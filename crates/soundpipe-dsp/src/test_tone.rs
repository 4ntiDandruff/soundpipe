use std::f32::consts::PI;

/// Generates a clean `-12.0 dBFS` stereo calibration sequence split into fixed-size
/// interleaved blocks: Left (440 Hz, 550 ms) -> pause (50 ms) -> Right (554.37 Hz, 550 ms)
/// -> pause (50 ms) -> Stereo (659.25 Hz, 650 ms), with 15 ms cosine ramps for zero clicks.
pub fn generate_test_tone_blocks(sample_rate: u32, frame_samples: usize) -> Vec<Vec<f32>> {
    let sr = sample_rate.max(8_000) as usize;
    let blk_frames = frame_samples.max(120);
    let amp = 10.0f32.powf(-12.0 / 20.0); // ~0.2512 (-12 dBFS)
    let fade_frames = (sr * 15) / 1000;

    // (duration_ms, freq_hz, left_on, right_on)
    let segments: [(usize, f32, bool, bool); 5] = [
        (550, 440.00, true, false),
        (50, 0.0, false, false),
        (550, 554.37, false, true),
        (50, 0.0, false, false),
        (650, 659.25, true, true),
    ];

    let total_frames: usize = segments.iter().map(|(ms, _, _, _)| (sr * ms) / 1000).sum();
    let padded_frames = total_frames.div_ceil(blk_frames) * blk_frames;
    let mut flat = Vec::with_capacity(padded_frames * 2);

    for &(ms, freq, left_on, right_on) in &segments {
        let seg_frames = (sr * ms) / 1000;
        let ramp = fade_frames.min(seg_frames / 2);
        for i in 0..seg_frames {
            let env = if !left_on && !right_on {
                0.0
            } else if i < ramp {
                0.5 * (1.0 - (PI * i as f32 / ramp as f32).cos())
            } else if i >= seg_frames - ramp {
                let rem = seg_frames - 1 - i;
                0.5 * (1.0 - (PI * rem as f32 / ramp as f32).cos())
            } else {
                1.0
            };
            let s = if env > 0.0 {
                amp * env * (2.0 * PI * freq * (i as f32 / sr as f32)).sin()
            } else {
                0.0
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
