use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use soundpipe_proto::ipc::{IpcRequest, IpcResponse};
use soundpipe_proto::ipc_transport::{connect_local_ipc, LocalStream};
use tauri::{AppHandle, Emitter};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, ReadHalf, WriteHalf};
use tokio::process::Command;
use tokio::sync::{watch, Mutex};

#[cfg(target_os = "linux")]
fn systemd_user_unit_installed() -> bool {
    if Path::new("/usr/lib/systemd/user/soundpiped.service").exists()
        || Path::new("/etc/systemd/user/soundpiped.service").exists()
        || Path::new("/usr/local/lib/systemd/user/soundpiped.service").exists()
    {
        return true;
    }
    let config_dir = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")));
    config_dir
        .map(|dir| dir.join("systemd/user/soundpiped.service").exists())
        .unwrap_or(false)
}

pub async fn ensure_daemon_running(
    socket_path: &Path,
    spawn_cmd: &Path,
    timeout: Duration,
) -> Result<(), String> {
    if connect_local_ipc(socket_path).await.is_ok() {
        return Ok(());
    }

    let deadline = Instant::now() + timeout;

    #[cfg(target_os = "linux")]
    if spawn_cmd == Path::new("/usr/bin/soundpiped") && systemd_user_unit_installed() {
        let systemctl_started = tokio::time::timeout(
            timeout,
            Command::new("systemctl")
                .args(["--user", "start", "soundpiped.service"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status(),
        )
        .await
        .ok()
        .and_then(Result::ok)
        .map(|status| status.success())
        .unwrap_or(false);
        if systemctl_started {
            loop {
                if connect_local_ipc(socket_path).await.is_ok() {
                    return Ok(());
                }
                if Instant::now() >= deadline {
                    return Err(format!(
                        "timeout waiting for soundpiped.service socket '{}' to become ready within {}ms",
                        socket_path.display(),
                        timeout.as_millis()
                    ));
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
    }

    let mut cmd = Command::new(spawn_cmd);
    cmd.arg("--socket")
        .arg(socket_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());

    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn daemon '{}': {e}", spawn_cmd.display()))?;

    loop {
        if connect_local_ipc(socket_path).await.is_ok() {
            return Ok(());
        }
        if let Ok(Some(status)) = child.try_wait() {
            if connect_local_ipc(socket_path).await.is_ok() {
                return Ok(());
            }
            return Err(format!(
                "daemon '{}' exited with {status} before socket '{}' became ready",
                spawn_cmd.display(),
                socket_path.display()
            ));
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "timeout waiting for daemon socket '{}' to become ready within {}ms",
                socket_path.display(),
                timeout.as_millis()
            ));
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

pub fn resolve_daemon_binary() -> PathBuf {
    let bin_name = if cfg!(windows) {
        "soundpiped.exe"
    } else {
        "soundpiped"
    };
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(bin_name);
            if sibling.exists() {
                return sibling;
            }
        }
    }
    #[cfg(not(windows))]
    {
        let sys_bin = PathBuf::from("/usr/bin/soundpiped");
        if sys_bin.exists() {
            return sys_bin;
        }
    }
    PathBuf::from(bin_name)
}

struct IpcConn {
    reader: BufReader<ReadHalf<LocalStream>>,
    writer: WriteHalf<LocalStream>,
}

#[derive(Clone)]
pub struct IpcClient {
    socket_path: PathBuf,
    conn: Arc<Mutex<Option<IpcConn>>>,
}

impl IpcClient {
    pub fn new(socket_path: PathBuf) -> Self {
        Self {
            socket_path,
            conn: Arc::new(Mutex::new(None)),
        }
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub async fn call(&self, req: &IpcRequest) -> Result<IpcResponse, String> {
        let mut payload =
            serde_json::to_string(req).map_err(|e| format!("serialize IPC request: {e}"))?;
        payload.push('\n');

        let call_timeout = match req {
            IpcRequest::PairWithServer { .. } => Duration::from_secs(15),
            _ => Duration::from_secs(6),
        };
        let mut guard = self.conn.lock().await;
        for attempt in 0..2 {
            let reused = guard.is_some();
            if guard.is_none() {
                let stream = connect_local_ipc(&self.socket_path)
                    .await
                    .map_err(|e| format!("connect to '{}': {e}", self.socket_path.display()))?;
                let (rd, wr) = tokio::io::split(stream);
                *guard = Some(IpcConn {
                    reader: BufReader::new(rd),
                    writer: wr,
                });
            }

            let res = {
                let conn = guard.as_mut().expect("connection initialized");
                send_and_recv(conn, payload.as_bytes(), call_timeout).await
            };

            match res {
                Ok(resp) => return Ok(resp),
                Err(e) if attempt == 0 && reused && !e.contains("timed out") => {
                    *guard = None;
                    continue;
                }
                Err(e) => {
                    *guard = None;
                    return Err(e);
                }
            }
        }
        Err("IPC call failed after reconnect attempt".into())
    }
}

async fn send_and_recv(
    conn: &mut IpcConn,
    bytes: &[u8],
    timeout_dur: Duration,
) -> Result<IpcResponse, String> {
    let io_future = async {
        conn.writer
            .write_all(bytes)
            .await
            .map_err(|e| format!("IPC write failed: {e}"))?;
        conn.writer
            .flush()
            .await
            .map_err(|e| format!("IPC flush failed: {e}"))?;

        let mut line = String::new();
        let n = conn
            .reader
            .read_line(&mut line)
            .await
            .map_err(|e| format!("IPC read failed: {e}"))?;
        if n == 0 {
            return Err("IPC connection closed by daemon".into());
        }
        serde_json::from_str(&line).map_err(|e| format!("invalid IPC response: {e}"))
    };

    tokio::time::timeout(timeout_dur, io_future)
        .await
        .map_err(|_| format!("IPC call timed out after {}s", timeout_dur.as_secs()))?
}

pub fn spawn_telemetry_bridge(
    socket_path: PathBuf,
    app: AppHandle,
    mut active_rx: watch::Receiver<bool>,
) {
    tauri::async_runtime::spawn(async move {
        loop {
            if !*active_rx.borrow() {
                if active_rx.changed().await.is_err() {
                    break;
                }
                continue;
            }

            let stream = match connect_local_ipc(&socket_path).await {
                Ok(s) => s,
                Err(_) => {
                    let _ = app.emit_to("main", "daemon-status", "reconnecting");
                    let daemon_bin = resolve_daemon_binary();
                    let _ =
                        ensure_daemon_running(&socket_path, &daemon_bin, Duration::from_secs(2))
                            .await;
                    tokio::select! {
                        _ = active_rx.changed() => {}
                        _ = tokio::time::sleep(Duration::from_millis(750)) => {}
                    }
                    continue;
                }
            };

            let (rd, mut wr) = tokio::io::split(stream);
            let sub_line = format!(
                "{}\n",
                serde_json::to_string(&IpcRequest::SubscribeTelemetry).expect("serialize sub")
            );
            if wr.write_all(sub_line.as_bytes()).await.is_err() {
                continue;
            }
            let _ = app.emit_to("main", "daemon-status", "connected");

            let mut reader = BufReader::new(rd);
            let mut line = String::new();
            loop {
                line.clear();
                tokio::select! {
                    biased;
                    changed = active_rx.changed() => {
                        if changed.is_err() || !*active_rx.borrow() {
                            break;
                        }
                    }
                    read_res = reader.read_line(&mut line) => {
                        match read_res {
                            Ok(0) | Err(_) => {
                                let _ = app.emit_to("main", "daemon-status", "reconnecting");
                                break;
                            }
                            Ok(_) => {
                                if let Ok(IpcResponse::Telemetry(tick)) = serde_json::from_str(&line) {
                                    let _ = app.emit_to("main", "telemetry-tick", &*tick);
                                }
                            }
                        }
                    }
                }
            }
        }
    });
}
