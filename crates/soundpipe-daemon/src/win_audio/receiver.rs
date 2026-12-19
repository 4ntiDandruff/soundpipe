use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use soundpipe_dsp::mixer::MultiSenderMixer;
use soundpipe_proto::packet::CHANNELS;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::Audio::{
    IAudioClient, IAudioRenderClient, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
};
use windows::Win32::System::Com::CLSCTX_ALL;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

use super::{
    create_enumerator, resolve_render_device, target_stereo_f32_48k_format, ComGuard,
    MmcssProAudioGuard, PowerAwakeGuard,
};
use crate::AudioError;

struct EventHandle(HANDLE);

impl EventHandle {
    fn new() -> Result<Self, String> {
        let h = unsafe { CreateEventW(None, false, false, None) }
            .map_err(|e| format!("CreateEventW failed: {e}"))?;
        Ok(Self(h))
    }
}

impl Drop for EventHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0 .0.is_null() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

pub struct WinReceiverHandle {
    stop_flag: Arc<AtomicBool>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl WinReceiverHandle {
    pub fn start(
        target_sink: Option<String>,
        mixer: Arc<Mutex<MultiSenderMixer>>,
    ) -> Result<Self, AudioError> {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_bg = stop_flag.clone();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();

        let thread = thread::Builder::new()
            .name("soundpipe-win-receiver".into())
            .spawn(move || {
                let run_res = (|| -> Result<(), String> {
                    let _com = ComGuard::init_mta().map_err(|e| e.to_string())?;
                    let _awake = PowerAwakeGuard::acquire();
                    let _mmcss = MmcssProAudioGuard::acquire();

                    let enumerator = create_enumerator().map_err(|e| e.to_string())?;
                    let dev = resolve_render_device(&enumerator, target_sink.as_deref())
                        .map_err(|e| e.to_string())?;
                    let client: IAudioClient = unsafe {
                        dev.Activate(CLSCTX_ALL, None)
                            .map_err(|e| format!("WASAPI render Activate failed: {e}"))?
                    };

                    let target_fmt = target_stereo_f32_48k_format();
                    let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                        | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;

                    unsafe {
                        client
                            .Initialize(
                                AUDCLNT_SHAREMODE_SHARED,
                                flags,
                                200_000,
                                0,
                                &target_fmt,
                                None,
                            )
                            .map_err(|e| format!("WASAPI render Initialize failed: {e}"))?;
                    }

                    let event = EventHandle::new()?;
                    unsafe {
                        client
                            .SetEventHandle(event.0)
                            .map_err(|e| format!("WASAPI render SetEventHandle failed: {e}"))?;
                    }

                    let buf_frames = unsafe {
                        client
                            .GetBufferSize()
                            .map_err(|e| format!("GetBufferSize failed: {e}"))?
                    };
                    let render: IAudioRenderClient = unsafe {
                        client
                            .GetService()
                            .map_err(|e| format!("GetService(IAudioRenderClient) failed: {e}"))?
                    };

                    let mut scratch = vec![0.0f32; (buf_frames as usize) * usize::from(CHANNELS)];

                    unsafe {
                        if let Ok(ptr) = render.GetBuffer(buf_frames) {
                            let slice =
                                std::slice::from_raw_parts_mut(ptr.cast::<f32>(), scratch.len());
                            slice.fill(0.0);
                            let _ = render.ReleaseBuffer(buf_frames, 0);
                        }
                        client
                            .Start()
                            .map_err(|e| format!("WASAPI render Start failed: {e}"))?;
                    }

                    let _ = ready_tx.send(Ok(()));

                    while !stop_bg.load(Ordering::Acquire) {
                        unsafe {
                            let _ = WaitForSingleObject(event.0, 40);
                        }
                        if stop_bg.load(Ordering::Acquire) {
                            break;
                        }
                        let padding = unsafe { client.GetCurrentPadding().unwrap_or(buf_frames) };
                        let avail = buf_frames.saturating_sub(padding);
                        if avail == 0 {
                            continue;
                        }
                        let n_floats = (avail as usize) * usize::from(CHANNELS);
                        scratch.resize(n_floats, 0.0);
                        if let Ok(mut guard) = mixer.lock() {
                            guard.mix_block(&mut scratch[..n_floats]);
                        } else {
                            scratch[..n_floats].fill(0.0);
                        }

                        unsafe {
                            if let Ok(ptr) = render.GetBuffer(avail) {
                                let dst =
                                    std::slice::from_raw_parts_mut(ptr.cast::<f32>(), n_floats);
                                dst.copy_from_slice(&scratch[..n_floats]);
                                let _ = render.ReleaseBuffer(avail, 0);
                            }
                        }
                    }

                    unsafe {
                        let _ = client.Stop();
                    }
                    Ok(())
                })();

                if let Err(err) = run_res {
                    let _ = ready_tx.send(Err(err));
                }
            })
            .map_err(|e| AudioError::PipeWire(format!("spawn win-receiver thread failed: {e}")))?;

        match ready_rx.recv_timeout(Duration::from_secs(6)) {
            Ok(Ok(())) => Ok(Self {
                stop_flag,
                thread: Mutex::new(Some(thread)),
            }),
            Ok(Err(e)) => {
                stop_flag.store(true, Ordering::Release);
                let _ = thread.join();
                Err(AudioError::PipeWire(e))
            }
            Err(_) => {
                stop_flag.store(true, Ordering::Release);
                let _ = thread.join();
                Err(AudioError::PipeWire(
                    "timed out starting Windows WASAPI receiver".into(),
                ))
            }
        }
    }

    pub fn stop(&self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Ok(mut slot) = self.thread.lock() {
            if let Some(handle) = slot.take() {
                let _ = handle.join();
            }
        }
    }
}

impl Drop for WinReceiverHandle {
    fn drop(&mut self) {
        self.stop();
    }
}
