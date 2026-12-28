mod guard;
mod receiver;
mod sender;
mod test_tone;

use std::collections::VecDeque;
use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use soundpipe_proto::control::DEFAULT_CONTROL_PORT;
use soundpipe_proto::ipc::{DaemonRole, IpcRequest, IpcResponse, PublicPeer};
use tokio::sync::{watch, Mutex, Notify};
use tokio::task::JoinHandle;

use crate::audio_platform::{
    list_output_sinks, set_sink_volume_pct, switch_bt_profile_sbc_xq, validate_target_sink,
    PlatformReceiverHandle,
};
use crate::discovery::{MdnsAdvertiser, MdnsBrowser};
use crate::net_control::{apply_local_output_mute, ReceiverControlServer, SenderControlClient};
use crate::net_media::UdpMediaReceiver;
use crate::state::DaemonState;

pub(super) struct LiveReceiver {
    pub(super) ctrl: ReceiverControlServer,
    pub(super) media: UdpMediaReceiver,
    pub(super) pw: PlatformReceiverHandle,
    pub(super) mdns: Option<MdnsAdvertiser>,
    pub(super) bluez_cancel: watch::Sender<bool>,
    pub(super) bluez_task: JoinHandle<()>,
}

impl LiveReceiver {
    pub(super) async fn stop(self) {
        let _ = self.bluez_cancel.send(true);
        self.bluez_task.abort();
        if let Some(adv) = self.mdns {
            adv.shutdown();
        }
        self.ctrl.shutdown();
        self.media.shutdown_and_wait().await;
        self.pw.stop();
    }
}

pub(super) struct LiveSender {
    pub(super) cancel_tx: watch::Sender<bool>,
    pub(super) remote_vol_tx: watch::Sender<Option<u8>>,
    pub(super) remote_mute_tx: watch::Sender<Option<bool>>,
    pub(super) frame_samples: usize,
    pub(super) test_overlay: Arc<StdMutex<VecDeque<Vec<f32>>>>,
    pub(super) test_notify: Arc<Notify>,
    pub(super) task: JoinHandle<()>,
}

impl LiveSender {
    pub(super) async fn stop(self) {
        let _ = self.cancel_tx.send(true);
        let _ = tokio::time::timeout(Duration::from_secs(3), self.task).await;
    }
}

pub struct DaemonRuntime {
    pub state: DaemonState,
    pub(super) receiver: Mutex<Option<LiveReceiver>>,
    pub(super) sender: Mutex<Option<LiveSender>>,
    pub(super) mdns_browser: Mutex<Option<(MdnsBrowser, JoinHandle<()>)>>,
    test_tone_active: Arc<AtomicBool>,
}

impl DaemonRuntime {
    pub fn new(state: DaemonState) -> Arc<Self> {
        Arc::new(Self {
            state,
            receiver: Mutex::new(None),
            sender: Mutex::new(None),
            mdns_browser: Mutex::new(None),
            test_tone_active: Arc::new(AtomicBool::new(false)),
        })
    }

    pub async fn handle_request(&self, req: IpcRequest) -> IpcResponse {
        match req {
            IpcRequest::GetState => {
                self.refresh_gain_guard().await;
                IpcResponse::State(Box::new(self.state.snapshot().await))
            }
            IpcRequest::SetMode { role } => {
                // Never kill a live Sender or Receiver merely for switching view tabs;
                // only persist preferred idle role when neither engine is actively running.
                let updated = {
                    let mut guard = self.state.inner.write().await;
                    if guard.receiver_running || guard.connected_peer_id.is_some() {
                        false
                    } else {
                        guard.config.role = role;
                        true
                    }
                };
                if updated {
                    if let Err(e) = self.state.save_config().await {
                        return err_resp("config_save_failed", &e.to_string());
                    }
                }
                self.refresh_gain_guard().await;
                IpcResponse::State(Box::new(self.state.snapshot().await))
            }
            IpcRequest::UpdateConfig { config } => {
                if let Some(ref sink) = config.output_sink {
                    if !sink.trim().is_empty() {
                        if let Err(e) = validate_target_sink(sink) {
                            return err_resp("self_loop_blocked", &e.to_string());
                        }
                    }
                }
                let ducking = config.auto_ducking_enabled;
                {
                    let mut guard = self.state.inner.write().await;
                    guard.config = config;
                }
                if let Ok(mut mixer) = self.state.mixer.lock() {
                    mixer.set_ducking_enabled(ducking);
                }
                if let Err(e) = self.state.save_config().await {
                    return err_resp("config_save_failed", &e.to_string());
                }
                IpcResponse::State(Box::new(self.state.snapshot().await))
            }
            IpcRequest::StartReceiver { target_sink } => self.start_receiver(target_sink).await,
            IpcRequest::StopReceiver => {
                self.stop_receiver_inner().await;
                {
                    let mut guard = self.state.inner.write().await;
                    guard.config.receiver_autostart = false;
                    guard.active_alerts.clear();
                }
                let _ = self.state.save_config().await;
                IpcResponse::Ok {
                    message: "receiver stopped".into(),
                }
            }
            IpcRequest::StartPairing => {
                let status = self.state.start_pairing(Duration::from_secs(120)).await;
                IpcResponse::PairingStarted {
                    pin: status.pin.unwrap_or_default(),
                    expires_in_secs: status.expires_in_secs,
                    qr_svg: status.qr_svg,
                    pair_uri: status.pair_uri,
                }
            }
            IpcRequest::StopPairing => {
                self.state.stop_pairing().await;
                IpcResponse::Ok {
                    message: "pairing stopped".into(),
                }
            }
            IpcRequest::PairWithServer { addr, pin } => self.pair_with_server(&addr, &pin).await,
            IpcRequest::Connect {
                peer_id,
                mode,
                jitter_ms,
            } => self.connect_sender(&peer_id, mode, jitter_ms).await,
            IpcRequest::Disconnect => {
                self.stop_sender_inner().await;
                {
                    let mut guard = self.state.inner.write().await;
                    guard.active_alerts.clear();
                    for p in &mut guard.peers {
                        p.auto_connect = false;
                    }
                }
                let _ = self.state.save_peers().await;
                IpcResponse::Ok {
                    message: "disconnected".into(),
                }
            }
            IpcRequest::SetSenderTrim {
                sender_id,
                trim_pct,
            } => {
                let clamped = trim_pct.min(100);
                self.state
                    .mixer
                    .lock()
                    .expect("mixer lock poisoned")
                    .set_trim(sender_id, f32::from(clamped) / 100.0);
                let peer_id_opt = {
                    let guard = self.state.inner.read().await;
                    guard
                        .active_senders
                        .get(&sender_id)
                        .map(|m| m.peer_id.clone())
                };
                if let Some(pid) = peer_id_opt {
                    {
                        let mut guard = self.state.inner.write().await;
                        if let Some(p) = guard.peers.iter_mut().find(|p| p.peer_id == pid) {
                            p.trim_pct = clamped;
                        }
                    }
                    let _ = self.state.save_peers().await;
                }
                IpcResponse::Ok {
                    message: format!("trim set to {clamped}%"),
                }
            }
            IpcRequest::SetSenderMute { sender_id, muted } => {
                self.state
                    .mixer
                    .lock()
                    .expect("mixer lock poisoned")
                    .set_mute(sender_id, muted);
                IpcResponse::Ok {
                    message: if muted { "muted" } else { "unmuted" }.into(),
                }
            }
            IpcRequest::SetOutputVolume { volume_pct } => {
                let clamped = volume_pct.min(100);
                let (rx_running, role, sink, active_peer) = {
                    let guard = self.state.inner.read().await;
                    let target_peer = guard
                        .connected_peer_id
                        .as_ref()
                        .and_then(|id| guard.peers.iter().find(|p| &p.peer_id == id))
                        .or_else(|| {
                            guard
                                .peers
                                .iter()
                                .find(|p| p.auto_connect && p.control_port > 0)
                        })
                        .or_else(|| guard.peers.iter().find(|p| p.control_port > 0))
                        .cloned();
                    (
                        guard.receiver_running,
                        guard.config.role,
                        guard.config.output_sink.clone().unwrap_or_default(),
                        target_peer,
                    )
                };

                if rx_running {
                    match set_sink_volume_pct(&sink, clamped).await {
                        Ok(final_pct) => {
                            self.state.publish_output_volume(final_pct).await;
                            if clamped > 0 {
                                if let Ok(mut mixer) = self.state.mixer.lock() {
                                    mixer.set_master_muted(false);
                                }
                                self.state.publish_output_mute(false).await;
                            }
                            IpcResponse::Ok {
                                message: format!("output volume set to {final_pct}%"),
                            }
                        }
                        Err(e) => err_resp("volume_failed", &e.to_string()),
                    }
                } else if let Some(live) = self.sender.lock().await.as_ref() {
                    let _ = live.remote_vol_tx.send(Some(clamped));
                    self.state.publish_output_volume(clamped).await;
                    if clamped > 0 {
                        self.state.publish_output_mute(false).await;
                    }
                    IpcResponse::Ok {
                        message: format!("remote speaker volume set to {clamped}%"),
                    }
                } else if role == DaemonRole::Sender {
                    if let Some(peer) = active_peer {
                        let addr_raw = format!("{}:{}", peer.last_addr, peer.control_port);
                        match resolve_host_port(&addr_raw, DEFAULT_CONTROL_PORT) {
                            Some(addr) => {
                                match SenderControlClient::set_remote_output_volume_standalone(
                                    addr, &peer, clamped,
                                )
                                .await
                                {
                                    Ok(final_pct) => {
                                        self.state.publish_output_volume(final_pct).await;
                                        if clamped > 0 {
                                            self.state.publish_output_mute(false).await;
                                        }
                                        IpcResponse::Ok {
                                            message: format!(
                                                "remote speaker volume set to {final_pct}%"
                                            ),
                                        }
                                    }
                                    Err(e) => err_resp("volume_failed", &e.to_string()),
                                }
                            }
                            None => err_resp("invalid_addr", "invalid peer address"),
                        }
                    } else {
                        if clamped > 0 {
                            if let Ok(mut mixer) = self.state.mixer.lock() {
                                mixer.set_master_muted(false);
                            }
                            self.state.publish_output_mute(false).await;
                        }
                        err_resp("no_receiver", "Select or pair a receiver first")
                    }
                } else {
                    match set_sink_volume_pct(&sink, clamped).await {
                        Ok(final_pct) => {
                            self.state.publish_output_volume(final_pct).await;
                            if clamped > 0 {
                                if let Ok(mut mixer) = self.state.mixer.lock() {
                                    mixer.set_master_muted(false);
                                }
                                self.state.publish_output_mute(false).await;
                            }
                            IpcResponse::Ok {
                                message: format!("output volume set to {final_pct}%"),
                            }
                        }
                        Err(e) => err_resp("volume_failed", &e.to_string()),
                    }
                }
            }
            IpcRequest::SetOutputMute { muted } => self.handle_output_mute(muted).await,
            IpcRequest::ToggleOutputMute => {
                let next = !self.state.current_output_mute().await;
                self.handle_output_mute(next).await
            }
            IpcRequest::RevokePeer { peer_id } => {
                let disconnect_needed = {
                    let guard = self.state.inner.read().await;
                    guard.connected_peer_id.as_deref() == Some(peer_id.as_str())
                };
                if disconnect_needed {
                    self.stop_sender_inner().await;
                }
                match self.state.revoke_peer(&peer_id).await {
                    Ok(_) => IpcResponse::Ok {
                        message: "peer revoked".into(),
                    },
                    Err(e) => err_resp("revoke_failed", &e.to_string()),
                }
            }
            IpcRequest::UndoRevokePeer { peer_id } => {
                match self.state.undo_revoke_peer(&peer_id).await {
                    Ok(peer) => IpcResponse::Paired {
                        peer: PublicPeer::from(&peer),
                    },
                    Err(e) => err_resp("undo_failed", &e.to_string()),
                }
            }
            IpcRequest::RunGainGuardFix { action } => self.run_gain_guard_fix(&action).await,
            IpcRequest::ListSinks => match list_output_sinks().await {
                Ok(sinks) => IpcResponse::Sinks { sinks },
                Err(e) => err_resp("list_sinks_failed", &e.to_string()),
            },
            IpcRequest::SwitchBtSbcXq { device_name } => {
                match switch_bt_profile_sbc_xq(device_name).await {
                    Ok(true) => {
                        self.refresh_gain_guard().await;
                        IpcResponse::Ok {
                            message: "switched Bluetooth profile to SBC-XQ".into(),
                        }
                    }
                    Ok(false) => err_resp(
                        "sbc_xq_unavailable",
                        "SBC-XQ profile not available on this device",
                    ),
                    Err(e) => err_resp("bt_switch_failed", &e.to_string()),
                }
            }
            IpcRequest::PlayTestTone => self.play_test_tone().await,
            IpcRequest::SubscribeTelemetry => IpcResponse::Ok {
                message: "subscribed".into(),
            },
            IpcRequest::Shutdown => IpcResponse::Ok {
                message: "shutting down".into(),
            },
        }
    }

    async fn handle_output_mute(&self, target_muted: bool) -> IpcResponse {
        let (rx_running, has_active_senders, role, active_peer) = {
            let guard = self.state.inner.read().await;
            let target_peer = guard
                .connected_peer_id
                .as_ref()
                .and_then(|id| guard.peers.iter().find(|p| &p.peer_id == id))
                .or_else(|| {
                    guard
                        .peers
                        .iter()
                        .find(|p| p.auto_connect && p.control_port > 0)
                })
                .or_else(|| guard.peers.iter().find(|p| p.control_port > 0))
                .cloned();
            (
                guard.receiver_running,
                !guard.active_senders.is_empty(),
                guard.config.role,
                target_peer,
            )
        };

        if rx_running || has_active_senders {
            let (_, final_muted) = apply_local_output_mute(&self.state, target_muted).await;
            return IpcResponse::Ok {
                message: if final_muted {
                    "output muted"
                } else {
                    "output unmuted"
                }
                .into(),
            };
        }

        if let Some(live) = self.sender.lock().await.as_ref() {
            let _ = live.remote_mute_tx.send(Some(target_muted));
            self.state.publish_output_mute(target_muted).await;
            return IpcResponse::Ok {
                message: if target_muted {
                    "remote speaker muted"
                } else {
                    "remote speaker unmuted"
                }
                .into(),
            };
        }

        if role == DaemonRole::Sender {
            if let Some(peer) = active_peer {
                let addr_raw = format!("{}:{}", peer.last_addr, peer.control_port);
                return match resolve_host_port(&addr_raw, DEFAULT_CONTROL_PORT) {
                    Some(addr) => {
                        match SenderControlClient::set_remote_output_mute_standalone(
                            addr,
                            &peer,
                            target_muted,
                        )
                        .await
                        {
                            Ok((vol, final_muted)) => {
                                self.state.publish_output_volume(vol).await;
                                self.state.publish_output_mute(final_muted).await;
                                IpcResponse::Ok {
                                    message: if final_muted {
                                        "remote speaker muted"
                                    } else {
                                        "remote speaker unmuted"
                                    }
                                    .into(),
                                }
                            }
                            Err(e) => err_resp("mute_failed", &e.to_string()),
                        }
                    }
                    None => err_resp("invalid_addr", "invalid peer address"),
                };
            }
        }

        let (_, final_muted) = apply_local_output_mute(&self.state, target_muted).await;
        IpcResponse::Ok {
            message: if final_muted {
                "output muted"
            } else {
                "output unmuted"
            }
            .into(),
        }
    }

    pub async fn shutdown(&self) {
        self.stop_sender_inner().await;
        self.stop_receiver_inner().await;
        if let Some((browser, task)) = self.mdns_browser.lock().await.take() {
            task.abort();
            browser.shutdown();
        }
    }
}

pub(super) fn resolve_host_port(raw: &str, default_port: u16) -> Option<SocketAddr> {
    let with_default_port = |mut addr: SocketAddr| {
        if addr.port() == 0 {
            addr.set_port(default_port);
        }
        addr
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(addr) = trimmed.parse::<SocketAddr>() {
        return Some(with_default_port(addr));
    }
    let with_port = if trimmed.starts_with('[') {
        if trimmed.contains("]:") {
            trimmed.to_string()
        } else {
            format!("{trimmed}:{default_port}")
        }
    } else if trimmed.matches(':').count() == 1 {
        trimmed.to_string()
    } else if trimmed.matches(':').count() > 1 {
        format!("[{trimmed}]:{default_port}")
    } else {
        format!("{trimmed}:{default_port}")
    };
    if let Ok(addr) = with_port.parse::<SocketAddr>() {
        return Some(with_default_port(addr));
    }
    let addrs: Vec<SocketAddr> = with_port.to_socket_addrs().ok()?.collect();
    addrs
        .iter()
        .copied()
        .find(SocketAddr::is_ipv4)
        .or_else(|| addrs.first().copied())
        .map(with_default_port)
}

pub(super) fn err_resp(code: &str, message: &str) -> IpcResponse {
    IpcResponse::Error {
        code: code.to_string(),
        message: message.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::resolve_host_port;

    #[test]
    fn resolve_host_port_treats_zero_port_as_default() {
        let addr = resolve_host_port("203.0.113.10:0", 47100).unwrap();
        assert_eq!(addr.to_string(), "203.0.113.10:47100");
    }
}
