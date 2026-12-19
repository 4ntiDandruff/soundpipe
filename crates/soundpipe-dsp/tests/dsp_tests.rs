use std::f32::consts::PI;

use soundpipe_dsp::codec::{AudioDecoder, AudioEncoder};
use soundpipe_dsp::jitter::JitterBuffer;
use soundpipe_dsp::limiter::BrickwallLimiter;
use soundpipe_dsp::meter::linear_to_dbfs;
use soundpipe_dsp::mixer::MultiSenderMixer;
use soundpipe_proto::ipc::TransportMode;
use soundpipe_proto::packet::LAN_PCM_FRAME_SAMPLES;

const SR: u32 = 48_000;

fn gen_sine_stereo(freq_hz: f32, amp: f32, start_frame: usize, frames: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let t = (start_frame + i) as f32 / SR as f32;
        let s = amp * (2.0 * PI * freq_hz * t).sin();
        out.push(s);
        out.push(s);
    }
    out
}

fn rms_dbfs(interleaved: &[f32]) -> f32 {
    let sum_sq: f64 = interleaved
        .iter()
        .map(|&x| f64::from(x) * f64::from(x))
        .sum();
    let rms = (sum_sq / interleaved.len().max(1) as f64).sqrt() as f32;
    linear_to_dbfs(rms)
}

fn peak_abs(interleaved: &[f32]) -> f32 {
    interleaved.iter().fold(0.0f32, |acc, &x| acc.max(x.abs()))
}

#[test]
fn test_limiter_unity_below_threshold() {
    let mut lim = BrickwallLimiter::new(SR, -0.5, 5.0, 50.0);
    let amp = 10.0f32.powf(-12.0 / 20.0); // -12.00 dBFS peak
    let mut buf = gen_sine_stereo(1000.0, amp, 0, 4800);
    let in_rms = rms_dbfs(&buf[480..]); // skip first 240 stereo frames (5 ms lookahead)
    let gr_db = lim.process_interleaved(&mut buf);
    let steady = &buf[960..]; // well past 5 ms lookahead settling
    let out_rms = rms_dbfs(steady);
    let out_peak_db = linear_to_dbfs(peak_abs(steady));

    assert!(
        (out_rms - in_rms).abs() < 0.01,
        "expected unity below -0.5 dBFS: in={in_rms:.4} dB out={out_rms:.4} dB"
    );
    assert!(out_peak_db <= -11.99, "out_peak_db={out_peak_db:.4}");
    assert!(gr_db.abs() < 0.001, "expected 0.00 dB GR, got {gr_db:.4}");
}

#[test]
fn test_two_fullscale_senders_sum_zero_clipping() {
    let mut mixer = MultiSenderMixer::new(SR);
    mixer.upsert_sender(1, 15);
    mixer.upsert_sender(2, 15);

    let mut max_abs = 0.0f32;
    let mut max_gr = 0.0f32;
    let mut total_clips = 0u64;
    let mut out = vec![0.0f32; LAN_PCM_FRAME_SAMPLES * 2];

    for seq in 0..80u32 {
        let start = seq as usize * LAN_PCM_FRAME_SAMPLES;
        let s1 = gen_sine_stereo(1000.0, 1.0, start, LAN_PCM_FRAME_SAMPLES);
        let s2 = gen_sine_stereo(60.0, 1.0, start, LAN_PCM_FRAME_SAMPLES);
        mixer.push_audio(1, seq, &s1);
        mixer.push_audio(2, seq, &s2);
        let tel = mixer.mix_block(&mut out);
        for &v in &out {
            assert!(v.is_finite(), "non-finite audio output");
            if v.abs() > 0.945 {
                total_clips += 1;
            }
            max_abs = max_abs.max(v.abs());
        }
        max_gr = max_gr.min(tel.limiter_gr_db);
    }

    assert_eq!(total_clips, 0, "clipped samples > 0.945 (-0.50 dBFS)");
    assert!(
        max_abs <= 0.945,
        "peak exceeded -0.50 dBFS brickwall: {max_abs:.5}"
    );
    assert!(
        max_abs > 0.85,
        "limiter over-attenuated hot signal: max_abs={max_abs:.4}"
    );
    assert!(
        max_gr < -4.0,
        "expected active limiting GR, got {max_gr:.2}"
    );
}

#[test]
fn test_cubic_trim_50_percent_is_minus_18db() {
    let mut mixer_full = MultiSenderMixer::new(SR);
    mixer_full.upsert_sender(1, 15);
    mixer_full.set_trim(1, 1.0);

    let mut mixer_half = MultiSenderMixer::new(SR);
    mixer_half.upsert_sender(1, 15);
    mixer_half.set_trim(1, 0.50);

    let mut full_steady = Vec::new();
    let mut half_steady = Vec::new();
    let mut out_a = vec![0.0f32; LAN_PCM_FRAME_SAMPLES * 2];
    let mut out_b = vec![0.0f32; LAN_PCM_FRAME_SAMPLES * 2];

    for seq in 0..40u32 {
        let start = seq as usize * LAN_PCM_FRAME_SAMPLES;
        let s = gen_sine_stereo(1000.0, 0.5, start, LAN_PCM_FRAME_SAMPLES);
        mixer_full.push_audio(1, seq, &s);
        mixer_half.push_audio(1, seq, &s);
        mixer_full.mix_block(&mut out_a);
        mixer_half.mix_block(&mut out_b);
        if seq >= 15 {
            full_steady.extend_from_slice(&out_a);
            half_steady.extend_from_slice(&out_b);
        }
    }

    let delta = rms_dbfs(&half_steady) - rms_dbfs(&full_steady);
    assert!(
        (delta - (-18.0618)).abs() <= 0.10,
        "expected -18.06 ± 0.10 dB, got {delta:.3} dB"
    );
}

#[test]
fn test_jitter_buffer_reorders_and_conceals_loss() {
    let mut jb = JitterBuffer::new(SR, 15, 120);
    let f0 = gen_sine_stereo(440.0, 0.5, 0, LAN_PCM_FRAME_SAMPLES);
    let f1 = gen_sine_stereo(440.0, 0.5, LAN_PCM_FRAME_SAMPLES, LAN_PCM_FRAME_SAMPLES);
    let f2 = gen_sine_stereo(440.0, 0.5, 2 * LAN_PCM_FRAME_SAMPLES, LAN_PCM_FRAME_SAMPLES);
    let f4 = gen_sine_stereo(440.0, 0.5, 4 * LAN_PCM_FRAME_SAMPLES, LAN_PCM_FRAME_SAMPLES);
    let f5 = gen_sine_stereo(440.0, 0.5, 5 * LAN_PCM_FRAME_SAMPLES, LAN_PCM_FRAME_SAMPLES);

    // Push out-of-order (0, 2, 1) and drop 3, then push 4, 5
    jb.push(0, &f0);
    jb.push(2, &f2);
    jb.push(1, &f1);
    jb.push(4, &f4);
    jb.push(5, &f5);

    let mut combined = Vec::new();
    let mut blk = vec![0.0f32; LAN_PCM_FRAME_SAMPLES * 2];
    let mut last_stats = Default::default();
    for _ in 0..6 {
        last_stats = jb.pop_resampled(&mut blk);
        combined.extend_from_slice(&blk);
    }

    assert!(
        last_stats.lost_packets >= 1,
        "expected missing seq 3 counted"
    );
    // Check no harsh discontinuity spikes > 0.25 between consecutive samples on left channel
    let mut max_step = 0.0f32;
    for i in 1..(combined.len() / 2) {
        let prev = combined[(i - 1) * 2];
        let curr = combined[i * 2];
        assert!(curr.is_finite());
        max_step = max_step.max((curr - prev).abs());
    }
    assert!(
        max_step <= 0.25,
        "concealment produced harsh click: max_step={max_step:.4}"
    );
}

#[test]
fn test_drift_resampler_tracks_50ppm_without_overflow() {
    let target_ms = 15u32;
    let mut jb = JitterBuffer::new(SR, target_ms, 120);

    // Prime buffer near target (3 blocks = 15 ms)
    for seq in 0..3u32 {
        let s = gen_sine_stereo(
            1000.0,
            0.25,
            seq as usize * LAN_PCM_FRAME_SAMPLES,
            LAN_PCM_FRAME_SAMPLES,
        );
        jb.push(seq, &s);
    }

    let mut out = vec![0.0f32; LAN_PCM_FRAME_SAMPLES * 2];
    let mut accum_extra = 0.0f64;
    let mut stats = Default::default();

    // Simulate +50 ppm sender clock (50 extra frames per 1_000_000 frames) over 1000 blocks (5 s)
    // Wait: at +50 ppm, every 240 frames has +0.012 extra frames -> push extra 240-frame packet once every ~20_000 blocks,
    // or more realistically push 240 frames while receiver pops slightly slower (+50 ppm fractional).
    // Here we feed 240 frames per block and every 83 blocks (240*83 = 19920 frames -> 1 extra sample ~ 50 ppm) push 1 extra sample-frame.
    for block in 0..600u32 {
        accum_extra += (LAN_PCM_FRAME_SAMPLES as f64) * 50e-6;
        let extra_frames = accum_extra.floor() as usize;
        accum_extra -= extra_frames as f64;

        let frames = LAN_PCM_FRAME_SAMPLES + extra_frames;
        let s = gen_sine_stereo(1000.0, 0.25, block as usize * LAN_PCM_FRAME_SAMPLES, frames);
        jb.push(3 + block, &s);

        stats = jb.pop_resampled(&mut out);
        assert!(
            (stats.fill_ms - target_ms as f32).abs() <= 5.0,
            "fill_ms drifted out of target ± 5 ms: {:.2} ms at block {}",
            stats.fill_ms,
            block
        );
    }

    assert!(
        stats.drift_ppm.abs() > 0.1,
        "expected non-zero drift_ppm tracking +50 ppm, got {:.3}",
        stats.drift_ppm
    );
}

#[test]
fn test_pcm_and_opus_codec_roundtrip_and_plc() {
    // LAN_PCM 5 ms (240 frames) round-trip
    let mut pcm_enc = AudioEncoder::new(TransportMode::LanPcm, 0).unwrap();
    let mut pcm_dec = AudioDecoder::new(TransportMode::LanPcm).unwrap();
    let src_pcm = gen_sine_stereo(1000.0, 0.5, 0, LAN_PCM_FRAME_SAMPLES);
    let mut wire = Vec::new();
    let mut dst_pcm = Vec::new();
    pcm_enc.encode(&src_pcm, &mut wire).unwrap();
    pcm_dec.decode(&wire, &mut dst_pcm).unwrap();
    assert_eq!(dst_pcm.len(), src_pcm.len());
    let pcm_err = (rms_dbfs(&dst_pcm) - rms_dbfs(&src_pcm)).abs();
    assert!(pcm_err < 0.01, "PCM RMS error too high: {pcm_err:.5} dB");

    // WAN_OPUS 10 ms (480 frames) encode/decode + PLC
    let frame_samples = 480usize;
    let mut opus_enc = AudioEncoder::new(TransportMode::WanOpus, 160).unwrap();
    let mut opus_dec = AudioDecoder::new(TransportMode::WanOpus).unwrap();
    let mut opus_steady_in = Vec::new();
    let mut opus_steady_out = Vec::new();
    for i in 0..12usize {
        let src = gen_sine_stereo(1000.0, 0.5, i * frame_samples, frame_samples);
        wire.clear();
        opus_enc.encode(&src, &mut wire).unwrap();
        assert!(!wire.is_empty() && wire.len() < 500);
        opus_dec.decode(&wire, &mut dst_pcm).unwrap();
        assert_eq!(dst_pcm.len(), frame_samples * 2);
        if i >= 6 {
            opus_steady_in.extend_from_slice(&src);
            opus_steady_out.extend_from_slice(&dst_pcm);
        }
    }
    let opus_err = (rms_dbfs(&opus_steady_out) - rms_dbfs(&opus_steady_in)).abs();
    assert!(
        opus_err <= 0.5,
        "Opus 1 kHz RMS error exceeded ±0.5 dB: {opus_err:.3} dB"
    );

    // PLC frame must be finite and have right sample count
    let mut plc = Vec::new();
    opus_dec.decode_plc(frame_samples, &mut plc).unwrap();
    assert_eq!(plc.len(), frame_samples * 2);
    assert!(plc.iter().all(|x| x.is_finite()));
}

#[test]
fn test_generate_test_tone_left_right_stereo_clean() {
    let blocks = soundpipe_dsp::test_tone::generate_test_tone_blocks(SR, LAN_PCM_FRAME_SAMPLES);
    assert!(
        blocks.len() >= 350,
        "expected >= 1.75s of 5ms blocks, got {}",
        blocks.len()
    );

    // Phase 1 (near attack peak ~50ms): Left active, Right silent
    let left_blk = &blocks[10];
    let l1_peak = left_blk
        .iter()
        .step_by(2)
        .fold(0.0f32, |a, &x| a.max(x.abs()));
    let r1_peak = left_blk
        .iter()
        .skip(1)
        .step_by(2)
        .fold(0.0f32, |a, &x| a.max(x.abs()));
    assert!(
        l1_peak > 0.06 && l1_peak < 0.14,
        "expected -18 dBFS warm left peak, got {l1_peak}"
    );
    assert!(
        r1_peak < 1e-6,
        "expected right silent during left phase, got {r1_peak}"
    );

    // Phase 2 (Right segment ~660ms = block 132): Right active, Left silent
    let right_blk = &blocks[132];
    let l2_peak = right_blk
        .iter()
        .step_by(2)
        .fold(0.0f32, |a, &x| a.max(x.abs()));
    let r2_peak = right_blk
        .iter()
        .skip(1)
        .step_by(2)
        .fold(0.0f32, |a, &x| a.max(x.abs()));
    assert!(
        l2_peak < 1e-6,
        "expected left silent during right phase, got {l2_peak}"
    );
    assert!(
        r2_peak > 0.06 && r2_peak < 0.14,
        "expected -18 dBFS warm right peak, got {r2_peak}"
    );

    // Phase 3 (Stereo chord ~1270ms = block 254): Both channels active, zero clips
    let st_blk = &blocks[254];
    let l3_peak = st_blk
        .iter()
        .step_by(2)
        .fold(0.0f32, |a, &x| a.max(x.abs()));
    let r3_peak = st_blk
        .iter()
        .skip(1)
        .step_by(2)
        .fold(0.0f32, |a, &x| a.max(x.abs()));
    assert!(l3_peak > 0.05 && r3_peak > 0.05);
    for blk in &blocks {
        assert_eq!(blk.len(), LAN_PCM_FRAME_SAMPLES * 2);
        assert!(blk.iter().all(|x| x.is_finite() && x.abs() <= 0.15));
    }
}

#[test]
fn test_jitter_buffer_tolerates_wifi_reordering_up_to_5_packets_zero_loss() {
    let mut jb = JitterBuffer::new(SR, 35, 140);
    let mk = |seq: usize| {
        gen_sine_stereo(
            440.0,
            0.4,
            seq * LAN_PCM_FRAME_SAMPLES,
            LAN_PCM_FRAME_SAMPLES,
        )
    };
    for seq in 0..3usize {
        jb.push(seq as u32, &mk(seq));
    }
    // Packet 3 arrives 5 packets (25 ms) late after packets 4..=8
    for seq in 4..=8usize {
        jb.push(seq as u32, &mk(seq));
    }
    jb.push(3, &mk(3));
    assert_eq!(
        jb.stats().lost_packets,
        0,
        "5-packet Wi-Fi reordering must not falsely trigger packet loss"
    );
}

#[test]
fn test_drift_resampler_tracks_500ppm_android_bt_clock_without_overflow() {
    let target_ms = 35u32;
    let mut jb = JitterBuffer::new(SR, target_ms, 140);
    for seq in 0..7u32 {
        let s = gen_sine_stereo(
            440.0,
            0.25,
            seq as usize * LAN_PCM_FRAME_SAMPLES,
            LAN_PCM_FRAME_SAMPLES,
        );
        jb.push(seq, &s);
    }
    let mut out = vec![0.0f32; LAN_PCM_FRAME_SAMPLES * 2];
    let mut accum_extra = 0.0f64;
    let mut stats = Default::default();
    for block in 0..1000u32 {
        accum_extra += (LAN_PCM_FRAME_SAMPLES as f64) * 500e-6;
        let extra = accum_extra.floor() as usize;
        accum_extra -= extra as f64;
        let s = gen_sine_stereo(
            440.0,
            0.25,
            block as usize * LAN_PCM_FRAME_SAMPLES,
            LAN_PCM_FRAME_SAMPLES + extra,
        );
        jb.push(7 + block, &s);
        stats = jb.pop_resampled(&mut out);
        assert!(
            stats.fill_ms < 80.0,
            "fill_ms ran away under +500ppm drift: {:.2} ms at block {}",
            stats.fill_ms,
            block
        );
    }
    assert!(
        stats.drift_ppm > 300.0,
        "expected drift_ppm to track +500ppm clock, got {:.1}",
        stats.drift_ppm
    );
}

#[test]
fn test_jitter_buffer_plc_first_lost_packet_preserves_continuity_without_silence_hole() {
    let mut jb = JitterBuffer::new(SR, 15, 120);
    let mk = |seq: usize| {
        gen_sine_stereo(
            261.63,
            0.5,
            seq * LAN_PCM_FRAME_SAMPLES,
            LAN_PCM_FRAME_SAMPLES,
        )
    };
    for seq in 0..3usize {
        jb.push(seq as u32, &mk(seq));
    }
    // Drop packet 3, push 4..=9
    for seq in 4..=9usize {
        jb.push(seq as u32, &mk(seq));
    }
    let mut combined = Vec::new();
    let mut blk = vec![0.0f32; LAN_PCM_FRAME_SAMPLES * 2];
    for _ in 0..7 {
        jb.pop_resampled(&mut blk);
        combined.extend_from_slice(&blk);
    }
    // Concealed packet slot (around frames 720..960) must keep non-zero RMS energy, not a silence hole
    let concealed_slice = &combined[720 * 2..960 * 2];
    let rms = rms_dbfs(concealed_slice);
    assert!(
        rms > -20.0,
        "expected waveform PLC energy > -20 dBFS, got {rms:.2} dBFS"
    );
    let mut max_step = 0.0f32;
    for i in 1..(combined.len() / 2) {
        max_step = max_step.max((combined[i * 2] - combined[(i - 1) * 2]).abs());
    }
    assert!(max_step <= 0.20, "PLC click too large: {max_step:.4}");
}

#[test]
fn test_mixer_mute_unmute_declick_ramp_has_no_step_pop() {
    let mut mixer = MultiSenderMixer::new(SR);
    mixer.upsert_sender(1, 15);
    mixer.set_trim(1, 1.0);

    let dc_block = vec![0.8f32; LAN_PCM_FRAME_SAMPLES * 2];
    let mut out = vec![0.0f32; LAN_PCM_FRAME_SAMPLES * 2];

    // Prime & reach steady state
    for seq in 0..10u32 {
        mixer.push_audio(1, seq, &dc_block);
        mixer.mix_block(&mut out);
    }
    let last_before_mute = out[out.len() - 2];
    assert!(
        last_before_mute > 0.7,
        "expected steady signal before mute, got {last_before_mute}"
    );

    // Mute must ramp smoothly over 5ms across limiter lookahead (no sudden 0.8 -> 0.0 pop)
    mixer.set_mute(1, true);
    let mut prev = last_before_mute;
    let mut max_step = 0.0f32;
    for seq in 10..13u32 {
        mixer.push_audio(1, seq, &dc_block);
        mixer.mix_block(&mut out);
        for frame in out.as_chunks::<2>().0 {
            let delta = (frame[0] - prev).abs();
            max_step = max_step.max(delta);
            prev = frame[0];
        }
    }
    assert!(
        max_step < 0.02,
        "abrupt pop detected during mute fade-out: max_step={max_step:.4}"
    );
    assert!(
        prev.abs() < 0.02,
        "expected muted fade-out to reach near zero after limiter lookahead, got {prev}"
    );
}

#[test]
fn test_jitter_buffer_recovers_from_large_packet_gap_without_jamming() {
    let mut jb = soundpipe_dsp::jitter::JitterBuffer::new(48_000, 15, 120);
    let tone = vec![0.4f32; 480];
    for seq in 0..5u32 {
        jb.push(seq, &tone);
    }
    let mut out = vec![0.0f32; 480];
    jb.pop_resampled(&mut out);

    // Simulate a 60-packet Wi-Fi dropout burst, then resume normal sequence
    for seq in 65..72u32 {
        jb.push(seq, &tone);
    }
    let mut max_after = 0.0f32;
    for _ in 0..8 {
        jb.pop_resampled(&mut out);
        for &s in &out {
            max_after = max_after.max(s.abs());
        }
    }
    let stats = jb.stats();
    assert!(
        stats.lost_packets >= 55,
        "must count skipped burst loss: {:?}",
        stats
    );
    assert!(
        max_after > 0.25,
        "must resume audible playback promptly after burst gap, max={max_after}"
    );
}

#[test]
fn test_jitter_buffer_reprimes_cleanly_after_idle_notification_burst() {
    let sr = 48_000u32;
    let sine = |freq: f32, amp: f32, frames: usize, start_idx: usize| -> Vec<f32> {
        let mut out = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let v = amp
                * (2.0 * std::f32::consts::PI * freq * ((start_idx + i) as f32) / sr as f32).sin();
            out.push(v);
            out.push(v);
        }
        out
    };

    let mut jb = soundpipe_dsp::jitter::JitterBuffer::new(sr, 25, 100);
    let mut seq = 0u32;

    // 1. Prime and play initial audio
    for _ in 0..8 {
        let block = sine(440.0, 0.4, 240, seq as usize * 240);
        jb.push(seq, &block);
        seq += 1;
    }
    let mut out = vec![0.0f32; 512 * 2];
    for _ in 0..4 {
        jb.pop_resampled(&mut out);
    }

    // 2. Go completely idle for >60 ms (drains buffer and arms idle re-prime)
    for _ in 0..10 {
        jb.pop_resampled(&mut out);
    }
    let underruns_before = jb.stats().underruns;

    // 3. Sudden short notification burst (880 Hz, ~250 ms) arriving in 5 ms chunks while
    //    PipeWire pulls 512-frame (10.67 ms) quantums.
    let mut captured = Vec::new();
    let mut sample_idx = 0usize;
    let mut pushed_frames = 0usize;
    let mut pulled_frames = 0usize;
    for tick in 0..24 {
        pulled_frames += 512;
        if tick < 20 {
            while pushed_frames < pulled_frames {
                let block = sine(880.0, 0.4, 240, sample_idx);
                jb.push(seq, &block);
                seq += 1;
                sample_idx += 240;
                pushed_frames += 240;
            }
        }
        jb.pop_resampled(&mut out);
        if tick == 19 {
            assert_eq!(
                jb.stats().underruns,
                underruns_before,
                "active notification burst after idle must have ZERO underruns"
            );
        }
        for f in out.as_chunks::<2>().0 {
            captured.push(f[0]);
        }
    }

    let first = captured
        .iter()
        .position(|&v| v.abs() > 0.01)
        .expect("audible");
    let last = captured
        .iter()
        .rposition(|&v| v.abs() > 0.01)
        .expect("audible end");
    let mut max_step = 0.0f32;
    for w in captured[first..=last].windows(2) {
        max_step = max_step.max((w[1] - w[0]).abs());
    }
    assert!(
        max_step < 0.075,
        "notification burst must have zero glitch discontinuities, got max_step={max_step}"
    );
}


#[test]
fn test_master_panic_mute_slew_ramps_5ms_without_step_pop() {
    let mut mixer = MultiSenderMixer::new(SR);
    mixer.upsert_sender(1, 15);
    mixer.set_trim(1, 1.0);

    let dc_block = vec![0.8f32; LAN_PCM_FRAME_SAMPLES * 2];
    let mut out = vec![0.0f32; LAN_PCM_FRAME_SAMPLES * 2];

    for seq in 0..10u32 {
        mixer.push_audio(1, seq, &dc_block);
        mixer.mix_block(&mut out);
    }
    assert!(!mixer.is_master_muted());
    let last_before_mute = out[out.len() - 2];
    assert!(last_before_mute > 0.7, "expected active signal, got {last_before_mute}");

    // Master mute must slew smoothly over 5 ms to 0.0 without step pop
    mixer.set_master_muted(true);
    assert!(mixer.is_master_muted());
    let mut prev = last_before_mute;
    let mut max_step = 0.0f32;
    for seq in 10..13u32 {
        mixer.push_audio(1, seq, &dc_block);
        mixer.mix_block(&mut out);
        for frame in out.as_chunks::<2>().0 {
            max_step = max_step.max((frame[0] - prev).abs());
            prev = frame[0];
        }
    }
    assert!(max_step <= 0.02, "step pop on master mute: max_step={max_step:.4}");
    assert!(prev.abs() < 1e-5, "must settle to silence, got {prev}");

    // Unmute must ramp smoothly back to unity within 10 ms without discontinuity
    mixer.set_master_muted(false);
    assert!(!mixer.is_master_muted());
    let mut max_unmute_step = 0.0f32;
    for seq in 13..16u32 {
        mixer.push_audio(1, seq, &dc_block);
        mixer.mix_block(&mut out);
        for frame in out.as_chunks::<2>().0 {
            max_unmute_step = max_unmute_step.max((frame[0] - prev).abs());
            prev = frame[0];
        }
    }
    assert!(
        max_unmute_step <= 0.02,
        "step pop on master unmute: max_unmute_step={max_unmute_step:.4}"
    );
    assert!(
        prev > 0.7,
        "must restore full level after unmute ramp, got {prev}"
    );
}

#[test]
fn test_mic_auto_ducking_reduces_music_12db_and_holds_700ms() {
    let mut mixer = MultiSenderMixer::new(SR);
    mixer.set_ducking_enabled(true);
    mixer.upsert_sender(1, 15); // Music sender
    mixer.upsert_sender(2, 15); // Mic sender
    mixer.set_sender_is_mic(2, true);
    mixer.set_trim(1, 1.0);
    mixer.set_trim(2, 1.0);

    let frames = LAN_PCM_FRAME_SAMPLES; // 240 frames = 5 ms
    let silence = vec![0.0f32; frames * 2];
    let mut out = vec![0.0f32; frames * 2];
    let mut seq = 0u32;

    // 1. Prime music alone (-6 dBFS ~ 0.501 peak, ~0.354 RMS)
    for _ in 0..12 {
        let music = gen_sine_stereo(440.0, 0.5, seq as usize * frames, frames);
        mixer.push_audio(1, seq, &music);
        mixer.push_audio(2, seq, &silence);
        mixer.mix_block(&mut out);
        seq += 1;
    }
    let baseline_rms_db = rms_dbfs(&out);
    assert!(
        (baseline_rms_db - (-9.0)).abs() < 1.0,
        "unexpected baseline music RMS: {baseline_rms_db:.2} dBFS"
    );

    // 2. Mic speaks for 60 ms (-18 dBFS ~ 0.125 amp), then 1 silent block so we measure pure music level
    for _ in 0..12 {
        let music = gen_sine_stereo(440.0, 0.5, seq as usize * frames, frames);
        let mic = gen_sine_stereo(1200.0, 0.18, seq as usize * frames, frames);
        mixer.push_audio(1, seq, &music);
        mixer.push_audio(2, seq, &mic);
        mixer.mix_block(&mut out);
        seq += 1;
    }

    // 3. During 500 ms silence gap (100 blocks x 5 ms), music must stay ducked (~-12 dB below baseline)
    let mut ducked_rms_db = 0.0f32;
    for idx in 0..100 {
        let music = gen_sine_stereo(440.0, 0.5, seq as usize * frames, frames);
        mixer.push_audio(1, seq, &music);
        mixer.push_audio(2, seq, &silence);
        mixer.mix_block(&mut out);
        seq += 1;
        if idx == 10 || idx == 95 {
            ducked_rms_db = rms_dbfs(&out);
            let drop_db = baseline_rms_db - ducked_rms_db;
            assert!(
                (drop_db - 12.0).abs() < 1.2,
                "at silence idx={idx}, expected ~12 dB ducking, got drop={drop_db:.2} dB (baseline={baseline_rms_db:.2}, ducked={ducked_rms_db:.2})"
            );
        }
    }
    assert!(ducked_rms_db < baseline_rms_db - 10.5);

    // 4. Continue silence another 700 ms (total 1200 ms > 700 ms hold + 300 ms release): music must smoothly return to 0 dB
    for _ in 0..140 {
        let music = gen_sine_stereo(440.0, 0.5, seq as usize * frames, frames);
        mixer.push_audio(1, seq, &music);
        mixer.push_audio(2, seq, &silence);
        mixer.mix_block(&mut out);
        seq += 1;
    }
    let restored_rms_db = rms_dbfs(&out);
    assert!(
        (restored_rms_db - baseline_rms_db).abs() < 0.6,
        "music must restore to baseline after hold+release: baseline={baseline_rms_db:.2}, restored={restored_rms_db:.2}"
    );
}
