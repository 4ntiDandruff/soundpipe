use std::f32::consts::PI;
use std::net::SocketAddr;
use std::time::Duration;

use soundpipe_daemon::net_control::{KeepaliveConfig, ReceiverControlServer, SenderControlClient};
use soundpipe_daemon::net_media::{UdpMediaReceiver, UdpMediaSender};
use soundpipe_daemon::state::DaemonState;
use soundpipe_daemon::DaemonError;
use soundpipe_proto::ipc::TransportMode;
use soundpipe_proto::packet::{LAN_PCM_FRAME_SAMPLES, SAMPLE_RATE};
use tempfile::tempdir;
use tokio::sync::watch;

fn gen_sine(freq_hz: f32, amp: f32, block: usize) -> Vec<f32> {
    let start = block * LAN_PCM_FRAME_SAMPLES;
    let mut out = Vec::with_capacity(LAN_PCM_FRAME_SAMPLES * 2);
    for i in 0..LAN_PCM_FRAME_SAMPLES {
        let t = (start + i) as f32 / SAMPLE_RATE as f32;
        let s = amp * (2.0 * PI * freq_hz * t).sin();
        out.push(s);
        out.push(s);
    }
    out
}

fn rms(samples: &[f32]) -> f32 {
    let sum: f64 = samples.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
    (sum / samples.len().max(1) as f64).sqrt() as f32
}

#[tokio::test]
async fn test_receiver_rebinds_same_port_after_shutdown() {
    let dir = tempdir().unwrap();
    let state = DaemonState::new(dir.path().to_path_buf()).unwrap();
    let first = UdpMediaReceiver::bind(
        "127.0.0.1:0".parse().unwrap(),
        state.sessions.clone(),
        state.mixer.clone(),
    )
    .await
    .unwrap();
    let addr = first.local_addr();
    first.shutdown_and_wait().await;

    let second = UdpMediaReceiver::bind(addr, state.sessions.clone(), state.mixer.clone())
        .await
        .unwrap();
    assert_eq!(second.local_addr(), addr);
    second.shutdown_and_wait().await;
}

#[tokio::test]
async fn test_spake2_pair_then_multi_sender_udp_audio() {
    let dir = tempdir().unwrap();
    let state = DaemonState::new(dir.path().to_path_buf()).unwrap();
    let mut media_rx = UdpMediaReceiver::bind(
        "127.0.0.1:0".parse().unwrap(),
        state.sessions.clone(),
        state.mixer.clone(),
    )
    .await
    .unwrap();
    let media_port = media_rx.local_addr().port();

    let ctrl_srv = ReceiverControlServer::bind(
        "127.0.0.1:0".parse().unwrap(),
        media_port,
        state.clone(),
        KeepaliveConfig::default(),
    )
    .await
    .unwrap();
    let ctrl_addr = ctrl_srv.local_addr();

    // Pair client 1 with valid 6-digit PIN
    let pair1 = state.start_pairing(Duration::from_secs(120)).await;
    let pin1 = pair1.pin.unwrap();
    let peer1 = SenderControlClient::pair(ctrl_addr, &pin1, "Client-One")
        .await
        .unwrap();

    // Start pairing for client 2; first test bad PIN x5 triggers rate limit
    let pair2 = state.start_pairing(Duration::from_secs(120)).await;
    let pin2 = pair2.pin.unwrap();
    let wrong_pin = if pin2 == "000000" { "000001" } else { "000000" };
    for _ in 0..4 {
        let err = SenderControlClient::pair(ctrl_addr, wrong_pin, "Attacker")
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            DaemonError::Pairing(_) | DaemonError::Auth(_)
        ));
    }
    let fifth = SenderControlClient::pair(ctrl_addr, wrong_pin, "Attacker")
        .await
        .unwrap_err();
    assert!(matches!(fifth, DaemonError::RateLimited(_)));
    let sixth = SenderControlClient::pair(ctrl_addr, &pin2, "Client-Two")
        .await
        .unwrap_err();
    assert!(matches!(sixth, DaemonError::RateLimited(_)));

    // Clear rate limiter for localhost test so client 2 can pair legitimately
    {
        let mut inner = state.inner.write().await;
        inner.rate_limiter = soundpipe_proto::pairing::PinRateLimiter::new();
    }
    let peer2 = SenderControlClient::pair(ctrl_addr, &pin2, "Client-Two")
        .await
        .unwrap();

    // Connect both clients simultaneously
    let (c1_tx, c1_rx) = watch::channel(false);
    let (c2_tx, c2_rx) = watch::channel(false);
    let active1 = SenderControlClient::connect(
        ctrl_addr,
        &peer1,
        TransportMode::LanPcm,
        15,
        0,
        KeepaliveConfig::default(),
        c1_rx,
    )
    .await
    .unwrap();
    let active2 = SenderControlClient::connect(
        ctrl_addr,
        &peer2,
        TransportMode::LanPcm,
        15,
        0,
        KeepaliveConfig::default(),
        c2_rx,
    )
    .await
    .unwrap();

    let target: SocketAddr = format!("127.0.0.1:{}", active1.session.udp_port)
        .parse()
        .unwrap();
    let mut udp1 = UdpMediaSender::new(target, active1.session.clone(), TransportMode::LanPcm, 0)
        .await
        .unwrap();
    let mut udp2 = UdpMediaSender::new(target, active2.session.clone(), TransportMode::LanPcm, 0)
        .await
        .unwrap();

    for blk in 0..20usize {
        udp1.send_pcm_frame(&gen_sine(1000.0, 0.7, blk))
            .await
            .unwrap();
        udp2.send_pcm_frame(&gen_sine(440.0, 0.7, blk))
            .await
            .unwrap();
    }
    tokio::time::sleep(Duration::from_millis(80)).await;

    let mut out = vec![0.0f32; LAN_PCM_FRAME_SAMPLES * 2];
    let mut max_abs = 0.0f32;
    let mut steady = Vec::new();
    for i in 0..15 {
        let mut mixer = state.mixer.lock().unwrap();
        mixer.mix_block(&mut out);
        for &v in &out {
            max_abs = max_abs.max(v.abs());
        }
        if i >= 4 {
            steady.extend_from_slice(&out);
        }
    }
    assert!(
        rms(&steady) > 0.25,
        "expected combined multi-sender audio, rms={}",
        rms(&steady)
    );
    assert!(
        max_abs <= 0.945,
        "expected 0 clipping <= -0.5 dBFS, got {max_abs}"
    );

    let _ = c1_tx.send(true);
    let _ = c2_tx.send(true);
    active1.shutdown();
    active2.shutdown();
    ctrl_srv.shutdown();
    media_rx.shutdown();
}

#[tokio::test]
async fn test_udp_roaming_survives_source_port_change() {
    let dir = tempdir().unwrap();
    let state = DaemonState::new(dir.path().to_path_buf()).unwrap();
    let mut media_rx = UdpMediaReceiver::bind(
        "127.0.0.1:0".parse().unwrap(),
        state.sessions.clone(),
        state.mixer.clone(),
    )
    .await
    .unwrap();
    let ctrl_srv = ReceiverControlServer::bind(
        "127.0.0.1:0".parse().unwrap(),
        media_rx.local_addr().port(),
        state.clone(),
        KeepaliveConfig::default(),
    )
    .await
    .unwrap();

    let pin = state
        .start_pairing(Duration::from_secs(60))
        .await
        .pin
        .unwrap();
    let peer = SenderControlClient::pair(ctrl_srv.local_addr(), &pin, "Roaming-Client")
        .await
        .unwrap();
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let active = SenderControlClient::connect(
        ctrl_srv.local_addr(),
        &peer,
        TransportMode::LanPcm,
        15,
        0,
        KeepaliveConfig::default(),
        cancel_rx,
    )
    .await
    .unwrap();

    let target: SocketAddr = format!("127.0.0.1:{}", active.session.udp_port)
        .parse()
        .unwrap();
    let mut udp = UdpMediaSender::new(target, active.session.clone(), TransportMode::LanPcm, 0)
        .await
        .unwrap();

    for blk in 0..8 {
        udp.send_pcm_frame(&gen_sine(1000.0, 0.5, blk))
            .await
            .unwrap();
    }
    // Simulate Tailscale/NAT source port change mid-stream
    udp.rebind_ephemeral().await.unwrap();
    for blk in 8..20 {
        udp.send_pcm_frame(&gen_sine(1000.0, 0.5, blk))
            .await
            .unwrap();
    }
    tokio::time::sleep(Duration::from_millis(80)).await;

    let mut out = vec![0.0f32; LAN_PCM_FRAME_SAMPLES * 2];
    let mut tail = Vec::new();
    for i in 0..16 {
        state.mixer.lock().unwrap().mix_block(&mut out);
        if i >= 10 {
            tail.extend_from_slice(&out);
        }
    }
    assert!(
        rms(&tail) > 0.2,
        "expected audio after UDP port change, rms={}",
        rms(&tail)
    );

    let _ = cancel_tx.send(true);
    active.shutdown();
    ctrl_srv.shutdown();
    media_rx.shutdown();
}

#[tokio::test]
async fn test_tcp_timeout_cleans_ghost_sender_slot() {
    let dir = tempdir().unwrap();
    let state = DaemonState::new(dir.path().to_path_buf()).unwrap();
    let fast_keepalive = KeepaliveConfig {
        ping_interval: Duration::from_millis(80),
        timeout: Duration::from_millis(260),
    };
    let mut media_rx = UdpMediaReceiver::bind(
        "127.0.0.1:0".parse().unwrap(),
        state.sessions.clone(),
        state.mixer.clone(),
    )
    .await
    .unwrap();
    let ctrl_srv = ReceiverControlServer::bind(
        "127.0.0.1:0".parse().unwrap(),
        media_rx.local_addr().port(),
        state.clone(),
        fast_keepalive,
    )
    .await
    .unwrap();

    let pin = state
        .start_pairing(Duration::from_secs(60))
        .await
        .pin
        .unwrap();
    let peer = SenderControlClient::pair(ctrl_srv.local_addr(), &pin, "Sleepy-Laptop")
        .await
        .unwrap();
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let active = SenderControlClient::connect(
        ctrl_srv.local_addr(),
        &peer,
        TransportMode::LanPcm,
        15,
        0,
        fast_keepalive,
        cancel_rx,
    )
    .await
    .unwrap();

    assert_eq!(state.mixer.lock().unwrap().sender_count(), 1);
    assert_eq!(state.sessions.read().await.len(), 1);

    // Abruptly terminate client TCP control loop
    let _ = cancel_tx.send(true);
    active.shutdown();

    tokio::time::sleep(Duration::from_millis(450)).await;
    assert_eq!(
        state.mixer.lock().unwrap().sender_count(),
        0,
        "ghost sender slot was not cleaned up"
    );
    assert_eq!(
        state.sessions.read().await.len(),
        0,
        "ghost UDP session was not cleaned up"
    );

    ctrl_srv.shutdown();
    media_rx.shutdown();
}

#[tokio::test]
async fn test_revoke_peer_drops_active_session_immediately() {
    let dir = tempdir().unwrap();
    let state = DaemonState::new(dir.path().to_path_buf()).unwrap();
    let mut media_rx = UdpMediaReceiver::bind(
        "127.0.0.1:0".parse().unwrap(),
        state.sessions.clone(),
        state.mixer.clone(),
    )
    .await
    .unwrap();
    let ctrl_srv = ReceiverControlServer::bind(
        "127.0.0.1:0".parse().unwrap(),
        media_rx.local_addr().port(),
        state.clone(),
        KeepaliveConfig::default(),
    )
    .await
    .unwrap();

    let pin = state
        .start_pairing(Duration::from_secs(60))
        .await
        .pin
        .unwrap();
    let peer = SenderControlClient::pair(ctrl_srv.local_addr(), &pin, "Revoked-Peer")
        .await
        .unwrap();
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let active = SenderControlClient::connect(
        ctrl_srv.local_addr(),
        &peer,
        TransportMode::LanPcm,
        15,
        0,
        KeepaliveConfig::default(),
        cancel_rx,
    )
    .await
    .unwrap();

    assert_eq!(state.mixer.lock().unwrap().sender_count(), 1);
    state.revoke_peer(&peer.peer_id).await.unwrap();

    // Immediately gone from sessions and mixer
    assert_eq!(state.sessions.read().await.len(), 0);
    assert_eq!(state.mixer.lock().unwrap().sender_count(), 0);

    // Subsequent UDP frames must be ignored (never re-create slot or produce sound)
    let target: SocketAddr = format!("127.0.0.1:{}", active.session.udp_port)
        .parse()
        .unwrap();
    let mut udp = UdpMediaSender::new(target, active.session.clone(), TransportMode::LanPcm, 0)
        .await
        .unwrap();
    for blk in 0..8 {
        udp.send_pcm_frame(&gen_sine(1000.0, 0.8, blk))
            .await
            .unwrap();
    }
    tokio::time::sleep(Duration::from_millis(60)).await;
    let mut out = vec![0.0f32; LAN_PCM_FRAME_SAMPLES * 2];
    state.mixer.lock().unwrap().mix_block(&mut out);
    assert!(rms(&out) < 1e-6, "revoked peer audio leaked into mixer");

    // Reconnecting with revoked credentials must fail
    let (_, rx2) = watch::channel(false);
    let reconn = SenderControlClient::connect(
        ctrl_srv.local_addr(),
        &peer,
        TransportMode::LanPcm,
        15,
        0,
        KeepaliveConfig::default(),
        rx2,
    )
    .await;
    assert!(reconn.is_err());

    let _ = cancel_tx.send(true);
    active.shutdown();
    ctrl_srv.shutdown();
    media_rx.shutdown();
}

#[tokio::test]
async fn test_udp_sender_refuses_seq_wraparound_nonce_reuse() {
    let session = soundpipe_daemon::net_media::ActiveSessionInfo {
        sender_id: 1,
        session_epoch: 1,
        session_key: [0x55u8; 32],
        udp_port: 47101,
        server_ip: "127.0.0.1".parse().unwrap(),
    };
    let mut udp = UdpMediaSender::new(
        "127.0.0.1:47101".parse().unwrap(),
        session,
        TransportMode::LanPcm,
        0,
    )
    .await
    .unwrap();
    udp.set_seq_for_test(u32::MAX);
    // Sending seq == u32::MAX succeeds, next frame MUST fail instead of wrapping to nonce 0
    udp.send_pcm_frame(&gen_sine(1000.0, 0.2, 0)).await.unwrap();
    let err = udp
        .send_pcm_frame(&gen_sine(1000.0, 0.2, 1))
        .await
        .unwrap_err();
    assert!(
        matches!(err, DaemonError::Auth(_)),
        "expected rekey Auth error, got {err:?}"
    );
}

#[tokio::test]
async fn test_concurrent_pairing_enforces_single_use_pin_and_hides_test_tone_sender() {
    let dir = std::env::temp_dir().join(format!("sp-audit-net-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let state = soundpipe_daemon::state::DaemonState::new(dir.clone()).unwrap();
    let ctrl = soundpipe_daemon::net_control::ReceiverControlServer::bind(
        std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
        47101,
        state.clone(),
        soundpipe_daemon::net_control::KeepaliveConfig::default(),
    )
    .await
    .unwrap();

    let pin = state
        .start_pairing(std::time::Duration::from_secs(60))
        .await
        .pin
        .unwrap();
    let addr = ctrl.local_addr();

    let (r1, r2) = tokio::join!(
        soundpipe_daemon::net_control::SenderControlClient::pair(addr, &pin, "dev-1"),
        soundpipe_daemon::net_control::SenderControlClient::pair(addr, &pin, "dev-2"),
    );
    let successes = usize::from(r1.is_ok()) + usize::from(r2.is_ok());
    assert_eq!(
        successes, 1,
        "single-use PIN must admit exactly one concurrent client"
    );

    // Verify local Receiver TEST_ID (u32::MAX) never leaks into TelemetryTick.senders
    {
        let mut m = state.mixer.lock().unwrap();
        m.upsert_sender(u32::MAX, 15);
        let mut out = vec![0.0f32; 480];
        m.mix_block(&mut out);
    }
    state.inner.write().await.receiver_running = true;
    let tick = state.build_telemetry().await;
    assert!(
        tick.senders.iter().all(|s| s.sender_id != u32::MAX),
        "local test tone ID must not appear in connected senders"
    );

    ctrl.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_sender_control_wait_closed_wakes_immediately_on_receiver_shutdown() {
    let dir = std::env::temp_dir().join(format!("sp-idle-close-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let state = soundpipe_daemon::state::DaemonState::new(dir.clone()).unwrap();
    let ctrl_srv = soundpipe_daemon::net_control::ReceiverControlServer::bind(
        std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
        47101,
        state.clone(),
        soundpipe_daemon::net_control::KeepaliveConfig::default(),
    )
    .await
    .unwrap();
    let addr = ctrl_srv.local_addr();
    let pin = state
        .start_pairing(std::time::Duration::from_secs(60))
        .await
        .pin
        .unwrap();
    let peer = soundpipe_daemon::net_control::SenderControlClient::pair(addr, &pin, "idle-sender")
        .await
        .unwrap();

    let (_cancel_tx, cancel_rx) = tokio::sync::watch::channel(false);
    let mut sender_ctrl = soundpipe_daemon::net_control::SenderControlClient::connect(
        addr,
        &peer,
        TransportMode::LanPcm,
        15,
        160,
        soundpipe_daemon::net_control::KeepaliveConfig::default(),
        cancel_rx,
    )
    .await
    .unwrap();

    // Shut down receiver while sender is completely silent (zero audio frames sent)
    ctrl_srv.shutdown();
    tokio::time::timeout(std::time::Duration::from_secs(2), sender_ctrl.wait_closed())
        .await
        .expect("wait_closed must wake immediately when receiver drops TCP");
    assert!(sender_ctrl.is_finished());

    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn test_linux_sender_2way_remote_volume_sync_in_session_and_standalone() {
    let dir = tempdir().unwrap();
    let srv_state = DaemonState::new(dir.path().join("srv")).unwrap();
    srv_state.publish_output_volume(82).await;

    let ctrl_srv = ReceiverControlServer::bind(
        "127.0.0.1:0".parse().unwrap(),
        47199,
        srv_state.clone(),
        KeepaliveConfig::default(),
    )
    .await
    .unwrap();
    let addr = ctrl_srv.local_addr();

    let pin = srv_state
        .start_pairing(Duration::from_secs(60))
        .await
        .pin
        .unwrap();
    let peer = SenderControlClient::pair(addr, &pin, "hizam-linux-sender")
        .await
        .unwrap();

    // 1. Standalone GET returns server's 82%
    let got_init = SenderControlClient::get_remote_output_volume_standalone(addr, &peer)
        .await
        .unwrap();
    assert_eq!(got_init, 82);

    // 2. Open live session: initial server volume 82% pushed immediately
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let active = SenderControlClient::connect(
        addr,
        &peer,
        TransportMode::LanPcm,
        25,
        160,
        KeepaliveConfig::default(),
        cancel_rx,
    )
    .await
    .unwrap();

    let mut srv_vol_rx = active.subscribe_server_volume();
    let initial = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Some(v) = *srv_vol_rx.borrow_and_update() {
                return v;
            }
            srv_vol_rx.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert_eq!(initial, 82);

    // 3. Linux Sender adjusts volume -> server updates to 65%
    active.set_remote_output_volume(65);
    let synced_srv = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if srv_state.current_output_volume().await == 65 {
                return 65u8;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(synced_srv, 65);

    // 4. Server publishes 45% (e.g. from Android phone) -> Linux Sender receives 45% live
    srv_state.publish_output_volume(45).await;
    let synced_cli = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if *srv_vol_rx.borrow_and_update() == Some(45) {
                return 45u8;
            }
            srv_vol_rx.changed().await.ok();
        }
    })
    .await
    .unwrap();
    assert_eq!(synced_cli, 45);

    active.shutdown();

    // 5. Standalone SET while idle -> updates server to 75%
    let standalone_set = SenderControlClient::set_remote_output_volume_standalone(addr, &peer, 75)
        .await
        .unwrap();
    assert_eq!(standalone_set, 75);
    assert_eq!(srv_state.current_output_volume().await, 75);

    ctrl_srv.shutdown();
}


#[tokio::test]
async fn test_2way_panic_mute_preserves_volume_and_syncs_across_nodes() {
    use soundpipe_daemon::runtime::DaemonRuntime;
    use soundpipe_proto::ipc::{IpcRequest, IpcResponse};

    let dir = tempdir().unwrap();
    let srv_state = DaemonState::new(dir.path().to_path_buf()).unwrap();
    srv_state.publish_output_volume(75).await;
    srv_state.publish_output_mute(false).await;
    let runtime = DaemonRuntime::new(srv_state.clone());

    let ctrl_srv = ReceiverControlServer::bind(
        SocketAddr::from(([127, 0, 0, 1], 0)),
        47101,
        srv_state.clone(),
        KeepaliveConfig::default(),
    )
    .await
    .unwrap();
    let addr = ctrl_srv.local_addr();

    let pin = srv_state
        .start_pairing(Duration::from_secs(60))
        .await
        .pin
        .unwrap();
    let peer = SenderControlClient::pair(addr, &pin, "mute-sync-sender")
        .await
        .unwrap();

    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let active = SenderControlClient::connect(
        addr,
        &peer,
        TransportMode::LanPcm,
        25,
        160,
        KeepaliveConfig::default(),
        cancel_rx,
    )
    .await
    .unwrap();

    let mut srv_state_rx = active.subscribe_server_output_state();
    // Initial sync: (75, false)
    let init = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if let Some(st) = *srv_state_rx.borrow_and_update() {
                return st;
            }
            srv_state_rx.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    assert_eq!(init, (75, false));

    // Sender mutes server -> server mixer & state muted=true, volume stays 75%
    active.set_remote_output_mute(true);
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if srv_state.current_output_mute().await {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(srv_state.current_output_volume().await, 75);
    assert!(srv_state.mixer.lock().unwrap().is_master_muted());

    // ToggleOutputMute via daemon IPC -> unmutes server, preserves 75%, broadcasts (75, false) to Sender
    let resp = runtime.handle_request(IpcRequest::ToggleOutputMute).await;
    assert!(matches!(resp, IpcResponse::Ok { .. }), "unexpected resp: {resp:?}");
    assert!(!srv_state.current_output_mute().await);
    assert_eq!(srv_state.current_output_volume().await, 75);
    assert!(!srv_state.mixer.lock().unwrap().is_master_muted());

    let synced_cli = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if *srv_state_rx.borrow_and_update() == Some((75, false)) {
                return (75u8, false);
            }
            srv_state_rx.changed().await.ok();
        }
    })
    .await
    .unwrap();
    assert_eq!(synced_cli, (75, false));

    // Standalone mute command while idle
    active.shutdown();
    let (vol, muted) = SenderControlClient::set_remote_output_mute_standalone(addr, &peer, true)
        .await
        .unwrap();
    assert_eq!((vol, muted), (75, true));
    assert!(srv_state.current_output_mute().await);
    assert_eq!(srv_state.current_output_volume().await, 75);

    ctrl_srv.shutdown();
}

#[tokio::test]
async fn test_start_pairing_returns_valid_qr_svg_and_uri() {
    use soundpipe_daemon::runtime::DaemonRuntime;
    use soundpipe_proto::ipc::{IpcRequest, IpcResponse};
    use soundpipe_proto::qr::parse_pairing_uri;

    let dir = tempdir().unwrap();
    let state = DaemonState::new(dir.path().to_path_buf()).unwrap();
    let runtime = DaemonRuntime::new(state);

    let resp = runtime.handle_request(IpcRequest::StartPairing).await;
    match resp {
        IpcResponse::PairingStarted {
            pin,
            expires_in_secs,
            qr_svg,
            pair_uri,
        } => {
            assert_eq!(pin.len(), 6);
            assert!(expires_in_secs > 0);
            let uri = pair_uri.expect("pair_uri must be present");
            let (addr, parsed_pin) = parse_pairing_uri(&uri).expect("valid pairing URI");
            assert_eq!(parsed_pin, pin);
            assert!(addr.contains(':'), "addr must include port: {addr}");
            let svg = qr_svg.expect("qr_svg must be present");
            assert!(svg.starts_with("<svg ") && svg.contains("<path ") && !svg.contains("stroke="));
        }
        other => panic!("expected PairingStarted, got {other:?}"),
    }
}
