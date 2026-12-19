use std::time::Duration;

use soundpipe_desktop::ipc_client::{ensure_daemon_running, IpcClient};
use soundpipe_proto::ipc::{IpcRequest, IpcResponse};
use soundpipe_proto::ipc_transport::LocalIpcListener;
use tempfile::tempdir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

#[cfg(unix)]
#[tokio::test]
async fn test_bootstrap_spawns_daemon_when_socket_missing() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let dir = tempdir().unwrap();
    let sock_path = dir.path().join("mock-soundpipe.sock");
    let helper = dir.path().join("mock-daemon.py");

    let script = r#"#!/usr/bin/env python3
import os, socket, sys, time
sock_path = sys.argv[sys.argv.index("--socket") + 1]
time.sleep(0.08)
if os.path.exists(sock_path):
    os.unlink(sock_path)
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.bind(sock_path)
s.listen(4)
s.settimeout(2.0)
try:
    conn, _ = s.accept()
    conn.close()
except Exception:
    pass
finally:
    s.close()
    if os.path.exists(sock_path):
        os.unlink(sock_path)
"#;
    fs::write(&helper, script).unwrap();
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).unwrap();

    ensure_daemon_running(&sock_path, &helper, Duration::from_secs(2))
        .await
        .expect("bootstrap must spawn mock daemon and wait for socket");

    let bad_sock = dir.path().join("never-created.sock");
    let noop = dir.path().join("noop.sh");
    fs::write(&noop, "#!/bin/sh\nexit 0\n").unwrap();
    fs::set_permissions(&noop, fs::Permissions::from_mode(0o755)).unwrap();

    let err = ensure_daemon_running(&bad_sock, &noop, Duration::from_millis(250))
        .await
        .unwrap_err();
    assert!(
        err.contains("never-created.sock") || err.contains("timeout") || err.contains("ready"),
        "expected descriptive bootstrap error, got: {err}"
    );
}

#[cfg(windows)]
#[tokio::test]
async fn test_bootstrap_reports_error_when_daemon_exits_early_on_windows() {
    let dir = tempdir().unwrap();
    let bad_sock = dir.path().join("never-created-win.sock");
    let noop = dir.path().join("noop.cmd");
    std::fs::write(&noop, "@echo off\r\nexit /b 0\r\n").unwrap();

    let err = ensure_daemon_running(&bad_sock, &noop, Duration::from_millis(400))
        .await
        .unwrap_err();
    assert!(
        err.contains("exited") || err.contains("timeout") || err.contains("ready"),
        "expected descriptive Windows bootstrap error, got: {err}"
    );
}

async fn spawn_mock_ipc_once(
    sock_path: std::path::PathBuf,
    reply_msg: &'static str,
) -> tokio::task::JoinHandle<()> {
    let mut listener = LocalIpcListener::bind(&sock_path).unwrap();
    tokio::spawn(async move {
        if let Ok(stream) = listener.accept().await {
            let (rd, mut wr) = tokio::io::split(stream);
            let mut reader = BufReader::new(rd);
            let mut line = String::new();
            if reader.read_line(&mut line).await.unwrap_or(0) > 0 {
                let resp = IpcResponse::Ok {
                    message: reply_msg.to_string(),
                };
                let payload = format!("{}\n", serde_json::to_string(&resp).unwrap());
                let _ = wr.write_all(payload.as_bytes()).await;
                let _ = wr.flush().await;
            }
        }
    })
}

#[tokio::test]
async fn test_ipc_client_reconnects_after_daemon_restart() {
    let dir = tempdir().unwrap();
    let sock_path = dir.path().join("restart.sock");

    let t1 = spawn_mock_ipc_once(sock_path.clone(), "gen-1").await;
    let client = IpcClient::new(sock_path.clone());
    let r1 = client.call(&IpcRequest::StopPairing).await.unwrap();
    assert!(matches!(r1, IpcResponse::Ok { ref message } if message == "gen-1"));
    t1.await.unwrap();

    let t2 = spawn_mock_ipc_once(sock_path.clone(), "gen-2").await;
    let r2 = client.call(&IpcRequest::StopPairing).await.unwrap();
    assert!(matches!(r2, IpcResponse::Ok { ref message } if message == "gen-2"));
    t2.await.unwrap();
}

#[test]
fn test_developer_url_is_allowlisted() {
    assert_eq!(
        soundpipe_desktop::DEVELOPER_URL,
        "https://megapass.web.id/teknisi/"
    );
}


#[tokio::test]
async fn test_panic_mute_hotkey_dispatch_sends_toggle_and_respects_enabled_flag() {
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    let dir = tempdir().unwrap();
    let sock_path = dir.path().join("hotkey-mute.sock");
    let enabled = Arc::new(AtomicBool::new(false));
    let client = IpcClient::new(sock_path.clone());

    // Disabled -> must not send any IPC request
    assert!(!soundpipe_desktop::dispatch_panic_mute_hotkey(&client, &enabled).await);

    // Enabled -> sends ToggleOutputMute over IPC
    enabled.store(true, std::sync::atomic::Ordering::Relaxed);
    let mut listener = LocalIpcListener::bind(&sock_path).unwrap();
    let srv = tokio::spawn(async move {
        let stream = listener.accept().await.unwrap();
        let (rd, mut wr) = tokio::io::split(stream);
        let mut reader = BufReader::new(rd);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        let req: IpcRequest = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(req, IpcRequest::ToggleOutputMute);
        let resp = IpcResponse::Ok {
            message: "output muted".into(),
        };
        let payload = format!("{}\n", serde_json::to_string(&resp).unwrap());
        wr.write_all(payload.as_bytes()).await.unwrap();
        wr.flush().await.unwrap();
    });

    assert!(soundpipe_desktop::dispatch_panic_mute_hotkey(&client, &enabled).await);
    srv.await.unwrap();
}
