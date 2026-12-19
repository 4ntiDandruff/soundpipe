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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_frame_accumulator_mono_upmix_and_remainder() {
        let mut acc = FrameAccumulator::new(240);
        let mut emitted: Vec<Vec<f32>> = Vec::new();

        let part1: Vec<i16> = vec![16384; 100];
        let part2: Vec<i16> = vec![-16384; 200];
        acc.push_pcm16(&part1, 1, |f| emitted.push(f.to_vec()));
        assert_eq!(emitted.len(), 0);

        acc.push_pcm16(&part2, 1, |f| emitted.push(f.to_vec()));
        assert_eq!(emitted.len(), 1);
        assert_eq!(emitted[0].len(), 480);
        assert!((emitted[0][0] - 0.5).abs() < 1e-4);
        assert!((emitted[0][1] - 0.5).abs() < 1e-4);
        assert!((emitted[0][200] + 0.5).abs() < 1e-4);
        assert!((emitted[0][201] + 0.5).abs() < 1e-4);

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
            chunk.push(16384i16);
            chunk.push(-8192i16);
        }
        acc.push_pcm16(&chunk[..300], 2, |f| emitted.push(f.to_vec()));
        assert_eq!(emitted.len(), 0);
        acc.push_pcm16(&chunk[300..], 2, |f| emitted.push(f.to_vec()));
        assert_eq!(emitted.len(), 1);
        assert_eq!(emitted[0].len(), 960);
        assert!((emitted[0][0] - 0.5).abs() < 1e-4);
        assert!((emitted[0][1] + 0.25).abs() < 1e-4);
    }
}
