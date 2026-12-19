use std::collections::VecDeque;
use std::net::{SocketAddr, ToSocketAddrs};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use soundpipe_dsp::codec::AudioEncoder;
use soundpipe_dsp::meter::LevelMeter;
use soundpipe_dsp::test_tone::generate_test_tone_blocks;
use soundpipe_proto::config::PeerRecord;
use soundpipe_proto::control::{
    read_frame, write_frame, ControlMsg, PairingCredentials, DEFAULT_CONTROL_PORT,
};
use soundpipe_proto::crypto::{
    compute_auth_mac, derive_session_key, verify_auth_mac, SessionCipher,
};
use soundpipe_proto::ipc::{StreamDirection, TransportMode};
use soundpipe_proto::packet::{
    MediaFlags, MediaHeader, CHANNELS, LAN_PCM_FRAME_SAMPLES, PROTOCOL_VERSION, SAMPLE_RATE,
};
use soundpipe_proto::pairing::{
    compute_key_confirmation, generate_random_bytes, open_pairing_payload,
    verify_key_confirmation, Spake2Session,
};
use tokio::net::{TcpStream, UdpSocket};
use tokio::runtime::{Builder, Runtime};
use tokio::sync::{mpsc, watch, Notify};

const PING_INTERVAL: Duration = Duration::from_secs(5);
const KEEPALIVE_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Serialize)]
pub struct AndroidTelemetry {
    pub connected: bool,
    pub rms_l_db: f32,
    pub rms_r_db: f32,
    pub peak_l_db: f32,
    pub peak_r_db: f32,
    pub clipped_samples: u64,
    pub frames_sent: u64,
    pub latency_ms: f32,
    pub last_error: Option<String>,
}

impl Default for AndroidTelemetry {
    fn default() -> Self {
        Self {
            connected: false,
            rms_l_db: -120.0,
            rms_r_db: -120.0,
            peak_l_db: -120.0,
            peak_r_db: -120.0,
            clipped_samples: 0,
            frames_sent: 0,
            latency_ms: 0.0,
            last_error: None,
        }
    }
}

pub struct FrameAccumulator {
    frame_samples: usize,
    buf: Vec<f32>,
}

impl FrameAccumulator {
    pub fn new(frame_samples: usize) -> Self {
        let fs = frame_samples.max(120);
        Self {
            frame_samples: fs,
            buf: Vec::with_capacity(fs * 4),
        }
    }

    pub fn push_pcm16<F>(&mut self, samples: &[i16], channels: usize, mut on_frame: F)
    where
        F: FnMut(&[f32]),
    {
        let target_len = self.frame_samples * 2;
        match channels {
            1 => {
                for &s in samples {
                    let f = (f32::from(s) / 32768.0).clamp(-1.0, 1.0);
                    self.buf.push(f);
                    self.buf.push(f);
                    if self.buf.len() >= target_len {
                        on_frame(&self.buf[..target_len]);
                        self.drain_prefix(target_len);
                    }
                }
            }
            2 => {
                for pair in samples.as_chunks::<2>().0 {
                    let l = (f32::from(pair[0]) / 32768.0).clamp(-1.0, 1.0);
                    let r = (f32::from(pair[1]) / 32768.0).clamp(-1.0, 1.0);
                    self.buf.push(l);
                    self.buf.push(r);
                    if self.buf.len() >= target_len {
                        on_frame(&self.buf[..target_len]);
                        self.drain_prefix(target_len);
                    }
                }
            }
            _ => {}
        }
    }

    pub fn clear(&mut self) {
        self.buf.clear();
    }

    fn drain_prefix(&mut self, count: usize) {
        let rem = self.buf.len().saturating_sub(count);
        if rem > 0 {
            self.buf.copy_within(count.., 0);
        }
        self.buf.truncate(rem);
    }
}

pub fn parse_host_port(raw: &str) -> Result<SocketAddr, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Host or IP is required".to_string());
    }

    let candidate = if trimmed.starts_with("[") {
        if trimmed.contains("]:") {
            trimmed.to_string()
        } else {
            format!("{trimmed}:{DEFAULT_CONTROL_PORT}")
        }
    } else if trimmed.matches(":").count() == 1 {
        trimmed.to_string()
    } else if trimmed.matches(":").count() > 1 {
        format!("[{trimmed}]:{DEFAULT_CONTROL_PORT}")
    } else {
        format!("{trimmed}:{DEFAULT_CONTROL_PORT}")
    };

    if let Ok(sock) = candidate.parse::<SocketAddr>() {
        return Ok(sock);
    }

    let addrs: Vec<SocketAddr> = candidate
        .to_socket_addrs()
        .map_err(|e| format!("Invalid host {trimmed}: {e}"))?
        .collect();

    addrs
        .iter()
        .copied()
        .find(SocketAddr::is_ipv4)
        .or_else(|| addrs.first().copied())
        .ok_or_else(|| format!("Could not resolve host {trimmed}"))
}

pub fn parse_transport_mode(raw: &str) -> TransportMode {
    match raw.trim().to_ascii_lowercase().as_str() {
        "wan_opus" | "opus" | "wan" => TransportMode::WanOpus,
        _ => TransportMode::LanPcm,
    }
}

pub fn frame_samples_for_mode(mode: TransportMode) -> usize {
    match mode {
        TransportMode::LanPcm => LAN_PCM_FRAME_SAMPLES,
        TransportMode::WanOpus => 480,
    }
}

pub fn pair_with_receiver_sync(
    host_port: &str,
    pin: &str,
    device_name: &str,
) -> Result<PeerRecord, String> {
    let pin_clean = pin.trim();
    if pin_clean.len() != 6 || !pin_clean.bytes().all(|b| b.is_ascii_digit()) {
        return Err("PIN must be exactly 6 digits".to_string());
    }
    let addr = parse_host_port(host_port)?;
    let dev = if device_name.trim().is_empty() {
        "android-sender".to_string()
    } else {
        device_name.trim().to_string()
    };

    let rt = Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("runtime init failed: {e}"))?;

    rt.block_on(pair_async(addr, pin_clean, &dev))
}

async fn pair_async(addr: SocketAddr, pin: &str, device_name: &str) -> Result<PeerRecord, String> {
    let mut stream = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(addr))
        .await
        .map_err(|_| "Connection timed out. Check Receiver IP and port.".to_string())?
        .map_err(|e| format!("Cannot reach receiver: {e}"))?;
    let _ = stream.set_nodelay(true);

    let (cli_spake, cli_msg) = Spake2Session::start_client(pin);
    write_frame(
        &mut stream,
        &ControlMsg::PairStart {
            device_name: device_name.to_string(),
            client_msg_hex: hex::encode(&cli_msg),
        },
    )
    .await
    .map_err(|e| format!("PairStart send failed: {e}"))?;

    let challenge = tokio::time::timeout(Duration::from_secs(10), read_frame(&mut stream))
        .await
        .map_err(|_| "Pairing timed out waiting for receiver".to_string())?
        .map_err(|e| format!("PairChallenge read failed: {e}"))?;

    let (server_name, srv_msg_hex, srv_confirm_hex) = match challenge {
        ControlMsg::PairChallenge {
            server_name,
            server_msg_hex,
            server_confirm_hex,
        } => (server_name, server_msg_hex, server_confirm_hex),
        ControlMsg::Error { code, message } => {
            return Err(format!("{code}: {message}"));
        }
        _ => return Err("Unexpected response to PairStart".to_string()),
    };

    let srv_msg =
        hex::decode(&srv_msg_hex).map_err(|_| "Invalid server_msg_hex from receiver".to_string())?;
    let srv_confirm = decode_fixed_32(&srv_confirm_hex)
        .ok_or_else(|| "Invalid server_confirm_hex from receiver".to_string())?;
    let shared_key = cli_spake
        .finish(&srv_msg)
        .map_err(|e| format!("SPAKE2 failed: {e}"))?;

    let mut transcript = Vec::with_capacity(cli_msg.len() + srv_msg.len());
    transcript.extend_from_slice(&cli_msg);
    transcript.extend_from_slice(&srv_msg);

    let server_verified = verify_key_confirmation(&shared_key, b"server", &transcript, &srv_confirm);
    let cli_confirm = if server_verified {
        compute_key_confirmation(&shared_key, b"client", &transcript)
    } else {
        [0u8; 32]
    };

    write_frame(
        &mut stream,
        &ControlMsg::PairProof {
            client_confirm_hex: hex::encode(cli_confirm),
        },
    )
    .await
    .map_err(|e| format!("PairProof send failed: {e}"))?;

    let result_msg = tokio::time::timeout(Duration::from_secs(10), read_frame(&mut stream))
        .await
        .map_err(|_| "Timed out waiting for pairing confirmation".to_string())?
        .map_err(|e| format!("PairResult read failed: {e}"))?;

    match result_msg {
        ControlMsg::PairResult {
            nonce_hex,
            encrypted_credentials_hex,
        } => {
            if !server_verified {
                return Err("Wrong PIN or receiver key mismatch".to_string());
            }
            let nonce = decode_fixed_12(&nonce_hex)
                .ok_or_else(|| "Invalid pairing nonce from receiver".to_string())?;
            let ct = hex::decode(&encrypted_credentials_hex)
                .map_err(|_| "Invalid encrypted credentials".to_string())?;
            let pt = open_pairing_payload(&shared_key, &nonce, &ct)
                .map_err(|_| "Failed to decrypt pairing credentials".to_string())?;
            let creds: PairingCredentials =
                serde_json::from_slice(&pt).map_err(|e| format!("Invalid credentials JSON: {e}"))?;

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
        ControlMsg::Error { code, message } => Err(format!("{code}: {message}")),
        _ => Err("Unexpected response to PairProof".to_string()),
    }
}

struct OpenedSession {
    sender_id: u32,
    session_epoch: u32,
    session_key: [u8; 32],
    media_addr: SocketAddr,
    control_cancel: watch::Sender<bool>,
    control_task: tokio::task::JoinHandle<()>,
}

impl OpenedSession {
    fn is_finished(&self) -> bool {
        self.control_task.is_finished()
    }

    fn shutdown(self) {
        let _ = self.control_cancel.send(true);
        self.control_task.abort();
    }
}

async fn open_control_session(
    addr: SocketAddr,
    peer: &PeerRecord,
    mode: TransportMode,
    jitter_ms: u16,
    bitrate_kbps: u16,
    mut ext_cancel: watch::Receiver<bool>,
) -> Result<OpenedSession, String> {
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
    .map_err(|e| format!("AuthHello failed: {e}"))?;

    let chal = tokio::time::timeout(Duration::from_secs(10), read_frame(&mut stream))
        .await
        .map_err(|_| "Auth challenge timeout".to_string())?
        .map_err(|e| format!("Auth challenge failed: {e}"))?;

    let (server_nonce_hex, server_mac_hex) = match chal {
        ControlMsg::AuthChallenge {
            server_nonce_hex,
            server_mac_hex,
        } => (server_nonce_hex, server_mac_hex),
        ControlMsg::Error { code, message } => return Err(format!("{code}: {message}")),
        _ => return Err("Unexpected auth challenge".to_string()),
    };

    let server_nonce = decode_fixed_32(&server_nonce_hex)
        .ok_or_else(|| "Invalid server_nonce".to_string())?;
    let server_mac =
        decode_fixed_32(&server_mac_hex).ok_or_else(|| "Invalid server_mac".to_string())?;

    if !verify_auth_mac(
        &psk,
        b"server",
        &peer.peer_id,
        &client_nonce,
        &server_nonce,
        &server_mac,
    ) {
        return Err("Receiver HMAC verification failed".to_string());
    }

    let client_mac =
        compute_auth_mac(&psk, b"client", &peer.peer_id, &client_nonce, &server_nonce);
    write_frame(
        &mut stream,
        &ControlMsg::AuthVerify {
            client_mac_hex: hex::encode(client_mac),
        },
    )
    .await
    .map_err(|e| format!("AuthVerify failed: {e}"))?;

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
    let control_task = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(PING_INTERVAL);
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
                        Ok(_) => {
                            last_seen = Instant::now();
                        }
                        Err(_) => break,
                    }
                }
            }
        }
    });

    Ok(OpenedSession {
        sender_id,
        session_epoch,
        session_key,
        media_addr,
        control_cancel,
        control_task,
    })
}

struct UdpPusher {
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
    async fn new(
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
        let cipher = SessionCipher::new(sess.session_key);
        let encoder =
            AudioEncoder::new(mode, bitrate_kbps).map_err(|e| format!("Encoder init failed: {e}"))?;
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

    async fn send_frame(&mut self, pcm_f32: &[f32]) -> Result<(), String> {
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

pub struct SenderEngine {
    runtime: Mutex<Option<Runtime>>,
    frame_samples: usize,
    accumulator: Mutex<FrameAccumulator>,
    frame_tx: mpsc::Sender<Vec<f32>>,
    test_overlay: Arc<Mutex<VecDeque<Vec<f32>>>>,
    test_notify: Arc<Notify>,
    telemetry: Arc<Mutex<AndroidTelemetry>>,
    cancel_tx: watch::Sender<bool>,
}

impl SenderEngine {
    pub fn start(
        peer: PeerRecord,
        mode: TransportMode,
        jitter_ms: u16,
        bitrate_kbps: u16,
    ) -> Result<Self, String> {
        let addr = parse_host_port(&format!("{}:{}", peer.last_addr, peer.control_port))?;
        let frame_samples = frame_samples_for_mode(mode);
        let runtime = Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("soundpipe-net")
            .enable_all()
            .build()
            .map_err(|e| format!("Failed to start Tokio runtime: {e}"))?;

        let (frame_tx, mut frame_rx) = mpsc::channel::<Vec<f32>>(24);
        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        let test_overlay: Arc<Mutex<VecDeque<Vec<f32>>>> = Arc::new(Mutex::new(VecDeque::new()));
        let test_notify = Arc::new(Notify::new());
        let telemetry = Arc::new(Mutex::new(AndroidTelemetry {
            latency_ms: f32::from(jitter_ms),
            ..AndroidTelemetry::default()
        }));

        let overlay_bg = Arc::clone(&test_overlay);
        let notify_bg = Arc::clone(&test_notify);
        let telem_bg = Arc::clone(&telemetry);

        runtime.spawn(async move {
            let mut backoff = Duration::from_secs(1);
            let mut meter = LevelMeter::new();
            let mut total_sent = 0u64;
            let frame_dur = Duration::from_millis(if frame_samples <= 240 { 5 } else { 10 });

            while !*cancel_rx.borrow() {
                let sess = match open_control_session(
                    addr,
                    &peer,
                    mode,
                    jitter_ms,
                    bitrate_kbps,
                    cancel_rx.clone(),
                )
                .await
                {
                    Ok(s) => {
                        backoff = Duration::from_secs(1);
                        s
                    }
                    Err(err) => {
                        if let Ok(mut t) = telem_bg.lock() {
                            t.connected = false;
                            t.last_error = Some(err);
                        }
                        tokio::select! {
                            _ = cancel_rx.changed() => break,
                            _ = tokio::time::sleep(backoff) => {}
                        }
                        backoff = (backoff * 2).min(Duration::from_secs(10));
                        continue;
                    }
                };

                let mut udp = match UdpPusher::new(&sess, mode, u32::from(bitrate_kbps)).await {
                    Ok(u) => u,
                    Err(err) => {
                        sess.shutdown();
                        if let Ok(mut t) = telem_bg.lock() {
                            t.connected = false;
                            t.last_error = Some(err);
                        }
                        tokio::select! {
                            _ = cancel_rx.changed() => break,
                            _ = tokio::time::sleep(backoff) => {}
                        }
                        continue;
                    }
                };

                if let Ok(mut t) = telem_bg.lock() {
                    t.connected = true;
                    t.latency_ms = f32::from(jitter_ms);
                    t.last_error = None;
                }

                let mut idle_pace = tokio::time::interval(frame_dur);
                idle_pace.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

                loop {
                    let has_test = overlay_bg.lock().map(|q| !q.is_empty()).unwrap_or(false);
                    let out_chunk: Option<Vec<f32>> = if has_test {
                        tokio::select! {
                            biased;
                            _ = cancel_rx.changed() => {
                                if *cancel_rx.borrow() {
                                    sess.shutdown();
                                    return;
                                }
                                None
                            }
                            chunk_opt = frame_rx.recv() => {
                                let Some(mut chunk) = chunk_opt else {
                                    sess.shutdown();
                                    return;
                                };
                                if let Ok(mut q) = overlay_bg.lock() {
                                    if let Some(tone) = q.pop_front() {
                                        for (dst, &src) in chunk.iter_mut().zip(tone.iter()) {
                                            *dst = (*dst + src).clamp(-1.0, 1.0);
                                        }
                                    }
                                }
                                idle_pace.reset();
                                Some(chunk)
                            }
                            _ = idle_pace.tick() => {
                                overlay_bg.lock().ok().and_then(|mut q| q.pop_front())
                            }
                        }
                    } else {
                        tokio::select! {
                            biased;
                            _ = cancel_rx.changed() => {
                                if *cancel_rx.borrow() {
                                    sess.shutdown();
                                    return;
                                }
                                None
                            }
                            _ = notify_bg.notified() => {
                                idle_pace.reset();
                                None
                            }
                            chunk_opt = frame_rx.recv() => {
                                let Some(chunk) = chunk_opt else {
                                    sess.shutdown();
                                    return;
                                };
                                Some(chunk)
                            }
                        }
                    };

                    if sess.is_finished() {
                        if let Ok(mut t) = telem_bg.lock() {
                            t.connected = false;
                            t.last_error = Some("Connection lost; reconnecting".to_string());
                        }
                        break;
                    }
                    let Some(chunk) = out_chunk else {
                        continue;
                    };
                    if let Err(err) = udp.send_frame(&chunk).await {
                        if let Ok(mut t) = telem_bg.lock() {
                            t.connected = false;
                            t.last_error = Some(err);
                        }
                        break;
                    }
                    total_sent = total_sent.wrapping_add(1);
                    if total_sent.is_multiple_of(4) {
                        let lv = meter.process_interleaved(&chunk);
                        if let Ok(mut t) = telem_bg.lock() {
                            t.rms_l_db = lv.rms_l_db;
                            t.rms_r_db = lv.rms_r_db;
                            t.peak_l_db = lv.peak_l_db;
                            t.peak_r_db = lv.peak_r_db;
                            t.clipped_samples = meter.total_clipped;
                            t.frames_sent = total_sent;
                        }
                    }
                }
                sess.shutdown();
            }

            if let Ok(mut t) = telem_bg.lock() {
                t.connected = false;
            }
        });

        Ok(Self {
            runtime: Mutex::new(Some(runtime)),
            frame_samples,
            accumulator: Mutex::new(FrameAccumulator::new(frame_samples)),
            frame_tx,
            test_overlay,
            test_notify,
            telemetry,
            cancel_tx,
        })
    }

    pub fn push_pcm16(&self, samples: &[i16], channels: usize) -> usize {
        let mut queued = 0usize;
        if let Ok(mut acc) = self.accumulator.lock() {
            acc.push_pcm16(samples, channels, |frame| {
                if self.frame_tx.try_send(frame.to_vec()).is_ok() {
                    queued += 1;
                }
            });
        }
        queued
    }

    pub fn trigger_test_tone(&self) -> Result<(), String> {
        let mut blocks = generate_test_tone_blocks(SAMPLE_RATE, self.frame_samples);
        let silence = vec![0.0f32; self.frame_samples * 2];
        for _ in 0..8 {
            blocks.push(silence.clone());
        }
        let mut q = self
            .test_overlay
            .lock()
            .map_err(|_| "test tone lock poisoned".to_string())?;
        q.clear();
        q.extend(blocks);
        drop(q);
        self.test_notify.notify_one();
        Ok(())
    }

    pub fn telemetry(&self) -> AndroidTelemetry {
        self.telemetry
            .lock()
            .map(|t| t.clone())
            .unwrap_or_default()
    }

    pub fn stop(&self) {
        let _ = self.cancel_tx.send(true);
        if let Ok(mut acc) = self.accumulator.lock() {
            acc.clear();
        }
        if let Ok(mut guard) = self.runtime.lock() {
            if let Some(rt) = guard.take() {
                rt.shutdown_timeout(Duration::from_millis(500));
            }
        }
    }
}

impl Drop for SenderEngine {
    fn drop(&mut self) {
        self.stop();
    }
}

pub fn play_standalone_test_tone_sync(
    peer: PeerRecord,
    mode: TransportMode,
    jitter_ms: u16,
    bitrate_kbps: u16,
) -> Result<(), String> {
    let addr = parse_host_port(&format!("{}:{}", peer.last_addr, peer.control_port))?;
    let frame_samples = frame_samples_for_mode(mode);
    let rt = Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("runtime init failed: {e}"))?;

    rt.block_on(async move {
        let (_cancel_tx, cancel_rx) = watch::channel(false);
        let sess = open_control_session(addr, &peer, mode, jitter_ms, bitrate_kbps, cancel_rx).await?;
        let mut udp = UdpPusher::new(&sess, mode, u32::from(bitrate_kbps)).await?;
        let mut blocks = generate_test_tone_blocks(SAMPLE_RATE, frame_samples);
        let silence = vec![0.0f32; frame_samples * 2];
        for _ in 0..8 {
            blocks.push(silence.clone());
        }
        let frame_dur = Duration::from_millis(if frame_samples <= 240 { 5 } else { 10 });
        let mut pace = tokio::time::interval(frame_dur);
        pace.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        for block in &blocks {
            pace.tick().await;
            if sess.is_finished() {
                sess.shutdown();
                return Err("Receiver closed connection during test tone".to_string());
            }
            udp.send_frame(block).await?;
        }
        // Small drain window so receiver plays final block before control teardown
        tokio::time::sleep(Duration::from_millis(80)).await;
        sess.shutdown();
        Ok(())
    })
}

fn decode_fixed_32(hex_str: &str) -> Option<[u8; 32]> {
    let bytes = hex::decode(hex_str).ok()?;
    if bytes.len() != 32 {
        return None;
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&bytes);
    Some(out)
}

fn decode_fixed_12(hex_str: &str) -> Option<[u8; 12]> {
    let bytes = hex::decode(hex_str).ok()?;
    if bytes.len() != 12 {
        return None;
    }
    let mut out = [0u8; 12];
    out.copy_from_slice(&bytes);
    Some(out)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_frame_accumulator_mono_upmix_and_remainder() {
        let mut acc = FrameAccumulator::new(240);
        let mut emitted: Vec<Vec<f32>> = Vec::new();

        // Feed 100 mono samples, then 200 mono samples -> 1 full 240-frame block, 60 remaining
        let part1: Vec<i16> = vec![16384; 100];
        let part2: Vec<i16> = vec![-16384; 200];
        acc.push_pcm16(&part1, 1, |f| emitted.push(f.to_vec()));
        assert_eq!(emitted.len(), 0);

        acc.push_pcm16(&part2, 1, |f| emitted.push(f.to_vec()));
        assert_eq!(emitted.len(), 1);
        assert_eq!(emitted[0].len(), 480);
        // First 100 stereo frames are +0.5 on both L and R
        assert!((emitted[0][0] - 0.5).abs() < 1e-4);
        assert!((emitted[0][1] - 0.5).abs() < 1e-4);
        // Frame 100 is -0.5 on both L and R
        assert!((emitted[0][200] + 0.5).abs() < 1e-4);
        assert!((emitted[0][201] + 0.5).abs() < 1e-4);

        // Feed 180 more -> 60 + 180 = 240 exact second block
        let part3: Vec<i16> = vec![8192; 180];
        acc.push_pcm16(&part3, 1, |f| emitted.push(f.to_vec()));
        assert_eq!(emitted.len(), 2);
        assert!((emitted[1][0] + 0.5).abs() < 1e-4);
        assert!((emitted[1][120] - 0.25).abs() < 1e-4);
    }

    #[test]
    fn test_frame_accumulator_stereo_exact_and_split() {
        let mut acc = FrameAccumulator::new(480);
        let mut emitted: Vec<Vec<f32>> = Vec::new();
        let mut chunk = Vec::with_capacity(960);
        for _ in 0..480 {
            chunk.push(16384i16); // L = +0.5
            chunk.push(-8192i16); // R = -0.25
        }
        acc.push_pcm16(&chunk[..300], 2, |f| emitted.push(f.to_vec()));
        assert_eq!(emitted.len(), 0);
        acc.push_pcm16(&chunk[300..], 2, |f| emitted.push(f.to_vec()));
        assert_eq!(emitted.len(), 1);
        assert_eq!(emitted[0].len(), 960);
        assert!((emitted[0][0] - 0.5).abs() < 1e-4);
        assert!((emitted[0][1] + 0.25).abs() < 1e-4);
    }

    #[test]
    fn test_host_port_parser_defaults_and_ipv6() {
        let a = parse_host_port("192.0.2.10").expect("ipv4 default port");
        assert_eq!(a.to_string(), "192.0.2.10:47100");

        let b = parse_host_port("192.0.2.10:48000").expect("ipv4 custom port");
        assert_eq!(b.to_string(), "192.0.2.10:48000");

        let c = parse_host_port("[::1]:47100").expect("ipv6 bracketed");
        assert_eq!(c.port(), 47100);

        assert!(parse_host_port("   ").is_err());
    }
}
