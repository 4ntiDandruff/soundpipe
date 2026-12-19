pub mod devices;
pub mod loopback;
pub mod receiver;
pub mod sender;

use soundpipe_proto::packet::{CHANNELS, SAMPLE_RATE};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX};
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED,
};
use windows::Win32::System::Power::{SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW,
};

use crate::AudioError;

pub use devices::{
    list_output_sinks, read_sink_volume_and_mute_blocking, read_sink_volume_pct_blocking,
    resolve_render_device, set_sink_mute_blocking, set_sink_volume_pct_blocking,
    spawn_windows_volume_watcher,
};
pub use receiver::WinReceiverHandle;
pub use sender::WinSenderHandle;

pub struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    pub fn init_mta() -> Result<Self, AudioError> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Ok(Self {
                should_uninit: true,
            })
        } else if hr.0 == -2147417850_i32 {
            // RPC_E_CHANGED_MODE means thread already initialized COM
            Ok(Self {
                should_uninit: false,
            })
        } else {
            Err(AudioError::PipeWire(format!("CoInitializeEx failed: {hr}")))
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe { CoUninitialize() };
        }
    }
}

pub struct PowerAwakeGuard;

impl PowerAwakeGuard {
    pub fn acquire() -> Self {
        unsafe {
            let _ = SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED);
        }
        Self
    }
}

impl Drop for PowerAwakeGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = SetThreadExecutionState(ES_CONTINUOUS);
        }
    }
}

pub struct MmcssProAudioGuard {
    handle: HANDLE,
}

impl MmcssProAudioGuard {
    pub fn acquire() -> Self {
        let mut task_idx = 0u32;
        let task_name: Vec<u16> = "Pro Audio\0".encode_utf16().collect();
        let handle = unsafe {
            AvSetMmThreadCharacteristicsW(PCWSTR(task_name.as_ptr()), &mut task_idx)
                .unwrap_or_default()
        };
        Self { handle }
    }
}

impl Drop for MmcssProAudioGuard {
    fn drop(&mut self) {
        if !self.handle.is_invalid() && !self.handle.0.is_null() {
            unsafe {
                let _ = AvRevertMmThreadCharacteristics(self.handle);
            }
        }
    }
}

pub struct EventHandle(pub HANDLE);

impl EventHandle {
    pub fn new() -> Result<Self, String> {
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

pub fn target_stereo_f32_48k_format() -> WAVEFORMATEX {
    let channels = CHANNELS;
    let bits = 32u16;
    let block_align = channels * (bits / 8);
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
        nChannels: channels,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * u32::from(block_align),
        nBlockAlign: block_align,
        wBitsPerSample: bits,
        cbSize: 0,
    }
}

pub fn create_enumerator() -> Result<IMMDeviceEnumerator, AudioError> {
    unsafe {
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
            .map_err(|e| AudioError::PipeWire(format!("MMDeviceEnumerator failed: {e}")))
    }
}

pub fn pwstr_to_string_and_free(ptr: PWSTR) -> String {
    if ptr.is_null() {
        return String::new();
    }
    let s = unsafe { ptr.to_string().unwrap_or_default() };
    unsafe { CoTaskMemFree(Some(ptr.0.cast())) };
    s
}
