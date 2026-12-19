use soundpipe_proto::ipc::{DaemonRole, IpcRequest, IpcResponse};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager};

use crate::DesktopState;

pub fn setup_tray(app: &AppHandle) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Open SoundPipe", true, None::<&str>)?;
    let toggle = MenuItem::with_id(app, "toggle", "Toggle Active", true, None::<&str>)?;
    let mute = MenuItem::with_id(app, "mute", "Panic Mute (Ctrl+Alt+M)", true, None::<&str>)?;
    let quit_ui = MenuItem::with_id(app, "quit_ui", "Quit UI (Keep Audio)", true, None::<&str>)?;
    let stop_all = MenuItem::with_id(app, "stop_all", "Stop Daemon & Quit", true, None::<&str>)?;

    let menu = Menu::with_items(app, &[&open, &toggle, &mute, &quit_ui, &stop_all])?;

    let mut builder = TrayIconBuilder::with_id("soundpipe-tray")
        .menu(&menu)
        .tooltip("SoundPipe - PipeWire Audio Tunnel")
        .on_menu_event(|app, event| match event.id.as_ref() {
            "open" => show_main_window(app),
            "toggle" => toggle_active_session(app),
            "mute" => {
                let ipc = app.state::<DesktopState>().ipc.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = ipc.call(&IpcRequest::ToggleOutputMute).await;
                });
            }
            "quit_ui" => app.exit(0),
            "stop_all" => {
                let ipc = app.state::<DesktopState>().ipc.clone();
                let handle = app.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = ipc.call(&IpcRequest::Shutdown).await;
                    handle.exit(0);
                });
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                toggle_window_visibility(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon().cloned() {
        builder = builder.icon(icon);
    }

    let _tray = builder.build(app)?;
    Ok(())
}

fn show_main_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
    }
    let _ = app.state::<DesktopState>().telemetry_active_tx.send(true);
}

fn toggle_window_visibility(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let visible = win.is_visible().unwrap_or(false);
        if visible {
            let _ = win.hide();
            let _ = app.state::<DesktopState>().telemetry_active_tx.send(false);
        } else {
            show_main_window(app);
        }
    }
}

fn toggle_active_session(app: &AppHandle) {
    let ipc = app.state::<DesktopState>().ipc.clone();
    tauri::async_runtime::spawn(async move {
        let Ok(IpcResponse::State(st)) = ipc.call(&IpcRequest::GetState).await else {
            return;
        };
        match st.role {
            DaemonRole::Receiver => {
                if st.receiver_running {
                    let _ = ipc.call(&IpcRequest::StopReceiver).await;
                } else {
                    let _ = ipc
                        .call(&IpcRequest::StartReceiver { target_sink: None })
                        .await;
                }
            }
            DaemonRole::Sender => {
                if st.connected_peer_id.is_some() {
                    let _ = ipc.call(&IpcRequest::Disconnect).await;
                } else if let Some(first) = st.peers.first() {
                    let _ = ipc
                        .call(&IpcRequest::Connect {
                            peer_id: first.peer_id.clone(),
                            mode: None,
                            jitter_ms: None,
                        })
                        .await;
                }
            }
        }
    });
}
