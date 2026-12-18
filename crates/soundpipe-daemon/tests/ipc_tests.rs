use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use soundpipe_daemon::ipc_server::IpcServerHandle;
use soundpipe_daemon::runtime::DaemonRuntime;
use soundpipe_daemon::state::DaemonState;
use soundpipe_proto::ipc::{DaemonRole, IpcRequest, IpcResponse};
use tempfile::tempdir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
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

    let mode = std::fs::metadata(&sock_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "IPC socket must be 0600");

    // Valid GetState returns IpcResponse::State
    let stream = UnixStream::connect(&sock_path).await.unwrap();
    let (rd, mut wr) = stream.into_split();
    let mut reader = BufReader::new(rd);

    let req_line = format!("{}\n", serde_json::to_string(&IpcRequest::GetState).unwrap());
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
        let stream = UnixStream::connect(&sock_path).await.unwrap();
        let (rd, mut wr) = stream.into_split();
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

    let stream = UnixStream::connect(&sock_path).await.unwrap();
    let (rd, mut wr) = stream.into_split();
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
            assert!(st.receiver_running, "active receiver must not be stopped by SetMode");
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
    assert!(!g.peers[0].auto_connect, "explicit Disconnect must clear auto_connect");
}
