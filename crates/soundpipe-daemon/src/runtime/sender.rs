use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use soundpipe_dsp::meter::LevelMeter;
use soundpipe_proto::control::DEFAULT_CONTROL_PORT;
use soundpipe_proto::ipc::{DaemonRole, IpcResponse, PublicPeer, TelemetryTick, TransportMode};
use soundpipe_proto::packet::LAN_PCM_FRAME_SAMPLES;
use tokio::sync::{mpsc, watch, Notify};

use crate::audio_platform::start_sender;
use crate::net_control::{KeepaliveConfig, SenderControlClient};
use crate::net_media::UdpMediaSender;

use super::{err_resp, resolve_host_port, DaemonRuntime, LiveSender};

impl DaemonRuntime {
    pub(super) async fn pair_with_server(&self, addr_str: &str, pin: &str) -> IpcResponse {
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

    pub(super) async fn connect_sender(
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
        let pw_handle = match start_sender(&peer.name, auto_default, frame_samples, frame_tx) {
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
        let (remote_mute_tx, remote_mute_rx_master) = watch::channel::<Option<bool>>(None);
        #[cfg(target_os = "linux")]
        let local_vol_tx_bg = remote_vol_tx.clone();
        #[cfg(target_os = "linux")]
        let local_mute_tx_bg = remote_mute_tx.clone();
        let test_overlay = Arc::new(StdMutex::new(VecDeque::<Vec<f32>>::new()));
        let test_notify = Arc::new(Notify::new());
        let overlay_bg = test_overlay.clone();
        let notify_bg = test_notify.clone();
        let st = self.state.clone();
        let peer_clone = peer.clone();

        let task = tokio::spawn(async move {
            let _pw_guard = pw_handle;
            #[cfg(target_os = "linux")]
            let _local_pw_task = _pw_guard.take_local_volume_rx().map(|mut rx| {
                let st_local = st.clone();
                let tx_v = local_vol_tx_bg.clone();
                let tx_m = local_mute_tx_bg.clone();
                tokio::spawn(async move {
                    while let Some((vol_opt, mute_opt)) = rx.recv().await {
                        if let Some(v) = vol_opt {
                            let _ = tx_v.send(Some(v));
                            st_local.publish_output_volume(v).await;
                            if v > 0 {
                                let _ = tx_m.send(Some(false));
                                st_local.publish_output_mute(false).await;
                            }
                        }
                        if let Some(m) = mute_opt {
                            let _ = tx_m.send(Some(m));
                            st_local.publish_output_mute(m).await;
                        }
                    }
                })
            });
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

                #[cfg(target_os = "linux")]
                let pw_vol_tx = _pw_guard.vol_cmd_sender();
                if let Some((v, m)) = ctrl.server_output_state() {
                    st.publish_output_volume(v).await;
                    st.publish_output_mute(m).await;
                    #[cfg(target_os = "linux")]
                    let _ = pw_vol_tx.send((v, m));
                }
                let mut srv_state_sub = ctrl.subscribe_server_output_state();
                let st_vol_in = st.clone();
                #[cfg(target_os = "linux")]
                let pw_vol_in = pw_vol_tx.clone();
                let vol_in_task = tokio::spawn(async move {
                    let initial = *srv_state_sub.borrow_and_update();
                    if let Some((v, m)) = initial {
                        st_vol_in.publish_output_volume(v).await;
                        st_vol_in.publish_output_mute(m).await;
                        #[cfg(target_os = "linux")]
                        let _ = pw_vol_in.send((v, m));
                    }
                    while srv_state_sub.changed().await.is_ok() {
                        let next = *srv_state_sub.borrow_and_update();
                        if let Some((v, m)) = next {
                            st_vol_in.publish_output_volume(v).await;
                            st_vol_in.publish_output_mute(m).await;
                            #[cfg(target_os = "linux")]
                            let _ = pw_vol_in.send((v, m));
                        }
                    }
                });

                let mut cli_vol_sub = remote_vol_rx_master.clone();
                let mut cli_mute_sub = remote_mute_rx_master.clone();
                let _ = cli_vol_sub.borrow_and_update();
                let _ = cli_mute_sub.borrow_and_update();
                let ctrl_vol_tx = ctrl.remote_vol_sender();
                let ctrl_mute_tx = ctrl.remote_mute_sender();
                let vol_out_task = tokio::spawn(async move {
                    loop {
                        tokio::select! {
                            res = cli_vol_sub.changed() => {
                                if res.is_err() {
                                    break;
                                }
                                if let Some(v) = *cli_vol_sub.borrow_and_update() {
                                    let _ = ctrl_vol_tx.send(Some(v));
                                }
                            }
                            res = cli_mute_sub.changed() => {
                                if res.is_err() {
                                    break;
                                }
                                if let Some(m) = *cli_mute_sub.borrow_and_update() {
                                    let _ = ctrl_mute_tx.send(Some(m));
                                }
                            }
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
            remote_mute_tx,
            frame_samples,
            test_overlay,
            test_notify,
            task,
        });
        self.refresh_gain_guard().await;
        IpcResponse::State(Box::new(self.state.snapshot().await))
    }

    pub(super) async fn stop_sender_inner(&self) {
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
}
