use soundpipe_proto::ipc::{DaemonRole, IpcResponse};

use crate::state::DaemonState;

use super::{read_sink_volume_pct, set_sink_unity_and_avrcp};

pub async fn run_gain_guard_fix(state: &DaemonState, action: &str) -> IpcResponse {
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

pub async fn refresh_gain_guard(
    state: &DaemonState,
    role: DaemonRole,
    output_sink: Option<String>,
    is_receiver_running: bool,
    lock_unity: bool,
) {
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
