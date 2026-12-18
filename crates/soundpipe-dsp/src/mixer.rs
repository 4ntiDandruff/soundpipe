use std::collections::BTreeMap;

use crate::jitter::{JitterBuffer, JitterStats};
use crate::limiter::BrickwallLimiter;
use crate::meter::{LevelMeter, LevelSnapshot};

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
}

impl MultiSenderMixer {
    pub fn new(sample_rate: u32) -> Self {
        Self {
            sample_rate,
            senders: BTreeMap::new(),
            limiter: BrickwallLimiter::new(sample_rate, -0.5, 5.0, 50.0),
            out_meter: LevelMeter::new(),
            latest: MixTelemetry::default(),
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

    pub fn push_audio(&mut self, sender_id: u32, seq: u32, pcm: &[f32]) {
        if let Some(slot) = self.senders.get_mut(&sender_id) {
            slot.jitter.push(seq, pcm);
        }
    }

    pub fn mix_block(&mut self, out: &mut [f32]) -> MixTelemetry {
        out.fill(0.0);
        let mut sender_snaps = Vec::with_capacity(self.senders.len());

        for (&sender_id, slot) in &mut self.senders {
            slot.scratch.resize(out.len(), 0.0);
            let jstats = slot.jitter.pop_resampled(&mut slot.scratch);
            let target_gain = if slot.muted {
                0.0
            } else {
                let v = slot.trim_vol.clamp(0.0, 1.0);
                v * v * v
            };
            // Smooth 5ms linear gain slew eliminates digital step clicks ("jeduk") on start/mute/trim
            let max_step = 1.0 / ((self.sample_rate as f32 * 0.005).max(1.0));

            if target_gain > 0.0 || slot.current_gain > 1e-6 {
                for (dst_frame, src_frame) in out
                    .as_chunks_mut::<2>()
                    .0
                    .iter_mut()
                    .zip(slot.scratch.as_chunks_mut::<2>().0.iter_mut())
                {
                    let delta = target_gain - slot.current_gain;
                    if delta.abs() <= max_step {
                        slot.current_gain = target_gain;
                    } else {
                        slot.current_gain += delta.signum() * max_step;
                    }
                    let g = slot.current_gain;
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
            slot.last_jitter = jstats;
            sender_snaps.push(SenderMixSnapshot {
                sender_id,
                trim_vol: slot.trim_vol,
                muted: slot.muted,
                levels: lv,
                jitter: jstats,
            });
        }

        let gr_db = self.limiter.process_interleaved(out);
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
