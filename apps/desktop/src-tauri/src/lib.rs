pub mod ipc_client;
pub mod tray;

use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream as StdUnixStream;
use std::path::PathBuf;
use std::time::Duration;

use soundpipe_proto::config::default_socket_path;
use soundpipe_proto::ipc::{IpcRequest, IpcResponse};
use tauri::{Manager, WindowEvent};
use tokio::io::{AsyncBufReadExt, AsyncReadExt};
use tokio::net::UnixListener;
use tokio::sync::watch;

use crate::ipc_client::{
    ensure_daemon_running, resolve_daemon_binary, spawn_telemetry_bridge, IpcClient,
};

pub struct DesktopState {
    pub ipc: IpcClient,
    pub telemetry_active_tx: watch::Sender<bool>,
}

#[tauri::command]
async fn ipc_call(
    state: tauri::State<'_, DesktopState>,
    req: IpcRequest,
) -> Result<IpcResponse, String> {
    match state.ipc.call(&req).await {
        Ok(resp) => Ok(resp),
        Err(first_err) => {
            let daemon_bin = resolve_daemon_binary();
            if ensure_daemon_running(
                state.ipc.socket_path(),
                &daemon_bin,
                Duration::from_secs(3),
            )
            .await
            .is_ok()
            {
                state.ipc.call(&req).await
            } else {
                Err(first_err)
            }
        }
    }
}

pub const DEVELOPER_URL: &str = "https://megapass.web.id/teknisi/";

#[tauri::command]
fn set_telemetry_active(state: tauri::State<'_, DesktopState>, active: bool) {
    let _ = state.telemetry_active_tx.send(active);
}

#[tauri::command]
fn open_developer_url() -> Result<(), String> {
    #[cfg(target_os = "linux")]
    let mut cmd = {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(DEVELOPER_URL);
        c
    };
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = std::process::Command::new("open");
        c.arg(DEVELOPER_URL);
        c
    };
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", "start", "", DEVELOPER_URL]);
        c
    };
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("failed to open developer page: {e}"))
}

fn gui_wakeup_socket_path() -> PathBuf {
    let base = default_socket_path();
    base.parent()
        .map(|p| p.join("soundpipe-gui.sock"))
        .unwrap_or_else(|| PathBuf::from("/tmp/soundpipe-gui.sock"))
}

fn try_focus_existing_gui(sock: &PathBuf) -> bool {
    if let Ok(mut stream) = StdUnixStream::connect(sock) {
        let _ = stream.set_write_timeout(Some(Duration::from_secs(1)));
        let _ = stream.write_all(b"show\n");
        let _ = stream.flush();
        return true;
    }
    false
}

pub fn run() {
    let start_minimized = std::env::args().any(|a| a == "--minimized" || a == "--tray");
    let gui_sock = gui_wakeup_socket_path();
    if !start_minimized && try_focus_existing_gui(&gui_sock) {
        return;
    }
    if start_minimized && StdUnixStream::connect(&gui_sock).is_ok() {
        return;
    }

    let socket_path = default_socket_path();
    let ipc = IpcClient::new(socket_path.clone());
    let (telemetry_active_tx, telemetry_active_rx) = watch::channel(!start_minimized);

    let cleanup_sock = gui_sock.clone();
    tauri::Builder::default()
        .manage(DesktopState {
            ipc,
            telemetry_active_tx: telemetry_active_tx.clone(),
        })
        .invoke_handler(tauri::generate_handler![ipc_call, set_telemetry_active, open_developer_url])
        .setup(move |app| {
            let handle = app.handle().clone();
            let sock = socket_path.clone();
            let rx = telemetry_active_rx.clone();

            tauri::async_runtime::spawn(async move {
                let daemon_bin = resolve_daemon_binary();
                let _ = ensure_daemon_running(&sock, &daemon_bin, Duration::from_secs(3)).await;
                spawn_telemetry_bridge(sock, handle, rx);
            });

            // Single-instance wake-up listener: clicking app icon again restores tray window
            let wake_handle = app.handle().clone();
            let wake_sock = gui_sock.clone();
            tauri::async_runtime::spawn(async move {
                if wake_sock.exists() {
                    let _ = fs::remove_file(&wake_sock);
                }
                if let Ok(listener) = UnixListener::bind(&wake_sock) {
                    let _ = fs::set_permissions(&wake_sock, fs::Permissions::from_mode(0o600));
                    while let Ok((stream, _)) = listener.accept().await {
                        let mut br = tokio::io::BufReader::new(stream).take(64);
                        let mut line = String::new();
                        if tokio::time::timeout(Duration::from_secs(1), br.read_line(&mut line))
                            .await
                            .ok()
                            .and_then(Result::ok)
                            .unwrap_or(0)
                            > 0
                        {
                            if let Some(win) = wake_handle.get_webview_window("main") {
                                let _ = win.show();
                                let _ = win.unminimize();
                                let _ = win.set_focus();
                            }
                            let _ = wake_handle
                                .state::<DesktopState>()
                                .telemetry_active_tx
                                .send(true);
                        }
                    }
                }
            });

            if start_minimized {
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.hide();
                }
            }
            let _ = tray::setup_tray(app.handle());
            Ok(())
        })
        .on_window_event(move |window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
                let _ = telemetry_active_tx.send(false);
            }
        })
        .run(tauri::generate_context!())
        .expect("error running SoundPipe desktop application");

    let _ = fs::remove_file(cleanup_sock);
}
