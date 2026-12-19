use std::sync::Mutex;

use windows::core::{implement, IUnknown, Interface, PROPVARIANT};
use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    eConsole, eRender, ActivateAudioInterfaceAsync, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
    IAudioClient, AUDIOCLIENT_ACTIVATION_PARAMS, AUDIOCLIENT_ACTIVATION_PARAMS_0,
    AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK, AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS,
    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
};
use windows::Win32::System::Com::{IAgileObject, IAgileObject_Impl, CLSCTX_ALL};
use windows::Win32::System::Threading::{GetCurrentProcessId, SetEvent, WaitForSingleObject};
use windows::Win32::System::Variant::VT_BLOB;

use super::{create_enumerator, EventHandle};

/// RAII guard that mutes the local Windows playback endpoint while Process Loopback
/// streams to the remote receiver, restoring the exact previous mute state on Drop.
pub struct LocalMuteGuard {
    prev_muted: bool,
    active: bool,
}

impl LocalMuteGuard {
    pub fn try_engage() -> Self {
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

pub fn activate_process_loopback_client() -> Result<IAudioClient, String> {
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

pub fn activate_endpoint_loopback_client() -> Result<IAudioClient, String> {
    let enumerator = create_enumerator().map_err(|e| e.to_string())?;
    unsafe {
        let dev = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|e| format!("GetDefaultAudioEndpoint failed: {e}"))?;
        dev.Activate::<IAudioClient>(CLSCTX_ALL, None)
            .map_err(|e| format!("endpoint IAudioClient activate failed: {e}"))
    }
}
