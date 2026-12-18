use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use soundpipe_proto::ipc::{IpcRequest, IpcResponse};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, watch, Notify};
use tokio::task::JoinHandle;

use crate::runtime::DaemonRuntime;
use crate::DaemonError;

const MAX_IPC_LINE_BYTES: usize = 65_536;
const TELEMETRY_INTERVAL: Duration = Duration::from_millis(66); // ~15 Hz

struct SubscriberGuard {
    count: Arc<AtomicUsize>,
}

impl SubscriberGuard {
    fn new(count: Arc<AtomicUsize>, notify: &Notify) -> Self {
        count.fetch_add(1, Ordering::AcqRel);
        notify.notify_one();
        Self { count }
    }
}

impl Drop for SubscriberGuard {
    fn drop(&mut self) {
        self.count.fetch_sub(1, Ordering::AcqRel);
    }
}

pub struct IpcServerHandle {
    socket_path: PathBuf,
    sub_count: Arc<AtomicUsize>,
    ticks_emitted: Arc<AtomicU64>,
    cancel_tx: watch::Sender<bool>,
    accept_task: JoinHandle<()>,
    telemetry_task: JoinHandle<()>,
}

impl IpcServerHandle {
    pub async fn bind(
        socket_path: PathBuf,
        runtime: Arc<DaemonRuntime>,
        shutdown_tx: watch::Sender<bool>,
    ) -> Result<Self, DaemonError> {
        if let Some(parent) = socket_path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        if socket_path.exists() {
            let _ = fs::remove_file(&socket_path);
        }

        let listener = UnixListener::bind(&socket_path)?;
        fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600))?;

        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        let sub_count = Arc::new(AtomicUsize::new(0));
        let ticks_emitted = Arc::new(AtomicU64::new(0));
        let sub_notify = Arc::new(Notify::new());
        let (tel_tx, _) = broadcast::channel::<String>(32);

        // On-demand 15 Hz telemetry broadcaster: 0% idle CPU when subscriber count == 0
        let tel_runtime = runtime.clone();
        let tel_subs = sub_count.clone();
        let tel_ticks = ticks_emitted.clone();
        let tel_notify = sub_notify.clone();
        let tel_tx_bg = tel_tx.clone();
        let mut tel_cancel = cancel_rx.clone();

        let telemetry_task = tokio::spawn(async move {
            loop {
                if *tel_cancel.borrow() {
                    break;
                }
                if tel_subs.load(Ordering::Acquire) == 0 {
                    tokio::select! {
                        biased;
                        _ = tel_cancel.changed() => {
                            if *tel_cancel.borrow() {
                                break;
                            }
                        }
                        _ = tel_notify.notified() => {}
                    }
                    continue;
                }

                let tick = tel_runtime.state.build_telemetry().await;
                if let Ok(mut json) = serde_json::to_string(&IpcResponse::Telemetry(Box::new(tick)))
                {
                    json.push('\n');
                    let _ = tel_tx_bg.send(json);
                    tel_ticks.fetch_add(1, Ordering::Relaxed);
                }

                tokio::select! {
                    biased;
                    _ = tel_cancel.changed() => {
                        if *tel_cancel.borrow() {
                            break;
                        }
                    }
                    _ = tokio::time::sleep(TELEMETRY_INTERVAL) => {}
                }
            }
        });

        let accept_subs = sub_count.clone();
        let accept_notify = sub_notify.clone();
        let accept_tel_tx = tel_tx.clone();
        let accept_task = tokio::spawn(async move {
            loop {
                let accepted = tokio::select! {
                    biased;
                    _ = cancel_rx.changed() => {
                        if *cancel_rx.borrow() {
                            break;
                        }
                        continue;
                    }
                    res = listener.accept() => res,
                };
                let Ok((stream, _)) = accepted else {
                    continue;
                };
                let rt = runtime.clone();
                let subs = accept_subs.clone();
                let notify = accept_notify.clone();
                let tx = accept_tel_tx.clone();
                let sd = shutdown_tx.clone();
                let mut cli_cancel = cancel_rx.clone();
                tokio::spawn(async move {
                    handle_ipc_client(stream, rt, subs, notify, tx, sd, &mut cli_cancel).await;
                });
            }
        });

        Ok(Self {
            socket_path,
            sub_count,
            ticks_emitted,
            cancel_tx,
            accept_task,
            telemetry_task,
        })
    }

    pub fn subscriber_count(&self) -> usize {
        self.sub_count.load(Ordering::Acquire)
    }

    pub fn telemetry_ticks_emitted(&self) -> u64 {
        self.ticks_emitted.load(Ordering::Relaxed)
    }

    pub fn shutdown(&self) {
        let _ = self.cancel_tx.send(true);
        self.accept_task.abort();
        self.telemetry_task.abort();
        let _ = fs::remove_file(&self.socket_path);
    }
}

impl Drop for IpcServerHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn handle_ipc_client(
    stream: UnixStream,
    runtime: Arc<DaemonRuntime>,
    sub_count: Arc<AtomicUsize>,
    sub_notify: Arc<Notify>,
    tel_tx: broadcast::Sender<String>,
    shutdown_tx: watch::Sender<bool>,
    cancel_rx: &mut watch::Receiver<bool>,
) {
    let (rd, mut wr) = stream.into_split();
    let mut reader = BufReader::new(rd);
    let mut line = String::new();

    loop {
        line.clear();
        let n = {
            let mut limited = (&mut reader).take((MAX_IPC_LINE_BYTES as u64) + 1);
            tokio::select! {
                biased;
                _ = cancel_rx.changed() => {
                    if *cancel_rx.borrow() {
                        break;
                    }
                    continue;
                }
                res = limited.read_line(&mut line) => match res {
                    Ok(n) => n,
                    Err(_) => break,
                }
            }
        };
        if n == 0 {
            break;
        }
        if line.len() > MAX_IPC_LINE_BYTES {
            let err = IpcResponse::Error {
                code: "line_too_large".into(),
                message: "IPC request exceeds 64 KiB limit".into(),
            };
            if write_json_line(&mut wr, &err).await.is_err() {
                break;
            }
            continue;
        }

        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let req: IpcRequest = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(e) => {
                let err = IpcResponse::Error {
                    code: "invalid_json".into(),
                    message: e.to_string(),
                };
                if write_json_line(&mut wr, &err).await.is_err() {
                    break;
                }
                continue;
            }
        };

        if matches!(req, IpcRequest::SubscribeTelemetry) {
            let _guard = SubscriberGuard::new(sub_count.clone(), &sub_notify);
            let mut rx = tel_tx.subscribe();
            let mut read_probe = [0u8; 16];
            loop {
                tokio::select! {
                    biased;
                    _ = cancel_rx.changed() => {
                        if *cancel_rx.borrow() {
                            return;
                        }
                    }
                    // Detect immediate client close without waiting for next tick
                    eof = tokio::io::AsyncReadExt::read(reader.get_mut(), &mut read_probe) => {
                        match eof {
                            Ok(0) | Err(_) => return,
                            Ok(_) => {}
                        }
                    }
                    tick_res = rx.recv() => match tick_res {
                        Ok(json_line) => {
                            if wr.write_all(json_line.as_bytes()).await.is_err() {
                                return;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => return,
                    }
                }
            }
        }

        let is_shutdown = matches!(req, IpcRequest::Shutdown);
        let resp = runtime.handle_request(req).await;
        if write_json_line(&mut wr, &resp).await.is_err() {
            break;
        }
        if is_shutdown {
            let _ = shutdown_tx.send(true);
            break;
        }
    }
}

async fn write_json_line<W: AsyncWriteExt + Unpin>(
    wr: &mut W,
    resp: &IpcResponse,
) -> std::io::Result<()> {
    let mut s = serde_json::to_string(resp)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    s.push('\n');
    wr.write_all(s.as_bytes()).await?;
    wr.flush().await
}
