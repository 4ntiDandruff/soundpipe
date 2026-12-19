use std::collections::{BTreeMap, VecDeque};
use std::time::Instant;

const MAX_REORDER_PACKETS: usize = 64;
const MAX_REORDER_WAIT_PACKETS: usize = 6;
const MAX_DRIFT_RATIO: f64 = 1500e-6;

#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct JitterStats {
    pub fill_ms: f32,
    pub jitter_ms: f32,
    pub drift_ppm: f32,
    pub underruns: u64,
    pub lost_packets: u64,
    pub received_packets: u64,
}

#[derive(Debug)]
pub struct JitterBuffer {
    sample_rate: u32,
    target_frames: usize,
    max_frames: usize,
    reorder: BTreeMap<u32, Vec<(f32, f32)>>,
    pcm: VecDeque<(f32, f32)>,
    next_seq: Option<u32>,
    last_frame_len: usize,
    last_pushed_sample: (f32, f32),
    last_good_frame: Vec<(f32, f32)>,
    consecutive_losses: u32,
    need_fade_in: bool,
    primed: bool,
    prev_sample: (f32, f32),
    curr_sample: (f32, f32),
    frac_pos: f64,
    ema_fill: f64,
    drift_int: f64,
    drift_ppm: f32,
    last_push_time: Option<Instant>,
    ema_interval_ms: f32,
    ema_jitter_ms: f32,
    empty_frames: usize,
    underruns: u64,
    lost_packets: u64,
    received_packets: u64,
}

impl JitterBuffer {
    pub fn new(sample_rate: u32, target_ms: u32, max_ms: u32) -> Self {
        let sr = sample_rate.max(8_000);
        let target_frames = ((sr as usize * target_ms.max(5) as usize) / 1000).max(240);
        let max_frames =
            ((sr as usize * max_ms.max(target_ms + 20) as usize) / 1000).max(target_frames * 2);

        Self {
            sample_rate: sr,
            target_frames,
            max_frames,
            reorder: BTreeMap::new(),
            pcm: VecDeque::with_capacity(max_frames),
            next_seq: None,
            last_frame_len: 240,
            last_pushed_sample: (0.0, 0.0),
            last_good_frame: Vec::with_capacity(480),
            consecutive_losses: 0,
            need_fade_in: false,
            primed: false,
            prev_sample: (0.0, 0.0),
            curr_sample: (0.0, 0.0),
            frac_pos: 1.0,
            ema_fill: target_frames as f64,
            drift_int: 0.0,
            drift_ppm: 0.0,
            last_push_time: None,
            ema_interval_ms: 5.0,
            ema_jitter_ms: 0.0,
            empty_frames: 0,
            underruns: 0,
            lost_packets: 0,
            received_packets: 0,
        }
    }

    pub fn push(&mut self, seq: u32, pcm_f32: &[f32]) {
        let now = Instant::now();
        if let Some(prev_t) = self.last_push_time {
            let dt_ms = now.saturating_duration_since(prev_t).as_secs_f32() * 1000.0;
            if dt_ms < 500.0 {
                let diff = (dt_ms - self.ema_interval_ms).abs();
                self.ema_jitter_ms = self.ema_jitter_ms * 0.9375 + diff * 0.0625;
                self.ema_interval_ms = self.ema_interval_ms * 0.9 + dt_ms * 0.1;
            }
        }
        self.last_push_time = Some(now);
        self.received_packets = self.received_packets.saturating_add(1);

        let frames: Vec<(f32, f32)> = pcm_f32
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| {
                (
                    if c[0].is_finite() { c[0] } else { 0.0 },
                    if c[1].is_finite() { c[1] } else { 0.0 },
                )
            })
            .collect();
        if frames.is_empty() {
            return;
        }
        self.last_frame_len = frames.len();

        let expected = match self.next_seq {
            Some(s) => s,
            None => {
                self.next_seq = Some(seq);
                seq
            }
        };

        // Ignore packets strictly older than next expected sequence
        if seq.wrapping_sub(expected) > 0x8000_0000 {
            return;
        }

        if self.reorder.len() >= MAX_REORDER_PACKETS && !self.reorder.contains_key(&seq) {
            self.conceal_one_missing();
        }
        self.reorder.insert(seq, frames);
        self.drain_ready();
        self.trim_overflow();
    }

    fn nearest_future_seq(&self, expected: u32) -> Option<(u32, u32)> {
        self.reorder
            .keys()
            .copied()
            .filter_map(|k| {
                let dist = k.wrapping_sub(expected);
                if dist <= 0x8000_0000 {
                    Some((dist, k))
                } else {
                    None
                }
            })
            .min_by_key(|&(dist, _)| dist)
    }

    fn drain_ready(&mut self) {
        loop {
            let Some(mut expected) = self.next_seq else {
                return;
            };
            while let Some(mut frames) = self.reorder.remove(&expected) {
                self.consecutive_losses = 0;
                if self.need_fade_in {
                    // Crossfade from last concealed sample into incoming packet to prevent clicks
                    let fade_len = ((self.sample_rate as usize * 25) / 10_000).min(frames.len());
                    let (prev_l, prev_r) = self.last_pushed_sample;
                    for (i, sample) in frames.iter_mut().take(fade_len).enumerate() {
                        let g = (i + 1) as f32 / (fade_len.max(1) as f32);
                        let inv = 1.0 - g;
                        sample.0 = prev_l * inv + sample.0 * g;
                        sample.1 = prev_r * inv + sample.1 * g;
                    }
                    self.need_fade_in = false;
                }
                if let Some(&last) = frames.last() {
                    self.last_pushed_sample = last;
                }
                self.last_good_frame.clear();
                self.last_good_frame.extend_from_slice(&frames);
                self.pcm.extend(frames);
                expected = expected.wrapping_add(1);
            }
            self.next_seq = Some(expected);

            // Drop any stale keys left behind expected after resync
            self.reorder
                .retain(|&k, _| k.wrapping_sub(expected) <= 0x8000_0000);

            let Some((gap, first_future)) = self.nearest_future_seq(expected) else {
                break;
            };
            if gap > 0 && self.reorder.len() >= MAX_REORDER_WAIT_PACKETS {
                if gap >= 32 {
                    // Burst loss: skip directly to earliest buffered future packet
                    self.lost_packets = self.lost_packets.saturating_add(u64::from(gap - 1));
                    self.next_seq = Some(first_future.wrapping_sub(1));
                }
                self.conceal_one_missing();
                continue;
            }
            break;
        }
    }

    fn conceal_one_missing(&mut self) {
        let Some(expected) = self.next_seq else {
            return;
        };
        self.lost_packets = self.lost_packets.saturating_add(1);
        self.consecutive_losses = self.consecutive_losses.saturating_add(1);
        let len = self.last_frame_len.max(120);

        if self.consecutive_losses <= 2 && !self.last_good_frame.is_empty() {
            // Time-reversed waveform repetition preserves C0 boundary continuity and
            // local timbre without cutting a jarring silence hole on single Wi-Fi packet drops.
            let target_gain = if self.consecutive_losses == 1 {
                0.80
            } else {
                0.45
            };
            let src_len = self.last_good_frame.len();
            let mut last_out = self.last_pushed_sample;
            for i in 0..len {
                let idx = src_len - 1 - (i % src_len);
                let s = self.last_good_frame[idx];
                let progress = (i + 1) as f32 / len as f32;
                let g = 1.0 - (1.0 - target_gain) * progress;
                last_out = (s.0 * g, s.1 * g);
                self.pcm.push_back(last_out);
            }
            self.last_pushed_sample = last_out;
        } else {
            let fade_len = ((self.sample_rate as usize * 25) / 10_000).min(len);
            let (sl, sr) = self.last_pushed_sample;
            for i in 0..len {
                if i < fade_len {
                    let g = 1.0 - ((i + 1) as f32 / fade_len as f32);
                    self.pcm.push_back((sl * g, sr * g));
                } else {
                    self.pcm.push_back((0.0, 0.0));
                }
            }
            self.last_pushed_sample = (0.0, 0.0);
        }

        self.need_fade_in = true;
        self.next_seq = Some(expected.wrapping_add(1));
    }

    fn trim_overflow(&mut self) {
        if self.pcm.len() <= self.max_frames {
            return;
        }
        let drop_n = self.pcm.len() - self.max_frames;
        let xfade = ((self.sample_rate as usize * 5) / 1000)
            .min(drop_n)
            .min(self.max_frames);
        let mut old_head = Vec::with_capacity(xfade);
        for _ in 0..xfade {
            if let Some(s) = self.pcm.pop_front() {
                old_head.push(s);
            }
        }
        for _ in xfade..drop_n {
            self.pcm.pop_front();
        }
        for (i, &(ol, or)) in old_head.iter().enumerate() {
            if let Some(dst) = self.pcm.get_mut(i) {
                let g = (i + 1) as f32 / (old_head.len().max(1) as f32);
                let inv = 1.0 - g;
                dst.0 = ol * inv + dst.0 * g;
                dst.1 = or * inv + dst.1 * g;
            }
        }
    }

    pub fn pop_resampled(&mut self, out: &mut [f32]) -> JitterStats {
        let out_frames = out.len() / 2;
        if out_frames == 0 {
            return self.stats();
        }

        if self.pcm.len() < out_frames && !self.reorder.is_empty() {
            self.conceal_one_missing();
            self.drain_ready();
        }

        if !self.primed {
            if self.pcm.len() >= self.target_frames {
                self.primed = true;
                self.empty_frames = 0;
                self.ema_fill = self.pcm.len() as f64;
                self.prev_sample = (0.0, 0.0);
                self.curr_sample = (0.0, 0.0);
                self.frac_pos = 1.0;
                // Smooth 5ms fade-in on stream wakeup prevents clicks at start of notifications
                let fade_len = ((self.sample_rate as usize * 5) / 1000).min(self.pcm.len());
                for i in 0..fade_len {
                    let g = (i + 1) as f32 / (fade_len.max(1) as f32);
                    if let Some(sample) = self.pcm.get_mut(i) {
                        sample.0 *= g;
                        sample.1 *= g;
                    }
                }
            } else {
                out.fill(0.0);
                return self.stats();
            }
        }

        // If stream went completely idle for >= 40ms, re-arm pre-buffering so the next
        // notification/audio burst buffers cleanly to target_frames without startup underruns.
        let idle_reprime_frames = ((self.sample_rate as usize * 40) / 1000).max(960);
        if self.pcm.is_empty() && self.reorder.is_empty() {
            self.empty_frames = self.empty_frames.saturating_add(out_frames);
            self.drift_int = 0.0;
            self.drift_ppm = 0.0;
            self.ema_fill = self.target_frames as f64;
            if self.empty_frames >= idle_reprime_frames {
                self.primed = false;
                self.prev_sample = (0.0, 0.0);
                self.curr_sample = (0.0, 0.0);
                self.frac_pos = 1.0;
                self.last_pushed_sample = (0.0, 0.0);
                self.last_good_frame.clear();
                self.consecutive_losses = 0;
                out.fill(0.0);
                return self.stats();
            }
        } else {
            self.empty_frames = 0;
        }

        // Smooth PI clock-drift tracker; handles up to ±1500 ppm Android/BT clock mismatch
        let read_rate = if self.pcm.is_empty() {
            self.drift_int = 0.0;
            self.drift_ppm = 0.0;
            self.ema_fill = self.target_frames as f64;
            1.0
        } else {
            let fill = self.pcm.len() as f64;
            self.ema_fill = self.ema_fill * 0.92 + fill * 0.08;
            let err = self.ema_fill - self.target_frames as f64;
            let kp = 4.0e-6;
            let ki = 3.0e-7;
            self.drift_int = (self.drift_int + ki * err).clamp(-MAX_DRIFT_RATIO, MAX_DRIFT_RATIO);
            let rate_offset = if err.abs() < 0.05 && self.drift_int.abs() < 1e-7 {
                0.0
            } else {
                (kp * err + self.drift_int).clamp(-MAX_DRIFT_RATIO, MAX_DRIFT_RATIO)
            };
            self.drift_ppm = (rate_offset * 1_000_000.0) as f32;
            1.0 + rate_offset
        };

        let mut hit_underrun = false;
        for frame in out.as_chunks_mut::<2>().0 {
            while self.frac_pos >= 1.0 {
                self.prev_sample = self.curr_sample;
                if let Some(next) = self.pcm.pop_front() {
                    self.curr_sample = next;
                } else {
                    hit_underrun = true;
                    self.curr_sample = (self.prev_sample.0 * 0.9, self.prev_sample.1 * 0.9);
                }
                self.frac_pos -= 1.0;
            }

            let t = self.frac_pos as f32;
            frame[0] = self.prev_sample.0 + (self.curr_sample.0 - self.prev_sample.0) * t;
            frame[1] = self.prev_sample.1 + (self.curr_sample.1 - self.prev_sample.1) * t;
            self.frac_pos += read_rate;
        }

        if hit_underrun {
            self.underruns = self.underruns.saturating_add(1);
        }

        self.stats()
    }

    pub fn stats(&self) -> JitterStats {
        JitterStats {
            fill_ms: (self.pcm.len() as f32 * 1000.0) / self.sample_rate as f32,
            jitter_ms: self.ema_jitter_ms,
            drift_ppm: self.drift_ppm,
            underruns: self.underruns,
            lost_packets: self.lost_packets,
            received_packets: self.received_packets,
        }
    }
}
