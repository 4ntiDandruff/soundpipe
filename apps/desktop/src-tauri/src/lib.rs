pub mod ipc_client;
pub mod tray;

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use soundpipe_proto::config::default_socket_path;
use soundpipe_proto::ipc::{IpcRequest, IpcResponse};
use soundpipe_proto::ipc_transport::{
    cleanup_stale_endpoint, derived_gui_wakeup_path, probe_local_ipc_sync, send_one_way_sync,
    LocalIpcListener,
};
use tauri::{Emitter, Manager, WindowEvent};
use tauri_plugin_global_shortcut::{Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState};
use tokio::io::{AsyncBufReadExt, AsyncReadExt};
use tokio::sync::watch;

use crate::ipc_client::{
    ensure_daemon_running, resolve_daemon_binary, spawn_telemetry_bridge, IpcClient,
};

pub struct DesktopState {
    pub ipc: IpcClient,
    pub telemetry_active_tx: watch::Sender<bool>,
    pub panic_mute_hotkey_enabled: Arc<AtomicBool>,
}

pub async fn dispatch_panic_mute_hotkey(ipc: &IpcClient, enabled: &AtomicBool) -> bool {
    if !enabled.load(Ordering::Relaxed) {
        return false;
    }
    ipc.call(&IpcRequest::ToggleOutputMute).await.is_ok()
}

#[tauri::command]
async fn ipc_call(
    state: tauri::State<'_, DesktopState>,
    req: IpcRequest,
) -> Result<IpcResponse, String> {
    let res = match state.ipc.call(&req).await {
        Ok(resp) => Ok(resp),
        Err(first_err) => {
            let daemon_bin = resolve_daemon_binary();
            if ensure_daemon_running(state.ipc.socket_path(), &daemon_bin, Duration::from_secs(3))
                .await
                .is_ok()
            {
                state.ipc.call(&req).await
            } else {
                Err(first_err)
            }
        }
    };
    if let Ok(IpcResponse::State(ref st)) = res {
        state
            .panic_mute_hotkey_enabled
            .store(st.config.panic_mute_hotkey_enabled, Ordering::Relaxed);
    }
    res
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
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", "start", "", DEVELOPER_URL])
            .creation_flags(CREATE_NO_WINDOW);
        c
    };
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("failed to open developer page: {e}"))
}

fn try_focus_existing_gui(sock: &Path) -> bool {
    send_one_way_sync(sock, b"show\n")
}

pub fn run() {
    let start_minimized = std::env::args().any(|a| a == "--minimized" || a == "--tray");
    let socket_path = default_socket_path();
    let gui_sock = derived_gui_wakeup_path(&socket_path);
    if !start_minimized && try_focus_existing_gui(&gui_sock) {
        return;
    }
    if start_minimized && probe_local_ipc_sync(&gui_sock) {
        return;
    }

    let ipc = IpcClient::new(socket_path.clone());
    let (telemetry_active_tx, telemetry_active_rx) = watch::channel(!start_minimized);
    let panic_mute_hotkey_enabled = Arc::new(AtomicBool::new(true));

    let cleanup_sock = gui_sock.clone();
    tauri::Builder::default()
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, _shortcut, event| {
                    if event.state() != ShortcutState::Pressed {
                        return;
                    }
                    let st = app.state::<DesktopState>();
                    let ipc_bg = st.ipc.clone();
                    let enabled_bg = st.panic_mute_hotkey_enabled.clone();
                    let app_bg = app.clone();
                    tauri::async_runtime::spawn(async move {
                        if dispatch_panic_mute_hotkey(&ipc_bg, &enabled_bg).await {
                            let _ = app_bg.emit("output-mute-toggled", true);
                        }
                    });
                })
                .build(),
        )
        .manage(DesktopState {
            ipc,
            telemetry_active_tx: telemetry_active_tx.clone(),
            panic_mute_hotkey_enabled: panic_mute_hotkey_enabled.clone(),
        })
        .invoke_handler(tauri::generate_handler![
            ipc_call,
            set_telemetry_active,
            open_developer_url
        ])
        .setup(move |app| {
            let handle = app.handle().clone();
            let sock = socket_path.clone();
            let rx = telemetry_active_rx.clone();

            let hotkey_flag = panic_mute_hotkey_enabled.clone();
            tauri::async_runtime::spawn(async move {
                let daemon_bin = resolve_daemon_binary();
                let _ = ensure_daemon_running(&sock, &daemon_bin, Duration::from_secs(3)).await;
                let init_ipc = IpcClient::new(sock.clone());
                if let Ok(IpcResponse::State(st)) = init_ipc.call(&IpcRequest::GetState).await {
                    hotkey_flag.store(st.config.panic_mute_hotkey_enabled, Ordering::Relaxed);
                }
                spawn_telemetry_bridge(sock, handle, rx);
            });

            // Register global Ctrl+Alt+M panic mute shortcut with graceful fallback on Wayland/headless
            let panic_shortcut = Shortcut::new(Some(Modifiers::CONTROL | Modifiers::ALT), Code::KeyM);
            if let Err(err) = app.global_shortcut().register(panic_shortcut) {
                eprintln!("soundpipe: global hotkey Ctrl+Alt+M unavailable ({err}); tray and UI mute remain active");
            }

            // Single-instance wake-up listener: clicking app icon again restores tray window
            let wake_handle = app.handle().clone();
            let wake_sock = gui_sock.clone();
            tauri::async_runtime::spawn(async move {
                if let Ok(mut listener) = LocalIpcListener::bind(&wake_sock) {
                    while let Ok(stream) = listener.accept().await {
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

    cleanup_stale_endpoint(&cleanup_sock);
}
