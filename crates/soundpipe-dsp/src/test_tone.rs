use std::f32::consts::PI;

/// Generate a warm, distortion-free L/R/Stereo studio chime at -18 dBFS:
///   1) Left  only : C4 (261.63 Hz) + soft C5 octave harmonic (520 ms)
///   2) Pause      : silence (90 ms)
///   3) Right only : E4 (329.63 Hz) + soft E5 octave harmonic (520 ms)
///   4) Pause      : silence (90 ms)
///   5) Stereo L+R : warm C4 + G4 + C5 chord (700 ms)
///
/// Designed with 18 dB headroom and smooth plucked decay so high-SPL PA/horn
/// rigs, EasyEffects EQ/limiter, and Bluetooth SBC-XQ never clip or ring harshly.
pub fn generate_test_tone_blocks(sample_rate: u32, frame_samples: usize) -> Vec<Vec<f32>> {
    let sr = sample_rate.max(8_000) as usize;
    let blk_frames = frame_samples.max(120);
    let amp = 10.0f32.powf(-18.0 / 20.0); // ~0.1259 (-18 dBFS peak)
    let attack_frames = (sr * 20) / 1000;

    // (duration_ms, tones: [(freq_hz, weight)], decay_tau_sec, release_ms, left_on, right_on)
    type ToneSpec = (usize, [(f32, f32); 3], f32, usize, bool, bool);
    let segments: [ToneSpec; 5] = [
        (
            520,
            [(261.63, 0.85), (523.25, 0.15), (0.0, 0.0)],
            0.28,
            35,
            true,
            false,
        ),
        (
            90,
            [(0.0, 0.0), (0.0, 0.0), (0.0, 0.0)],
            1.0,
            1,
            false,
            false,
        ),
        (
            520,
            [(329.63, 0.85), (659.25, 0.15), (0.0, 0.0)],
            0.28,
            35,
            false,
            true,
        ),
        (
            90,
            [(0.0, 0.0), (0.0, 0.0), (0.0, 0.0)],
            1.0,
            1,
            false,
            false,
        ),
        (
            700,
            [(261.63, 0.45), (392.00, 0.40), (523.25, 0.15)],
            0.38,
            50,
            true,
            true,
        ),
    ];

    let total_frames: usize = segments.iter().map(|s| (sr * s.0) / 1000).sum();
    let padded_frames = total_frames.div_ceil(blk_frames) * blk_frames;
    let mut flat = Vec::with_capacity(padded_frames * 2);

    for &(ms, tones, tau, release_ms, left_on, right_on) in &segments {
        let seg_frames = (sr * ms) / 1000;
        let atk = attack_frames.min(seg_frames / 3).max(1);
        let rel = ((sr * release_ms) / 1000).min(seg_frames / 3).max(1);
        for i in 0..seg_frames {
            let s = if !left_on && !right_on {
                0.0
            } else {
                let t = i as f32 / sr as f32;
                let atk_env = if i < atk {
                    0.5 * (1.0 - (PI * i as f32 / atk as f32).cos())
                } else {
                    1.0
                };
                let rel_env = if i >= seg_frames - rel {
                    let rem = seg_frames - 1 - i;
                    0.5 * (1.0 - (PI * rem as f32 / rel as f32).cos())
                } else {
                    1.0
                };
                let decay_env = (-t / tau).exp();
                let mut wave = 0.0f32;
                for &(freq, weight) in &tones {
                    if freq > 0.0 && weight > 0.0 {
                        wave += weight * (2.0 * PI * freq * t).sin();
                    }
                }
                amp * atk_env * rel_env * decay_env * wave
            };
            flat.push(if left_on { s } else { 0.0 });
            flat.push(if right_on { s } else { 0.0 });
        }
    }

    flat.resize(padded_frames * 2, 0.0);
    flat.chunks_exact(blk_frames * 2)
        .map(|c| c.to_vec())
        .collect()
}
