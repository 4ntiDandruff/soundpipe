use std::time::Duration;

use soundpipe_proto::ipc::SinkInfo;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use windows::core::PCWSTR;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    eConsole, eRender, IMMDevice, IMMDeviceEnumerator, DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::{CLSCTX_ALL, STGM_READ};

use super::{create_enumerator, pwstr_to_string_and_free, ComGuard};
use crate::state::DaemonState;
use crate::AudioError;

fn device_id(device: &IMMDevice) -> String {
    unsafe {
        device
            .GetId()
            .map(pwstr_to_string_and_free)
            .unwrap_or_default()
    }
}

fn device_friendly_name(device: &IMMDevice) -> String {
    unsafe {
        let Ok(store) = device.OpenPropertyStore(STGM_READ) else {
            return String::new();
        };
        let Ok(prop) = store.GetValue(&PKEY_Device_FriendlyName) else {
            return String::new();
        };
        match PropVariantToStringAlloc(&prop) {
            Ok(pwstr) => pwstr_to_string_and_free(pwstr),
            Err(_) => String::new(),
        }
    }
}

fn looks_like_bluetooth(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("bluetooth")
        || lower.contains("hands-free")
        || lower.contains("a2dp")
        || lower.contains("airpods")
        || lower.contains("ugreen")
        || lower.contains("buds")
        || lower.contains("earbuds")
        || lower.contains("tws")
}

pub fn resolve_render_device(
    enumerator: &IMMDeviceEnumerator,
    target_sink: Option<&str>,
) -> Result<IMMDevice, AudioError> {
    let wanted = target_sink.map(str::trim).filter(|s| !s.is_empty());
    if let Some(sink) = wanted {
        let wide: Vec<u16> = sink.encode_utf16().chain(std::iter::once(0)).collect();
        if let Ok(dev) = unsafe { enumerator.GetDevice(PCWSTR(wide.as_ptr())) } {
            return Ok(dev);
        }
        let needle = sink.to_ascii_lowercase();
        if let Ok(coll) = unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) } {
            let count = unsafe { coll.GetCount().unwrap_or(0) };
            for i in 0..count {
                if let Ok(dev) = unsafe { coll.Item(i) } {
                    let fname = device_friendly_name(&dev);
                    if fname.to_ascii_lowercase().contains(&needle) {
                        return Ok(dev);
                    }
                }
            }
        }
        return Err(AudioError::PipeWire(format!(
            "Windows audio output device '{sink}' not found"
        )));
    }

    unsafe {
        enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|e| AudioError::PipeWire(format!("default Windows audio output failed: {e}")))
    }
}

fn read_device_volume_and_mute(device: &IMMDevice) -> (u8, bool) {
    unsafe {
        let Ok(vol) = device.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) else {
            return (100, false);
        };
        let scalar = vol.GetMasterVolumeLevelScalar().unwrap_or(1.0);
        let muted = vol.GetMute().map(|b| b.as_bool()).unwrap_or(false);
        let pct = (scalar.clamp(0.0, 1.0) * 100.0).round() as u8;
        (pct, muted)
    }
}

pub fn list_output_sinks() -> Result<Vec<SinkInfo>, AudioError> {
    let _com = ComGuard::init_mta()?;
    let enumerator = create_enumerator()?;
    let default_id = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }
        .ok()
        .map(|d| device_id(&d))
        .unwrap_or_default();

    let coll = unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) }
        .map_err(|e| AudioError::PipeWire(format!("EnumAudioEndpoints failed: {e}")))?;
    let count = unsafe { coll.GetCount().unwrap_or(0) };
    let mut sinks = Vec::with_capacity(count as usize);

    for idx in 0..count {
        let Ok(dev) = (unsafe { coll.Item(idx) }) else {
            continue;
        };
        let id_str = device_id(&dev);
        let desc = device_friendly_name(&dev);
        let display = if desc.is_empty() {
            id_str.clone()
        } else {
            desc
        };
        let (volume_pct, muted) = read_device_volume_and_mute(&dev);
        let is_bt = looks_like_bluetooth(&display);
        sinks.push(SinkInfo {
            id: idx + 1,
            name: id_str.clone(),
            description: display.clone(),
            volume_pct,
            muted,
            is_default: !default_id.is_empty() && id_str == default_id,
            is_virtual: false,
            is_bluetooth: is_bt,
            bt_codec: None,
            bt_device_name: if is_bt { Some(display) } else { None },
        });
    }
    Ok(sinks)
}

pub fn read_sink_volume_and_mute_blocking(sink: &str) -> Result<(u8, bool), AudioError> {
    let _com = ComGuard::init_mta()?;
    let enumerator = create_enumerator()?;
    let dev = resolve_render_device(&enumerator, Some(sink))?;
    Ok(read_device_volume_and_mute(&dev))
}

pub fn read_sink_volume_pct_blocking(sink: &str) -> Result<u8, AudioError> {
    let (pct, _) = read_sink_volume_and_mute_blocking(sink)?;
    Ok(pct)
}

pub fn set_sink_mute_blocking(sink: &str, muted: bool) -> Result<bool, AudioError> {
    let _com = ComGuard::init_mta()?;
    let enumerator = create_enumerator()?;
    let dev = resolve_render_device(&enumerator, Some(sink))?;
    unsafe {
        let vol = dev
            .Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)
            .map_err(|e| AudioError::PipeWire(format!("IAudioEndpointVolume failed: {e}")))?;
        vol.SetMute(muted, std::ptr::null())
            .map_err(|e| AudioError::PipeWire(format!("SetMute failed: {e}")))?;
    }
    Ok(muted)
}

pub fn set_sink_volume_pct_blocking(sink: &str, pct: u8) -> Result<u8, AudioError> {
    let clamped = pct.min(100);
    let _com = ComGuard::init_mta()?;
    let enumerator = create_enumerator()?;
    let dev = resolve_render_device(&enumerator, Some(sink))?;
    unsafe {
        let vol = dev
            .Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)
            .map_err(|e| AudioError::PipeWire(format!("IAudioEndpointVolume failed: {e}")))?;
        let scalar = f32::from(clamped) / 100.0;
        vol.SetMasterVolumeLevelScalar(scalar, std::ptr::null())
            .map_err(|e| AudioError::PipeWire(format!("SetMasterVolumeLevelScalar failed: {e}")))?;
        if clamped > 0 {
            let _ = vol.SetMute(false, std::ptr::null());
        }
    }
    Ok(clamped)
}

pub fn spawn_windows_volume_watcher(
    state: DaemonState,
    mut cancel_rx: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_millis(250));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                _ = cancel_rx.changed() => {
                    if *cancel_rx.borrow() {
                        break;
                    }
                }
                _ = ticker.tick() => {
                    let (running, sink) = {
                        let guard = state.inner.read().await;
                        (
                            guard.receiver_running,
                            guard.config.output_sink.clone().unwrap_or_default(),
                        )
                    };
                    if !running {
                        continue;
                    }
                    if let Ok(Ok((live_vol, live_muted))) = tokio::task::spawn_blocking(move || {
                        read_sink_volume_and_mute_blocking(&sink)
                    })
                    .await
                    {
                        if live_vol != state.current_output_volume().await {
                            state.publish_output_volume(live_vol).await;
                        }
                        let mixer_muted = state
                            .mixer
                            .lock()
                            .map(|m| m.is_master_muted())
                            .unwrap_or(false);
                        let eff_muted = live_muted || mixer_muted;
                        if eff_muted != state.current_output_mute().await {
                            state.publish_output_mute(eff_muted).await;
                        }
                    }
                }
            }
        }
    })
}
