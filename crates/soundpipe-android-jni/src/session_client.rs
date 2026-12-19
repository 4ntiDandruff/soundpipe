use soundpipe_proto::net_opt::tune_media_udp_socket;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicI16, AtomicI8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use soundpipe_dsp::codec::AudioEncoder;
use soundpipe_proto::config::PeerRecord;
use soundpipe_proto::control::{read_frame, write_frame, ControlMsg};
use soundpipe_proto::crypto::{
    compute_auth_mac, derive_session_key, verify_auth_mac, SessionCipher,
};
use soundpipe_proto::ipc::{StreamDirection, TransportMode};
use soundpipe_proto::packet::{MediaFlags, MediaHeader, CHANNELS, PROTOCOL_VERSION, SAMPLE_RATE};
use soundpipe_proto::pairing::generate_random_bytes;
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::watch;

use crate::pairing_client::{decode_fixed_32, now_ms};

const PING_INTERVAL: Duration = Duration::from_secs(5);
const KEEPALIVE_TIMEOUT: Duration = Duration::from_secs(15);

pub(crate) struct OpenedSession {
    sender_id: u32,
    session_epoch: u32,
    session_key: [u8; 32],
    media_addr: SocketAddr,
    control_cancel: watch::Sender<bool>,
    closed_rx: watch::Receiver<bool>,
    control_task: tokio::task::JoinHandle<()>,
}

impl OpenedSession {
    pub(crate) fn is_finished(&self) -> bool {
        self.control_task.is_finished()
    }

    pub(crate) async fn wait_closed(&mut self) {
        let _ = self.closed_rx.wait_for(|&closed| closed).await;
    }

    pub(crate) fn shutdown(self) {
        let _ = self.control_cancel.send(true);
        self.control_task.abort();
    }
}

async fn connect_and_authenticate(
    addr: SocketAddr,
    peer: &PeerRecord,
) -> Result<(TcpStream, [u8; 32], [u8; 32], [u8; 32]), String> {
    let psk = peer
        .decode_psk()
        .map_err(|e| format!("Invalid stored peer key: {e}"))?;
    let mut stream = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(addr))
        .await
        .map_err(|_| "Connect timeout".to_string())?
        .map_err(|e| format!("TCP connect failed: {e}"))?;
    let _ = stream.set_nodelay(true);

    let client_nonce = generate_random_bytes::<32>();
    write_frame(
        &mut stream,
        &ControlMsg::AuthHello {
            peer_id: peer.peer_id.clone(),
            client_nonce_hex: hex::encode(client_nonce),
        },
    )
    .await
    .map_err(|e| format!("AuthHello write failed: {e}"))?;

    let challenge = tokio::time::timeout(Duration::from_secs(10), read_frame(&mut stream))
        .await
        .map_err(|_| "AuthChallenge timeout".to_string())?
        .map_err(|e| format!("AuthChallenge read failed: {e}"))?;

    let (server_nonce_hex, server_mac_hex) = match challenge {
        ControlMsg::AuthChallenge {
            server_nonce_hex,
            server_mac_hex,
        } => (server_nonce_hex, server_mac_hex),
        ControlMsg::Error { code, message } => return Err(format!("{code}: {message}")),
        _ => return Err("Expected AuthChallenge".to_string()),
    };

    let server_nonce =
        decode_fixed_32(&server_nonce_hex).ok_or_else(|| "Invalid server nonce".to_string())?;
    let server_mac =
        decode_fixed_32(&server_mac_hex).ok_or_else(|| "Invalid server MAC".to_string())?;
    if !verify_auth_mac(
        &psk,
        b"server",
        &peer.peer_id,
        &client_nonce,
        &server_nonce,
        &server_mac,
    ) {
        return Err("Server authentication failed (revoked or mismatched key)".to_string());
    }

    let client_mac = compute_auth_mac(&psk, b"client", &peer.peer_id, &client_nonce, &server_nonce);
    write_frame(
        &mut stream,
        &ControlMsg::AuthVerify {
            client_mac_hex: hex::encode(client_mac),
        },
    )
    .await
    .map_err(|e| format!("AuthVerify write failed: {e}"))?;

    Ok((stream, psk, client_nonce, server_nonce))
}

pub(crate) async fn send_standalone_output_cmd(
    addr: SocketAddr,
    peer: &PeerRecord,
    msg: ControlMsg,
) -> Result<(u8, bool), String> {
    let (mut stream, _, _, _) = connect_and_authenticate(addr, peer).await?;
    write_frame(&mut stream, &msg)
        .await
        .map_err(|e| format!("Output command write failed: {e}"))?;
    let reply = tokio::time::timeout(Duration::from_secs(5), read_frame(&mut stream))
        .await
        .map_err(|_| "Output response timeout".to_string())?
        .map_err(|e| format!("Output response failed: {e}"))?;
    match reply {
        ControlMsg::OutputVolumeChanged { volume_pct, muted } => Ok((volume_pct.min(100), muted)),
        ControlMsg::Error { code, message } => Err(format!("{code}: {message}")),
        _ => Err("Unexpected output response".to_string()),
    }
}

pub(crate) struct VolumeSync {
    pub(crate) out_vol_rx: watch::Receiver<Option<u8>>,
    pub(crate) out_mute_rx: watch::Receiver<Option<bool>>,
    pub(crate) server_vol_out: Arc<AtomicI16>,
    pub(crate) server_mute_out: Arc<AtomicI8>,
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn open_control_session(
    addr: SocketAddr,
    peer: &PeerRecord,
    mode: TransportMode,
    jitter_ms: u16,
    bitrate_kbps: u16,
    is_mic: bool,
    mut ext_cancel: watch::Receiver<bool>,
    vol_sync: VolumeSync,
) -> Result<OpenedSession, String> {
    let VolumeSync {
        mut out_vol_rx,
        mut out_mute_rx,
        server_vol_out,
        server_mute_out,
    } = vol_sync;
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
            is_mic,
        },
    )
    .await
    .map_err(|e| format!("StreamOpen failed: {e}"))?;

    let ready = tokio::time::timeout(Duration::from_secs(10), read_frame(&mut stream))
        .await
        .map_err(|_| "StreamReady timeout".to_string())?
        .map_err(|e| format!("StreamReady failed: {e}"))?;

    let (sender_id, session_epoch, udp_port) = match ready {
        ControlMsg::StreamReady {
            sender_id,
            session_epoch,
            udp_port,
        } => (sender_id, session_epoch, udp_port),
        ControlMsg::Error { code, message } => return Err(format!("{code}: {message}")),
        _ => return Err("Expected StreamReady".to_string()),
    };

    let session_key = derive_session_key(&psk, &client_nonce, &server_nonce);
    let media_addr = SocketAddr::new(addr.ip(), udp_port);

    let (control_cancel, mut cancel_rx) = watch::channel(false);
    let (closed_tx, closed_rx) = watch::channel(false);
    let control_task = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(PING_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_seen = Instant::now();
        let mut last_vol_sent = Instant::now() - Duration::from_secs(1);
        let _ = out_vol_rx.borrow_and_update();
        let _ = out_mute_rx.borrow_and_update();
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
                res = out_mute_rx.changed() => {
                    if res.is_ok() {
                        let req_mute = *out_mute_rx.borrow_and_update();
                        if let Some(muted) = req_mute {
                            if write_frame(&mut stream, &ControlMsg::SetOutputMute { muted }).await.is_err() {
                                break;
                            }
                        }
                    }
                }
                res = out_vol_rx.changed() => {
                    if res.is_ok() {
                        let req_opt = *out_vol_rx.borrow_and_update();
                        if let Some(pct) = req_opt {
                            let elapsed = last_vol_sent.elapsed();
                            if elapsed < Duration::from_millis(40) {
                                tokio::time::sleep(Duration::from_millis(40) - elapsed).await;
                            }
                            let latest = out_vol_rx.borrow_and_update().unwrap_or(pct).min(100);
                            last_vol_sent = Instant::now();
                            if write_frame(&mut stream, &ControlMsg::SetOutputVolume { volume_pct: latest }).await.is_err() {
                                break;
                            }
                        }
                    }
                }
                _ = ticker.tick() => {
                    if last_seen.elapsed() >= KEEPALIVE_TIMEOUT {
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
                        Ok(ControlMsg::OutputVolumeChanged { volume_pct, muted }) => {
                            last_seen = Instant::now();
                            server_vol_out.store(i16::from(volume_pct.min(100)), Ordering::Relaxed);
                            server_mute_out.store(if muted { 1 } else { 0 }, Ordering::Relaxed);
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

    Ok(OpenedSession {
        sender_id,
        session_epoch,
        session_key,
        media_addr,
        control_cancel,
        closed_rx,
        control_task,
    })
}

pub(crate) struct UdpPusher {
    socket: UdpSocket,
    target_addr: SocketAddr,
    sender_id: u32,
    session_epoch: u32,
    mode: TransportMode,
    cipher: SessionCipher,
    encoder: AudioEncoder,
    seq: u32,
    seq_exhausted: bool,
    timestamp_samples: u64,
    encoded_buf: Vec<u8>,
    packet_buf: Vec<u8>,
}

impl UdpPusher {
    pub(crate) async fn new(
        sess: &OpenedSession,
        mode: TransportMode,
        bitrate_kbps: u32,
    ) -> Result<Self, String> {
        let bind_addr = if sess.media_addr.is_ipv6() {
            "[::]:0"
        } else {
            "0.0.0.0:0"
        };
        let socket = UdpSocket::bind(bind_addr)
            .await
            .map_err(|e| format!("UDP bind failed: {e}"))?;
        tune_media_udp_socket(&socket, sess.media_addr.is_ipv6());
        let cipher = SessionCipher::new(sess.session_key);
        let encoder = AudioEncoder::new(mode, bitrate_kbps)
            .map_err(|e| format!("Encoder init failed: {e}"))?;
        Ok(Self {
            socket,
            target_addr: sess.media_addr,
            sender_id: sess.sender_id,
            session_epoch: sess.session_epoch,
            mode,
            cipher,
            encoder,
            seq: 0,
            seq_exhausted: false,
            timestamp_samples: 0,
            encoded_buf: Vec::with_capacity(1200),
            packet_buf: Vec::with_capacity(1280),
        })
    }

    pub(crate) async fn send_frame(&mut self, pcm_f32: &[f32]) -> Result<(), String> {
        if self.seq_exhausted {
            return Err("Session sequence exhausted; reconnecting".to_string());
        }
        let frames = pcm_f32.len() / 2;
        if frames == 0 {
            return Ok(());
        }
        self.encoder
            .encode(pcm_f32, &mut self.encoded_buf)
            .map_err(|e| format!("Audio encode failed: {e}"))?;

        let flags = match self.mode {
            TransportMode::LanPcm => MediaFlags(0),
            TransportMode::WanOpus => MediaFlags(MediaFlags::CODEC_OPUS | MediaFlags::FEC_ENABLED),
        };
        let hdr = MediaHeader {
            version: PROTOCOL_VERSION,
            flags,
            sender_id: self.sender_id,
            session_epoch: self.session_epoch,
            seq: self.seq,
            timestamp_samples: self.timestamp_samples,
        };
        self.cipher
            .seal_media(&hdr, &self.encoded_buf, &mut self.packet_buf)
            .map_err(|e| format!("Cipher seal failed: {e}"))?;
        self.socket
            .send_to(&self.packet_buf, self.target_addr)
            .await
            .map_err(|e| format!("UDP send failed: {e}"))?;

        if let Some(next_seq) = self.seq.checked_add(1) {
            self.seq = next_seq;
        } else {
            self.seq_exhausted = true;
        }
        self.timestamp_samples = self.timestamp_samples.wrapping_add(frames as u64);
        Ok(())
    }
}
