use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::time::Duration;

use soundpipe_dsp::meter::LevelMeter;
use soundpipe_dsp::mixer::MultiSenderMixer;
use soundpipe_dsp::test_tone::generate_test_tone_blocks;
use soundpipe_proto::config::default_state_dir;
use soundpipe_proto::control::DEFAULT_CONTROL_PORT;
use soundpipe_proto::ipc::{
    DaemonRole, GainGuardAlert, IpcRequest, IpcResponse, PublicPeer, TelemetryTick, TransportMode,
};
use soundpipe_proto::packet::{LAN_PCM_FRAME_SAMPLES, SAMPLE_RATE};
use tokio::sync::{mpsc, watch, Mutex, Notify};
use tokio::task::JoinHandle;

use crate::bluez_guard::{
    extract_bt_mac_from_sink, get_avrcp_volume, set_sink_unity_and_avrcp, set_sink_volume_pct,
    spawn_bluez_reconnect_guard, switch_bt_profile_sbc_xq,
};
use crate::discovery::{MdnsAdvertiser, MdnsBrowser, MdnsService};
use crate::gain_guard::{
    default_easyeffects_config_path, ensure_easyeffects_bypassed, find_node_id_by_name,
    inspect_client_graph, inspect_receiver_graph, is_easyeffects_output_bypassed,
    list_sinks_from_pw_dump, restart_easyeffects_user_service, run_pw_dump,
};
use crate::net_control::{KeepaliveConfig, ReceiverControlServer, SenderControlClient};
use crate::net_media::{UdpMediaReceiver, UdpMediaSender};
use crate::pw_receiver::{validate_target_sink, PwReceiverHandle};
use crate::pw_sender::{PwSenderHandle, SENDER_NODE_NAME};
use crate::state::DaemonState;

struct LiveReceiver {
    ctrl: ReceiverControlServer,
    media: UdpMediaReceiver,
    pw: PwReceiverHandle,
    mdns: Option<MdnsAdvertiser>,
    bluez_cancel: watch::Sender<bool>,
    bluez_task: JoinHandle<()>,
}

impl LiveReceiver {
    fn stop(self) {
        let _ = self.bluez_cancel.send(true);
        self.bluez_task.abort();
        if let Some(adv) = self.mdns {
            adv.shutdown();
        }
        self.ctrl.shutdown();
        self.media.shutdown();
        self.pw.stop();
    }
}

struct LiveSender {
    cancel_tx: watch::Sender<bool>,
    remote_vol_tx: watch::Sender<Option<u8>>,
    frame_samples: usize,
    test_overlay: Arc<StdMutex<VecDeque<Vec<f32>>>>,
    test_notify: Arc<Notify>,
    task: JoinHandle<()>,
}

impl LiveSender {
    async fn stop(self) {
        let _ = self.cancel_tx.send(true);
        let _ = tokio::time::timeout(Duration::from_secs(3), self.task).await;
    }
}

pub struct DaemonRuntime {
    pub state: DaemonState,
    receiver: Mutex<Option<LiveReceiver>>,
    sender: Mutex<Option<LiveSender>>,
    mdns_browser: Mutex<Option<(MdnsBrowser, JoinHandle<()>)>>,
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
                {
                    let mut guard = self.state.inner.write().await;
                    guard.config = config;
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
                            IpcResponse::Ok {
                                message: format!("output volume set to {final_pct}%"),
                            }
                        }
                        Err(e) => err_resp("volume_failed", &e.to_string()),
                    }
                } else if let Some(live) = self.sender.lock().await.as_ref() {
                    let _ = live.remote_vol_tx.send(Some(clamped));
                    self.state.publish_output_volume(clamped).await;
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
                        err_resp("no_receiver", "Select or pair a receiver first")
                    }
                } else {
                    match set_sink_volume_pct(&sink, clamped).await {
                        Ok(final_pct) => {
                            self.state.publish_output_volume(final_pct).await;
                            IpcResponse::Ok {
                                message: format!("output volume set to {final_pct}%"),
                            }
                        }
                        Err(e) => err_resp("volume_failed", &e.to_string()),
                    }
                }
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
            IpcRequest::ListSinks => match tokio::task::spawn_blocking(run_pw_dump).await {
                Ok(Ok(dump)) => IpcResponse::Sinks {
                    sinks: list_sinks_from_pw_dump(&dump),
                },
                Ok(Err(e)) => err_resp("pw_dump_failed", &e.to_string()),
                Err(e) => err_resp("pw_dump_failed", &e.to_string()),
            },
            IpcRequest::SwitchBtSbcXq { device_name } => {
                match tokio::task::spawn_blocking(move || switch_bt_profile_sbc_xq(&device_name))
                    .await
                {
                    Ok(Ok(true)) => {
                        self.refresh_gain_guard().await;
                        IpcResponse::Ok {
                            message: "switched Bluetooth profile to SBC-XQ".into(),
                        }
                    }
                    Ok(Ok(false)) => err_resp(
                        "sbc_xq_unavailable",
                        "SBC-XQ profile not available on this device",
                    ),
                    Ok(Err(e)) => err_resp("bt_switch_failed", &e.to_string()),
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

    async fn start_receiver(&self, target_sink: Option<String>) -> IpcResponse {
        let (cfg, effective_sink) = {
            let guard = self.state.inner.read().await;
            let mut next_cfg = guard.config.clone();
            if let Some(sink) = target_sink {
                next_cfg.output_sink = if sink.trim().is_empty() {
                    None
                } else {
                    Some(sink)
                };
            }
            let eff = next_cfg.output_sink.clone();
            (next_cfg, eff)
        };

        if let Some(ref sink) = effective_sink {
            if let Err(e) = validate_target_sink(sink) {
                return err_resp("self_loop_blocked", &e.to_string());
            }
        }

        self.stop_sender_inner().await;
        self.stop_receiver_inner().await;

        let media_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), cfg.media_port);
        let media = match UdpMediaReceiver::bind(
            media_addr,
            self.state.sessions.clone(),
            self.state.mixer.clone(),
        )
        .await
        {
            Ok(m) => m,
            Err(e) => return err_resp("media_bind_failed", &e.to_string()),
        };

        let ctrl_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), cfg.control_port);
        let ctrl = match ReceiverControlServer::bind(
            ctrl_addr,
            media.local_addr().port(),
            self.state.clone(),
            KeepaliveConfig::default(),
        )
        .await
        {
            Ok(c) => c,
            Err(e) => {
                media.shutdown();
                return err_resp("control_bind_failed", &e.to_string());
            }
        };

        let pw = match PwReceiverHandle::start(effective_sink.clone(), self.state.mixer.clone()) {
            Ok(h) => h,
            Err(e) => {
                ctrl.shutdown();
                media.shutdown();
                return err_resp("pipewire_failed", &e.to_string());
            }
        };

        let mdns = MdnsService::advertise(
            &cfg.device_name,
            ctrl.local_addr().port(),
            media.local_addr().port(),
        )
        .ok();

        let (bluez_cancel, bluez_rx) = watch::channel(false);
        let bluez_task = spawn_bluez_reconnect_guard(self.state.clone(), bluez_rx);

        {
            let mut guard = self.state.inner.write().await;
            guard.config.output_sink = effective_sink.clone();
            guard.config.role = DaemonRole::Receiver;
            guard.config.receiver_autostart = true;
            guard.receiver_running = true;
        }
        let _ = self.state.save_config().await;
        *self.receiver.lock().await = Some(LiveReceiver {
            ctrl,
            media,
            pw,
            mdns,
            bluez_cancel,
            bluez_task,
        });

        if cfg.lock_output_unity {
            let sink_str = effective_sink.unwrap_or_default();
            let _ = set_sink_unity_and_avrcp(&sink_str).await;
        }
        self.refresh_gain_guard().await;

        IpcResponse::State(Box::new(self.state.snapshot().await))
    }

    async fn stop_receiver_inner(&self) {
        if let Some(rx) = self.receiver.lock().await.take() {
            rx.stop();
        }
        self.state.sessions.write().await.clear();
        {
            let mut guard = self.state.inner.write().await;
            guard.receiver_running = false;
            let ids: Vec<u32> = guard.active_senders.keys().copied().collect();
            for (_, meta) in guard.active_senders.drain() {
                let _ = meta.cancel_tx.send(true);
            }
            let mut mixer = self.state.mixer.lock().expect("mixer lock poisoned");
            for sid in ids {
                mixer.remove_sender(sid);
            }
        }
    }

    async fn pair_with_server(&self, addr_str: &str, pin: &str) -> IpcResponse {
        let Some(sock_addr) = resolve_host_port(addr_str, DEFAULT_CONTROL_PORT) else {
            return err_resp("invalid_addr", "could not resolve host:port");
        };
        let device_name = self.state.inner.read().await.config.device_name.clone();
        match SenderControlClient::pair(sock_addr, pin.trim(), &device_name).await {
            Ok(peer) => {
                let pub_peer = PublicPeer::from(&peer);
                if let Err(e) = self.state.upsert_peer(peer).await {
                    return err_resp("peer_save_failed", &e.to_string());
                }
                IpcResponse::Paired { peer: pub_peer }
            }
            Err(e) => err_resp("pair_failed", &e.to_string()),
        }
    }

    async fn connect_sender(
        &self,
        peer_id: &str,
        mode_override: Option<TransportMode>,
        jitter_override: Option<u16>,
    ) -> IpcResponse {
        let (peer, cfg) = {
            let guard = self.state.inner.read().await;
            let Some(p) = guard.peers.iter().find(|p| p.peer_id == peer_id).cloned() else {
                return err_resp("peer_not_found", "peer does not exist");
            };
            (p, guard.config.clone())
        };

        let mode = mode_override.unwrap_or(peer.preferred_mode);
        let jitter_ms = jitter_override.unwrap_or(match mode {
            TransportMode::LanPcm => cfg.lan_buffer_ms,
            TransportMode::WanOpus => cfg.wan_buffer_ms,
        });
        let frame_samples = match mode {
            TransportMode::LanPcm => LAN_PCM_FRAME_SAMPLES,
            TransportMode::WanOpus => 480,
        };
        let bitrate_kbps = cfg.wan_bitrate_kbps;
        let auto_default = cfg.auto_set_default_sink;

        let addr_raw = format!("{}:{}", peer.last_addr, peer.control_port);
        let Some(ctrl_addr) = resolve_host_port(&addr_raw, DEFAULT_CONTROL_PORT) else {
            return err_resp("invalid_addr", "invalid peer address");
        };

        self.stop_receiver_inner().await;
        self.stop_sender_inner().await;

        let (frame_tx, mut frame_rx) = mpsc::channel::<Vec<f32>>(64);
        let pw_handle =
            match PwSenderHandle::start(&peer.name, auto_default, frame_samples, frame_tx) {
                Ok(h) => h,
                Err(e) => {
                    return err_resp("pipewire_failed", &e.to_string());
                }
            };

        {
            let mut guard = self.state.inner.write().await;
            guard.config.role = DaemonRole::Sender;
            guard.config.receiver_autostart = false;
            guard.connected_peer_id = Some(peer.peer_id.clone());
            for rec in &mut guard.peers {
                rec.auto_connect = rec.peer_id == peer.peer_id;
                if rec.peer_id == peer.peer_id {
                    rec.preferred_mode = mode;
                }
            }
        }
        let _ = self.state.save_config().await;
        let _ = self.state.save_peers().await;

        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        let (remote_vol_tx, remote_vol_rx_master) = watch::channel::<Option<u8>>(None);
        let test_overlay = Arc::new(StdMutex::new(VecDeque::<Vec<f32>>::new()));
        let test_notify = Arc::new(Notify::new());
        let overlay_bg = test_overlay.clone();
        let notify_bg = test_notify.clone();
        let st = self.state.clone();
        let peer_clone = peer.clone();

        let task = tokio::spawn(async move {
            let _pw_guard = pw_handle;
            let mut backoff = Duration::from_secs(1);
            let mut meter = LevelMeter::new();

            loop {
                if *cancel_rx.borrow() {
                    break;
                }

                let mut ctrl = match SenderControlClient::connect(
                    ctrl_addr,
                    &peer_clone,
                    mode,
                    jitter_ms,
                    bitrate_kbps,
                    KeepaliveConfig::default(),
                    cancel_rx.clone(),
                )
                .await
                {
                    Ok(c) => {
                        backoff = Duration::from_secs(1);
                        c
                    }
                    Err(_) => {
                        {
                            let mut guard = st.inner.write().await;
                            guard.sender_telemetry.connected = false;
                        }
                        tokio::select! {
                            _ = cancel_rx.changed() => break,
                            _ = tokio::time::sleep(backoff) => {}
                        }
                        backoff = (backoff * 2).min(Duration::from_secs(10));
                        continue;
                    }
                };

                if let Some(initial_srv_vol) = ctrl.server_output_volume() {
                    st.publish_output_volume(initial_srv_vol).await;
                }
                let mut srv_vol_sub = ctrl.subscribe_server_volume();
                let st_vol_in = st.clone();
                let vol_in_task = tokio::spawn(async move {
                    let initial = *srv_vol_sub.borrow_and_update();
                    if let Some(v) = initial {
                        st_vol_in.publish_output_volume(v).await;
                    }
                    while srv_vol_sub.changed().await.is_ok() {
                        let next = *srv_vol_sub.borrow_and_update();
                        if let Some(v) = next {
                            st_vol_in.publish_output_volume(v).await;
                        }
                    }
                });

                let mut cli_vol_sub = remote_vol_rx_master.clone();
                let _ = cli_vol_sub.borrow_and_update();
                let ctrl_vol_tx = ctrl.remote_vol_sender();
                let vol_out_task = tokio::spawn(async move {
                    while cli_vol_sub.changed().await.is_ok() {
                        if let Some(v) = *cli_vol_sub.borrow_and_update() {
                            let _ = ctrl_vol_tx.send(Some(v));
                        }
                    }
                });

                let media_addr = SocketAddr::new(ctrl.session.server_ip, ctrl.session.udp_port);
                let Ok(mut udp) = UdpMediaSender::new(
                    media_addr,
                    ctrl.session.clone(),
                    mode,
                    u32::from(bitrate_kbps),
                )
                .await
                else {
                    vol_in_task.abort();
                    vol_out_task.abort();
                    ctrl.shutdown();
                    tokio::time::sleep(backoff).await;
                    continue;
                };

                {
                    let mut guard = st.inner.write().await;
                    guard.sender_telemetry = TelemetryTick {
                        role: DaemonRole::Sender,
                        connected: true,
                        receiver_running: false,
                        active_peer_name: Some(peer_clone.name.clone()),
                        mode,
                        latency_ms: f32::from(jitter_ms),
                        ..TelemetryTick::default()
                    };
                }

                let mut frame_counter = 0u32;
                let frame_dur = Duration::from_millis(if frame_samples <= 240 { 5 } else { 10 });
                let mut idle_pace = tokio::time::interval(frame_dur);
                idle_pace.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                let idle_cutoff = Duration::from_millis(60);
                let mut last_live_frame = std::time::Instant::now()
                    .checked_sub(Duration::from_secs(1))
                    .unwrap_or_else(std::time::Instant::now);

                loop {
                    let has_test = overlay_bg.lock().map(|q| !q.is_empty()).unwrap_or(false);
                    let live_paused = last_live_frame.elapsed() >= idle_cutoff;
                    let mut out_chunk: Option<Vec<f32>> = None;

                    if has_test && live_paused {
                        tokio::select! {
                            biased;
                            _ = cancel_rx.changed() => {
                                if *cancel_rx.borrow() {
                                    vol_in_task.abort();
                                    vol_out_task.abort();
                                    ctrl.shutdown();
                                    return;
                                }
                            }
                            _ = ctrl.wait_closed() => {
                                let mut guard = st.inner.write().await;
                                guard.sender_telemetry.connected = false;
                                break;
                            }
                            chunk_opt = frame_rx.recv() => {
                                let Some(mut chunk) = chunk_opt else {
                                    vol_in_task.abort();
                                    vol_out_task.abort();
                                    ctrl.shutdown();
                                    return;
                                };
                                last_live_frame = std::time::Instant::now();
                                if let Ok(mut q) = overlay_bg.lock() {
                                    if let Some(tone) = q.pop_front() {
                                        for (dst, &src) in chunk.iter_mut().zip(tone.iter()) {
                                            *dst = (*dst + src).clamp(-1.0, 1.0);
                                        }
                                    }
                                }
                                idle_pace.reset();
                                out_chunk = Some(chunk);
                            }
                            // PipeWire suspends idle Audio/Sink when no app plays; pace test tone directly
                            _ = idle_pace.tick() => {
                                if let Ok(mut q) = overlay_bg.lock() {
                                    out_chunk = q.pop_front();
                                }
                            }
                        }
                    } else if has_test {
                        let stall_deadline =
                            tokio::time::Instant::from_std(last_live_frame + idle_cutoff);
                        tokio::select! {
                            biased;
                            _ = cancel_rx.changed() => {
                                if *cancel_rx.borrow() {
                                    vol_in_task.abort();
                                    vol_out_task.abort();
                                    ctrl.shutdown();
                                    return;
                                }
                            }
                            _ = ctrl.wait_closed() => {
                                let mut guard = st.inner.write().await;
                                guard.sender_telemetry.connected = false;
                                break;
                            }
                            chunk_opt = frame_rx.recv() => {
                                let Some(mut chunk) = chunk_opt else {
                                    vol_in_task.abort();
                                    vol_out_task.abort();
                                    ctrl.shutdown();
                                    return;
                                };
                                last_live_frame = std::time::Instant::now();
                                if let Ok(mut q) = overlay_bg.lock() {
                                    if let Some(tone) = q.pop_front() {
                                        for (dst, &src) in chunk.iter_mut().zip(tone.iter()) {
                                            *dst = (*dst + src).clamp(-1.0, 1.0);
                                        }
                                    }
                                }
                                out_chunk = Some(chunk);
                            }
                            _ = tokio::time::sleep_until(stall_deadline) => {
                                idle_pace.reset();
                                continue;
                            }
                        }
                    } else {
                        tokio::select! {
                            biased;
                            _ = cancel_rx.changed() => {
                                if *cancel_rx.borrow() {
                                    vol_in_task.abort();
                                    vol_out_task.abort();
                                    ctrl.shutdown();
                                    return;
                                }
                            }
                            _ = ctrl.wait_closed() => {
                                let mut guard = st.inner.write().await;
                                guard.sender_telemetry.connected = false;
                                break;
                            }
                            _ = notify_bg.notified() => {
                                idle_pace.reset();
                                continue;
                            }
                            chunk_opt = frame_rx.recv() => {
                                let Some(chunk) = chunk_opt else {
                                    vol_in_task.abort();
                                    vol_out_task.abort();
                                    ctrl.shutdown();
                                    return;
                                };
                                last_live_frame = std::time::Instant::now();
                                out_chunk = Some(chunk);
                            }
                        }
                    }

                    if ctrl.is_finished() {
                        let mut guard = st.inner.write().await;
                        guard.sender_telemetry.connected = false;
                        break;
                    }
                    let Some(chunk) = out_chunk else {
                        continue;
                    };
                    if udp.send_pcm_frame(&chunk).await.is_err() {
                        let mut guard = st.inner.write().await;
                        guard.sender_telemetry.connected = false;
                        break;
                    }
                    frame_counter = frame_counter.wrapping_add(1);
                    if frame_counter.is_multiple_of(4) {
                        let lv = meter.process_interleaved(&chunk);
                        let mut guard = st.inner.write().await;
                        guard.sender_telemetry.mixer_rms_l_db = lv.rms_l_db;
                        guard.sender_telemetry.mixer_rms_r_db = lv.rms_r_db;
                        guard.sender_telemetry.mixer_peak_l_db = lv.peak_l_db;
                        guard.sender_telemetry.mixer_peak_r_db = lv.peak_r_db;
                        guard.sender_telemetry.clipped_samples = meter.total_clipped;
                    }
                }
                vol_in_task.abort();
                vol_out_task.abort();
                ctrl.shutdown();
            }

            let mut guard = st.inner.write().await;
            guard.connected_peer_id = None;
            guard.sender_telemetry.connected = false;
        });

        *self.sender.lock().await = Some(LiveSender {
            cancel_tx,
            remote_vol_tx,
            frame_samples,
            test_overlay,
            test_notify,
            task,
        });
        self.refresh_gain_guard().await;
        IpcResponse::State(Box::new(self.state.snapshot().await))
    }

    async fn stop_sender_inner(&self) {
        if let Some(s) = self.sender.lock().await.take() {
            s.stop().await;
        }
        let mut guard = self.state.inner.write().await;
        guard.connected_peer_id = None;
        guard.sender_telemetry = TelemetryTick {
            role: DaemonRole::Sender,
            ..TelemetryTick::default()
        };
    }

    async fn play_test_tone(&self) -> IpcResponse {
        let (role, receiver_running, output_sink) = {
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
                guard.receiver_running,
                guard.config.output_sink.clone(),
            )
        };

        if role == DaemonRole::Sender {
            let sender_guard = self.sender.lock().await;
            let Some(live) = sender_guard.as_ref() else {
                return err_resp(
                    "not_connected",
                    "Connect to a receiver first to test the audio tunnel",
                );
            };
            let mut blocks = generate_test_tone_blocks(SAMPLE_RATE, live.frame_samples);
            // Append trailing silence frames so meters drop smoothly back to -inf when sink is idle
            let silence = vec![0.0f32; live.frame_samples * 2];
            for _ in 0..8 {
                blocks.push(silence.clone());
            }
            if let Ok(mut q) = live.test_overlay.lock() {
                q.clear();
                q.extend(blocks);
            }
            live.test_notify.notify_one();
            return IpcResponse::Ok {
                message: "Playing Left -> Right -> Stereo test tone over tunnel".into(),
            };
        }

        // Receiver mode: avoid overlapping local test tones
        if self
            .test_tone_active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return IpcResponse::Ok {
                message: "Test tone already playing".into(),
            };
        }

        let flag = self.test_tone_active.clone();
        if receiver_running {
            let mixer = self.state.mixer.clone();
            tokio::spawn(async move {
                const TEST_ID: u32 = u32::MAX;
                let blocks = generate_test_tone_blocks(SAMPLE_RATE, LAN_PCM_FRAME_SAMPLES);
                {
                    let mut m = mixer.lock().expect("mixer lock poisoned");
                    m.upsert_sender(TEST_ID, 15);
                    m.set_trim(TEST_ID, 1.0);
                }
                let mut ticker = tokio::time::interval(Duration::from_millis(5));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Burst);
                for (seq, blk) in blocks.iter().enumerate() {
                    ticker.tick().await;
                    let mut m = mixer.lock().expect("mixer lock poisoned");
                    m.push_audio(TEST_ID, seq as u32, blk);
                }
                tokio::time::sleep(Duration::from_millis(80)).await;
                mixer
                    .lock()
                    .expect("mixer lock poisoned")
                    .remove_sender(TEST_ID);
                flag.store(false, Ordering::Release);
            });
            return IpcResponse::Ok {
                message: "Playing Left -> Right -> Stereo speaker test".into(),
            };
        }

        if let Some(ref sink) = output_sink {
            if !sink.trim().is_empty() {
                if let Err(e) = validate_target_sink(sink) {
                    self.test_tone_active.store(false, Ordering::Release);
                    return err_resp("self_loop_blocked", &e.to_string());
                }
            }
        }

        let temp_mixer = Arc::new(StdMutex::new(MultiSenderMixer::new(SAMPLE_RATE)));
        let pw = match PwReceiverHandle::start(output_sink, temp_mixer.clone()) {
            Ok(h) => h,
            Err(e) => {
                self.test_tone_active.store(false, Ordering::Release);
                return err_resp("pipewire_failed", &e.to_string());
            }
        };

        tokio::spawn(async move {
            const TEST_ID: u32 = 1;
            let blocks = generate_test_tone_blocks(SAMPLE_RATE, LAN_PCM_FRAME_SAMPLES);
            {
                let mut m = temp_mixer.lock().expect("mixer lock poisoned");
                m.upsert_sender(TEST_ID, 15);
                m.set_trim(TEST_ID, 1.0);
            }
            let mut ticker = tokio::time::interval(Duration::from_millis(5));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Burst);
            for (seq, blk) in blocks.iter().enumerate() {
                ticker.tick().await;
                let mut m = temp_mixer.lock().expect("mixer lock poisoned");
                m.push_audio(TEST_ID, seq as u32, blk);
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
            pw.stop();
            flag.store(false, Ordering::Release);
        });

        IpcResponse::Ok {
            message: "Playing Left -> Right -> Stereo speaker test".into(),
        }
    }

    async fn run_gain_guard_fix(&self, action: &str) -> IpcResponse {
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
                    Ok::<Option<std::path::PathBuf>, crate::AudioError>(changed)
                })
                .await;
                match res {
                    Ok(Ok(Some(backup_path))) => {
                        self.refresh_gain_guard().await;
                        IpcResponse::Ok {
                            message: format!(
                                "EasyEffects output bypassed (backup: {})",
                                backup_path.display()
                            ),
                        }
                    }
                    Ok(Ok(None)) => {
                        self.refresh_gain_guard().await;
                        IpcResponse::Ok {
                            message: "EasyEffects output already bypassed".into(),
                        }
                    }
                    Ok(Err(e)) => err_resp("fix_failed", &e.to_string()),
                    Err(e) => err_resp("fix_failed", &e.to_string()),
                }
            }
            "lock_unity" => {
                let sink = self
                    .state
                    .inner
                    .read()
                    .await
                    .config
                    .output_sink
                    .clone()
                    .unwrap_or_default();
                match set_sink_unity_and_avrcp(&sink).await {
                    Ok(()) => {
                        self.refresh_gain_guard().await;
                        IpcResponse::Ok {
                            message: "Output sink and AVRCP locked to 100%".into(),
                        }
                    }
                    Err(e) => err_resp("fix_failed", &e.to_string()),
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
                self.refresh_gain_guard().await;
                IpcResponse::Ok {
                    message: "Sender sink unmuted and set to 100%".into(),
                }
            }
            _ => err_resp("unknown_action", "unsupported Gain-Guard fix action"),
        }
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

        let Ok(Ok(dump)) = tokio::task::spawn_blocking(run_pw_dump).await else {
            return;
        };

        match role {
            DaemonRole::Sender => {
                // Zero-touch auto-bypass EasyEffects and auto-unmute soundpipe_out without blocking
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
                        // Respect user dynamic volume & mute on Linux sender sink (never force back to 100%)
                        GainGuardAlert::ClientVolumeLowOrMuted { .. } => {}
                        other => remaining.push(other),
                    }
                }
                self.state.inner.write().await.active_alerts = remaining;
            }
            DaemonRole::Receiver => {
                let sink = output_sink.unwrap_or_default();
                let pre = inspect_receiver_graph(&dump, &sink, None);
                if !is_receiver_running {
                    let mut guard = self.state.inner.write().await;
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
                        let dev = device_name.clone();
                        if tokio::task::spawn_blocking(move || switch_bt_profile_sbc_xq(&dev))
                            .await
                            .ok()
                            .and_then(Result::ok)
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
                    let mut guard = self.state.inner.write().await;
                    guard.active_alerts = alerts;
                    guard.active_bt_codec = info.bt_codec;
                    let prev = guard.output_volume_pct;
                    guard.output_volume_pct = cur_vol;
                    prev != cur_vol
                };
                if changed {
                    let _ = self.state.output_volume_tx.send(cur_vol);
                }
            }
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

fn resolve_host_port(raw: &str, default_port: u16) -> Option<SocketAddr> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(addr) = trimmed.parse::<SocketAddr>() {
        return Some(addr);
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
        return Some(addr);
    }
    let addrs: Vec<SocketAddr> = with_port.to_socket_addrs().ok()?.collect();
    addrs
        .iter()
        .copied()
        .find(SocketAddr::is_ipv4)
        .or_else(|| addrs.first().copied())
}

fn err_resp(code: &str, message: &str) -> IpcResponse {
    IpcResponse::Error {
        code: code.to_string(),
        message: message.to_string(),
    }
}
