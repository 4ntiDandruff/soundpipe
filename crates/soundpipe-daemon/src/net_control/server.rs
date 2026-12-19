use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use soundpipe_dsp::codec::AudioDecoder;
use soundpipe_proto::control::{read_frame, write_frame, ControlMsg};
use soundpipe_proto::crypto::{
    compute_auth_mac, derive_session_key, verify_auth_mac, ReplayWindow, SessionCipher,
};
use soundpipe_proto::ipc::{StreamDirection, TransportMode};
use soundpipe_proto::packet::{CHANNELS, LAN_PCM_FRAME_SAMPLES, SAMPLE_RATE};
use soundpipe_proto::pairing::generate_random_bytes;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::pair_server::handle_pair_server;
use super::{decode_fixed_32, now_ms, KeepaliveConfig};
use crate::audio_platform::{read_sink_volume_and_mute, set_sink_mute, set_sink_volume_pct};
use crate::net_media::ReceiverMediaSession;
use crate::state::{ActiveSenderMeta, DaemonState};
use crate::DaemonError;

pub struct ReceiverControlServer {
    local_addr: SocketAddr,
    cancel_tx: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl ReceiverControlServer {
    pub async fn bind(
        addr: SocketAddr,
        media_port: u16,
        state: DaemonState,
        keepalive: KeepaliveConfig,
    ) -> Result<Self, DaemonError> {
        let listener = TcpListener::bind(addr).await?;
        let local_addr = listener.local_addr()?;
        let (cancel_tx, mut cancel_rx) = watch::channel(false);

        let task = tokio::spawn(async move {
            loop {
                let accepted = tokio::select! {
                    biased;
                    _ = cancel_rx.changed() => {
                        if *cancel_rx.borrow() {
                            break;
                        }
                        continue;
                    }
                    res = listener.accept() => res,
                };
                let Ok((stream, peer_addr)) = accepted else {
                    continue;
                };
                let _ = stream.set_nodelay(true);
                let st = state.clone();
                let srv_cancel = cancel_rx.clone();
                tokio::spawn(async move {
                    let _ = handle_receiver_conn(
                        stream, peer_addr, media_port, st, keepalive, srv_cancel,
                    )
                    .await;
                });
            }
        });

        Ok(Self {
            local_addr,
            cancel_tx,
            task,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn shutdown(&self) {
        let _ = self.cancel_tx.send(true);
        self.task.abort();
    }
}

impl Drop for ReceiverControlServer {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn handle_receiver_conn(
    mut stream: TcpStream,
    peer_addr: SocketAddr,
    media_port: u16,
    state: DaemonState,
    keepalive: KeepaliveConfig,
    mut srv_cancel: watch::Receiver<bool>,
) -> Result<(), DaemonError> {
    let first = tokio::time::timeout(Duration::from_secs(10), read_frame(&mut stream))
        .await
        .map_err(|_| DaemonError::Auth("handshake timeout".into()))??;

    match first {
        ControlMsg::PairStart {
            device_name,
            client_msg_hex,
        } => {
            handle_pair_server(
                &mut stream,
                peer_addr.ip(),
                media_port,
                &state,
                device_name,
                client_msg_hex,
            )
            .await
        }
        ControlMsg::AuthHello {
            peer_id,
            client_nonce_hex,
        } => {
            handle_auth_and_session(
                &mut stream,
                peer_addr,
                media_port,
                &state,
                keepalive,
                &mut srv_cancel,
                peer_id,
                client_nonce_hex,
            )
            .await
        }
        _ => {
            let _ = write_frame(
                &mut stream,
                &ControlMsg::Error {
                    code: "bad_request".into(),
                    message: "expected pair_start or auth_hello".into(),
                },
            )
            .await;
            Ok(())
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_auth_and_session(
    stream: &mut TcpStream,
    peer_addr: SocketAddr,
    media_port: u16,
    state: &DaemonState,
    keepalive: KeepaliveConfig,
    srv_cancel: &mut watch::Receiver<bool>,
    peer_id: String,
    client_nonce_hex: String,
) -> Result<(), DaemonError> {
    let Some(client_nonce) = decode_fixed_32(&client_nonce_hex) else {
        let _ = write_frame(
            stream,
            &ControlMsg::Error {
                code: "bad_nonce".into(),
                message: "invalid client_nonce".into(),
            },
        )
        .await;
        return Err(DaemonError::Auth("invalid client nonce".into()));
    };

    let peer_opt = {
        let guard = state.inner.read().await;
        guard.peers.iter().find(|p| p.peer_id == peer_id).cloned()
    };
    let Some(peer) = peer_opt else {
        let _ = write_frame(
            stream,
            &ControlMsg::Error {
                code: "unauthorized".into(),
                message: "unknown or revoked peer".into(),
            },
        )
        .await;
        return Err(DaemonError::Auth("unknown peer".into()));
    };

    let psk = peer.decode_psk()?;
    let server_nonce = generate_random_bytes::<32>();
    let server_mac = compute_auth_mac(&psk, b"server", &peer.peer_id, &client_nonce, &server_nonce);

    write_frame(
        stream,
        &ControlMsg::AuthChallenge {
            server_nonce_hex: hex::encode(server_nonce),
            server_mac_hex: hex::encode(server_mac),
        },
    )
    .await?;

    let verify_msg = tokio::time::timeout(Duration::from_secs(10), read_frame(stream))
        .await
        .map_err(|_| DaemonError::Auth("auth verify timeout".into()))??;
    let ControlMsg::AuthVerify { client_mac_hex } = verify_msg else {
        return Err(DaemonError::Auth("expected auth_verify".into()));
    };

    let valid = decode_fixed_32(&client_mac_hex).is_some_and(|mac| {
        verify_auth_mac(
            &psk,
            b"client",
            &peer.peer_id,
            &client_nonce,
            &server_nonce,
            &mac,
        )
    });
    if !valid {
        let _ = write_frame(
            stream,
            &ControlMsg::Error {
                code: "unauthorized".into(),
                message: "HMAC verification failed".into(),
            },
        )
        .await;
        return Err(DaemonError::Auth("client HMAC failed".into()));
    }

    let open_msg = tokio::time::timeout(Duration::from_secs(10), read_frame(stream))
        .await
        .map_err(|_| DaemonError::Auth("stream_open timeout".into()))??;
    match open_msg {
        ControlMsg::GetOutputVolume => {
            let (cur_vol, cur_muted) = read_current_output_state(state).await;
            let _ = write_frame(
                stream,
                &ControlMsg::OutputVolumeChanged {
                    volume_pct: cur_vol,
                    muted: cur_muted,
                },
            )
            .await;
            return Ok(());
        }
        ControlMsg::SetOutputVolume { volume_pct } => {
            let (clamped, muted) = apply_remote_output_volume(state, volume_pct).await;
            let _ = write_frame(
                stream,
                &ControlMsg::OutputVolumeChanged {
                    volume_pct: clamped,
                    muted,
                },
            )
            .await;
            return Ok(());
        }
        ControlMsg::SetOutputMute { muted } => {
            let (vol, final_muted) = apply_local_output_mute(state, muted).await;
            let _ = write_frame(
                stream,
                &ControlMsg::OutputVolumeChanged {
                    volume_pct: vol,
                    muted: final_muted,
                },
            )
            .await;
            return Ok(());
        }
        _ => {}
    }

    let ControlMsg::StreamOpen {
        direction,
        mode,
        sample_rate,
        channels,
        frame_ms,
        target_jitter_ms,
        bitrate_kbps: _,
        is_mic,
    } = open_msg
    else {
        return Err(DaemonError::Auth("expected stream_open".into()));
    };

    if direction != StreamDirection::Playback || sample_rate != SAMPLE_RATE || channels != CHANNELS
    {
        let _ = write_frame(
            stream,
            &ControlMsg::Error {
                code: "unsupported_format".into(),
                message: "v1 supports 48000 Hz stereo playback only".into(),
            },
        )
        .await;
        return Err(DaemonError::Auth("unsupported stream format".into()));
    }

    let session_key = derive_session_key(&psk, &client_nonce, &server_nonce);
    let frame_samples = match mode {
        TransportMode::LanPcm => LAN_PCM_FRAME_SAMPLES,
        TransportMode::WanOpus => {
            ((SAMPLE_RATE as usize * usize::from(frame_ms.clamp(10, 20))) / 1000).clamp(480, 960)
        }
    };
    let decoder = AudioDecoder::new(mode)?;

    let (sess_cancel_tx, mut sess_cancel_rx) = watch::channel(false);
    let (sender_id, session_epoch) = {
        let mut guard = state.inner.write().await;
        let sid = guard.next_sender_id;
        guard.next_sender_id = guard.next_sender_id.wrapping_add(1).max(1);
        let epoch = guard.next_session_epoch;
        guard.next_session_epoch = guard.next_session_epoch.wrapping_add(1).max(1);

        if let Some(p) = guard.peers.iter_mut().find(|p| p.peer_id == peer.peer_id) {
            p.last_addr = peer_addr.ip().to_string();
        }
        guard.active_senders.insert(
            sid,
            ActiveSenderMeta {
                sender_id: sid,
                session_epoch: epoch,
                peer_id: peer.peer_id.clone(),
                name: peer.name.clone(),
                mode,
                cancel_tx: sess_cancel_tx,
            },
        );
        (sid, epoch)
    };

    let media_sess = Arc::new(Mutex::new(ReceiverMediaSession {
        peer_id: peer.peer_id.clone(),
        sender_id,
        session_epoch,
        mode,
        frame_samples,
        cipher: SessionCipher::new(session_key),
        replay: ReplayWindow::new(),
        decoder,
        last_seq: None,
    }));
    state
        .sessions
        .write()
        .await
        .insert((sender_id, session_epoch), media_sess);

    {
        let mut mixer = state.mixer.lock().expect("mixer lock poisoned");
        mixer.upsert_sender(sender_id, u32::from(target_jitter_ms.clamp(20, 200)));
        mixer.set_trim(sender_id, f32::from(peer.trim_pct.min(100)) / 100.0);
        mixer.set_sender_is_mic(sender_id, is_mic);
    }

    let ready_res = write_frame(
        stream,
        &ControlMsg::StreamReady {
            sender_id,
            session_epoch,
            udp_port: media_port,
        },
    )
    .await;

    if ready_res.is_err() {
        state
            .sessions
            .write()
            .await
            .remove(&(sender_id, session_epoch));
        state
            .mixer
            .lock()
            .expect("mixer lock poisoned")
            .remove_sender(sender_id);
        state.inner.write().await.active_senders.remove(&sender_id);
        return ready_res.map_err(DaemonError::from);
    }

    // Push initial server output volume + mute state so connected sender UIs sync immediately
    let (initial_vol, initial_muted) = read_current_output_state(state).await;
    let mut vol_rx = state.output_volume_tx.subscribe();
    let mut mute_rx = state.output_mute_tx.subscribe();
    let _ = vol_rx.borrow_and_update();
    let _ = mute_rx.borrow_and_update();
    let _ = write_frame(
        stream,
        &ControlMsg::OutputVolumeChanged {
            volume_pct: initial_vol,
            muted: initial_muted,
        },
    )
    .await;

    // Keepalive & remote volume control loop
    let mut ticker = tokio::time::interval(keepalive.ping_interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_seen = Instant::now();

    loop {
        tokio::select! {
            biased;
            _ = srv_cancel.changed() => {
                if *srv_cancel.borrow() {
                    break;
                }
            }
            _ = sess_cancel_rx.changed() => {
                if *sess_cancel_rx.borrow() {
                    break;
                }
            }
            res = vol_rx.changed() => {
                if res.is_ok() {
                    let latest_vol = *vol_rx.borrow_and_update();
                    let latest_muted = state.current_output_mute().await;
                    if write_frame(
                        stream,
                        &ControlMsg::OutputVolumeChanged {
                            volume_pct: latest_vol,
                            muted: latest_muted,
                        },
                    )
                    .await
                    .is_err()
                    {
                        break;
                    }
                }
            }
            res = mute_rx.changed() => {
                if res.is_ok() {
                    let latest_muted = *mute_rx.borrow_and_update();
                    let latest_vol = state.current_output_volume().await;
                    if write_frame(
                        stream,
                        &ControlMsg::OutputVolumeChanged {
                            volume_pct: latest_vol,
                            muted: latest_muted,
                        },
                    )
                    .await
                    .is_err()
                    {
                        break;
                    }
                }
            }
            _ = ticker.tick() => {
                if last_seen.elapsed() >= keepalive.timeout {
                    break;
                }
                if write_frame(stream, &ControlMsg::Ping { ts_ms: now_ms() }).await.is_err() {
                    break;
                }
            }
            msg = read_frame(stream) => {
                match msg {
                    Ok(ControlMsg::Ping { ts_ms }) => {
                        last_seen = Instant::now();
                        if write_frame(stream, &ControlMsg::Pong { ts_ms }).await.is_err() {
                            break;
                        }
                    }
                    Ok(ControlMsg::Pong { .. }) => {
                        last_seen = Instant::now();
                    }
                    Ok(ControlMsg::GetOutputVolume) => {
                        last_seen = Instant::now();
                        let (cur_vol, cur_muted) = read_current_output_state(state).await;
                        if write_frame(
                            stream,
                            &ControlMsg::OutputVolumeChanged {
                                volume_pct: cur_vol,
                                muted: cur_muted,
                            },
                        )
                        .await
                        .is_err()
                        {
                            break;
                        }
                    }
                    Ok(ControlMsg::SetOutputVolume { volume_pct }) => {
                        last_seen = Instant::now();
                        let (clamped, cur_muted) =
                            apply_remote_output_volume(state, volume_pct).await;
                        let _ = vol_rx.borrow_and_update();
                        let _ = mute_rx.borrow_and_update();
                        if write_frame(
                            stream,
                            &ControlMsg::OutputVolumeChanged {
                                volume_pct: clamped,
                                muted: cur_muted,
                            },
                        )
                        .await
                        .is_err()
                        {
                            break;
                        }
                    }
                    Ok(ControlMsg::SetOutputMute { muted }) => {
                        last_seen = Instant::now();
                        let (cur_vol, final_muted) = apply_local_output_mute(state, muted).await;
                        let _ = mute_rx.borrow_and_update();
                        if write_frame(
                            stream,
                            &ControlMsg::OutputVolumeChanged {
                                volume_pct: cur_vol,
                                muted: final_muted,
                            },
                        )
                        .await
                        .is_err()
                        {
                            break;
                        }
                    }
                    Ok(_) => {
                        last_seen = Instant::now();
                    }
                    Err(_) => break,
                }
            }
        }
    }

    // Guaranteed cleanup so ghost sender slots can never linger
    state
        .sessions
        .write()
        .await
        .remove(&(sender_id, session_epoch));
    state
        .mixer
        .lock()
        .expect("mixer lock poisoned")
        .remove_sender(sender_id);
    state.inner.write().await.active_senders.remove(&sender_id);
    Ok(())
}

async fn read_current_output_state(state: &DaemonState) -> (u8, bool) {
    let (running, sink) = {
        let guard = state.inner.read().await;
        (
            guard.receiver_running,
            guard.config.output_sink.clone().unwrap_or_default(),
        )
    };
    if running {
        if let Ok((live_vol, live_muted)) = read_sink_volume_and_mute(&sink).await {
            let mixer_muted = state
                .mixer
                .lock()
                .map(|m| m.is_master_muted())
                .unwrap_or(false);
            let eff_muted = live_muted || mixer_muted;
            state.publish_output_volume(live_vol).await;
            state.publish_output_mute(eff_muted).await;
            return (live_vol, eff_muted);
        }
    }
    (
        state.current_output_volume().await,
        state.current_output_mute().await,
    )
}

async fn apply_remote_output_volume(state: &DaemonState, volume_pct: u8) -> (u8, bool) {
    let clamped = volume_pct.min(100);
    let (running, sink) = {
        let guard = state.inner.read().await;
        (
            guard.receiver_running,
            guard.config.output_sink.clone().unwrap_or_default(),
        )
    };
    let final_pct = if running {
        set_sink_volume_pct(&sink, clamped).await.unwrap_or(clamped)
    } else {
        clamped
    };
    state.publish_output_volume(final_pct).await;
    if clamped > 0 && state.current_output_mute().await {
        if let Ok(mut mixer) = state.mixer.lock() {
            mixer.set_master_muted(false);
        }
        state.publish_output_mute(false).await;
    }
    (final_pct, state.current_output_mute().await)
}

pub(crate) async fn apply_local_output_mute(state: &DaemonState, muted: bool) -> (u8, bool) {
    let (running, sink) = {
        let guard = state.inner.read().await;
        (
            guard.receiver_running,
            guard.config.output_sink.clone().unwrap_or_default(),
        )
    };
    if muted {
        if let Ok(mut mixer) = state.mixer.lock() {
            mixer.set_master_muted(true);
        }
        if running {
            // Wait for 5 ms DSP anti-pop ramp to settle at 0.0 before hardware/OS mute
            tokio::time::sleep(Duration::from_millis(10)).await;
            let _ = set_sink_mute(&sink, true).await;
        }
        state.publish_output_mute(true).await;
    } else {
        if running {
            let _ = set_sink_mute(&sink, false).await;
        }
        if let Ok(mut mixer) = state.mixer.lock() {
            mixer.set_master_muted(false);
        }
        state.publish_output_mute(false).await;
    }
    (state.current_output_volume().await, muted)
}
