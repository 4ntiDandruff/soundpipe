use std::net::SocketAddr;
use std::time::{Duration, Instant};

use soundpipe_proto::config::PeerRecord;
use soundpipe_proto::control::{read_frame, write_frame, ControlMsg, PairingCredentials};
use soundpipe_proto::crypto::{compute_auth_mac, derive_session_key, verify_auth_mac};
use soundpipe_proto::ipc::{StreamDirection, TransportMode};
use soundpipe_proto::packet::{CHANNELS, SAMPLE_RATE};
use soundpipe_proto::pairing::{
    compute_key_confirmation, generate_random_bytes, open_pairing_payload, verify_key_confirmation,
    Spake2Session,
};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::{decode_fixed_12, decode_fixed_32, now_ms, KeepaliveConfig};
use crate::net_media::ActiveSessionInfo;
use crate::DaemonError;

pub struct ActiveSenderControl {
    pub session: ActiveSessionInfo,
    cancel_tx: watch::Sender<bool>,
    closed_rx: watch::Receiver<bool>,
    remote_vol_tx: watch::Sender<Option<u8>>,
    remote_mute_tx: watch::Sender<Option<bool>>,
    server_vol_rx: watch::Receiver<Option<u8>>,
    server_state_rx: watch::Receiver<Option<(u8, bool)>>,
    task: JoinHandle<()>,
}

impl ActiveSenderControl {
    pub fn is_finished(&self) -> bool {
        self.task.is_finished()
    }

    pub async fn wait_closed(&mut self) {
        let _ = self.closed_rx.wait_for(|&closed| closed).await;
    }

    pub fn set_remote_output_volume(&self, volume_pct: u8) {
        let _ = self.remote_vol_tx.send(Some(volume_pct.min(100)));
    }

    pub fn remote_vol_sender(&self) -> watch::Sender<Option<u8>> {
        self.remote_vol_tx.clone()
    }

    pub fn server_output_volume(&self) -> Option<u8> {
        *self.server_vol_rx.borrow()
    }

    pub fn subscribe_server_volume(&self) -> watch::Receiver<Option<u8>> {
        self.server_vol_rx.clone()
    }

    pub fn set_remote_output_mute(&self, muted: bool) {
        let _ = self.remote_mute_tx.send(Some(muted));
    }

    pub fn remote_mute_sender(&self) -> watch::Sender<Option<bool>> {
        self.remote_mute_tx.clone()
    }

    pub fn server_output_state(&self) -> Option<(u8, bool)> {
        *self.server_state_rx.borrow()
    }

    pub fn subscribe_server_output_state(&self) -> watch::Receiver<Option<(u8, bool)>> {
        self.server_state_rx.clone()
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
                    return Err(DaemonError::Pairing(
                        "server key confirmation failed".into(),
                    ));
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
        let (mut stream, psk, client_nonce, server_nonce) =
            connect_and_authenticate(addr, peer).await?;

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
                is_mic: false,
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
        let (closed_tx, closed_rx) = watch::channel(false);
        let (remote_vol_tx, mut remote_vol_rx) = watch::channel::<Option<u8>>(None);
        let (remote_mute_tx, mut remote_mute_rx) = watch::channel::<Option<bool>>(None);
        let (server_vol_tx, server_vol_rx) = watch::channel::<Option<u8>>(None);
        let (server_state_tx, server_state_rx) = watch::channel::<Option<(u8, bool)>>(None);
        let task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(keepalive.ping_interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut last_seen = Instant::now();
            let mut last_vol_sent_at = Instant::now() - Duration::from_secs(1);
            let mut pending_vol: Option<u8> = None;

            loop {
                let vol_flush_sleep = async {
                    if pending_vol.is_some() {
                        let wait =
                            Duration::from_millis(35).saturating_sub(last_vol_sent_at.elapsed());
                        tokio::time::sleep(wait).await;
                    } else {
                        std::future::pending::<()>().await;
                    }
                };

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
                    res = remote_mute_rx.changed() => {
                        if res.is_ok() {
                            let next_muted = *remote_mute_rx.borrow_and_update();
                            if let Some(muted) = next_muted {
                                if write_frame(&mut stream, &ControlMsg::SetOutputMute { muted }).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                    res = remote_vol_rx.changed() => {
                        if res.is_ok() {
                            let next_pct = *remote_vol_rx.borrow_and_update();
                        if let Some(pct) = next_pct {
                                if last_vol_sent_at.elapsed() >= Duration::from_millis(35) {
                                    last_vol_sent_at = Instant::now();
                                    pending_vol = None;
                                    if write_frame(&mut stream, &ControlMsg::SetOutputVolume { volume_pct: pct }).await.is_err() {
                                        break;
                                    }
                                } else {
                                    pending_vol = Some(pct);
                                }
                            }
                        }
                    }
                    _ = vol_flush_sleep => {
                        if let Some(pct) = pending_vol.take() {
                            last_vol_sent_at = Instant::now();
                            if write_frame(&mut stream, &ControlMsg::SetOutputVolume { volume_pct: pct }).await.is_err() {
                                break;
                            }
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
                            Ok(ControlMsg::OutputVolumeChanged { volume_pct, muted }) => {
                                last_seen = Instant::now();
                                let clamped = volume_pct.min(100);
                                let _ = server_vol_tx.send(Some(clamped));
                                let _ = server_state_tx.send(Some((clamped, muted)));
                            }
                            Ok(_) => {
                                last_seen = Instant::now();
                            }
                            Err(_) => break,
                        }
                    }
                }
            }
            let _ = closed_tx.send(true);
        });

        Ok(ActiveSenderControl {
            session,
            cancel_tx,
            closed_rx,
            remote_vol_tx,
            remote_mute_tx,
            server_vol_rx,
            server_state_rx,
            task,
        })
    }

    pub async fn set_remote_output_volume_standalone(
        addr: SocketAddr,
        peer: &PeerRecord,
        volume_pct: u8,
    ) -> Result<u8, DaemonError> {
        send_standalone_volume(addr, peer, Some(volume_pct.min(100))).await
    }

    pub async fn get_remote_output_volume_standalone(
        addr: SocketAddr,
        peer: &PeerRecord,
    ) -> Result<u8, DaemonError> {
        send_standalone_volume(addr, peer, None).await
    }

    pub async fn set_remote_output_mute_standalone(
        addr: SocketAddr,
        peer: &PeerRecord,
        muted: bool,
    ) -> Result<(u8, bool), DaemonError> {
        let (mut stream, _, _, _) = connect_and_authenticate(addr, peer).await?;
        write_frame(&mut stream, &ControlMsg::SetOutputMute { muted }).await?;
        let reply = tokio::time::timeout(Duration::from_secs(4), read_frame(&mut stream))
            .await
            .map_err(|_| DaemonError::Auth("mute command timeout".into()))??;
        match reply {
            ControlMsg::OutputVolumeChanged { volume_pct, muted } => {
                Ok((volume_pct.min(100), muted))
            }
            ControlMsg::Error { code, message } => Err(map_server_error(&code, &message)),
            _ => Err(DaemonError::Auth("unexpected mute reply".into())),
        }
    }
}

async fn connect_and_authenticate(
    addr: SocketAddr,
    peer: &PeerRecord,
) -> Result<(TcpStream, [u8; 32], [u8; 32], [u8; 32]), DaemonError> {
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

    let chal = tokio::time::timeout(Duration::from_secs(5), read_frame(&mut stream))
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

    let client_mac = compute_auth_mac(&psk, b"client", &peer.peer_id, &client_nonce, &server_nonce);
    write_frame(
        &mut stream,
        &ControlMsg::AuthVerify {
            client_mac_hex: hex::encode(client_mac),
        },
    )
    .await?;

    Ok((stream, psk, client_nonce, server_nonce))
}

async fn send_standalone_volume(
    addr: SocketAddr,
    peer: &PeerRecord,
    set_pct: Option<u8>,
) -> Result<u8, DaemonError> {
    let (mut stream, _, _, _) = connect_and_authenticate(addr, peer).await?;
    let msg = match set_pct {
        Some(pct) => ControlMsg::SetOutputVolume {
            volume_pct: pct.min(100),
        },
        None => ControlMsg::GetOutputVolume,
    };
    write_frame(&mut stream, &msg).await?;
    let reply = tokio::time::timeout(Duration::from_secs(4), read_frame(&mut stream))
        .await
        .map_err(|_| DaemonError::Auth("volume command timeout".into()))??;
    match reply {
        ControlMsg::OutputVolumeChanged { volume_pct, .. } => Ok(volume_pct.min(100)),
        ControlMsg::Error { code, message } => Err(map_server_error(&code, &message)),
        _ => Err(DaemonError::Auth("unexpected volume reply".into())),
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
