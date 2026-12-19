#[cfg(target_os = "linux")]
mod linux_guard;
#[cfg(target_os = "windows")]
mod windows_guard;

use std::sync::{Arc, Mutex};

use soundpipe_dsp::mixer::MultiSenderMixer;
use soundpipe_proto::ipc::{DaemonRole, IpcResponse, SinkInfo};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::state::DaemonState;
use crate::{AudioError, SENDER_NODE_NAME};

#[cfg(target_os = "linux")]
pub type PlatformReceiverHandle = crate::pw_receiver::PwReceiverHandle;
#[cfg(target_os = "windows")]
pub type PlatformReceiverHandle = crate::win_audio::WinReceiverHandle;

#[cfg(target_os = "linux")]
pub type PlatformSenderHandle = crate::pw_sender::PwSenderHandle;
#[cfg(target_os = "windows")]
pub type PlatformSenderHandle = crate::win_audio::WinSenderHandle;

pub fn validate_target_sink(sink_name: &str) -> Result<(), AudioError> {
    let trimmed = sink_name.trim();
    if trimmed == SENDER_NODE_NAME || trimmed.contains(SENDER_NODE_NAME) {
        return Err(AudioError::SelfLoopBlocked);
    }
    Ok(())
}

pub fn start_receiver(
    target_sink: Option<String>,
    mixer: Arc<Mutex<MultiSenderMixer>>,
) -> Result<PlatformReceiverHandle, AudioError> {
    if let Some(ref sink) = target_sink {
        if !sink.trim().is_empty() {
            validate_target_sink(sink)?;
        }
    }
    PlatformReceiverHandle::start(target_sink, mixer)
}

pub fn start_sender(
    peer_name: &str,
    auto_default: bool,
    frame_samples: usize,
    tx: mpsc::Sender<Vec<f32>>,
) -> Result<PlatformSenderHandle, AudioError> {
    PlatformSenderHandle::start(peer_name, auto_default, frame_samples, tx)
}

pub async fn list_output_sinks() -> Result<Vec<SinkInfo>, AudioError> {
    #[cfg(target_os = "linux")]
    {
        let dump = tokio::task::spawn_blocking(crate::gain_guard::run_pw_dump)
            .await
            .map_err(|e| AudioError::PipeWire(e.to_string()))??;
        Ok(crate::gain_guard::list_sinks_from_pw_dump(&dump))
    }
    #[cfg(target_os = "windows")]
    {
        tokio::task::spawn_blocking(crate::win_audio::list_output_sinks)
            .await
            .map_err(|e| AudioError::PipeWire(e.to_string()))?
    }
}

pub async fn read_sink_volume_pct(sink: &str) -> Result<u8, AudioError> {
    #[cfg(target_os = "linux")]
    {
        crate::bluez_guard::read_sink_volume_pct(sink).await
    }
    #[cfg(target_os = "windows")]
    {
        let sink_owned = sink.to_string();
        tokio::task::spawn_blocking(move || {
            crate::win_audio::read_sink_volume_pct_blocking(&sink_owned)
        })
        .await
        .map_err(|e| AudioError::PipeWire(e.to_string()))?
    }
}

pub async fn read_sink_volume_and_mute(sink: &str) -> Result<(u8, bool), AudioError> {
    #[cfg(target_os = "linux")]
    {
        crate::bluez_guard::read_sink_volume_and_mute(sink).await
    }
    #[cfg(target_os = "windows")]
    {
        let sink_owned = sink.to_string();
        tokio::task::spawn_blocking(move || {
            crate::win_audio::read_sink_volume_and_mute_blocking(&sink_owned)
        })
        .await
        .map_err(|e| AudioError::PipeWire(e.to_string()))?
    }
}

pub async fn set_sink_volume_pct(sink: &str, pct: u8) -> Result<u8, AudioError> {
    #[cfg(target_os = "linux")]
    {
        crate::bluez_guard::set_sink_volume_pct(sink, pct).await
    }
    #[cfg(target_os = "windows")]
    {
        let sink_owned = sink.to_string();
        tokio::task::spawn_blocking(move || {
            crate::win_audio::set_sink_volume_pct_blocking(&sink_owned, pct)
        })
        .await
        .map_err(|e| AudioError::PipeWire(e.to_string()))?
    }
}

pub async fn set_sink_mute(sink: &str, muted: bool) -> Result<bool, AudioError> {
    #[cfg(target_os = "linux")]
    {
        crate::bluez_guard::set_sink_mute(sink, muted).await
    }
    #[cfg(target_os = "windows")]
    {
        let sink_owned = sink.to_string();
        tokio::task::spawn_blocking(move || {
            crate::win_audio::set_sink_mute_blocking(&sink_owned, muted)
        })
        .await
        .map_err(|e| AudioError::PipeWire(e.to_string()))?
    }
}

pub async fn set_sink_unity_and_avrcp(sink: &str) -> Result<(), AudioError> {
    #[cfg(target_os = "linux")]
    {
        crate::bluez_guard::set_sink_unity_and_avrcp(sink).await
    }
    #[cfg(target_os = "windows")]
    {
        let _ = set_sink_volume_pct(sink, 100).await?;
        Ok(())
    }
}

pub async fn switch_bt_profile_sbc_xq(device_name: String) -> Result<bool, AudioError> {
    #[cfg(target_os = "linux")]
    {
        tokio::task::spawn_blocking(move || {
            crate::bluez_guard::switch_bt_profile_sbc_xq(&device_name)
        })
        .await
        .map_err(|e| AudioError::PipeWire(e.to_string()))?
    }
    #[cfg(target_os = "windows")]
    {
        let _ = device_name;
        Ok(false)
    }
}

pub fn spawn_output_guard(state: DaemonState, cancel_rx: watch::Receiver<bool>) -> JoinHandle<()> {
    #[cfg(target_os = "linux")]
    {
        crate::bluez_guard::spawn_bluez_reconnect_guard(state, cancel_rx)
    }
    #[cfg(target_os = "windows")]
    {
        crate::win_audio::spawn_windows_volume_watcher(state, cancel_rx)
    }
}

pub async fn run_platform_gain_guard_fix(state: &DaemonState, action: &str) -> IpcResponse {
    #[cfg(target_os = "linux")]
    {
        linux_guard::run_gain_guard_fix(state, action).await
    }
    #[cfg(target_os = "windows")]
    {
        windows_guard::run_gain_guard_fix(state, action).await
    }
}

pub async fn refresh_platform_gain_guard(
    state: &DaemonState,
    role: DaemonRole,
    output_sink: Option<String>,
    is_receiver_running: bool,
    lock_unity: bool,
) {
    #[cfg(target_os = "linux")]
    {
        linux_guard::refresh_gain_guard(state, role, output_sink, is_receiver_running, lock_unity)
            .await;
    }
    #[cfg(target_os = "windows")]
    {
        windows_guard::refresh_gain_guard(
            state,
            role,
            output_sink,
            is_receiver_running,
            lock_unity,
        )
        .await;
    }
}
