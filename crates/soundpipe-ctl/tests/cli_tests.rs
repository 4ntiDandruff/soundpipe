use std::process::Command;

use soundpipe_daemon::ipc_server::IpcServerHandle;
use soundpipe_daemon::runtime::DaemonRuntime;
use soundpipe_daemon::state::DaemonState;
use soundpipe_proto::ipc::IpcResponse;
use tempfile::tempdir;
use tokio::sync::watch;

#[tokio::test]
async fn test_cli_status_json_output() {
    let dir = tempdir().unwrap();
    let sock_path = dir.path().join("soundpipe-cli.sock");
    let state = DaemonState::new(dir.path().to_path_buf()).unwrap();
    let runtime = DaemonRuntime::new(state);
    let (shutdown_tx, _) = watch::channel(false);

    let srv = IpcServerHandle::bind(sock_path.clone(), runtime, shutdown_tx)
        .await
        .unwrap();

    let bin = env!("CARGO_BIN_EXE_soundpipe-ctl");
    let sock_str = sock_path.to_string_lossy().to_string();
    let out = tokio::task::spawn_blocking(move || {
        Command::new(bin)
            .args(["--socket", &sock_str, "status", "--json"])
            .output()
            .expect("run soundpipe-ctl")
    })
    .await
    .unwrap();

    assert!(
        out.status.success(),
        "soundpipe-ctl exited with {}: stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: IpcResponse =
        serde_json::from_slice(&out.stdout).expect("valid IpcResponse JSON");
    assert!(matches!(parsed, IpcResponse::State(_)));

    srv.shutdown();
}

#[test]
fn test_cli_rejects_trim_over_100_and_invalid_start_receiver_flags() {
    let bin = env!("CARGO_BIN_EXE_soundpipe-ctl");
    let out1 = std::process::Command::new(bin)
        .args(["trim", "1", "150"])
        .output()
        .expect("run trim 150");
    assert_eq!(out1.status.code(), Some(2));

    let out2 = std::process::Command::new(bin)
        .args(["start-receiver", "--sink"])
        .output()
        .expect("run start-receiver --sink");
    assert_eq!(out2.status.code(), Some(2));
}
