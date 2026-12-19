use std::collections::VecDeque;
use std::sync::atomic::{AtomicI16, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;
use soundpipe_dsp::meter::LevelMeter;
use soundpipe_dsp::test_tone::generate_test_tone_blocks;
use soundpipe_proto::config::PeerRecord;
use soundpipe_proto::ipc::TransportMode;
use soundpipe_proto::packet::SAMPLE_RATE;
use tokio::runtime::{Builder, Runtime};
use tokio::sync::{mpsc, watch, Notify};

pub use crate::accumulator::FrameAccumulator;
pub use crate::pairing_client::{
    frame_samples_for_mode, pair_with_receiver_sync, parse_host_port, parse_transport_mode,
};
use crate::session_client::{
    open_control_session, send_standalone_volume_cmd, UdpPusher, VolumeSync,
};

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
    pub server_volume_pct: Option<u8>,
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
            server_volume_pct: None,
            last_error: None,
        }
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
    target_gain_bits: Arc<AtomicU32>,
    remote_vol_tx: watch::Sender<Option<u8>>,
    server_vol: Arc<AtomicI16>,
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
        let target_gain_bits = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let (remote_vol_tx, remote_vol_rx) = watch::channel::<Option<u8>>(None);
        let server_vol = Arc::new(AtomicI16::new(-1));

        let overlay_bg = Arc::clone(&test_overlay);
        let notify_bg = Arc::clone(&test_notify);
        let telem_bg = Arc::clone(&telemetry);
        let gain_bg = Arc::clone(&target_gain_bits);
        let server_vol_bg = Arc::clone(&server_vol);

        runtime.spawn(async move {
            let mut backoff = Duration::from_secs(1);
            let mut meter = LevelMeter::new();
            let mut current_gain = 1.0f32;
            let max_gain_step = 1.0f32 / ((SAMPLE_RATE as f32 * 0.005).max(1.0));
            let mut total_sent = 0u64;
            let frame_dur = Duration::from_millis(if frame_samples <= 240 { 5 } else { 10 });

            while !*cancel_rx.borrow() {
                let mut sess = match open_control_session(
                    addr,
                    &peer,
                    mode,
                    jitter_ms,
                    bitrate_kbps,
                    cancel_rx.clone(),
                    VolumeSync {
                        out_vol_rx: remote_vol_rx.clone(),
                        server_vol_out: Arc::clone(&server_vol_bg),
                    },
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
                let idle_cutoff = Duration::from_millis(60);
                let mut last_live_frame = Instant::now()
                    .checked_sub(Duration::from_secs(1))
                    .unwrap_or_else(Instant::now);

                loop {
                    let has_test = overlay_bg.lock().map(|q| !q.is_empty()).unwrap_or(false);
                    let live_paused = last_live_frame.elapsed() >= idle_cutoff;
                    let out_chunk: Option<Vec<f32>> = if has_test && live_paused {
                        tokio::select! {
                            biased;
                            _ = cancel_rx.changed() => {
                                if *cancel_rx.borrow() {
                                    sess.shutdown();
                                    return;
                                }
                                None
                            }
                            _ = sess.wait_closed() => {
                                if let Ok(mut t) = telem_bg.lock() {
                                    t.connected = false;
                                    t.last_error = Some("Connection lost; reconnecting".to_string());
                                }
                                break;
                            }
                            chunk_opt = frame_rx.recv() => {
                                let Some(mut chunk) = chunk_opt else {
                                    sess.shutdown();
                                    return;
                                };
                                last_live_frame = Instant::now();
                                apply_slewed_gain(&mut chunk, &gain_bg, &mut current_gain, max_gain_step);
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
                    } else if has_test {
                        let stall_deadline = tokio::time::Instant::from_std(last_live_frame + idle_cutoff);
                        tokio::select! {
                            biased;
                            _ = cancel_rx.changed() => {
                                if *cancel_rx.borrow() {
                                    sess.shutdown();
                                    return;
                                }
                                None
                            }
                            _ = sess.wait_closed() => {
                                if let Ok(mut t) = telem_bg.lock() {
                                    t.connected = false;
                                    t.last_error = Some("Connection lost; reconnecting".to_string());
                                }
                                break;
                            }
                            chunk_opt = frame_rx.recv() => {
                                let Some(mut chunk) = chunk_opt else {
                                    sess.shutdown();
                                    return;
                                };
                                last_live_frame = Instant::now();
                                apply_slewed_gain(&mut chunk, &gain_bg, &mut current_gain, max_gain_step);
                                if let Ok(mut q) = overlay_bg.lock() {
                                    if let Some(tone) = q.pop_front() {
                                        for (dst, &src) in chunk.iter_mut().zip(tone.iter()) {
                                            *dst = (*dst + src).clamp(-1.0, 1.0);
                                        }
                                    }
                                }
                                Some(chunk)
                            }
                            _ = tokio::time::sleep_until(stall_deadline) => {
                                idle_pace.reset();
                                None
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
                            _ = sess.wait_closed() => {
                                if let Ok(mut t) = telem_bg.lock() {
                                    t.connected = false;
                                    t.last_error = Some("Connection lost; reconnecting".to_string());
                                }
                                break;
                            }
                            _ = notify_bg.notified() => {
                                idle_pace.reset();
                                None
                            }
                            chunk_opt = frame_rx.recv() => {
                                let Some(mut chunk) = chunk_opt else {
                                    sess.shutdown();
                                    return;
                                };
                                last_live_frame = Instant::now();
                                apply_slewed_gain(&mut chunk, &gain_bg, &mut current_gain, max_gain_step);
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
            target_gain_bits,
            remote_vol_tx,
            server_vol,
            cancel_tx,
        })
    }

    pub fn set_remote_output_volume(&self, volume_pct: u8) {
        let clamped = volume_pct.min(100);
        self.server_vol.store(i16::from(clamped), Ordering::Relaxed);
        let _ = self.remote_vol_tx.send(Some(clamped));
    }

    pub fn set_gain(&self, linear_gain: f32) {
        let clamped = if linear_gain.is_finite() {
            linear_gain.clamp(0.0, 1.0)
        } else {
            1.0
        };
        self.target_gain_bits
            .store(clamped.to_bits(), Ordering::Relaxed);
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
        let mut t = self.telemetry.lock().map(|g| g.clone()).unwrap_or_default();
        let sv = self.server_vol.load(Ordering::Relaxed);
        t.server_volume_pct = if (0..=100).contains(&sv) {
            Some(sv as u8)
        } else {
            None
        };
        t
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

static STANDALONE_TEST_METER: OnceLock<Mutex<AndroidTelemetry>> = OnceLock::new();

fn standalone_meter_cell() -> &'static Mutex<AndroidTelemetry> {
    STANDALONE_TEST_METER.get_or_init(|| Mutex::new(AndroidTelemetry::default()))
}

pub fn standalone_test_telemetry() -> AndroidTelemetry {
    standalone_meter_cell()
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

struct ResetStandaloneMeter;
impl Drop for ResetStandaloneMeter {
    fn drop(&mut self) {
        if let Ok(mut g) = standalone_meter_cell().lock() {
            *g = AndroidTelemetry::default();
        }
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
        let (_vol_tx, vol_rx) = watch::channel::<Option<u8>>(None);
        let srv_vol = Arc::new(AtomicI16::new(-1));
        let sess = open_control_session(
            addr,
            &peer,
            mode,
            jitter_ms,
            bitrate_kbps,
            cancel_rx,
            VolumeSync {
                out_vol_rx: vol_rx,
                server_vol_out: srv_vol,
            },
        )
        .await?;
        let mut udp = UdpPusher::new(&sess, mode, u32::from(bitrate_kbps)).await?;
        let mut blocks = generate_test_tone_blocks(SAMPLE_RATE, frame_samples);
        let silence = vec![0.0f32; frame_samples * 2];
        for _ in 0..8 {
            blocks.push(silence.clone());
        }
        let _reset_guard = ResetStandaloneMeter;
        let mut meter = LevelMeter::new();
        let frame_dur = Duration::from_millis(if frame_samples <= 240 { 5 } else { 10 });
        let mut pace = tokio::time::interval(frame_dur);
        pace.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        for (idx, block) in blocks.iter().enumerate() {
            pace.tick().await;
            if sess.is_finished() {
                sess.shutdown();
                return Err("Receiver closed connection during test tone".to_string());
            }
            udp.send_frame(block).await?;
            let lv = meter.process_interleaved(block);
            if idx.is_multiple_of(2) {
                if let Ok(mut t) = standalone_meter_cell().lock() {
                    t.rms_l_db = lv.rms_l_db;
                    t.rms_r_db = lv.rms_r_db;
                    t.peak_l_db = lv.peak_l_db;
                    t.peak_r_db = lv.peak_r_db;
                    t.clipped_samples = meter.total_clipped;
                }
            }
        }
        // Small drain window so receiver plays final block before control teardown
        tokio::time::sleep(Duration::from_millis(80)).await;
        sess.shutdown();
        Ok(())
    })
}

fn apply_slewed_gain(
    chunk: &mut [f32],
    target_bits: &AtomicU32,
    current_gain: &mut f32,
    max_step: f32,
) {
    let target = f32::from_bits(target_bits.load(Ordering::Relaxed)).clamp(0.0, 1.0);
    if (target - 1.0).abs() < 1e-6 && (*current_gain - 1.0).abs() < 1e-6 {
        return;
    }
    for frame in chunk.as_chunks_mut::<2>().0 {
        let delta = target - *current_gain;
        if delta.abs() <= max_step {
            *current_gain = target;
        } else {
            *current_gain += delta.signum() * max_step;
        }
        let g = *current_gain;
        frame[0] *= g;
        frame[1] *= g;
    }
}

pub fn set_remote_output_volume_sync(peer: PeerRecord, volume_pct: u8) -> Result<u8, String> {
    let addr = parse_host_port(&format!("{}:{}", peer.last_addr, peer.control_port))?;
    let rt = Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("runtime init failed: {e}"))?;
    rt.block_on(send_standalone_volume_cmd(
        addr,
        &peer,
        Some(volume_pct.min(100)),
    ))
}

pub fn get_remote_output_volume_sync(peer: PeerRecord) -> Result<u8, String> {
    let addr = parse_host_port(&format!("{}:{}", peer.last_addr, peer.control_port))?;
    let rt = Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("runtime init failed: {e}"))?;
    rt.block_on(send_standalone_volume_cmd(addr, &peer, None))
}
