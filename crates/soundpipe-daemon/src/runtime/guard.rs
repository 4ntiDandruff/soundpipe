use std::time::Duration;

use soundpipe_proto::control::DEFAULT_CONTROL_PORT;
use soundpipe_proto::ipc::{DaemonRole, IpcResponse};

use crate::audio_platform::{refresh_platform_gain_guard, run_platform_gain_guard_fix};
use crate::discovery::MdnsService;
use crate::net_control::SenderControlClient;

use super::{resolve_host_port, DaemonRuntime};

impl DaemonRuntime {
    pub async fn start_discovery(&self) {
        let Ok((browser, mut rx)) = MdnsService::browse() else {
            return;
        };
        let st = self.state.clone();
        let task = tokio::spawn(async move {
            while rx.changed().await.is_ok() {
                let list = rx.borrow().clone();
                st.inner.write().await.discovered = list;
            }
        });
        *self.mdns_browser.lock().await = Some((browser, task));
    }

    pub(super) async fn run_gain_guard_fix(&self, action: &str) -> IpcResponse {
        let resp = run_platform_gain_guard_fix(&self.state, action).await;
        if matches!(resp, IpcResponse::Ok { .. }) {
            self.refresh_gain_guard().await;
        }
        resp
    }

    pub async fn refresh_gain_guard(&self) {
        let (role, output_sink, is_sender_connected, is_receiver_running, lock_unity) = {
            let guard = self.state.inner.read().await;
            let effective_role = if guard.receiver_running {
                DaemonRole::Receiver
            } else if guard.connected_peer_id.is_some() {
                DaemonRole::Sender
            } else {
                guard.config.role
            };
            (
                effective_role,
                guard.config.output_sink.clone(),
                guard.connected_peer_id.is_some(),
                guard.receiver_running,
                guard.config.lock_output_unity,
            )
        };

        if role == DaemonRole::Sender && !is_sender_connected {
            let idle_peer = {
                let mut guard = self.state.inner.write().await;
                guard.active_alerts.clear();
                guard
                    .peers
                    .iter()
                    .find(|p| p.auto_connect && p.control_port > 0)
                    .or_else(|| guard.peers.iter().find(|p| p.control_port > 0))
                    .cloned()
            };
            if let Some(peer) = idle_peer {
                let addr_raw = format!("{}:{}", peer.last_addr, peer.control_port);
                if let Some(addr) = resolve_host_port(&addr_raw, DEFAULT_CONTROL_PORT) {
                    if let Ok(Ok(vol)) = tokio::time::timeout(
                        Duration::from_millis(600),
                        SenderControlClient::get_remote_output_volume_standalone(addr, &peer),
                    )
                    .await
                    {
                        self.state.publish_output_volume(vol).await;
                    }
                }
            }
            return;
        }

        refresh_platform_gain_guard(
            &self.state,
            role,
            output_sink,
            is_receiver_running,
            lock_unity,
        )
        .await;
    }
}
