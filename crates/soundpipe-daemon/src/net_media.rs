use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};

use soundpipe_dsp::codec::{AudioDecoder, AudioEncoder};
use soundpipe_dsp::mixer::MultiSenderMixer;
use soundpipe_proto::crypto::{ReplayWindow, SessionCipher};
use soundpipe_proto::ipc::TransportMode;
use soundpipe_proto::net_opt::tune_media_udp_socket;
use soundpipe_proto::packet::{
    decode_header, MediaFlags, MediaHeader, LAN_PCM_FRAME_SAMPLES, PROTOCOL_VERSION,
};
use tokio::net::UdpSocket;
use tokio::sync::{watch, RwLock};
use tokio::task::JoinHandle;

use crate::DaemonError;

pub struct ReceiverMediaSession {
    pub peer_id: String,
    pub sender_id: u32,
    pub session_epoch: u32,
    pub mode: TransportMode,
    pub frame_samples: usize,
    pub cipher: SessionCipher,
    pub replay: ReplayWindow,
    pub decoder: AudioDecoder,
    pub last_seq: Option<u32>,
}

pub type MediaSessionTable = Arc<RwLock<HashMap<(u32, u32), Arc<Mutex<ReceiverMediaSession>>>>>;

#[derive(Debug, Clone)]
pub struct ActiveSessionInfo {
    pub sender_id: u32,
    pub session_epoch: u32,
    pub session_key: [u8; 32],
    pub udp_port: u16,
    pub server_ip: IpAddr,
}

pub struct UdpMediaReceiver {
    local_addr: SocketAddr,
    cancel_tx: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl UdpMediaReceiver {
    pub async fn bind(
        addr: SocketAddr,
        sessions: MediaSessionTable,
        mixer: Arc<Mutex<MultiSenderMixer>>,
    ) -> Result<Self, DaemonError> {
        let socket = UdpSocket::bind(addr).await?;
        tune_media_udp_socket(&socket, addr.is_ipv6());
        let local_addr = socket.local_addr()?;
        let (cancel_tx, mut cancel_rx) = watch::channel(false);

        let task = tokio::spawn(async move {
            let mut rx_buf = [0u8; 2048];
            let mut plaintext = Vec::with_capacity(1200);
            let mut pcm_f32 = Vec::with_capacity(1920);
            let mut fec_f32 = Vec::with_capacity(1920);

            loop {
                let n = tokio::select! {
                    biased;
                    _ = cancel_rx.changed() => {
                        if *cancel_rx.borrow() {
                            break;
                        }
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

                // Look up authenticated session by (sender_id, session_epoch) for seamless NAT/Tailscale roaming
                let session_arc = {
                    let guard = sessions.read().await;
                    guard
                        .get(&(peek_hdr.sender_id, peek_hdr.session_epoch))
                        .cloned()
                };
                let Some(session_arc) = session_arc else {
                    continue;
                };

                let decoded = {
                    let mut sess = session_arc.lock().expect("media session lock poisoned");
                    let Ok(hdr) = sess.cipher.open_media(pkt, &mut plaintext) else {
                        continue;
                    };
                    if !sess.replay.check_and_accept(hdr.seq) {
                        continue;
                    }

                    let frame_samples = sess.frame_samples;
                    let mut recovered_frames: Vec<(u32, Vec<f32>)> = Vec::new();
                    if sess.mode == TransportMode::WanOpus && !hdr.flags.is_silence() {
                        if let Some(prev) = sess.last_seq {
                            let gap = hdr.seq.wrapping_sub(prev);
                            if gap == 3 {
                                if sess.decoder.decode_plc(frame_samples, &mut fec_f32).is_ok() {
                                    recovered_frames.push((prev.wrapping_add(1), fec_f32.clone()));
                                }
                                if hdr.flags.fec_enabled()
                                    && sess
                                        .decoder
                                        .decode_fec(&plaintext, frame_samples, &mut fec_f32)
                                        .is_ok()
                                {
                                    recovered_frames.push((prev.wrapping_add(2), fec_f32.clone()));
                                }
                            } else if gap == 2
                                && hdr.flags.fec_enabled()
                                && sess
                                    .decoder
                                    .decode_fec(&plaintext, frame_samples, &mut fec_f32)
                                    .is_ok()
                            {
                                recovered_frames.push((prev.wrapping_add(1), fec_f32.clone()));
                            }
                        }
                    }

                    if hdr.flags.is_silence() {
                        pcm_f32.clear();
                        pcm_f32.resize(sess.frame_samples * 2, 0.0);
                    } else if sess.decoder.decode(&plaintext, &mut pcm_f32).is_err() {
                        continue;
                    }
                    sess.last_seq = Some(hdr.seq);
                    (hdr.sender_id, hdr.seq, recovered_frames, pcm_f32.clone())
                };

                let (sender_id, seq, recovered_frames, samples) = decoded;
                let mut mix = mixer.lock().expect("mixer lock poisoned");
                for (lost_seq, recovered) in recovered_frames {
                    mix.push_audio(sender_id, lost_seq, &recovered);
                }
                mix.push_audio(sender_id, seq, &samples);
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

impl Drop for UdpMediaReceiver {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub struct UdpMediaSender {
    socket: UdpSocket,
    target_addr: SocketAddr,
    session: ActiveSessionInfo,
    mode: TransportMode,
    cipher: SessionCipher,
    encoder: AudioEncoder,
    seq: u32,
    seq_exhausted: bool,
    timestamp_samples: u64,
    encoded_buf: Vec<u8>,
    packet_buf: Vec<u8>,
}

impl UdpMediaSender {
    pub async fn new(
        target_addr: SocketAddr,
        session: ActiveSessionInfo,
        mode: TransportMode,
        bitrate_kbps: u32,
    ) -> Result<Self, DaemonError> {
        let bind_addr = if target_addr.is_ipv6() {
            "[::]:0"
        } else {
            "0.0.0.0:0"
        };
        let socket = UdpSocket::bind(bind_addr).await?;
        tune_media_udp_socket(&socket, target_addr.is_ipv6());
        let cipher = SessionCipher::new(session.session_key);
        let encoder = AudioEncoder::new(mode, bitrate_kbps)?;

        Ok(Self {
            socket,
            target_addr,
            session,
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

    pub fn set_seq_for_test(&mut self, seq: u32) {
        self.seq = seq;
        self.seq_exhausted = false;
    }

    pub async fn send_pcm_frame(&mut self, pcm_f32: &[f32]) -> Result<(), DaemonError> {
        if self.seq_exhausted {
            return Err(DaemonError::Auth(
                "session sequence counter exhausted; rekey required".into(),
            ));
        }
        let frames = pcm_f32.len() / 2;
        if frames == 0 {
            return Ok(());
        }
        self.encoder.encode(pcm_f32, &mut self.encoded_buf)?;

        let flags = match self.mode {
            TransportMode::LanPcm => MediaFlags(0),
            TransportMode::WanOpus => MediaFlags(MediaFlags::CODEC_OPUS | MediaFlags::FEC_ENABLED),
        };
        let hdr = MediaHeader {
            version: PROTOCOL_VERSION,
            flags,
            sender_id: self.session.sender_id,
            session_epoch: self.session.session_epoch,
            seq: self.seq,
            timestamp_samples: self.timestamp_samples,
        };
        self.cipher
            .seal_media(&hdr, &self.encoded_buf, &mut self.packet_buf)?;
        self.socket
            .send_to(&self.packet_buf, self.target_addr)
            .await?;

        if let Some(next_seq) = self.seq.checked_add(1) {
            self.seq = next_seq;
        } else {
            self.seq_exhausted = true;
        }
        self.timestamp_samples = self.timestamp_samples.wrapping_add(frames as u64);
        Ok(())
    }

    pub async fn send_silence_keepalive(&mut self) -> Result<(), DaemonError> {
        if self.seq_exhausted {
            return Err(DaemonError::Auth(
                "session sequence counter exhausted; rekey required".into(),
            ));
        }
        let flags = match self.mode {
            TransportMode::LanPcm => MediaFlags(MediaFlags::SILENCE_DTX),
            TransportMode::WanOpus => MediaFlags(MediaFlags::CODEC_OPUS | MediaFlags::SILENCE_DTX),
        };
        let hdr = MediaHeader {
            version: PROTOCOL_VERSION,
            flags,
            sender_id: self.session.sender_id,
            session_epoch: self.session.session_epoch,
            seq: self.seq,
            timestamp_samples: self.timestamp_samples,
        };
        self.cipher.seal_media(&hdr, &[], &mut self.packet_buf)?;
        self.socket
            .send_to(&self.packet_buf, self.target_addr)
            .await?;

        if let Some(next_seq) = self.seq.checked_add(1) {
            self.seq = next_seq;
        } else {
            self.seq_exhausted = true;
        }
        self.timestamp_samples = self
            .timestamp_samples
            .wrapping_add(LAN_PCM_FRAME_SAMPLES as u64);
        Ok(())
    }

    pub async fn rebind_ephemeral(&mut self) -> Result<(), DaemonError> {
        let bind_addr = if self.target_addr.is_ipv6() {
            "[::]:0"
        } else {
            "0.0.0.0:0"
        };
        self.socket = UdpSocket::bind(bind_addr).await?;
        tune_media_udp_socket(&self.socket, self.target_addr.is_ipv6());
        Ok(())
    }
}
