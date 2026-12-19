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
        use std::process::Command;

        use soundpipe_proto::config::default_state_dir;

        use crate::gain_guard::{
            default_easyeffects_config_path, ensure_easyeffects_bypassed, find_node_id_by_name,
            restart_easyeffects_user_service, run_pw_dump,
        };

        match action {
            "bypass_easyeffects" => {
                let Some(cfg_path) = default_easyeffects_config_path() else {
                    return IpcResponse::Ok {
                        message: "EasyEffects not installed".into(),
                    };
                };
                let backup_dir = default_state_dir().join("backups");
                let res = tokio::task::spawn_blocking(move || {
                    let changed = ensure_easyeffects_bypassed(&cfg_path, &backup_dir)?;
                    if changed.is_some() {
                        restart_easyeffects_user_service();
                    }
                    Ok::<Option<std::path::PathBuf>, AudioError>(changed)
                })
                .await;
                match res {
                    Ok(Ok(Some(backup_path))) => IpcResponse::Ok {
                        message: format!(
                            "EasyEffects output bypassed (backup: {})",
                            backup_path.display()
                        ),
                    },
                    Ok(Ok(None)) => IpcResponse::Ok {
                        message: "EasyEffects output already bypassed".into(),
                    },
                    Ok(Err(e)) => IpcResponse::Error {
                        code: "fix_failed".into(),
                        message: e.to_string(),
                    },
                    Err(e) => IpcResponse::Error {
                        code: "fix_failed".into(),
                        message: e.to_string(),
                    },
                }
            }
            "lock_unity" => {
                let sink = state
                    .inner
                    .read()
                    .await
                    .config
                    .output_sink
                    .clone()
                    .unwrap_or_default();
                match set_sink_unity_and_avrcp(&sink).await {
                    Ok(()) => IpcResponse::Ok {
                        message: "Output sink and AVRCP locked to 100%".into(),
                    },
                    Err(e) => IpcResponse::Error {
                        code: "fix_failed".into(),
                        message: e.to_string(),
                    },
                }
            }
            "unmute_sender" => {
                let _ = tokio::task::spawn_blocking(|| {
                    if let Ok(dump) = run_pw_dump() {
                        if let Some(id) = find_node_id_by_name(&dump, SENDER_NODE_NAME) {
                            let id_s = id.to_string();
                            let _ = Command::new("wpctl")
                                .args(["set-mute", &id_s, "0"])
                                .status();
                            let _ = Command::new("wpctl")
                                .args(["set-volume", &id_s, "1.0"])
                                .status();
                        }
                    }
                })
                .await;
                IpcResponse::Ok {
                    message: "Sender sink unmuted and set to 100%".into(),
                }
            }
            _ => IpcResponse::Error {
                code: "unknown_action".into(),
                message: "unsupported Gain-Guard fix action".into(),
            },
        }
    }

    #[cfg(target_os = "windows")]
    {
        match action {
            "lock_unity" => {
                let sink = state
                    .inner
                    .read()
                    .await
                    .config
                    .output_sink
                    .clone()
                    .unwrap_or_default();
                match set_sink_unity_and_avrcp(&sink).await {
                    Ok(()) => IpcResponse::Ok {
                        message: "Windows output endpoint set to 100%".into(),
                    },
                    Err(e) => IpcResponse::Error {
                        code: "fix_failed".into(),
                        message: e.to_string(),
                    },
                }
            }
            "bypass_easyeffects" | "unmute_sender" => IpcResponse::Ok {
                message: "No Linux DSP guard action required on Windows".into(),
            },
            _ => IpcResponse::Error {
                code: "unknown_action".into(),
                message: "unsupported Gain-Guard fix action".into(),
            },
        }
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
        use soundpipe_proto::config::default_state_dir;
        use soundpipe_proto::ipc::GainGuardAlert;

        use crate::bluez_guard::{extract_bt_mac_from_sink, get_avrcp_volume};
        use crate::gain_guard::{
            default_easyeffects_config_path, ensure_easyeffects_bypassed, inspect_client_graph,
            inspect_receiver_graph, is_easyeffects_output_bypassed,
            restart_easyeffects_user_service, run_pw_dump,
        };

        let Ok(Ok(dump)) = tokio::task::spawn_blocking(run_pw_dump).await else {
            return;
        };

        match role {
            DaemonRole::Sender => {
                let raw_alerts: Vec<GainGuardAlert> = inspect_client_graph(&dump);
                let mut remaining = Vec::new();
                for alert in raw_alerts {
                    match alert {
                        GainGuardAlert::DoubleDspDetected { .. } => {
                            if let Some(cfg_path) = default_easyeffects_config_path() {
                                if !is_easyeffects_output_bypassed(&cfg_path) {
                                    let backup_dir = default_state_dir().join("backups");
                                    let _ = tokio::task::spawn_blocking(move || {
                                        if let Ok(Some(_)) =
                                            ensure_easyeffects_bypassed(&cfg_path, &backup_dir)
                                        {
                                            restart_easyeffects_user_service();
                                        }
                                    })
                                    .await;
                                }
                            }
                        }
                        GainGuardAlert::ClientVolumeLowOrMuted { .. } => {}
                        other => remaining.push(other),
                    }
                }
                state.inner.write().await.active_alerts = remaining;
            }
            DaemonRole::Receiver => {
                let sink = output_sink.unwrap_or_default();
                let pre = inspect_receiver_graph(&dump, &sink, None);
                if !is_receiver_running {
                    let mut guard = state.inner.write().await;
                    guard.active_alerts.clear();
                    guard.active_bt_codec = pre.bt_codec;
                    return;
                }

                let avrcp = if let Some(mac) = extract_bt_mac_from_sink(&pre.resolved_sink) {
                    get_avrcp_volume(&mac).await.ok().flatten()
                } else {
                    None
                };
                let mut info = inspect_receiver_graph(&dump, &sink, avrcp);
                let mut auto_healed = false;
                if lock_unity
                    && info
                        .alerts
                        .iter()
                        .any(|a| matches!(a, GainGuardAlert::OutputVolumeLow { .. }))
                    && set_sink_unity_and_avrcp(&sink).await.is_ok()
                {
                    auto_healed = true;
                }
                for alert in &info.alerts {
                    if let GainGuardAlert::BluetoothSuboptimalCodec { device_name, .. } = alert {
                        if switch_bt_profile_sbc_xq(device_name.clone())
                            .await
                            .unwrap_or(false)
                        {
                            auto_healed = true;
                        }
                    }
                }
                if auto_healed {
                    if let Ok(Ok(fresh_dump)) = tokio::task::spawn_blocking(run_pw_dump).await {
                        let fresh_pre = inspect_receiver_graph(&fresh_dump, &sink, None);
                        let fresh_avrcp =
                            if let Some(mac) = extract_bt_mac_from_sink(&fresh_pre.resolved_sink) {
                                get_avrcp_volume(&mac).await.ok().flatten()
                            } else {
                                None
                            };
                        info = inspect_receiver_graph(&fresh_dump, &sink, fresh_avrcp);
                    }
                }
                let alerts = if lock_unity {
                    info.alerts
                } else {
                    info.alerts
                        .into_iter()
                        .filter(|a| !matches!(a, GainGuardAlert::OutputVolumeLow { .. }))
                        .collect()
                };
                let cur_vol = if info.muted {
                    0
                } else {
                    info.volume_pct.min(100)
                };
                let changed = {
                    let mut guard = state.inner.write().await;
                    guard.active_alerts = alerts;
                    guard.active_bt_codec = info.bt_codec;
                    let prev = guard.output_volume_pct;
                    guard.output_volume_pct = cur_vol;
                    prev != cur_vol
                };
                if changed {
                    let _ = state.output_volume_tx.send(cur_vol);
                }
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        let _ = lock_unity;
        match role {
            DaemonRole::Sender => {
                state.inner.write().await.active_alerts.clear();
            }
            DaemonRole::Receiver => {
                if !is_receiver_running {
                    let mut guard = state.inner.write().await;
                    guard.active_alerts.clear();
                    guard.active_bt_codec = None;
                    return;
                }
                let sink = output_sink.unwrap_or_default();
                let vol = read_sink_volume_pct(&sink).await.ok();
                let changed = {
                    let mut guard = state.inner.write().await;
                    guard.active_alerts.clear();
                    guard.active_bt_codec = None;
                    if let Some(v) = vol {
                        let prev = guard.output_volume_pct;
                        guard.output_volume_pct = v;
                        prev != v
                    } else {
                        false
                    }
                };
                if changed {
                    if let Some(v) = vol {
                        let _ = state.output_volume_tx.send(v);
                    }
                }
            }
        }
    }
}
