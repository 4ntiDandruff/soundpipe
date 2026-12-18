use std::collections::VecDeque;

/// Zero-overshoot lookahead brickwall safety limiter (`alr=false`, `gainBoost=false`).
/// Guarantees strictly 0.00 dB gain modification below `threshold_db` and strictly
/// zero samples exceeding `threshold_db` on multi-sender full-scale sums.
#[derive(Debug, Clone)]
pub struct BrickwallLimiter {
    threshold: f32,
    lookahead: usize,
    release_coeff: f64,
    delay_l: Vec<f32>,
    delay_r: Vec<f32>,
    delay_pos: usize,
    sample_index: u64,
    min_deque: VecDeque<(u64, f64)>,
    held_gain: f64,
    ma_buf: Vec<f64>,
    ma_pos: usize,
    ma_sum: f64,
}

impl BrickwallLimiter {
    pub fn new(sample_rate: u32, threshold_db: f32, lookahead_ms: f32, release_ms: f32) -> Self {
        let sr = sample_rate.max(8_000) as f64;
        let lookahead = ((sr * f64::from(lookahead_ms) / 1000.0).round() as usize).max(1);
        let release_samples = (sr * f64::from(release_ms.max(1.0)) / 1000.0).max(1.0);
        let release_coeff = (-1.0 / release_samples).exp();
        let threshold = 10.0f32.powf(threshold_db / 20.0);

        Self {
            threshold,
            lookahead,
            release_coeff,
            delay_l: vec![0.0; lookahead],
            delay_r: vec![0.0; lookahead],
            delay_pos: 0,
            sample_index: 0,
            min_deque: VecDeque::with_capacity(lookahead + 2),
            held_gain: 1.0,
            ma_buf: vec![1.0; lookahead],
            ma_pos: 0,
            ma_sum: lookahead as f64,
        }
    }

    pub fn lookahead_frames(&self) -> usize {
        self.lookahead
    }

    /// Processes stereo interleaved samples in-place. Returns the minimum (most negative)
    /// gain reduction in dB applied during this block (`0.0` when transparent).
    pub fn process_interleaved(&mut self, buf: &mut [f32]) -> f32 {
        let mut min_gain = 1.0f64;
        let thr_f64 = f64::from(self.threshold);
        let window_span = (self.lookahead as u64) + 1;

        for frame in buf.as_chunks_mut::<2>().0 {
            let in_l = if frame[0].is_finite() { frame[0] } else { 0.0 };
            let in_r = if frame[1].is_finite() { frame[1] } else { 0.0 };

            let dl = self.delay_l[self.delay_pos];
            let dr = self.delay_r[self.delay_pos];
            self.delay_l[self.delay_pos] = in_l;
            self.delay_r[self.delay_pos] = in_r;
            self.delay_pos += 1;
            if self.delay_pos == self.lookahead {
                self.delay_pos = 0;
            }

            let in_peak = f64::from(in_l.abs().max(in_r.abs()));
            let req_gain = if in_peak > thr_f64 {
                thr_f64 / in_peak
            } else {
                1.0
            };

            let idx = self.sample_index;
            self.sample_index = self.sample_index.wrapping_add(1);

            while let Some(&(_, back_g)) = self.min_deque.back() {
                if back_g >= req_gain {
                    self.min_deque.pop_back();
                } else {
                    break;
                }
            }
            self.min_deque.push_back((idx, req_gain));
            while let Some(&(front_idx, _)) = self.min_deque.front() {
                if idx.wrapping_sub(front_idx) >= window_span {
                    self.min_deque.pop_front();
                } else {
                    break;
                }
            }

            let window_min = self.min_deque.front().map_or(1.0, |x| x.1);
            if window_min < self.held_gain {
                self.held_gain = window_min;
            } else {
                let released = 1.0 - self.release_coeff * (1.0 - self.held_gain);
                self.held_gain = released.min(window_min).clamp(0.0, 1.0);
                if (1.0 - self.held_gain) < 1e-9 && window_min >= 1.0 {
                    self.held_gain = 1.0;
                }
            }

            let old_ma = self.ma_buf[self.ma_pos];
            self.ma_buf[self.ma_pos] = self.held_gain;
            self.ma_pos += 1;
            if self.ma_pos == self.lookahead {
                self.ma_pos = 0;
            }
            self.ma_sum += self.held_gain - old_ma;

            let mut gain = (self.ma_sum / self.lookahead as f64).clamp(0.0, 1.0);
            if (1.0 - gain) < 1e-7 && self.held_gain >= 1.0 && window_min >= 1.0 {
                // Re-anchor floating sum to prevent cumulative drift at unity
                self.ma_sum = self.lookahead as f64;
                gain = 1.0;
            }

            let dl_peak = f64::from(dl.abs().max(dr.abs()));
            if dl_peak * gain > thr_f64 {
                gain = thr_f64 / dl_peak;
            }

            let g32 = gain as f32;
            frame[0] = dl * g32;
            frame[1] = dr * g32;
            if gain < min_gain {
                min_gain = gain;
            }
        }

        if min_gain >= 0.999_999 {
            0.0
        } else {
            (20.0 * min_gain.log10()) as f32
        }
    }
}
