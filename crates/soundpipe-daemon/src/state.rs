use std::collections::HashMap;
use std::net::{IpAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use soundpipe_dsp::mixer::MultiSenderMixer;
use soundpipe_proto::config::{
    load_config, load_peers, save_config_atomic, save_peers_atomic, AppConfig, PeerRecord,
};
use soundpipe_proto::ipc::{
    DaemonRole, DaemonStateSnapshot, DiscoveredServer, GainGuardAlert, PairingStatus, PublicPeer,
    SenderTelemetry, TelemetryTick, TransportMode,
};
use soundpipe_proto::packet::SAMPLE_RATE;
use soundpipe_proto::pairing::{generate_pin_6, PinRateLimiter};
use soundpipe_proto::qr::{encode_pairing_uri, render_qr_svg};
use tokio::sync::{watch, RwLock};

use crate::net_media::MediaSessionTable;
use crate::DaemonError;

#[derive(Debug, Clone)]
pub struct ActiveSenderMeta {
    pub sender_id: u32,
    pub session_epoch: u32,
    pub peer_id: String,
    pub name: String,
    pub mode: TransportMode,
    pub cancel_tx: watch::Sender<bool>,
}

#[derive(Debug, Clone)]
pub struct ActivePairing {
    pub pin: String,
    pub expires_at: Instant,
    pub pair_uri: String,
    pub qr_svg: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RevokedPeerUndo {
    pub peer: PeerRecord,
    pub expires_at: Instant,
}

pub struct DaemonStateInner {
    pub config_dir: PathBuf,
    pub config: AppConfig,
    pub peers: Vec<PeerRecord>,
    pub undo_revoked: HashMap<String, RevokedPeerUndo>,
    pub discovered: Vec<DiscoveredServer>,
    pub pairing: Option<ActivePairing>,
    pub rate_limiter: PinRateLimiter,
    pub next_sender_id: u32,
    pub next_session_epoch: u32,
    pub active_senders: HashMap<u32, ActiveSenderMeta>,
    pub connected_peer_id: Option<String>,
    pub receiver_running: bool,
    pub active_alerts: Vec<GainGuardAlert>,
    pub active_bt_codec: Option<String>,
    pub output_volume_pct: u8,
    pub output_muted: bool,
    pub sender_telemetry: TelemetryTick,
}

#[derive(Clone)]
pub struct DaemonState {
    pub inner: Arc<RwLock<DaemonStateInner>>,
    pub sessions: MediaSessionTable,
    pub mixer: Arc<Mutex<MultiSenderMixer>>,
    pub output_volume_tx: watch::Sender<u8>,
    pub output_mute_tx: watch::Sender<bool>,
}

impl DaemonState {
    pub fn new(config_dir: PathBuf) -> Result<Self, DaemonError> {
        let cfg_path = config_dir.join("config.toml");
        let peers_path = config_dir.join("peers.json");
        let config = load_config(&cfg_path)?;
        let peers = load_peers(&peers_path)?;

        let ducking_enabled = config.auto_ducking_enabled;
        let inner = DaemonStateInner {
            config_dir,
            config,
            peers,
            undo_revoked: HashMap::new(),
            discovered: Vec::new(),
            pairing: None,
            rate_limiter: PinRateLimiter::new(),
            next_sender_id: 1,
            next_session_epoch: 1,
            active_senders: HashMap::new(),
            connected_peer_id: None,
            receiver_running: false,
            active_alerts: Vec::new(),
            active_bt_codec: None,
            output_volume_pct: 100,
            output_muted: false,
            sender_telemetry: TelemetryTick::default(),
        };

        let (output_volume_tx, _) = watch::channel(100u8);
        let (output_mute_tx, _) = watch::channel(false);
        let mut mixer = MultiSenderMixer::new(SAMPLE_RATE);
        mixer.set_ducking_enabled(ducking_enabled);
        Ok(Self {
            inner: Arc::new(RwLock::new(inner)),
            sessions: Arc::new(RwLock::new(HashMap::new())),
            mixer: Arc::new(Mutex::new(mixer)),
            output_volume_tx,
            output_mute_tx,
        })
    }

    pub async fn publish_output_volume(&self, volume_pct: u8) {
        let clamped = volume_pct.min(100);
        let changed = {
            let mut guard = self.inner.write().await;
            let prev = guard.output_volume_pct;
            guard.output_volume_pct = clamped;
            prev != clamped
        };
        if changed {
            let _ = self.output_volume_tx.send(clamped);
        }
    }

    pub async fn current_output_volume(&self) -> u8 {
        self.inner.read().await.output_volume_pct
    }

    pub async fn publish_output_mute(&self, muted: bool) {
        let changed = {
            let mut guard = self.inner.write().await;
            let prev = guard.output_muted;
            guard.output_muted = muted;
            prev != muted
        };
        if changed {
            let _ = self.output_mute_tx.send(muted);
        }
    }

    pub async fn current_output_mute(&self) -> bool {
        self.inner.read().await.output_muted
    }

    pub async fn save_config(&self) -> Result<(), DaemonError> {
        let (path, cfg) = {
            let guard = self.inner.read().await;
            (guard.config_dir.join("config.toml"), guard.config.clone())
        };
        save_config_atomic(&path, &cfg)?;
        Ok(())
    }

    pub async fn save_peers(&self) -> Result<(), DaemonError> {
        let (path, peers) = {
            let guard = self.inner.read().await;
            (guard.config_dir.join("peers.json"), guard.peers.clone())
        };
        save_peers_atomic(&path, &peers)?;
        Ok(())
    }

    pub async fn start_pairing(&self, ttl: Duration) -> PairingStatus {
        let pin = generate_pin_6();
        let expires_at = Instant::now() + ttl;
        let control_port = self.inner.read().await.config.control_port;
        let addr = format!("{}:{control_port}", detect_best_lan_ipv4());
        let pair_uri = encode_pairing_uri(&addr, &pin);
        let qr_svg = render_qr_svg(&pair_uri).ok();
        {
            let mut guard = self.inner.write().await;
            guard.pairing = Some(ActivePairing {
                pin: pin.clone(),
                expires_at,
                pair_uri: pair_uri.clone(),
                qr_svg: qr_svg.clone(),
            });
        }
        PairingStatus {
            active: true,
            pin: Some(pin),
            expires_in_secs: ttl.as_secs(),
            qr_svg,
            pair_uri: Some(pair_uri),
        }
    }

    pub async fn stop_pairing(&self) {
        let mut guard = self.inner.write().await;
        guard.pairing = None;
    }

    pub async fn upsert_peer(&self, peer: PeerRecord) -> Result<(), DaemonError> {
        {
            let mut guard = self.inner.write().await;
            if let Some(existing) = guard.peers.iter_mut().find(|p| p.peer_id == peer.peer_id) {
                *existing = peer;
            } else {
                guard.peers.push(peer);
            }
        }
        self.save_peers().await
    }

    pub async fn revoke_peer(&self, peer_id: &str) -> Result<PeerRecord, DaemonError> {
        let (removed, active_ids, cancel_handles) = {
            let mut guard = self.inner.write().await;
            let pos = guard
                .peers
                .iter()
                .position(|p| p.peer_id == peer_id)
                .ok_or_else(|| DaemonError::PeerNotFound(peer_id.to_string()))?;
            let removed = guard.peers.remove(pos);

            // Keep short-lived in-memory undo backup (10s) so UI Undo works without exposing PSK
            let now = Instant::now();
            guard.undo_revoked.retain(|_, v| v.expires_at > now);
            guard.undo_revoked.insert(
                removed.peer_id.clone(),
                RevokedPeerUndo {
                    peer: removed.clone(),
                    expires_at: now + Duration::from_secs(10),
                },
            );

            let matching: Vec<(u32, u32, watch::Sender<bool>)> = guard
                .active_senders
                .values()
                .filter(|m| m.peer_id == peer_id)
                .map(|m| (m.sender_id, m.session_epoch, m.cancel_tx.clone()))
                .collect();

            for &(sid, _, _) in &matching {
                guard.active_senders.remove(&sid);
            }
            let ids: Vec<(u32, u32)> = matching.iter().map(|&(s, e, _)| (s, e)).collect();
            let cancels: Vec<watch::Sender<bool>> =
                matching.into_iter().map(|(_, _, tx)| tx).collect();
            (removed, ids, cancels)
        };

        // Drop active UDP sessions & mixer slots immediately before persisting
        {
            let mut sess = self.sessions.write().await;
            for key in &active_ids {
                sess.remove(key);
            }
        }
        {
            let mut mixer = self.mixer.lock().expect("mixer lock poisoned");
            for &(sid, _) in &active_ids {
                mixer.remove_sender(sid);
            }
        }
        for tx in cancel_handles {
            let _ = tx.send(true);
        }

        self.save_peers().await?;
        Ok(removed)
    }

    pub async fn undo_revoke_peer(&self, peer_id: &str) -> Result<PeerRecord, DaemonError> {
        let restored = {
            let mut guard = self.inner.write().await;
            let now = Instant::now();
            guard.undo_revoked.retain(|_, v| v.expires_at > now);
            let entry = guard
                .undo_revoked
                .remove(peer_id)
                .ok_or_else(|| DaemonError::PeerNotFound(peer_id.to_string()))?;
            guard.peers.push(entry.peer.clone());
            entry.peer
        };
        self.save_peers().await?;
        Ok(restored)
    }

    pub async fn build_telemetry(&self) -> TelemetryTick {
        let guard = self.inner.read().await;
        let effective_role = if guard.receiver_running {
            DaemonRole::Receiver
        } else if guard.connected_peer_id.is_some() {
            DaemonRole::Sender
        } else {
            guard.config.role
        };
        if effective_role == DaemonRole::Sender {
            let mut t = guard.sender_telemetry.clone();
            t.role = DaemonRole::Sender;
            t.receiver_running = guard.receiver_running;
            t.output_volume_pct = guard.output_volume_pct;
            t.output_muted = guard.output_muted;
            t.alerts = guard.active_alerts.clone();
            return t;
        }

        let mix = self
            .mixer
            .lock()
            .expect("mixer lock poisoned")
            .latest_telemetry();
        let mut senders = Vec::with_capacity(mix.senders.len());
        let mut max_jitter = 0.0f32;
        let mut max_fill = 0.0f32;
        let mut total_rx = 0u64;
        let mut total_lost = 0u64;

        for s in &mix.senders {
            if s.sender_id == u32::MAX {
                continue;
            }
            let meta = guard.active_senders.get(&s.sender_id);
            let (peer_id, name, mode) = match meta {
                Some(m) => (m.peer_id.clone(), m.name.clone(), m.mode),
                None => (
                    format!("sender-{}", s.sender_id),
                    format!("Sender #{}", s.sender_id),
                    guard.config.default_mode,
                ),
            };
            max_jitter = max_jitter.max(s.jitter.jitter_ms);
            max_fill = max_fill.max(s.jitter.fill_ms);
            total_rx = total_rx.saturating_add(s.jitter.received_packets);
            total_lost = total_lost.saturating_add(s.jitter.lost_packets);

            let total_s = s.jitter.received_packets + s.jitter.lost_packets;
            let loss_pct = if total_s == 0 {
                0.0
            } else {
                (s.jitter.lost_packets as f32 * 100.0) / total_s as f32
            };

            senders.push(SenderTelemetry {
                sender_id: s.sender_id,
                peer_id,
                name,
                mode,
                trim_pct: (s.trim_vol * 100.0).round() as u8,
                muted: s.muted,
                rms_l_db: s.levels.rms_l_db,
                rms_r_db: s.levels.rms_r_db,
                peak_l_db: s.levels.peak_l_db,
                peak_r_db: s.levels.peak_r_db,
                jitter_ms: s.jitter.jitter_ms,
                fill_ms: s.jitter.fill_ms,
                drift_ppm: s.jitter.drift_ppm,
                packet_loss_pct: loss_pct,
            });
        }

        let overall_total = total_rx + total_lost;
        let overall_loss_pct = if overall_total == 0 {
            0.0
        } else {
            (total_lost as f32 * 100.0) / overall_total as f32
        };

        TelemetryTick {
            role: DaemonRole::Receiver,
            connected: !senders.is_empty(),
            receiver_running: guard.receiver_running,
            active_peer_name: None,
            mode: guard.config.default_mode,
            mixer_rms_l_db: mix.output_levels.rms_l_db,
            mixer_rms_r_db: mix.output_levels.rms_r_db,
            mixer_peak_l_db: mix.output_levels.peak_l_db,
            mixer_peak_r_db: mix.output_levels.peak_r_db,
            limiter_gr_db: mix.limiter_gr_db,
            clipped_samples: mix.total_clipped,
            latency_ms: max_fill,
            jitter_ms: max_jitter,
            packet_loss_pct: overall_loss_pct,
            active_bt_codec: guard.active_bt_codec.clone(),
            output_volume_pct: guard.output_volume_pct,
            output_muted: guard.output_muted,
            senders,
            alerts: guard.active_alerts.clone(),
        }
    }

    pub async fn snapshot(&self) -> DaemonStateSnapshot {
        let telemetry = self.build_telemetry().await;
        let guard = self.inner.read().await;
        let now = Instant::now();
        let pairing = match &guard.pairing {
            Some(p) if p.expires_at > now => PairingStatus {
                active: true,
                pin: Some(p.pin.clone()),
                expires_in_secs: p.expires_at.saturating_duration_since(now).as_secs(),
                qr_svg: p.qr_svg.clone(),
                pair_uri: Some(p.pair_uri.clone()),
            },
            _ => PairingStatus::default(),
        };

        DaemonStateSnapshot {
            role: if guard.receiver_running {
                DaemonRole::Receiver
            } else if guard.connected_peer_id.is_some() {
                DaemonRole::Sender
            } else {
                guard.config.role
            },
            config: guard.config.clone(),
            peers: guard.peers.iter().map(PublicPeer::from).collect(),
            discovered: guard.discovered.clone(),
            pairing,
            connected_peer_id: guard.connected_peer_id.clone(),
            receiver_running: guard.receiver_running,
            telemetry,
        }
    }
}

fn detect_best_lan_ipv4() -> String {
    for probe in ["1.1.1.1:80", "192.168.1.1:80"] {
        if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
            if sock.connect(probe).is_ok() {
                if let Ok(local) = sock.local_addr() {
                    if let IpAddr::V4(v4) = local.ip() {
                        if !v4.is_loopback() && !v4.is_unspecified() {
                            return v4.to_string();
                        }
                    }
                }
            }
        }
    }
    "127.0.0.1".to_string()
}
