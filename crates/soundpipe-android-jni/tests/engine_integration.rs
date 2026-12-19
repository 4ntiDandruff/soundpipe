#![cfg(target_os = "linux")]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use soundpipe_android::engine::{
    get_remote_output_volume_sync, pair_with_receiver_sync, play_standalone_test_tone_sync,
    set_remote_output_volume_sync, SenderEngine,
};
use soundpipe_daemon::net_control::{KeepaliveConfig, ReceiverControlServer};
use soundpipe_daemon::net_media::UdpMediaReceiver;
use soundpipe_daemon::state::DaemonState;
use soundpipe_proto::config::{save_config_atomic, AppConfig};
use soundpipe_proto::ipc::TransportMode;

#[test]
fn test_android_pair_stream_and_standalone_test_tone_against_real_receiver() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime");

    let tmp_dir = std::env::temp_dir().join(format!("sp-android-it-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).expect("mkdir tmp");

    let cfg = AppConfig {
        device_name: "bench-receiver".to_string(),
        ..AppConfig::default()
    };
    save_config_atomic(&tmp_dir.join("config.toml"), &cfg).expect("save cfg");
    let state = DaemonState::new(tmp_dir.clone()).expect("DaemonState::new");

    let (ctrl_addr, pin, _udp_rx, ctrl_srv) = rt.block_on(async {
        let udp_rx = UdpMediaReceiver::bind(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            Arc::clone(&state.sessions),
            Arc::clone(&state.mixer),
        )
        .await
        .expect("udp bind");
        let media_port = udp_rx.local_addr().port();
        let ctrl_srv = ReceiverControlServer::bind(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            media_port,
            state.clone(),
            KeepaliveConfig::default(),
        )
        .await
        .expect("ctrl bind");
        let pin = state
            .start_pairing(Duration::from_secs(60))
            .await
            .pin
            .expect("pin");
        (ctrl_srv.local_addr(), pin, udp_rx, ctrl_srv)
    });

    // 1. Pair using real SPAKE2 6-digit PIN
    let peer = pair_with_receiver_sync(&ctrl_addr.to_string(), &pin, "Android-Phone")
        .expect("SPAKE2 pairing must succeed");
    assert_eq!(peer.name, "bench-receiver");

    // 2. Start live LAN PCM session and push mono mic PCM16 audio
    let engine = SenderEngine::start(peer.clone(), TransportMode::LanPcm, 15, 160)
        .expect("SenderEngine start");

    let mut connected = false;
    for _ in 0..40 {
        if engine.telemetry().connected {
            connected = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        connected,
        "Android SenderEngine must connect to ReceiverControlServer"
    );

    // Push 100 ms of 440 Hz sine wave in mono (channels=1) at ~-12 dBFS
    let mut mono = Vec::with_capacity(4800);
    for i in 0..4800 {
        let v = (0.25 * (2.0 * std::f32::consts::PI * 440.0 * (i as f32 / 48000.0)).sin() * 32767.0)
            as i16;
        mono.push(v);
    }
    let queued = engine.push_pcm16(&mono, 1);
    assert_eq!(queued, 20);

    std::thread::sleep(Duration::from_millis(180));
    let telem = engine.telemetry();
    assert!(
        telem.frames_sent >= 16,
        "expected >=16 frames sent, got {}",
        telem.frames_sent
    );
    assert!(
        telem.rms_l_db > -20.0 && telem.rms_r_db > -20.0,
        "expected audible L/R RMS: {:?}",
        telem
    );
    assert_eq!(telem.clipped_samples, 0);

    // Pull mixed audio on receiver and confirm non-silent stereo arrived
    let mut out = vec![0.0f32; 480];
    let mut max_rx = 0.0f32;
    for _ in 0..10 {
        state.mixer.lock().expect("mixer").mix_block(&mut out);
        for &s in &out {
            max_rx = max_rx.max(s.abs());
        }
    }
    assert!(
        max_rx > 0.1,
        "receiver mixer must receive audible audio, max={max_rx}"
    );

    // Drain any remaining full-scale frames buffered in receiver jitter buffer first
    for _ in 0..25 {
        state.mixer.lock().expect("mixer").mix_block(&mut out);
    }

    // Verify dynamic volume scaling: drop gain to 0.125 (-18 dB) and confirm received peak drops
    engine.set_gain(0.125);
    engine.push_pcm16(&mono, 1);
    std::thread::sleep(Duration::from_millis(160));
    // Skip first 10ms ramp block, then measure steady-state attenuated peak
    for _ in 0..6 {
        state.mixer.lock().expect("mixer").mix_block(&mut out);
    }
    let mut attenuated_max = 0.0f32;
    for _ in 0..10 {
        state.mixer.lock().expect("mixer").mix_block(&mut out);
        for &s in &out {
            attenuated_max = attenuated_max.max(s.abs());
        }
    }
    assert!(
        attenuated_max < max_rx * 0.35,
        "dynamic gain 0.125 must attenuate received peak: full={max_rx}, attenuated={attenuated_max}"
    );
    engine.set_gain(1.0);

    // Trigger live test tone while streaming
    engine.trigger_test_tone().expect("live test tone");
    std::thread::sleep(Duration::from_millis(120));

    // 3a. Verify 2-way remote server output volume control over active session TCP
    engine.set_remote_output_volume(62);
    let mut synced_62 = false;
    for _ in 0..30 {
        if rt.block_on(state.current_output_volume()) == 62 {
            synced_62 = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        synced_62,
        "server output volume must update to 62% from active Android session"
    );

    // Server-side volume change pushes back to Android telemetry 2-way
    rt.block_on(state.publish_output_volume(44));
    let mut client_saw_44 = false;
    for _ in 0..30 {
        if engine.telemetry().server_volume_pct == Some(44) {
            client_saw_44 = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        client_saw_44,
        "Android telemetry must receive 2-way server volume update (44%)"
    );

    // 3b. Verify standalone one-shot remote volume set/get when not streaming
    assert_eq!(
        set_remote_output_volume_sync(peer.clone(), 73).expect("standalone set volume"),
        73
    );
    assert_eq!(
        get_remote_output_volume_sync(peer.clone()).expect("standalone get volume"),
        73
    );

    // 3c. Verify standalone one-shot test tone works over WanOpus while receiver is live
    play_standalone_test_tone_sync(peer, TransportMode::WanOpus, 40, 160)
        .expect("standalone WanOpus test tone must succeed");

    // 4. Verify idle disconnect detection: shut down receiver with zero new audio frames pushed
    ctrl_srv.shutdown();
    let mut disconnected = false;
    for _ in 0..40 {
        if !engine.telemetry().connected {
            disconnected = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        disconnected,
        "Android SenderEngine must detect Receiver shutdown while completely idle"
    );
    engine.stop();

    let _ = std::fs::remove_dir_all(&tmp_dir);
}


#[test]
fn test_qr_luma_decoder_roundtrip_and_invalid_rejection() {
    use soundpipe_android::qr_scan::decode_pairing_qr_luma;
    use soundpipe_proto::qr::encode_pairing_uri;

    let uri = encode_pairing_uri("192.0.2.10:47100", "482913");
    let svg = soundpipe_proto::qr::render_qr_svg(&uri).unwrap();
    assert!(svg.contains("<svg "));

    let rasterize = |payload: &str, scale: usize, extra_stride: usize| -> (Vec<u8>, usize, usize, usize) {
        let qr = qrcodegen::QrCode::encode_text(payload, qrcodegen::QrCodeEcc::Medium).unwrap();
        let border = 4usize;
        let mods = qr.size() as usize + border * 2;
        let width = mods * scale;
        let height = mods * scale;
        let row_stride = width + extra_stride;
        let mut buf = vec![255u8; height * row_stride];
        for my in 0..qr.size() {
            for mx in 0..qr.size() {
                if qr.get_module(mx, my) {
                    let bx = (mx as usize + border) * scale;
                    let by = (my as usize + border) * scale;
                    for dy in 0..scale {
                        for dx in 0..scale {
                            buf[(by + dy) * row_stride + (bx + dx)] = 0u8;
                        }
                    }
                }
            }
        }
        (buf, width, height, row_stride)
    };

    // Rasterize pairing QR into a Camera2-style Y-plane with row_stride padding > width
    let (y_plane, width, height, row_stride) = rasterize(&uri, 6, 16);
    let parsed = decode_pairing_qr_luma(&y_plane, width, height, row_stride);
    assert_eq!(
        parsed,
        Some(("192.0.2.10:47100".to_string(), "482913".to_string()))
    );

    // Non-SoundPipe QR must be rejected cleanly (None, never panic)
    let (other_y, ow, oh, os) = rasterize("https://example.com", 6, 8);
    assert_eq!(decode_pairing_qr_luma(&other_y, ow, oh, os), None);

    // Truncated / empty buffers must return None safely
    assert_eq!(decode_pairing_qr_luma(&[], 0, 0, 0), None);
    assert_eq!(decode_pairing_qr_luma(&[0u8; 10], 100, 100, 128), None);
}

#[test]
fn test_android_jni_2way_mute_and_mic_flag() {
    use soundpipe_android::engine::{
        get_remote_output_state_sync, set_remote_output_mute_sync, SenderEngine,
    };

    let rt = tokio::runtime::Runtime::new().unwrap();
    let tmp_dir = std::env::temp_dir().join(format!(
        "soundpipe-android-mute-test-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).unwrap();

    let state = DaemonState::new(tmp_dir.clone()).unwrap();
    rt.block_on(state.publish_output_volume(75));
    rt.block_on(state.publish_output_mute(false));

    let (ctrl_addr, pin, _ctrl_srv) = rt.block_on(async {
        let ctrl_srv = ReceiverControlServer::bind(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            47101,
            state.clone(),
            KeepaliveConfig::default(),
        )
        .await
        .unwrap();
        let addr = ctrl_srv.local_addr();
        let pin = state
            .start_pairing(Duration::from_secs(60))
            .await
            .pin
            .unwrap();
        (addr, pin, ctrl_srv)
    });

    let peer = pair_with_receiver_sync(&ctrl_addr.to_string(), &pin, "Android-Mic-Test")
        .expect("pairing");

    // Start in Mic mode (is_mic = true)
    let engine =
        SenderEngine::start_with_mic(peer.clone(), TransportMode::LanPcm, 15, 160, true)
            .expect("start mic engine");

    let mut connected = false;
    for _ in 0..40 {
        if engine.telemetry().connected {
            connected = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(connected, "Mic SenderEngine must connect");

    // Mute from Android -> server muted=true, volume stays 75%
    engine.set_remote_output_mute(true);
    let mut srv_muted = false;
    for _ in 0..30 {
        if rt.block_on(state.current_output_mute()) {
            srv_muted = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(srv_muted, "server must mute from Android live session");
    assert_eq!(rt.block_on(state.current_output_volume()), 75);

    // Server unmutes -> Android telemetry sees server_muted = Some(false) and volume = 75
    rt.block_on(state.publish_output_mute(false));
    let mut cli_unmuted = false;
    for _ in 0..30 {
        let t = engine.telemetry();
        if t.server_muted == Some(false) && t.server_volume_pct == Some(75) {
            cli_unmuted = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(cli_unmuted, "Android telemetry must receive 2-way unmute sync");

    engine.stop();

    // Standalone mute set/get while idle
    let (v, m) = set_remote_output_mute_sync(peer.clone(), true).expect("standalone mute");
    assert_eq!((v, m), (75, true));
    let (v2, m2) = get_remote_output_state_sync(peer).expect("standalone state");
    assert_eq!((v2, m2), (75, true));

    let _ = std::fs::remove_dir_all(&tmp_dir);
}
