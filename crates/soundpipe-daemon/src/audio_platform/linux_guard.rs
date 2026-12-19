use std::process::Command;

use soundpipe_proto::config::default_state_dir;
use soundpipe_proto::ipc::{DaemonRole, GainGuardAlert, IpcResponse};

use crate::bluez_guard::{extract_bt_mac_from_sink, get_avrcp_volume};
use crate::gain_guard::{
    default_easyeffects_config_path, ensure_easyeffects_bypassed, find_node_id_by_name,
    inspect_client_graph, inspect_receiver_graph, is_easyeffects_output_bypassed,
    restart_easyeffects_user_service, run_pw_dump,
};
use crate::state::DaemonState;
use crate::{AudioError, SENDER_NODE_NAME};

use super::{set_sink_unity_and_avrcp, switch_bt_profile_sbc_xq};

pub async fn run_gain_guard_fix(state: &DaemonState, action: &str) -> IpcResponse {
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

pub async fn refresh_gain_guard(
    state: &DaemonState,
    role: DaemonRole,
    output_sink: Option<String>,
    is_receiver_running: bool,
    lock_unity: bool,
) {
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
            let panic_muted = state.current_output_mute().await;
            let mut auto_healed = false;
            if lock_unity
                && !panic_muted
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
            let cur_vol = info.volume_pct.min(100);
            let mixer_muted = state
                .mixer
                .lock()
                .map(|m| m.is_master_muted())
                .unwrap_or(false);
            let cur_muted = info.muted || mixer_muted;
            let (vol_changed, mute_changed) = {
                let mut guard = state.inner.write().await;
                guard.active_alerts = alerts;
                guard.active_bt_codec = info.bt_codec;
                let prev_vol = guard.output_volume_pct;
                let prev_mute = guard.output_muted;
                guard.output_volume_pct = cur_vol;
                guard.output_muted = cur_muted;
                (prev_vol != cur_vol, prev_mute != cur_muted)
            };
            if vol_changed {
                let _ = state.output_volume_tx.send(cur_vol);
            }
            if mute_changed {
                let _ = state.output_mute_tx.send(cur_muted);
            }
        }
    }
}
