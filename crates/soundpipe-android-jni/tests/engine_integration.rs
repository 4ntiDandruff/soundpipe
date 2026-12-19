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
