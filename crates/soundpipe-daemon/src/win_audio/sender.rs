use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use soundpipe_proto::packet::CHANNELS;
use tokio::sync::mpsc;
use windows::core::{implement, IUnknown, Interface, PROPVARIANT};
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    eConsole, eRender, ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
    IAudioCaptureClient, IAudioClient, AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED,
    AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
    AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
    AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
};
use windows::Win32::System::Com::{IAgileObject, IAgileObject_Impl, CLSCTX_ALL};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcessId, SetEvent, WaitForSingleObject,
};
use windows::Win32::System::Variant::VT_BLOB;

use super::{
    create_enumerator, target_stereo_f32_48k_format, ComGuard, MmcssProAudioGuard, PowerAwakeGuard,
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

/// RAII guard that mutes the local Windows playback endpoint while Process Loopback
/// streams to the remote receiver, restoring the exact previous mute state on Drop.
struct LocalMuteGuard {
    prev_muted: bool,
    active: bool,
}

impl LocalMuteGuard {
    fn try_engage() -> Self {
        let mut guard = Self {
            prev_muted: false,
            active: false,
        };
        if let Ok(enumerator) = create_enumerator() {
            unsafe {
                if let Ok(dev) = enumerator.GetDefaultAudioEndpoint(eRender, eConsole) {
                    if let Ok(vol) = dev.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) {
                        guard.prev_muted = vol.GetMute().map(|b| b.as_bool()).unwrap_or(false);
                        if !guard.prev_muted && vol.SetMute(true, std::ptr::null()).is_ok() {
                            guard.active = true;
                        }
                    }
                }
            }
        }
        guard
    }
}

impl Drop for LocalMuteGuard {
    fn drop(&mut self) {
        if !self.active {
            return;
        }
        if let Ok(enumerator) = create_enumerator() {
            unsafe {
                if let Ok(dev) = enumerator.GetDefaultAudioEndpoint(eRender, eConsole) {
                    if let Ok(vol) = dev.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) {
                        let _ = vol.SetMute(self.prev_muted, std::ptr::null());
                    }
                }
            }
        }
    }
}

#[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
struct ProcessLoopbackHandler {
    done_event: HANDLE,
    result: Mutex<Option<windows::core::Result<IAudioClient>>>,
}

impl IAgileObject_Impl for ProcessLoopbackHandler_Impl {}

impl IActivateAudioInterfaceCompletionHandler_Impl for ProcessLoopbackHandler_Impl {
    fn ActivateCompleted(
        &self,
        activateoperation: Option<&IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        let outcome = (|| -> windows::core::Result<IAudioClient> {
            let op = activateoperation
                .ok_or_else(|| windows::core::Error::from(windows::Win32::Foundation::E_POINTER))?;
            let mut hr = windows::core::HRESULT(0);
            let mut unk: Option<IUnknown> = None;
            unsafe { op.GetActivateResult(&mut hr, &mut unk)? };
            hr.ok()?;
            let unk = unk.ok_or_else(|| {
                windows::core::Error::from(windows::Win32::Foundation::E_NOINTERFACE)
            })?;
            unk.cast::<IAudioClient>()
        })();
        if let Ok(mut slot) = self.result.lock() {
            *slot = Some(outcome);
        }
        unsafe {
            let _ = SetEvent(self.done_event);
        }
        Ok(())
    }
}

fn activate_process_loopback_client() -> Result<IAudioClient, String> {
    let done = EventHandle::new()?;
    let pid = unsafe { GetCurrentProcessId() };
    let params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };

    // Exact Win32 x64 PROPVARIANT layout for VT_BLOB (propidlbase.h).
    // Stack-backed and never passed to PropVariantClear; kept alive until WaitForSingleObject completes.
    #[repr(C)]
    struct RawBlobPropVariant {
        vt: u16,
        reserved1: u16,
        reserved2: u16,
        reserved3: u16,
        cb_size: u32,
        #[cfg(target_pointer_width = "64")]
        _pad: u32,
        p_blob_data: *const u8,
    }
    const _: () =
        assert!(std::mem::size_of::<RawBlobPropVariant>() == std::mem::size_of::<PROPVARIANT>());

    let raw_prop = RawBlobPropVariant {
        vt: VT_BLOB.0,
        reserved1: 0,
        reserved2: 0,
        reserved3: 0,
        cb_size: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
        #[cfg(target_pointer_width = "64")]
        _pad: 0,
        p_blob_data: (&params as *const AUDIOCLIENT_ACTIVATION_PARAMS).cast::<u8>(),
    };

    let handler_obj = ProcessLoopbackHandler {
        done_event: done.0,
        result: Mutex::new(None),
    };
    let handler: IActivateAudioInterfaceCompletionHandler = handler_obj.into();

    let _op = unsafe {
        ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some((&raw_prop as *const RawBlobPropVariant).cast::<PROPVARIANT>()),
            &handler,
        )
        .map_err(|e| format!("ActivateAudioInterfaceAsync failed: {e}"))?
    };

    let waited = unsafe { WaitForSingleObject(done.0, 5000) };
    if waited != WAIT_OBJECT_0 {
        return Err("timeout waiting for WASAPI Process Loopback activation".into());
    }

    let impl_ref: &ProcessLoopbackHandler = unsafe { windows::core::AsImpl::as_impl(&handler) };
    let res = impl_ref
        .result
        .lock()
        .ok()
        .and_then(|mut g| g.take())
        .ok_or_else(|| "Process Loopback callback produced no result".to_string())?;
    res.map_err(|e| format!("Process Loopback IAudioClient failed: {e}"))
}

fn activate_endpoint_loopback_client() -> Result<IAudioClient, String> {
    let enumerator = create_enumerator().map_err(|e| e.to_string())?;
    unsafe {
        let dev = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|e| format!("GetDefaultAudioEndpoint failed: {e}"))?;
        dev.Activate::<IAudioClient>(CLSCTX_ALL, None)
            .map_err(|e| format!("endpoint IAudioClient activate failed: {e}"))
    }
}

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
