use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use soundpipe_dsp::codec::AudioDecoder;
use soundpipe_proto::config::PeerRecord;
use soundpipe_proto::control::{read_frame, write_frame, ControlMsg, PairingCredentials};
use soundpipe_proto::crypto::{
    compute_auth_mac, derive_session_key, verify_auth_mac, ReplayWindow, SessionCipher,
};
use soundpipe_proto::ipc::{StreamDirection, TransportMode};
use soundpipe_proto::packet::{CHANNELS, LAN_PCM_FRAME_SAMPLES, SAMPLE_RATE};
use soundpipe_proto::pairing::{
    compute_key_confirmation, generate_peer_id, generate_random_bytes, open_pairing_payload,
    seal_pairing_payload, verify_key_confirmation, Spake2Session,
};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::net_media::{ActiveSessionInfo, ReceiverMediaSession};
use crate::state::{ActiveSenderMeta, DaemonState};
use crate::DaemonError;

#[derive(Debug, Clone, Copy)]
pub struct KeepaliveConfig {
    pub ping_interval: Duration,
    pub timeout: Duration,
}

impl Default for KeepaliveConfig {
    fn default() -> Self {
        Self {
            ping_interval: Duration::from_secs(5),
            timeout: Duration::from_secs(15),
        }
    }
}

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
                    let _ =
                        handle_receiver_conn(stream, peer_addr, media_port, st, keepalive, srv_cancel)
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

async fn handle_pair_server(
    stream: &mut TcpStream,
    peer_ip: IpAddr,
    media_port: u16,
    state: &DaemonState,
    device_name: String,
    client_msg_hex: String,
) -> Result<(), DaemonError> {
    let now = Instant::now();
    let (pin, server_name) = {
        let mut guard = state.inner.write().await;
        if let Err(wait) = guard.rate_limiter.check_locked(peer_ip, now) {
            let secs = wait.as_secs().max(1);
            let _ = write_frame(
                stream,
                &ControlMsg::Error {
                    code: "rate_limited".into(),
                    message: format!("too many failed attempts; retry in {secs}s"),
                },
            )
            .await;
            return Err(DaemonError::RateLimited(secs));
        }

        let active_pin = match &guard.pairing {
            Some(p) if p.expires_at > now => p.pin.clone(),
            _ => {
                guard.pairing = None;
                let _ = write_frame(
                    stream,
                    &ControlMsg::Error {
                        code: "pairing_inactive".into(),
                        message: "pairing mode is not active or expired".into(),
                    },
                )
                .await;
                return Err(DaemonError::Pairing("pairing inactive".into()));
            }
        };
        (active_pin, guard.config.device_name.clone())
    };

    let Ok(client_msg) = hex::decode(&client_msg_hex) else {
        record_pair_failure(stream, peer_ip, state).await?;
        return Err(DaemonError::Pairing("malformed client message".into()));
    };

    let (srv_spake, srv_msg) = Spake2Session::start_server(&pin);
    let Ok(shared_key) = srv_spake.finish(&client_msg) else {
        record_pair_failure(stream, peer_ip, state).await?;
        return Err(DaemonError::Pairing("spake2 finish failed".into()));
    };

    let mut transcript = Vec::with_capacity(client_msg.len() + srv_msg.len());
    transcript.extend_from_slice(&client_msg);
    transcript.extend_from_slice(&srv_msg);
    let srv_confirm = compute_key_confirmation(&shared_key, b"server", &transcript);

    write_frame(
        stream,
        &ControlMsg::PairChallenge {
            server_name: server_name.clone(),
            server_msg_hex: hex::encode(&srv_msg),
            server_confirm_hex: hex::encode(srv_confirm),
        },
    )
    .await?;

    let proof_msg = match tokio::time::timeout(Duration::from_secs(10), read_frame(stream)).await {
        Ok(Ok(ControlMsg::PairProof { client_confirm_hex })) => client_confirm_hex,
        _ => {
            // Early disconnect counts as failed PIN attempt to prevent offline/side-channel probing
            record_pair_failure(stream, peer_ip, state).await?;
            return Err(DaemonError::Pairing("missing client proof".into()));
        }
    };

    let proof_valid = decode_fixed_32(&proof_msg).is_some_and(|tag| {
        verify_key_confirmation(&shared_key, b"client", &transcript, &tag)
    });

    if !proof_valid {
        record_pair_failure(stream, peer_ip, state).await?;
        return Err(DaemonError::Pairing("invalid PIN".into()));
    }

    // Atomically verify & consume single-use PIN so concurrent clients cannot reuse it
    let consumed = {
        let mut guard = state.inner.write().await;
        let now = Instant::now();
        let still_valid = guard
            .pairing
            .as_ref()
            .is_some_and(|p| p.pin == pin && p.expires_at > now);
        if still_valid {
            let _ = guard.rate_limiter.check_and_record(peer_ip, now, true);
            guard.pairing = None;
            true
        } else {
            false
        }
    };
    if !consumed {
        let _ = write_frame(
            stream,
            &ControlMsg::Error {
                code: "pairing_inactive".into(),
                message: "pairing PIN was already used or expired".into(),
            },
        )
        .await;
        return Err(DaemonError::Pairing("pairing PIN already consumed".into()));
    }

    let peer_id = generate_peer_id();
    let peer_psk = generate_random_bytes::<32>();
    let peer_psk_hex = hex::encode(peer_psk);
    let nonce = generate_random_bytes::<12>();

    let creds = PairingCredentials {
        peer_id: peer_id.clone(),
        peer_psk_hex: peer_psk_hex.clone(),
        server_name,
        media_port,
    };
    let creds_bytes = serde_json::to_vec(&creds).map_err(soundpipe_proto::ProtoError::from)?;
    let encrypted = seal_pairing_payload(&shared_key, &nonce, &creds_bytes)?;

    let peer_record = PeerRecord {
        peer_id,
        name: if device_name.trim().is_empty() {
            peer_ip.to_string()
        } else {
            device_name
        },
        last_addr: peer_ip.to_string(),
        control_port: 0,
        peer_psk_hex,
        preferred_mode: TransportMode::LanPcm,
        trim_pct: 100,
        auto_connect: false,
    };
    state.upsert_peer(peer_record).await?;

    write_frame(
        stream,
        &ControlMsg::PairResult {
            nonce_hex: hex::encode(nonce),
            encrypted_credentials_hex: hex::encode(encrypted),
        },
    )
    .await?;

    Ok(())
}

async fn record_pair_failure(
    stream: &mut TcpStream,
    peer_ip: IpAddr,
    state: &DaemonState,
) -> Result<(), DaemonError> {
    let res = {
        let mut guard = state.inner.write().await;
        guard
            .rate_limiter
            .check_and_record(peer_ip, Instant::now(), false)
    };
    match res {
        Err(wait) => {
            let secs = wait.as_secs().max(1);
            let _ = write_frame(
                stream,
                &ControlMsg::Error {
                    code: "rate_limited".into(),
                    message: format!("too many failed attempts; retry in {secs}s"),
                },
            )
            .await;
        }
        Ok(()) => {
            let _ = write_frame(
                stream,
                &ControlMsg::Error {
                    code: "invalid_pin".into(),
                    message: "pairing PIN verification failed".into(),
                },
            )
            .await;
        }
    }
    Ok(())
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
    let ControlMsg::StreamOpen {
        direction,
        mode,
        sample_rate,
        channels,
        frame_ms,
        target_jitter_ms,
        bitrate_kbps: _,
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
        TransportMode::WanOpus => ((SAMPLE_RATE as usize * usize::from(frame_ms.clamp(10, 20))) / 1000)
            .clamp(480, 960),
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
        mixer.upsert_sender(sender_id, u32::from(target_jitter_ms.clamp(10, 200)));
        mixer.set_trim(sender_id, f32::from(peer.trim_pct.min(100)) / 100.0);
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
        state.sessions.write().await.remove(&(sender_id, session_epoch));
        state
            .mixer
            .lock()
            .expect("mixer lock poisoned")
            .remove_sender(sender_id);
        state.inner.write().await.active_senders.remove(&sender_id);
        return ready_res.map_err(DaemonError::from);
    }

    // Keepalive loop: tears down session cleanly on EOF, timeout, peer revocation, or server stop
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
                    Ok(_) => {
                        last_seen = Instant::now();
                    }
                    Err(_) => break,
                }
            }
        }
    }

    // Guaranteed cleanup so ghost sender slots can never linger
    state.sessions.write().await.remove(&(sender_id, session_epoch));
    state
        .mixer
        .lock()
        .expect("mixer lock poisoned")
        .remove_sender(sender_id);
    state.inner.write().await.active_senders.remove(&sender_id);
    Ok(())
}

pub struct ActiveSenderControl {
    pub session: ActiveSessionInfo,
    cancel_tx: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl ActiveSenderControl {
    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
    }

    pub fn shutdown(self) {
        let _ = self.cancel_tx.send(true);
        self.task.abort();
    }
}

pub struct SenderControlClient;

impl SenderControlClient {
    pub async fn pair(
        addr: SocketAddr,
        pin: &str,
        device_name: &str,
    ) -> Result<PeerRecord, DaemonError> {
        let mut stream = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(addr))
            .await
            .map_err(|_| DaemonError::Pairing("connection timed out".into()))??;
        let _ = stream.set_nodelay(true);

        let (cli_spake, cli_msg) = Spake2Session::start_client(pin);
        write_frame(
            &mut stream,
            &ControlMsg::PairStart {
                device_name: device_name.to_string(),
                client_msg_hex: hex::encode(&cli_msg),
            },
        )
        .await?;

        let challenge = tokio::time::timeout(Duration::from_secs(10), read_frame(&mut stream))
            .await
            .map_err(|_| DaemonError::Pairing("challenge timeout".into()))??;

        let (server_name, srv_msg_hex, srv_confirm_hex) = match challenge {
            ControlMsg::PairChallenge {
                server_name,
                server_msg_hex,
                server_confirm_hex,
            } => (server_name, server_msg_hex, server_confirm_hex),
            ControlMsg::Error { code, message } => {
                return Err(map_server_error(&code, &message));
            }
            _ => {
                return Err(DaemonError::Pairing(
                    "unexpected response to pair_start".into(),
                ));
            }
        };

        let srv_msg = hex::decode(&srv_msg_hex)
            .map_err(|_| DaemonError::Pairing("invalid server_msg_hex".into()))?;
        let srv_confirm = decode_fixed_32(&srv_confirm_hex)
            .ok_or_else(|| DaemonError::Pairing("invalid server_confirm_hex".into()))?;
        let shared_key = cli_spake.finish(&srv_msg)?;

        let mut transcript = Vec::with_capacity(cli_msg.len() + srv_msg.len());
        transcript.extend_from_slice(&cli_msg);
        transcript.extend_from_slice(&srv_msg);

        let server_verified =
            verify_key_confirmation(&shared_key, b"server", &transcript, &srv_confirm);
        let cli_confirm = if server_verified {
            compute_key_confirmation(&shared_key, b"client", &transcript)
        } else {
            // Send invalid proof so server enforces PIN rate-limit and returns authoritative status
            [0u8; 32]
        };

        write_frame(
            &mut stream,
            &ControlMsg::PairProof {
                client_confirm_hex: hex::encode(cli_confirm),
            },
        )
        .await?;

        let result_msg = tokio::time::timeout(Duration::from_secs(10), read_frame(&mut stream))
            .await
            .map_err(|_| DaemonError::Pairing("pair result timeout".into()))??;

        match result_msg {
            ControlMsg::PairResult {
                nonce_hex,
                encrypted_credentials_hex,
            } => {
                if !server_verified {
                    return Err(DaemonError::Pairing("server key confirmation failed".into()));
                }
                let nonce = decode_fixed_12(&nonce_hex)
                    .ok_or_else(|| DaemonError::Pairing("invalid pairing nonce".into()))?;
                let ct = hex::decode(&encrypted_credentials_hex)
                    .map_err(|_| DaemonError::Pairing("invalid encrypted credentials".into()))?;
                let pt = open_pairing_payload(&shared_key, &nonce, &ct)?;
                let creds: PairingCredentials =
                    serde_json::from_slice(&pt).map_err(soundpipe_proto::ProtoError::from)?;

                Ok(PeerRecord {
                    peer_id: creds.peer_id,
                    name: if creds.server_name.is_empty() {
                        server_name
                    } else {
                        creds.server_name
                    },
                    last_addr: addr.ip().to_string(),
                    control_port: addr.port(),
                    peer_psk_hex: creds.peer_psk_hex,
                    preferred_mode: TransportMode::LanPcm,
                    trim_pct: 100,
                    auto_connect: false,
                })
            }
            ControlMsg::Error { code, message } => Err(map_server_error(&code, &message)),
            _ => Err(DaemonError::Pairing(
                "unexpected response to pair_proof".into(),
            )),
        }
    }

    pub async fn connect(
        addr: SocketAddr,
        peer: &PeerRecord,
        mode: TransportMode,
        jitter_ms: u16,
        bitrate_kbps: u16,
        keepalive: KeepaliveConfig,
        mut ext_cancel: watch::Receiver<bool>,
    ) -> Result<ActiveSenderControl, DaemonError> {
        let psk = peer.decode_psk()?;
        let mut stream = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(addr))
            .await
            .map_err(|_| DaemonError::Auth("connect timeout".into()))??;
        let _ = stream.set_nodelay(true);

        let client_nonce = generate_random_bytes::<32>();
        write_frame(
            &mut stream,
            &ControlMsg::AuthHello {
                peer_id: peer.peer_id.clone(),
                client_nonce_hex: hex::encode(client_nonce),
            },
        )
        .await?;

        let chal = tokio::time::timeout(Duration::from_secs(10), read_frame(&mut stream))
            .await
            .map_err(|_| DaemonError::Auth("auth challenge timeout".into()))??;

        let (server_nonce_hex, server_mac_hex) = match chal {
            ControlMsg::AuthChallenge {
                server_nonce_hex,
                server_mac_hex,
            } => (server_nonce_hex, server_mac_hex),
            ControlMsg::Error { code, message } => return Err(map_server_error(&code, &message)),
            _ => return Err(DaemonError::Auth("unexpected auth challenge".into())),
        };

        let server_nonce = decode_fixed_32(&server_nonce_hex)
            .ok_or_else(|| DaemonError::Auth("invalid server_nonce".into()))?;
        let server_mac = decode_fixed_32(&server_mac_hex)
            .ok_or_else(|| DaemonError::Auth("invalid server_mac".into()))?;

        if !verify_auth_mac(
            &psk,
            b"server",
            &peer.peer_id,
            &client_nonce,
            &server_nonce,
            &server_mac,
        ) {
            return Err(DaemonError::Auth("server HMAC verification failed".into()));
        }

        let client_mac =
            compute_auth_mac(&psk, b"client", &peer.peer_id, &client_nonce, &server_nonce);
        write_frame(
            &mut stream,
            &ControlMsg::AuthVerify {
                client_mac_hex: hex::encode(client_mac),
            },
        )
        .await?;

        let frame_ms = match mode {
            TransportMode::LanPcm => 5,
            TransportMode::WanOpus => 10,
        };
        write_frame(
            &mut stream,
            &ControlMsg::StreamOpen {
                direction: StreamDirection::Playback,
                mode,
                sample_rate: SAMPLE_RATE,
                channels: CHANNELS,
                frame_ms,
                target_jitter_ms: jitter_ms,
                bitrate_kbps,
            },
        )
        .await?;

        let ready = tokio::time::timeout(Duration::from_secs(10), read_frame(&mut stream))
            .await
            .map_err(|_| DaemonError::Auth("stream_ready timeout".into()))??;

        let (sender_id, session_epoch, udp_port) = match ready {
            ControlMsg::StreamReady {
                sender_id,
                session_epoch,
                udp_port,
            } => (sender_id, session_epoch, udp_port),
            ControlMsg::Error { code, message } => return Err(map_server_error(&code, &message)),
            _ => return Err(DaemonError::Auth("expected stream_ready".into())),
        };

        let session_key = derive_session_key(&psk, &client_nonce, &server_nonce);
        let session = ActiveSessionInfo {
            sender_id,
            session_epoch,
            session_key,
            udp_port,
            server_ip: addr.ip(),
        };

        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        let task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(keepalive.ping_interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut last_seen = Instant::now();
            loop {
                tokio::select! {
                    biased;
                    _ = cancel_rx.changed() => {
                        if *cancel_rx.borrow() {
                            break;
                        }
                    }
                    _ = ext_cancel.changed() => {
                        if *ext_cancel.borrow() {
                            break;
                        }
                    }
                    _ = ticker.tick() => {
                        if last_seen.elapsed() >= keepalive.timeout {
                            break;
                        }
                        if write_frame(&mut stream, &ControlMsg::Ping { ts_ms: now_ms() }).await.is_err() {
                            break;
                        }
                    }
                    msg = read_frame(&mut stream) => {
                        match msg {
                            Ok(ControlMsg::Ping { ts_ms }) => {
                                last_seen = Instant::now();
                                if write_frame(&mut stream, &ControlMsg::Pong { ts_ms }).await.is_err() {
                                    break;
                                }
                            }
                            Ok(ControlMsg::Pong { .. }) => {
                                last_seen = Instant::now();
                            }
                            Ok(_) => {
                                last_seen = Instant::now();
                            }
                            Err(_) => break,
                        }
                    }
                }
            }
        });

        Ok(ActiveSenderControl {
            session,
            cancel_tx,
            task,
        })
    }
}

fn map_server_error(code: &str, message: &str) -> DaemonError {
    match code {
        "rate_limited" => {
            let secs = message
                .split_whitespace()
                .find_map(|tok| tok.trim_end_matches('s').parse::<u64>().ok())
                .unwrap_or(60);
            DaemonError::RateLimited(secs)
        }
        "invalid_pin" | "pairing_inactive" => DaemonError::Pairing(message.to_string()),
        _ => DaemonError::Auth(format!("{code}: {message}")),
    }
}

fn decode_fixed_32(hex_str: &str) -> Option<[u8; 32]> {
    let bytes = hex::decode(hex_str).ok()?;
    if bytes.len() != 32 {
        return None;
    }
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&bytes);
    Some(arr)
}

fn decode_fixed_12(hex_str: &str) -> Option<[u8; 12]> {
    let bytes = hex::decode(hex_str).ok()?;
    if bytes.len() != 12 {
        return None;
    }
    let mut arr = [0u8; 12];
    arr.copy_from_slice(&bytes);
    Some(arr)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}
