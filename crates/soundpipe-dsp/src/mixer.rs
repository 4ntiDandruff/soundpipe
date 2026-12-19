use std::collections::BTreeMap;

use crate::jitter::{JitterBuffer, JitterStats};
use crate::limiter::BrickwallLimiter;
use crate::meter::{LevelMeter, LevelSnapshot};

// Auto-ducking constants for Mic/Intercom mode:
// -42 dBFS voice activity gate (linear RMS ~0.007943), -12 dB attenuation (linear 0.2512)
const MIC_GATE_MEAN_SQ: f32 = 0.007_943 * 0.007_943;
const DUCK_TARGET_GAIN: f32 = 0.2512;
const DUCK_ATTACK_SECS: f32 = 0.020;
const DUCK_HOLD_SECS: f32 = 0.700;
const DUCK_RELEASE_SECS: f32 = 0.300;

#[derive(Debug, Clone, Default)]
pub struct SenderMixSnapshot {
    pub sender_id: u32,
    pub trim_vol: f32,
    pub muted: bool,
    pub levels: LevelSnapshot,
    pub jitter: JitterStats,
}

#[derive(Debug, Clone, Default)]
pub struct MixTelemetry {
    pub output_levels: LevelSnapshot,
    pub limiter_gr_db: f32,
    pub total_clipped: u64,
    pub senders: Vec<SenderMixSnapshot>,
}

struct SenderSlot {
    jitter: JitterBuffer,
    meter: LevelMeter,
    trim_vol: f32,
    current_gain: f32,
    muted: bool,
    is_mic: bool,
    scratch: Vec<f32>,
    last_levels: LevelSnapshot,
    last_jitter: JitterStats,
}

pub struct MultiSenderMixer {
    sample_rate: u32,
    senders: BTreeMap<u32, SenderSlot>,
    limiter: BrickwallLimiter,
    out_meter: LevelMeter,
    latest: MixTelemetry,
    master_muted: bool,
    master_gain: f32,
    ducking_enabled: bool,
    duck_gain: f32,
    duck_hold_remaining: u32,
    duck_env: Vec<f32>,
}

impl MultiSenderMixer {
    pub fn new(sample_rate: u32) -> Self {
        Self {
            sample_rate,
            senders: BTreeMap::new(),
            limiter: BrickwallLimiter::new(sample_rate, -0.5, 5.0, 50.0),
            out_meter: LevelMeter::new(),
            latest: MixTelemetry::default(),
            master_muted: false,
            master_gain: 1.0,
            ducking_enabled: true,
            duck_gain: 1.0,
            duck_hold_remaining: 0,
            duck_env: Vec::with_capacity(960),
        }
    }

    pub fn upsert_sender(&mut self, sender_id: u32, target_ms: u32) {
        let max_ms = target_ms.saturating_mul(4).max(120);
        self.senders.entry(sender_id).or_insert_with(|| SenderSlot {
            jitter: JitterBuffer::new(self.sample_rate, target_ms, max_ms),
            meter: LevelMeter::new(),
            trim_vol: 1.0,
            current_gain: 0.0,
            muted: false,
            is_mic: false,
            scratch: Vec::with_capacity(1920),
            last_levels: LevelSnapshot::default(),
            last_jitter: JitterStats::default(),
        });
    }

    pub fn remove_sender(&mut self, sender_id: u32) {
        self.senders.remove(&sender_id);
        self.latest.senders.retain(|s| s.sender_id != sender_id);
    }

    pub fn set_trim(&mut self, sender_id: u32, cubic_vol: f32) {
        if let Some(slot) = self.senders.get_mut(&sender_id) {
            slot.trim_vol = cubic_vol.clamp(0.0, 1.0);
        }
    }

    pub fn set_mute(&mut self, sender_id: u32, muted: bool) {
        if let Some(slot) = self.senders.get_mut(&sender_id) {
            slot.muted = muted;
        }
    }

    pub fn set_sender_is_mic(&mut self, sender_id: u32, is_mic: bool) {
        if let Some(slot) = self.senders.get_mut(&sender_id) {
            slot.is_mic = is_mic;
        }
    }

    pub fn set_master_muted(&mut self, muted: bool) {
        self.master_muted = muted;
    }

    pub fn is_master_muted(&self) -> bool {
        self.master_muted
    }

    pub fn set_ducking_enabled(&mut self, enabled: bool) {
        self.ducking_enabled = enabled;
        if !enabled {
            self.duck_hold_remaining = 0;
        }
    }

    pub fn push_audio(&mut self, sender_id: u32, seq: u32, pcm: &[f32]) {
        if let Some(slot) = self.senders.get_mut(&sender_id) {
            slot.jitter.push(seq, pcm);
        }
    }

    pub fn mix_block(&mut self, out: &mut [f32]) -> MixTelemetry {
        out.fill(0.0);
        let frames = out.len() / 2;
        let mut sender_snaps = Vec::with_capacity(self.senders.len());

        // Pass 1: pop each sender block and detect voice activity on active mic senders
        let mut mic_active = false;
        for slot in self.senders.values_mut() {
            slot.scratch.resize(out.len(), 0.0);
            slot.last_jitter = slot.jitter.pop_resampled(&mut slot.scratch);
            if self.ducking_enabled && slot.is_mic && !slot.muted && !slot.scratch.is_empty() {
                let v = slot.trim_vol.clamp(0.0, 1.0);
                let g = v * v * v;
                let g2 = g * g;
                let sum_sq: f32 = slot.scratch.iter().map(|&s| s * s).sum();
                let mean_sq = (sum_sq / slot.scratch.len() as f32) * g2;
                if mean_sq > MIC_GATE_MEAN_SQ {
                    mic_active = true;
                }
            }
        }

        // Compute shared per-frame ducking envelope (20 ms attack, 700 ms hold, 300 ms release)
        let hold_frames = (self.sample_rate as f32 * DUCK_HOLD_SECS) as u32;
        if self.ducking_enabled && mic_active {
            self.duck_hold_remaining = hold_frames;
        }
        let attack_step = (1.0 - DUCK_TARGET_GAIN) / ((self.sample_rate as f32 * DUCK_ATTACK_SECS).max(1.0));
        let release_step = (1.0 - DUCK_TARGET_GAIN) / ((self.sample_rate as f32 * DUCK_RELEASE_SECS).max(1.0));

        self.duck_env.resize(frames, 1.0);
        for env in &mut self.duck_env {
            let target = if self.ducking_enabled && self.duck_hold_remaining > 0 {
                if !mic_active {
                    self.duck_hold_remaining = self.duck_hold_remaining.saturating_sub(1);
                }
                DUCK_TARGET_GAIN
            } else {
                1.0
            };
            let delta = target - self.duck_gain;
            let step = if delta < 0.0 { attack_step } else { release_step };
            if delta.abs() <= step {
                self.duck_gain = target;
            } else {
                self.duck_gain += delta.signum() * step;
            }
            *env = self.duck_gain;
        }

        // Smooth 5ms linear gain slew eliminates digital step clicks ("jeduk") on start/mute/trim
        let max_step = 1.0 / ((self.sample_rate as f32 * 0.005).max(1.0));

        // Pass 2: mix senders with per-sender slew and shared ducking envelope for non-mic senders
        for (&sender_id, slot) in &mut self.senders {
            let target_gain = if slot.muted {
                0.0
            } else {
                let v = slot.trim_vol.clamp(0.0, 1.0);
                v * v * v
            };

            if target_gain > 0.0 || slot.current_gain > 1e-6 {
                for (frame_idx, (dst_frame, src_frame)) in out
                    .as_chunks_mut::<2>()
                    .0
                    .iter_mut()
                    .zip(slot.scratch.as_chunks_mut::<2>().0.iter_mut())
                    .enumerate()
                {
                    let delta = target_gain - slot.current_gain;
                    if delta.abs() <= max_step {
                        slot.current_gain = target_gain;
                    } else {
                        slot.current_gain += delta.signum() * max_step;
                    }
                    let duck = if slot.is_mic { 1.0 } else { self.duck_env[frame_idx] };
                    let g = slot.current_gain * duck;
                    src_frame[0] *= g;
                    src_frame[1] *= g;
                    dst_frame[0] += src_frame[0];
                    dst_frame[1] += src_frame[1];
                }
            } else {
                slot.current_gain = 0.0;
                slot.scratch.fill(0.0);
            }

            let lv = slot.meter.process_interleaved(&slot.scratch);
            slot.last_levels = lv;
            sender_snaps.push(SenderMixSnapshot {
                sender_id,
                trim_vol: slot.trim_vol,
                muted: slot.muted,
                levels: lv,
                jitter: slot.last_jitter,
            });
        }

        let gr_db = self.limiter.process_interleaved(out);

        // Master panic mute 5 ms slew applied post-limiter so mute/unmute has zero click or lookahead burst
        let master_target = if self.master_muted { 0.0 } else { 1.0 };
        if master_target == 0.0 && self.master_gain <= 1e-6 {
            self.master_gain = 0.0;
            out.fill(0.0);
        } else if (master_target - self.master_gain).abs() > 1e-6 || master_target < 1.0 {
            for frame in out.as_chunks_mut::<2>().0 {
                let delta = master_target - self.master_gain;
                if delta.abs() <= max_step {
                    self.master_gain = master_target;
                } else {
                    self.master_gain += delta.signum() * max_step;
                }
                frame[0] *= self.master_gain;
                frame[1] *= self.master_gain;
            }
        }

        let output_levels = self.out_meter.process_interleaved(out);

        let tel = MixTelemetry {
            output_levels,
            limiter_gr_db: gr_db,
            total_clipped: self.out_meter.total_clipped,
            senders: sender_snaps,
        };
        self.latest = tel.clone();
        tel
    }

    pub fn latest_telemetry(&self) -> MixTelemetry {
        self.latest.clone()
    }

    pub fn sender_count(&self) -> usize {
        self.senders.len()
    }
}
