#[derive(Copy, Clone, Debug, PartialEq)]
pub struct LevelSnapshot {
    pub rms_l_db: f32,
    pub rms_r_db: f32,
    pub peak_l_db: f32,
    pub peak_r_db: f32,
    pub clipped_samples: u64,
}


impl Default for LevelSnapshot {
    fn default() -> Self {
        Self {
            rms_l_db: -120.0,
            rms_r_db: -120.0,
            peak_l_db: -120.0,
            peak_r_db: -120.0,
            clipped_samples: 0,
        }
    }
}

#[derive(Debug, Default, Clone)]
pub struct LevelMeter {
    pub total_clipped: u64,
}

impl LevelMeter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn process_interleaved(&mut self, samples: &[f32]) -> LevelSnapshot {
        let frames = samples.len() / 2;
        if frames == 0 {
            return LevelSnapshot {
                rms_l_db: -120.0,
                rms_r_db: -120.0,
                peak_l_db: -120.0,
                peak_r_db: -120.0,
                clipped_samples: 0,
            };
        }

        let mut sum_l = 0.0f64;
        let mut sum_r = 0.0f64;
        let mut peak_l = 0.0f32;
        let mut peak_r = 0.0f32;
        let mut clips = 0u64;

        for ch in samples.as_chunks::<2>().0 {
            let l = ch[0].abs();
            let r = ch[1].abs();
            sum_l += f64::from(l) * f64::from(l);
            sum_r += f64::from(r) * f64::from(r);
            peak_l = peak_l.max(l);
            peak_r = peak_r.max(r);
            if l >= 0.9999 || !ch[0].is_finite() {
                clips += 1;
            }
            if r >= 0.9999 || !ch[1].is_finite() {
                clips += 1;
            }
        }

        self.total_clipped = self.total_clipped.saturating_add(clips);

        LevelSnapshot {
            rms_l_db: linear_to_dbfs((sum_l / frames as f64).sqrt() as f32),
            rms_r_db: linear_to_dbfs((sum_r / frames as f64).sqrt() as f32),
            peak_l_db: linear_to_dbfs(peak_l),
            peak_r_db: linear_to_dbfs(peak_r),
            clipped_samples: clips,
        }
    }
}

pub fn linear_to_dbfs(v: f32) -> f32 {
    if !v.is_finite() || v <= 1e-6 {
        -120.0
    } else {
        20.0 * v.log10()
    }
}
