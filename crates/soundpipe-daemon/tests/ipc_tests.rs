#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use soundpipe_daemon::ipc_server::IpcServerHandle;
use soundpipe_daemon::runtime::DaemonRuntime;
use soundpipe_daemon::state::DaemonState;
use soundpipe_proto::ipc::{DaemonRole, IpcRequest, IpcResponse};
use soundpipe_proto::ipc_transport::connect_local_ipc;
use tempfile::tempdir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::watch;

#[tokio::test]
async fn test_ipc_socket_permissions_0600_and_get_state() {
    let dir = tempdir().unwrap();
    let sock_path = dir.path().join("soundpipe.sock");
    let state = DaemonState::new(dir.path().to_path_buf()).unwrap();
    let runtime = DaemonRuntime::new(state);
    let (shutdown_tx, _) = watch::channel(false);

    let srv = IpcServerHandle::bind(sock_path.clone(), runtime, shutdown_tx)
        .await
        .unwrap();

    #[cfg(unix)]
    {
        let mode = std::fs::metadata(&sock_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "IPC socket must be 0600");
    }

    // Valid GetState returns IpcResponse::State
    let stream = connect_local_ipc(&sock_path).await.unwrap();
    let (rd, mut wr) = tokio::io::split(stream);
    let mut reader = BufReader::new(rd);

    let req_line = format!(
        "{}\n",
        serde_json::to_string(&IpcRequest::GetState).unwrap()
    );
    wr.write_all(req_line.as_bytes()).await.unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    let resp: IpcResponse = serde_json::from_str(&line).unwrap();
    assert!(matches!(resp, IpcResponse::State(_)));

    // Invalid JSON returns structured IpcResponse::Error without crashing server
    wr.write_all(b"{not-valid-json\n").await.unwrap();
    line.clear();
    reader.read_line(&mut line).await.unwrap();
    let err_resp: IpcResponse = serde_json::from_str(&line).unwrap();
    assert!(matches!(err_resp, IpcResponse::Error { .. }));

    // Server still responds to subsequent valid GetState
    wr.write_all(req_line.as_bytes()).await.unwrap();
    line.clear();
    reader.read_line(&mut line).await.unwrap();
    let resp2: IpcResponse = serde_json::from_str(&line).unwrap();
    assert!(matches!(resp2, IpcResponse::State(_)));

    srv.shutdown();
}

#[tokio::test]
async fn test_telemetry_stops_when_no_subscribers() {
    let dir = tempdir().unwrap();
    let sock_path = dir.path().join("soundpipe-tel.sock");
    let state = DaemonState::new(dir.path().to_path_buf()).unwrap();
    let runtime = DaemonRuntime::new(state);
    let (shutdown_tx, _) = watch::channel(false);

    let srv = IpcServerHandle::bind(sock_path.clone(), runtime, shutdown_tx)
        .await
        .unwrap();

    // Initially zero subscribers and zero ticks emitted
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(srv.subscriber_count(), 0);
    assert_eq!(srv.telemetry_ticks_emitted(), 0);

    // Subscribe and confirm telemetry ticks arrive
    {
        let stream = connect_local_ipc(&sock_path).await.unwrap();
        let (rd, mut wr) = tokio::io::split(stream);
        let mut reader = BufReader::new(rd);
        let req = format!(
            "{}\n",
            serde_json::to_string(&IpcRequest::SubscribeTelemetry).unwrap()
        );
        wr.write_all(req.as_bytes()).await.unwrap();

        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(2), reader.read_line(&mut line))
            .await
            .unwrap()
            .unwrap();
        let resp: IpcResponse = serde_json::from_str(&line).unwrap();
        assert!(matches!(resp, IpcResponse::Telemetry(_)));
        assert_eq!(srv.subscriber_count(), 1);
    }

    // After subscriber drops, count returns to 0 and ticks freeze
    tokio::time::sleep(Duration::from_millis(180)).await;
    assert_eq!(srv.subscriber_count(), 0);
    let frozen = srv.telemetry_ticks_emitted();
    tokio::time::sleep(Duration::from_millis(180)).await;
    assert_eq!(
        srv.telemetry_ticks_emitted(),
        frozen,
        "telemetry kept ticking with zero subscribers"
    );

    srv.shutdown();
}

#[tokio::test]
async fn test_play_test_tone_disconnected_sender_returns_error() {
    let dir = tempdir().unwrap();
    let sock_path = dir.path().join("soundpipe-tone.sock");
    let state = DaemonState::new(dir.path().to_path_buf()).unwrap();
    let runtime = DaemonRuntime::new(state);
    let (shutdown_tx, _) = watch::channel(false);

    let srv = IpcServerHandle::bind(sock_path.clone(), runtime, shutdown_tx)
        .await
        .unwrap();

    let stream = connect_local_ipc(&sock_path).await.unwrap();
    let (rd, mut wr) = tokio::io::split(stream);
    let mut reader = BufReader::new(rd);

    let req = format!(
        "{}
",
        serde_json::to_string(&IpcRequest::PlayTestTone).unwrap()
    );
    wr.write_all(req.as_bytes()).await.unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    let resp: IpcResponse = serde_json::from_str(&line).unwrap();
    assert!(matches!(resp, IpcResponse::Error { ref code, .. } if code == "not_connected"));

    srv.shutdown();
}

#[tokio::test]
async fn test_set_mode_preserves_active_sender_and_receiver() {
    let dir = tempdir().unwrap();
    let state = DaemonState::new(dir.path().to_path_buf()).unwrap();
    let runtime = DaemonRuntime::new(state.clone());

    // Simulate active Sender: switching to Receiver view must NOT drop Sender
    {
        let mut g = state.inner.write().await;
        g.config.role = DaemonRole::Sender;
        g.connected_peer_id = Some("peer-live-1".to_string());
    }
    let resp = runtime
        .handle_request(IpcRequest::SetMode {
            role: DaemonRole::Receiver,
        })
        .await;
    match resp {
        IpcResponse::State(st) => {
            assert_eq!(st.connected_peer_id.as_deref(), Some("peer-live-1"));
            assert_eq!(st.role, DaemonRole::Sender);
        }
        other => panic!("expected State response, got {other:?}"),
    }

    // Simulate active Receiver: switching to Sender view must NOT drop Receiver
    {
        let mut g = state.inner.write().await;
        g.connected_peer_id = None;
        g.config.role = DaemonRole::Receiver;
        g.receiver_running = true;
    }
    let resp2 = runtime
        .handle_request(IpcRequest::SetMode {
            role: DaemonRole::Sender,
        })
        .await;
    match resp2 {
        IpcResponse::State(st) => {
            assert!(
                st.receiver_running,
                "active receiver must not be stopped by SetMode"
            );
            assert_eq!(st.role, DaemonRole::Receiver);
        }
        other => panic!("expected State response, got {other:?}"),
    }

    // When both are idle, SetMode updates preferred role cleanly
    {
        let mut g = state.inner.write().await;
        g.receiver_running = false;
    }
    let resp3 = runtime
        .handle_request(IpcRequest::SetMode {
            role: DaemonRole::Sender,
        })
        .await;
    match resp3 {
        IpcResponse::State(st) => {
            assert_eq!(st.role, DaemonRole::Sender);
        }
        other => panic!("expected State response, got {other:?}"),
    }
}

#[tokio::test]
async fn test_disconnect_clears_peer_auto_connect() {
    let dir = tempdir().unwrap();
    let state = DaemonState::new(dir.path().to_path_buf()).unwrap();
    state
        .upsert_peer(soundpipe_proto::config::PeerRecord {
            peer_id: "peer-boot-1".into(),
            name: "receiver-box".into(),
            peer_psk_hex: "00".repeat(32),
            last_addr: "192.0.2.10".into(),
            control_port: 47100,
            preferred_mode: soundpipe_proto::ipc::TransportMode::LanPcm,
            trim_pct: 100,
            auto_connect: true,
        })
        .await
        .unwrap();

    let runtime = DaemonRuntime::new(state.clone());
    let resp = runtime.handle_request(IpcRequest::Disconnect).await;
    assert!(matches!(resp, IpcResponse::Ok { .. }));

    let g = state.inner.read().await;
    assert!(
        !g.peers[0].auto_connect,
        "explicit Disconnect must clear auto_connect"
    );
}

#[tokio::test]
async fn test_connect_unknown_peer_and_self_loop_receiver_preserve_state() {
    let dir = std::env::temp_dir().join(format!("sp-audit-ipc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let state = soundpipe_daemon::state::DaemonState::new(dir.clone()).unwrap();
    let runtime = soundpipe_daemon::runtime::DaemonRuntime::new(state.clone());

    // Self-loop sink must fail BEFORE poisoning config.toml
    let resp = runtime
        .handle_request(soundpipe_proto::ipc::IpcRequest::StartReceiver {
            target_sink: Some("soundpipe_out".into()),
        })
        .await;
    assert!(
        matches!(resp, soundpipe_proto::ipc::IpcResponse::Error { ref code, .. } if code == "self_loop_blocked")
    );
    {
        let g = state.inner.read().await;
        assert_ne!(g.config.output_sink.as_deref(), Some("soundpipe_out"));
        assert!(!g.config.receiver_autostart);
    }

    // Unknown peer must fail without changing role or mutating config
    let resp2 = runtime
        .handle_request(soundpipe_proto::ipc::IpcRequest::Connect {
            peer_id: "does-not-exist".into(),
            mode: None,
            jitter_ms: None,
        })
        .await;
    assert!(
        matches!(resp2, soundpipe_proto::ipc::IpcResponse::Error { ref code, .. } if code == "peer_not_found")
    );

    // Oversized IPC line must return line_too_large and close connection cleanly (no spurious invalid_json)
    let sock = dir.join("audit.sock");
    let (sd_tx, _) = tokio::sync::watch::channel(false);
    let ipc =
        soundpipe_daemon::ipc_server::IpcServerHandle::bind(sock.clone(), runtime.clone(), sd_tx)
            .await
            .unwrap();
    let mut stream = connect_local_ipc(&sock).await.unwrap();
    let huge = format!("{}\n", "A".repeat(70_000));
    tokio::io::AsyncWriteExt::write_all(&mut stream, huge.as_bytes())
        .await
        .unwrap();
    let mut reader = tokio::io::BufReader::new(stream);
    let mut line1 = String::new();
    tokio::io::AsyncBufReadExt::read_line(&mut reader, &mut line1)
        .await
        .unwrap();
    assert!(line1.contains("line_too_large"), "got: {line1}");
    let mut line2 = String::new();
    let n2 = tokio::io::AsyncBufReadExt::read_line(&mut reader, &mut line2)
        .await
        .unwrap();
    assert_eq!(
        n2, 0,
        "server must close connection after oversized frame, got: {line2}"
    );

    ipc.shutdown();
    let _ = std::fs::remove_dir_all(&dir);
}


#[tokio::test]
async fn test_set_output_volume_while_muted_unmutes_mixer_and_state() {
    use soundpipe_daemon::runtime::DaemonRuntime;
    use soundpipe_daemon::state::DaemonState;
    use soundpipe_proto::ipc::{IpcRequest, IpcResponse};
    use tempfile::tempdir;

    let dir = tempdir().unwrap();
    let state = DaemonState::new(dir.path().to_path_buf()).unwrap();
    state.publish_output_volume(75).await;
    let runtime = DaemonRuntime::new(state.clone());

    // Mute locally
    let r1 = runtime
        .handle_request(IpcRequest::SetOutputMute { muted: true })
        .await;
    assert!(matches!(r1, IpcResponse::Ok { .. }));
    assert!(state.current_output_mute().await);
    assert!(state.mixer.lock().unwrap().is_master_muted());

    // Adjusting volume up > 0 must unmute mixer + output_muted (never stuck silent at 80%)
    let _ = runtime
        .handle_request(IpcRequest::SetOutputVolume { volume_pct: 80 })
        .await;
    assert!(
        !state.mixer.lock().unwrap().is_master_muted(),
        "mixer must unmute when output volume is raised above 0%"
    );
    assert!(
        !state.current_output_mute().await,
        "output_muted must clear when output volume is raised above 0%"
    );
}
