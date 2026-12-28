use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket as StdUdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use soundpipe_dsp::codec::AudioDecoder;
use soundpipe_dsp::mixer::MultiSenderMixer;
use soundpipe_proto::config::PeerRecord;
use soundpipe_proto::control::{read_frame, write_frame, ControlMsg, PairingCredentials};
use soundpipe_proto::crypto::{
    compute_auth_mac, derive_session_key, verify_auth_mac, ReplayWindow, SessionCipher,
};
use soundpipe_proto::ipc::TransportMode;
use soundpipe_proto::net_opt::tune_media_udp_socket;
use soundpipe_proto::packet::{decode_header, SAMPLE_RATE};
use soundpipe_proto::pairing::{
    compute_key_confirmation, generate_peer_id, generate_pin_6, generate_random_bytes,
    seal_pairing_payload, verify_key_confirmation, PinRateLimiter, Spake2Session,
};
use soundpipe_proto::qr::{encode_pairing_uri, render_qr_svg};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::runtime::{Builder, Runtime};
use tokio::sync::{broadcast, watch, RwLock};
use tokio::task::JoinHandle;

#[derive(Debug, Clone, Default, Serialize)]
pub struct AndroidConnectedSender {
    pub sender_id: u32,
    pub peer_id: String,
    pub name: String,
    pub mode: String,
    pub is_mic: bool,
    pub trim_pct: u8,
    pub muted: bool,
    pub rms_l: f32,
    pub rms_r: f32,
    pub rtt_ms: f32,
    pub jitter_depth_ms: f32,
    pub loss_pct: f32,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct AndroidReceiverTelemetry {
    pub running: bool,
    pub control_port: u16,
    pub media_port: u16,
    pub pairing_active: bool,
    pub pairing_pin: Option<String>,
    pub volume_pct: u8,
    pub muted: bool,
    pub ducking_enabled: bool,
    pub output_rms_l: f32,
    pub output_rms_r: f32,
    pub output_peak_l: f32,
    pub output_peak_r: f32,
    pub limiter_gr_db: f32,
    pub total_clipped: u64,
    pub sender_count: usize,
    pub senders: Vec<AndroidConnectedSender>,
}

struct PairingWindow {
    pin: String,
    expires_at: Instant,
}

struct MediaSession {
    cipher: SessionCipher,
    replay: ReplayWindow,
    decoder: AudioDecoder,
    mode: TransportMode,
    frame_samples: usize,
    last_seq: Option<u32>,
}

struct SenderMeta {
    peer_id: String,
    name: String,
    mode: TransportMode,
    is_mic: bool,
    trim_pct: u8,
    muted: bool,
}

type MediaSessionMap = Arc<RwLock<HashMap<(u32, u32), Arc<Mutex<MediaSession>>>>>;

struct MixerGuard {
    mixer: MultiSenderMixer,
    scratch: Vec<f32>,
}

struct SharedState {
    device_name: String,
    peers: HashMap<String, PeerRecord>,
    newly_paired: Vec<PeerRecord>,
    pairing: Option<PairingWindow>,
    rate_limiter: PinRateLimiter,
    volume_pct: u8,
    muted: bool,
    ducking_enabled: bool,
    pending_remote_vol: Option<u8>,
    pending_remote_mute: Option<bool>,
    senders: HashMap<u32, SenderMeta>,
}

pub struct ReceiverEngine {
    runtime: Mutex<Option<Runtime>>,
    control_port: u16,
    media_port: u16,
    running: AtomicBool,
    next_sender_id: AtomicU32,
    next_epoch: AtomicU32,
    state: Arc<Mutex<SharedState>>,
    mixer_guard: Arc<Mutex<MixerGuard>>,
    sessions: MediaSessionMap,
    vol_tx: broadcast::Sender<(u8, bool)>,
    cancel_tx: watch::Sender<bool>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl ReceiverEngine {
    pub fn start(
        device_name: String,
        peers: Vec<PeerRecord>,
        ctrl_port: u16,
        media_port: u16,
    ) -> Result<Arc<Self>, String> {
        let rt = Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| format!("tokio runtime error: {e}"))?;

        let (udp_socket, tcp_listener) = rt
            .block_on(async {
                let udp = UdpSocket::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), media_port))
                    .await
                    .map_err(|e| format!("bind udp media :{media_port} failed: {e}"))?;
                tune_media_udp_socket(&udp, false);
                let tcp = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), ctrl_port))
                    .await
                    .map_err(|e| format!("bind tcp ctrl :{ctrl_port} failed: {e}"))?;
                Ok::<_, String>((udp, tcp))
            })?;

        let actual_media_port = udp_socket
            .local_addr()
            .map_err(|e| format!("udp local_addr: {e}"))?
            .port();
        let actual_ctrl_port = tcp_listener
            .local_addr()
            .map_err(|e| format!("tcp local_addr: {e}"))?
            .port();

        let mut peer_map = HashMap::new();
        for p in peers {
            peer_map.insert(p.peer_id.clone(), p);
        }

        let state = Arc::new(Mutex::new(SharedState {
            device_name,
            peers: peer_map,
            newly_paired: Vec::new(),
            pairing: None,
            rate_limiter: PinRateLimiter::default(),
            volume_pct: 100,
            muted: false,
            ducking_enabled: true,
            pending_remote_vol: None,
            pending_remote_mute: None,
            senders: HashMap::new(),
        }));

        let mixer_guard = Arc::new(Mutex::new(MixerGuard {
            mixer: MultiSenderMixer::new(SAMPLE_RATE),
            scratch: vec![0f32; 4096],
        }));
        let sessions = Arc::new(RwLock::new(HashMap::new()));
        let (vol_tx, _) = broadcast::channel(32);
        let (cancel_tx, cancel_rx) = watch::channel(false);

        let engine = Arc::new(Self {
            runtime: Mutex::new(Some(rt)),
            control_port: actual_ctrl_port,
            media_port: actual_media_port,
            running: AtomicBool::new(true),
            next_sender_id: AtomicU32::new(1),
            next_epoch: AtomicU32::new(1),
            state,
            mixer_guard,
            sessions,
            vol_tx,
            cancel_tx,
            tasks: Mutex::new(Vec::new()),
        });

        let udp_task = {
            let sessions = Arc::clone(&engine.sessions);
            let mixer_guard = Arc::clone(&engine.mixer_guard);
            let mut rx_cancel = cancel_rx.clone();
            let guard = engine.runtime.lock().expect("rt lock");
            guard.as_ref().expect("rt alive").spawn(async move {
                run_udp_loop(udp_socket, sessions, mixer_guard, &mut rx_cancel).await;
            })
        };

        let tcp_task = {
            let eng = Arc::clone(&engine);
            let mut rx_cancel = cancel_rx;
            let guard = engine.runtime.lock().expect("rt lock");
            guard.as_ref().expect("rt alive").spawn(async move {
                run_tcp_accept_loop(tcp_listener, eng, &mut rx_cancel).await;
            })
        };

        if let Ok(mut tasks) = engine.tasks.lock() {
            tasks.push(udp_task);
            tasks.push(tcp_task);
        }

        Ok(engine)
    }

    pub fn control_port(&self) -> u16 {
        self.control_port
    }

    pub fn media_port(&self) -> u16 {
        self.media_port
    }

    pub fn start_pairing(&self) -> (String, String, String) {
        let pin = generate_pin_6();
        if let Ok(mut st) = self.state.lock() {
            st.pairing = Some(PairingWindow {
                pin: pin.clone(),
                expires_at: Instant::now() + Duration::from_secs(120),
            });
        }
        let ip = detect_local_ipv4().unwrap_or(Ipv4Addr::LOCALHOST);
        let addr = format!("{ip}:{}", self.control_port);
        let pair_uri = encode_pairing_uri(&addr, &pin);
        let qr_svg = render_qr_svg(&pair_uri).unwrap_or_default();
        (pin, pair_uri, qr_svg)
    }

    pub fn stop_pairing(&self) {
        if let Ok(mut st) = self.state.lock() {
            st.pairing = None;
        }
    }

    /// Zero-allocation pull path called by Android AudioTrack thread.
    pub fn pull_pcm16(&self, out: &mut [i16]) -> usize {
        let len = out.len();
        if len == 0 || !self.running.load(Ordering::Acquire) {
            out.fill(0);
            return len;
        }
        let Ok(mut mg) = self.mixer_guard.lock() else {
            out.fill(0);
            return len;
        };
        let chunk_max = mg.scratch.len();
        let mut offset = 0usize;
        while offset < len {
            let n = (len - offset).min(chunk_max);
            let MixerGuard { mixer, scratch } = &mut *mg;
            let buf = &mut scratch[..n];
            let _ = mixer.mix_block(buf);
            for (dst, &src) in out[offset..offset + n].iter_mut().zip(buf.iter()) {
                let s = src.clamp(-1.0, 1.0);
                *dst = (s * 32767.0) as i16;
            }
            offset += n;
        }
        len
    }

    pub fn set_local_volume_state(&self, volume_pct: u8, muted: bool) {
        let vol = volume_pct.min(100);
        if let Ok(mut st) = self.state.lock() {
            st.volume_pct = vol;
            st.muted = muted;
        }
        if let Ok(mut mg) = self.mixer_guard.lock() {
            mg.mixer.set_master_muted(muted);
        }
        let _ = self.vol_tx.send((vol, muted));
    }

    pub fn take_pending_remote_volume_cmd(&self) -> Option<(Option<u8>, Option<bool>)> {
        let mut st = self.state.lock().ok()?;
        let vol = st.pending_remote_vol.take();
        let mute = st.pending_remote_mute.take();
        if vol.is_none() && mute.is_none() {
            None
        } else {
            Some((vol, mute))
        }
    }

    pub fn take_newly_paired_peers(&self) -> Vec<PeerRecord> {
        self.state
            .lock()
            .map(|mut st| std::mem::take(&mut st.newly_paired))
            .unwrap_or_default()
    }

    pub fn set_sender_trim(&self, sender_id: u32, trim_pct: u8) {
        let pct = trim_pct.min(150);
        let gain = (pct as f32 / 100.0).powi(3);
        if let Ok(mut st) = self.state.lock() {
            if let Some(meta) = st.senders.get_mut(&sender_id) {
                meta.trim_pct = pct;
            }
        }
        if let Ok(mut mg) = self.mixer_guard.lock() {
            mg.mixer.set_trim(sender_id, gain);
        }
    }

    pub fn set_sender_muted(&self, sender_id: u32, muted: bool) {
        if let Ok(mut st) = self.state.lock() {
            if let Some(meta) = st.senders.get_mut(&sender_id) {
                meta.muted = muted;
            }
        }
        if let Ok(mut mg) = self.mixer_guard.lock() {
            mg.mixer.set_mute(sender_id, muted);
        }
    }

    pub fn set_ducking_enabled(&self, enabled: bool) {
        if let Ok(mut st) = self.state.lock() {
            st.ducking_enabled = enabled;
        }
        if let Ok(mut mg) = self.mixer_guard.lock() {
            mg.mixer.set_ducking_enabled(enabled);
        }
    }

    pub fn telemetry(&self) -> AndroidReceiverTelemetry {
        let mix_t = self
            .mixer_guard
            .lock()
            .map(|mg| mg.mixer.latest_telemetry())
            .ok();
        let (pairing_active, pairing_pin, volume_pct, muted, ducking_enabled, meta_map) = self
            .state
            .lock()
            .map(|mut st| {
                let now = Instant::now();
                let pin = match &st.pairing {
                    Some(p) if p.expires_at > now => Some(p.pin.clone()),
                    _ => {
                        st.pairing = None;
                        None
                    }
                };
                let senders_clone: HashMap<u32, (String, String, String, bool, u8, bool)> = st
                    .senders
                    .iter()
                    .map(|(&id, m)| {
                        let mode_s = match m.mode {
                            TransportMode::LanPcm => "lan_pcm",
                            TransportMode::WanOpus => "wan_opus",
                        }
                        .to_string();
                        (
                            id,
                            (
                                m.peer_id.clone(),
                                m.name.clone(),
                                mode_s,
                                m.is_mic,
                                m.trim_pct,
                                m.muted,
                            ),
                        )
                    })
                    .collect();
                (
                    pin.is_some(),
                    pin,
                    st.volume_pct,
                    st.muted,
                    st.ducking_enabled,
                    senders_clone,
                )
            })
            .unwrap_or_default();

        let mut senders = Vec::new();
        let (mut out_rl, mut out_rr, mut out_pl, mut out_pr, mut gr, mut clipped) =
            (0f32, 0f32, 0f32, 0f32, 0f32, 0u64);
        if let Some(mt) = mix_t {
            out_rl = mt.output_levels.rms_l_db;
            out_rr = mt.output_levels.rms_r_db;
            out_pl = mt.output_levels.peak_l_db;
            out_pr = mt.output_levels.peak_r_db;
            gr = mt.limiter_gr_db;
            clipped = mt.total_clipped;
            for sm in mt.senders {
                if let Some((peer_id, name, mode, is_mic, trim_pct, smuted)) =
                    meta_map.get(&sm.sender_id)
                {
                    let loss_pct = if sm.jitter.received_packets + sm.jitter.lost_packets > 0 {
                        (sm.jitter.lost_packets as f32 * 100.0)
                            / (sm.jitter.received_packets + sm.jitter.lost_packets) as f32
                    } else {
                        0.0
                    };
                    senders.push(AndroidConnectedSender {
                        sender_id: sm.sender_id,
                        peer_id: peer_id.clone(),
                        name: name.clone(),
                        mode: mode.clone(),
                        is_mic: *is_mic,
                        trim_pct: *trim_pct,
                        muted: *smuted,
                        rms_l: sm.levels.rms_l_db,
                        rms_r: sm.levels.rms_r_db,
                        rtt_ms: 0.0,
                        jitter_depth_ms: sm.jitter.fill_ms,
                        loss_pct,
                    });
                }
            }
        }

        AndroidReceiverTelemetry {
            running: self.running.load(Ordering::Acquire),
            control_port: self.control_port,
            media_port: self.media_port,
            pairing_active,
            pairing_pin,
            volume_pct,
            muted,
            ducking_enabled,
            output_rms_l: out_rl,
            output_rms_r: out_rr,
            output_peak_l: out_pl,
            output_peak_r: out_pr,
            limiter_gr_db: gr,
            total_clipped: clipped,
            sender_count: senders.len(),
            senders,
        }
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::Release);
        let _ = self.cancel_tx.send(true);
        if let Ok(mut tasks) = self.tasks.lock() {
            for t in tasks.drain(..) {
                t.abort();
            }
        }
        if let Ok(mut rt_opt) = self.runtime.lock() {
            if let Some(rt) = rt_opt.take() {
                rt.shutdown_timeout(Duration::from_millis(500));
            }
        }
    }
}

async fn run_udp_loop(
    socket: UdpSocket,
    sessions: MediaSessionMap,
    mixer_guard: Arc<Mutex<MixerGuard>>,
    cancel_rx: &mut watch::Receiver<bool>,
) {
    let mut rx_buf = [0u8; 2048];
    let mut plaintext = Vec::with_capacity(1200);
    let mut pcm_f32 = Vec::with_capacity(1920);
    let mut fec_f32 = Vec::with_capacity(1920);

    loop {
        let n = tokio::select! {
            biased;
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() { break; }
                continue;
            }
            res = socket.recv(&mut rx_buf) => match res {
                Ok(n) => n,
                Err(_) => continue,
            }
        };
        let pkt = &rx_buf[..n];
        let Ok(peek_hdr) = decode_header(pkt) else {
            continue;
        };
        let sess_arc = {
            let guard = sessions.read().await;
            guard.get(&(peek_hdr.sender_id, peek_hdr.session_epoch)).cloned()
        };
        let Some(sess_arc) = sess_arc else { continue };

        let decoded = {
            let Ok(mut sess) = sess_arc.lock() else { continue };
            let Ok(hdr) = sess.cipher.open_media(pkt, &mut plaintext) else { continue };
            if !sess.replay.check_and_accept(hdr.seq) {
                continue;
            }
            let frame_samples = sess.frame_samples;
            let mut recovered: Vec<(u32, Vec<f32>)> = Vec::new();
            if sess.mode == TransportMode::WanOpus && !hdr.flags.is_silence() {
                if let Some(prev) = sess.last_seq {
                    let gap = hdr.seq.wrapping_sub(prev);
                    if gap == 2
                        && hdr.flags.fec_enabled()
                        && sess.decoder.decode_fec(&plaintext, frame_samples, &mut fec_f32).is_ok()
                    {
                        recovered.push((prev.wrapping_add(1), fec_f32.clone()));
                    } else if gap == 3 {
                        if sess.decoder.decode_plc(frame_samples, &mut fec_f32).is_ok() {
                            recovered.push((prev.wrapping_add(1), fec_f32.clone()));
                        }
                        if hdr.flags.fec_enabled()
                            && sess.decoder.decode_fec(&plaintext, frame_samples, &mut fec_f32).is_ok()
                        {
                            recovered.push((prev.wrapping_add(2), fec_f32.clone()));
                        }
                    }
                }
            }
            if hdr.flags.is_silence() {
                pcm_f32.clear();
                pcm_f32.resize(frame_samples * 2, 0.0);
            } else if sess.decoder.decode(&plaintext, &mut pcm_f32).is_err() {
                continue;
            }
            sess.last_seq = Some(hdr.seq);
            (hdr.sender_id, hdr.seq, recovered, pcm_f32.clone())
        };

        let (sender_id, seq, recovered, samples) = decoded;
        if let Ok(mut mg) = mixer_guard.lock() {
            for (lost_seq, rec) in recovered {
                mg.mixer.push_audio(sender_id, lost_seq, &rec);
            }
            mg.mixer.push_audio(sender_id, seq, &samples);
        }
    }
}

async fn run_tcp_accept_loop(
    listener: TcpListener,
    engine: Arc<ReceiverEngine>,
    cancel_rx: &mut watch::Receiver<bool>,
) {
    loop {
        let (stream, peer_addr) = tokio::select! {
            biased;
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() { break; }
                continue;
            }
            res = listener.accept() => match res {
                Ok(pair) => pair,
                Err(_) => continue,
            }
        };
        let eng = Arc::clone(&engine);
        let rx_cancel = cancel_rx.clone();
        tokio::spawn(async move {
            let _ = handle_client(stream, peer_addr, eng, rx_cancel).await;
        });
    }
}

async fn handle_client(
    mut stream: TcpStream,
    peer_addr: SocketAddr,
    engine: Arc<ReceiverEngine>,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<(), ()> {
    let _ = stream.set_nodelay(true);
    let first = tokio::time::timeout(Duration::from_secs(10), read_frame(&mut stream))
        .await
        .map_err(|_| ())?
        .map_err(|_| ())?;

    match first {
        ControlMsg::PairStart {
            device_name,
            client_msg_hex,
        } => {
            handle_pair(&mut stream, peer_addr.ip(), &engine, device_name, client_msg_hex).await
        }
        ControlMsg::AuthHello {
            peer_id,
            client_nonce_hex,
        } => {
            handle_session(
                &mut stream,
                peer_addr.ip(),
                &engine,
                peer_id,
                client_nonce_hex,
                &mut cancel_rx,
            )
            .await
        }
        _ => {
            let _ = write_frame(
                &mut stream,
                &ControlMsg::Error {
                    code: "unexpected_msg".into(),
                    message: "expected pair_start or auth_hello".into(),
                },
            )
            .await;
            Err(())
        }
    }
}

async fn handle_pair(
    stream: &mut TcpStream,
    peer_ip: IpAddr,
    engine: &ReceiverEngine,
    device_name: String,
    client_msg_hex: String,
) -> Result<(), ()> {
    let check = {
        let now = Instant::now();
        let mut st = engine.state.lock().map_err(|_| ())?;
        if let Err(wait) = st.rate_limiter.check_locked(peer_ip, now) {
            Err(("rate_limited", format!("too many failed attempts; retry in {}s", wait.as_secs().max(1))))
        } else {
            match &st.pairing {
                Some(p) if p.expires_at > now => Ok((p.pin.clone(), st.device_name.clone())),
                _ => {
                    st.pairing = None;
                    Err(("pairing_inactive", "pairing mode is not active or expired".into()))
                }
            }
        }
    };
    let (pin, server_name) = match check {
        Ok(v) => v,
        Err((code, message)) => {
            let _ = write_frame(stream, &ControlMsg::Error { code: code.into(), message }).await;
            return Err(());
        }
    };

    let Ok(client_msg) = hex::decode(&client_msg_hex) else {
        record_pair_fail(stream, peer_ip, engine).await;
        return Err(());
    };
    let (srv_spake, srv_msg) = Spake2Session::start_server(&pin);
    let Ok(shared_key) = srv_spake.finish(&client_msg) else {
        record_pair_fail(stream, peer_ip, engine).await;
        return Err(());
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
    .await
    .map_err(|_| ())?;

    let proof_hex = match tokio::time::timeout(Duration::from_secs(10), read_frame(stream)).await {
        Ok(Ok(ControlMsg::PairProof { client_confirm_hex })) => client_confirm_hex,
        _ => {
            record_pair_fail(stream, peer_ip, engine).await;
            return Err(());
        }
    };
    let Some(proof_tag) = decode_fixed_32(&proof_hex) else {
        record_pair_fail(stream, peer_ip, engine).await;
        return Err(());
    };
    if !verify_key_confirmation(&shared_key, b"client", &transcript, &proof_tag) {
        record_pair_fail(stream, peer_ip, engine).await;
        return Err(());
    }

    let consumed = {
        let now = Instant::now();
        let mut st = engine.state.lock().map_err(|_| ())?;
        if st.pairing.as_ref().is_some_and(|p| p.pin == pin && p.expires_at > now) {
            let _ = st.rate_limiter.check_and_record(peer_ip, now, true);
            st.pairing = None;
            true
        } else {
            false
        }
    };
    if !consumed {
        return Err(());
    }

    let peer_id = generate_peer_id();
    let peer_psk = generate_random_bytes::<32>();
    let peer_psk_hex = hex::encode(peer_psk);
    let nonce = generate_random_bytes::<12>();
    let creds = PairingCredentials {
        peer_id: peer_id.clone(),
        peer_psk_hex: peer_psk_hex.clone(),
        server_name,
        media_port: engine.media_port,
    };
    let plaintext = serde_json::to_vec(&creds).map_err(|_| ())?;
    let ciphertext = seal_pairing_payload(&shared_key, &nonce, &plaintext).map_err(|_| ())?;

    let peer_record = PeerRecord {
        peer_id: peer_id.clone(),
        name: device_name,
        last_addr: peer_ip.to_string(),
        control_port: engine.control_port,
        peer_psk_hex,
        preferred_mode: TransportMode::LanPcm,
        trim_pct: 100,
        auto_connect: false,
    };
    if let Ok(mut st) = engine.state.lock() {
        st.peers.insert(peer_id, peer_record.clone());
        st.newly_paired.push(peer_record);
    }

    write_frame(
        stream,
        &ControlMsg::PairResult {
            nonce_hex: hex::encode(nonce),
            encrypted_credentials_hex: hex::encode(ciphertext),
        },
    )
    .await
    .map_err(|_| ())
}

async fn record_pair_fail(stream: &mut TcpStream, peer_ip: IpAddr, engine: &ReceiverEngine) {
    let locked_secs = engine.state.lock().ok().and_then(|mut st| {
        st.rate_limiter
            .check_and_record(peer_ip, Instant::now(), false)
            .err()
            .map(|d| d.as_secs().max(1))
    });
    let (code, message) = match locked_secs {
        Some(secs) => ("rate_limited", format!("locked for {secs}s")),
        None => ("invalid_pin", "invalid PIN".to_string()),
    };
    let _ = write_frame(
        stream,
        &ControlMsg::Error {
            code: code.into(),
            message,
        },
    )
    .await;
}

async fn handle_session(
    stream: &mut TcpStream,
    peer_ip: IpAddr,
    engine: &ReceiverEngine,
    peer_id: String,
    client_nonce_hex: String,
    cancel_rx: &mut watch::Receiver<bool>,
) -> Result<(), ()> {
    let Some(client_nonce) = decode_fixed_32(&client_nonce_hex) else {
        return Err(());
    };
    let peer = engine
        .state
        .lock()
        .ok()
        .and_then(|st| st.peers.get(&peer_id).cloned())
        .ok_or(())?;
    let Some(psk) = decode_fixed_32(&peer.peer_psk_hex) else {
        return Err(());
    };

    let server_nonce = generate_random_bytes::<32>();
    let server_mac = compute_auth_mac(&psk, b"server", &peer_id, &client_nonce, &server_nonce);
    write_frame(
        stream,
        &ControlMsg::AuthChallenge {
            server_nonce_hex: hex::encode(server_nonce),
            server_mac_hex: hex::encode(server_mac),
        },
    )
    .await
    .map_err(|_| ())?;

    let verify_msg = tokio::time::timeout(Duration::from_secs(10), read_frame(stream))
        .await
        .map_err(|_| ())?
        .map_err(|_| ())?;
    let ControlMsg::AuthVerify { client_mac_hex } = verify_msg else {
        return Err(());
    };
    let Some(client_mac) = decode_fixed_32(&client_mac_hex) else {
        return Err(());
    };
    if !verify_auth_mac(
        &psk,
        b"client",
        &peer_id,
        &client_nonce,
        &server_nonce,
        &client_mac,
    ) {
        return Err(());
    }

    // Update last_addr on reconnect
    if let Ok(mut st) = engine.state.lock() {
        if let Some(p) = st.peers.get_mut(&peer_id) {
            p.last_addr = peer_ip.to_string();
        }
    }

    let mut vol_rx = engine.vol_tx.subscribe();
    let mut registered_session: Option<(u32, u32)> = None;
    let mut keepalive_deadline = tokio::time::Instant::now() + Duration::from_secs(20);

    loop {
        tokio::select! {
            biased;
            _ = cancel_rx.changed() => {
                if *cancel_rx.borrow() { break; }
            }
            res = vol_rx.recv() => {
                if let Ok((volume_pct, muted)) = res {
                    if write_frame(stream, &ControlMsg::OutputVolumeChanged { volume_pct, muted }).await.is_err() {
                        break;
                    }
                }
            }
            _ = tokio::time::sleep_until(keepalive_deadline) => {
                if write_frame(stream, &ControlMsg::Ping { ts_ms: now_ms() }).await.is_err() {
                    break;
                }
                keepalive_deadline = tokio::time::Instant::now() + Duration::from_secs(15);
            }
            msg_res = read_frame(stream) => {
                let Ok(msg) = msg_res else { break; };
                keepalive_deadline = tokio::time::Instant::now() + Duration::from_secs(20);
                match msg {
                    ControlMsg::StreamOpen { mode, frame_ms, target_jitter_ms, is_mic, .. } => {
                        let sender_id = engine.next_sender_id.fetch_add(1, Ordering::Relaxed);
                        let session_epoch = engine.next_epoch.fetch_add(1, Ordering::Relaxed);
                        let session_key = derive_session_key(&psk, &client_nonce, &server_nonce);
                        let Ok(decoder) = AudioDecoder::new(mode) else {
                            let _ = write_frame(stream, &ControlMsg::Error {
                                code: "decoder_error".into(),
                                message: "failed to init audio decoder".into(),
                            }).await;
                            continue;
                        };
                        let frame_samples = ((SAMPLE_RATE as u64 * frame_ms.max(5) as u64) / 1000) as usize;
                        let sess = Arc::new(Mutex::new(MediaSession {
                            cipher: SessionCipher::new(session_key),
                            replay: ReplayWindow::default(),
                            decoder,
                            mode,
                            frame_samples,
                            last_seq: None,
                        }));
                        engine.sessions.write().await.insert((sender_id, session_epoch), sess);
                        if let Ok(mut mg) = engine.mixer_guard.lock() {
                            mg.mixer.upsert_sender(sender_id, target_jitter_ms.clamp(10, 150) as u32);
                            mg.mixer.set_sender_is_mic(sender_id, is_mic);
                        }
                        if let Ok(mut st) = engine.state.lock() {
                            st.senders.insert(sender_id, SenderMeta {
                                peer_id: peer.peer_id.clone(),
                                name: peer.name.clone(),
                                mode,
                                is_mic,
                                trim_pct: 100,
                                muted: false,
                            });
                        }
                        registered_session = Some((sender_id, session_epoch));
                        if write_frame(stream, &ControlMsg::StreamReady {
                            sender_id,
                            session_epoch,
                            udp_port: engine.media_port,
                        }).await.is_err() {
                            break;
                        }
                        let vol_state = engine.state.lock().ok().map(|s| (s.volume_pct, s.muted));
                        if let Some((volume_pct, muted)) = vol_state {
                            let _ = write_frame(stream, &ControlMsg::OutputVolumeChanged { volume_pct, muted }).await;
                        }
                    }
                    ControlMsg::SetOutputVolume { volume_pct } => {
                        let vol = volume_pct.min(100);
                        if let Ok(mut st) = engine.state.lock() {
                            st.volume_pct = vol;
                            st.pending_remote_vol = Some(vol);
                        }
                        let muted = engine.state.lock().map(|s| s.muted).unwrap_or(false);
                        let _ = engine.vol_tx.send((vol, muted));
                    }
                    ControlMsg::SetOutputMute { muted } => {
                        if let Ok(mut st) = engine.state.lock() {
                            st.muted = muted;
                            st.pending_remote_mute = Some(muted);
                        }
                        if let Ok(mut mg) = engine.mixer_guard.lock() {
                            mg.mixer.set_master_muted(muted);
                        }
                        let vol = engine.state.lock().map(|s| s.volume_pct).unwrap_or(100);
                        let _ = engine.vol_tx.send((vol, muted));
                    }
                    ControlMsg::GetOutputVolume => {
                        let vol_state = engine.state.lock().ok().map(|s| (s.volume_pct, s.muted));
                        if let Some((volume_pct, muted)) = vol_state {
                            let _ = write_frame(stream, &ControlMsg::OutputVolumeChanged { volume_pct, muted }).await;
                        }
                    }
                    ControlMsg::Ping { ts_ms } => {
                        let _ = write_frame(stream, &ControlMsg::Pong { ts_ms }).await;
                    }
                    ControlMsg::Pong { .. } => {}
                    _ => {}
                }
            }
        }
    }

    if let Some((sid, epoch)) = registered_session {
        engine.sessions.write().await.remove(&(sid, epoch));
        if let Ok(mut st) = engine.state.lock() {
            st.senders.remove(&sid);
        }
        if let Ok(mut mg) = engine.mixer_guard.lock() {
            mg.mixer.remove_sender(sid);
        }
    }
    Ok(())
}

fn decode_fixed_32(hex_str: &str) -> Option<[u8; 32]> {
    let bytes = hex::decode(hex_str).ok()?;
    bytes.try_into().ok()
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn detect_local_ipv4() -> Option<Ipv4Addr> {
    let sock = StdUdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("1.1.1.1:80").ok()?;
    match sock.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_loopback() => Some(ip),
        _ => None,
    }
}
