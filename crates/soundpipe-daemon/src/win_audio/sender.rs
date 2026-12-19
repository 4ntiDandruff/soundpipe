use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use soundpipe_proto::packet::CHANNELS;
use tokio::sync::mpsc;
use windows::Win32::Media::Audio::{
    IAudioCaptureClient, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
};
use windows::Win32::System::Threading::WaitForSingleObject;

use super::loopback::{
    activate_endpoint_loopback_client, activate_process_loopback_client, LocalMuteGuard,
};
use super::{
    target_stereo_f32_48k_format, ComGuard, EventHandle, MmcssProAudioGuard, PowerAwakeGuard,
};
use crate::AudioError;

pub struct WinSenderHandle {
    stop_flag: Arc<AtomicBool>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl WinSenderHandle {
    pub fn start(
        _peer_name: &str,
        auto_mute_local: bool,
        frame_samples: usize,
        tx: mpsc::Sender<Vec<f32>>,
    ) -> Result<Self, AudioError> {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_bg = stop_flag.clone();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();

        let thread = thread::Builder::new()
            .name("soundpipe-win-sender".into())
            .spawn(move || {
                let run_res = (|| -> Result<(), String> {
                    let _com = ComGuard::init_mta().map_err(|e| e.to_string())?;
                    let _awake = PowerAwakeGuard::acquire();
                    let _mmcss = MmcssProAudioGuard::acquire();

                    let target_fmt = target_stereo_f32_48k_format();
                    let (client, use_event, is_process_loopback) =
                        match activate_process_loopback_client() {
                            Ok(c) => (c, true, true),
                            Err(_) => (activate_endpoint_loopback_client()?, false, false),
                        };

                    let stream_flags = if use_event {
                        AUDCLNT_STREAMFLAGS_LOOPBACK
                            | AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY
                    } else {
                        AUDCLNT_STREAMFLAGS_LOOPBACK
                            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY
                    };

                    unsafe {
                        client
                            .Initialize(
                                AUDCLNT_SHAREMODE_SHARED,
                                stream_flags,
                                200_000,
                                0,
                                &target_fmt,
                                None,
                            )
                            .map_err(|e| format!("WASAPI loopback Initialize failed: {e}"))?;
                    }

                    let event = if use_event {
                        let ev = EventHandle::new()?;
                        unsafe {
                            client
                                .SetEventHandle(ev.0)
                                .map_err(|e| format!("WASAPI SetEventHandle failed: {e}"))?;
                        }
                        Some(ev)
                    } else {
                        None
                    };

                    let capture: IAudioCaptureClient = unsafe {
                        client
                            .GetService()
                            .map_err(|e| format!("GetService(IAudioCaptureClient) failed: {e}"))?
                    };

                    // Only mute local physical speaker when Process Loopback is active
                    let _mute_guard = if is_process_loopback && auto_mute_local {
                        Some(LocalMuteGuard::try_engage())
                    } else {
                        None
                    };

                    unsafe {
                        client
                            .Start()
                            .map_err(|e| format!("WASAPI loopback Start failed: {e}"))?;
                    }

                    let _ = ready_tx.send(Ok(()));

                    let target_floats = frame_samples * usize::from(CHANNELS);
                    let mut accum: Vec<f32> = Vec::with_capacity(target_floats * 4);

                    while !stop_bg.load(Ordering::Acquire) {
                        if let Some(ref ev) = event {
                            unsafe {
                                let _ = WaitForSingleObject(ev.0, 25);
                            }
                        } else {
                            thread::sleep(Duration::from_millis(4));
                        }

                        loop {
                            let packet_frames = unsafe { capture.GetNextPacketSize().unwrap_or(0) };
                            if packet_frames == 0 {
                                break;
                            }
                            let mut data_ptr: *mut u8 = std::ptr::null_mut();
                            let mut num_frames = 0u32;
                            let mut flags = 0u32;
                            let hr = unsafe {
                                capture.GetBuffer(
                                    &mut data_ptr,
                                    &mut num_frames,
                                    &mut flags,
                                    None,
                                    None,
                                )
                            };
                            if hr.is_err() {
                                break;
                            }

                            let n_floats = (num_frames as usize) * usize::from(CHANNELS);
                            if (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0
                                || data_ptr.is_null()
                            {
                                accum.resize(accum.len() + n_floats, 0.0);
                            } else {
                                let slice = unsafe {
                                    std::slice::from_raw_parts(data_ptr.cast::<f32>(), n_floats)
                                };
                                accum.extend_from_slice(slice);
                            }

                            unsafe {
                                let _ = capture.ReleaseBuffer(num_frames);
                            }

                            while accum.len() >= target_floats {
                                let chunk: Vec<f32> = accum.drain(..target_floats).collect();
                                let _ = tx.try_send(chunk);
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
            .map_err(|e| AudioError::PipeWire(format!("spawn win-sender thread failed: {e}")))?;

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
                    "timed out starting Windows WASAPI loopback sender".into(),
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

impl Drop for WinSenderHandle {
    fn drop(&mut self) {
        self.stop();
    }
}
