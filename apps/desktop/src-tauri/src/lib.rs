pub mod ipc_client;
pub mod tray;

use std::time::Duration;

use soundpipe_proto::config::default_socket_path;
use soundpipe_proto::ipc::{IpcRequest, IpcResponse};
use tauri::WindowEvent;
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

#[tauri::command]
fn set_telemetry_active(state: tauri::State<'_, DesktopState>, active: bool) {
    let _ = state.telemetry_active_tx.send(active);
}

pub fn run() {
    let socket_path = default_socket_path();
    let ipc = IpcClient::new(socket_path.clone());
    let (telemetry_active_tx, telemetry_active_rx) = watch::channel(true);

    tauri::Builder::default()
        .manage(DesktopState {
            ipc,
            telemetry_active_tx: telemetry_active_tx.clone(),
        })
        .invoke_handler(tauri::generate_handler![ipc_call, set_telemetry_active])
        .setup(move |app| {
            let handle = app.handle().clone();
            let sock = socket_path.clone();
            let rx = telemetry_active_rx.clone();

            tauri::async_runtime::spawn(async move {
                let daemon_bin = resolve_daemon_binary();
                let _ = ensure_daemon_running(&sock, &daemon_bin, Duration::from_secs(3)).await;
                spawn_telemetry_bridge(sock, handle, rx);
            });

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
}
