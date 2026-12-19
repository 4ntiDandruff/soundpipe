use std::path::PathBuf;

use soundpipe_daemon::ipc_server::IpcServerHandle;
use soundpipe_daemon::runtime::DaemonRuntime;
use soundpipe_daemon::state::DaemonState;
use soundpipe_proto::config::{default_config_dir, default_socket_path};
use soundpipe_proto::ipc_transport::connect_local_ipc;
use tokio::sync::watch;

struct DaemonArgs {
    socket_path: PathBuf,
    config_dir: PathBuf,
}

fn parse_args() -> Result<DaemonArgs, String> {
    let mut socket_path = default_socket_path();
    let mut config_dir = default_config_dir();
    let mut args = std::env::args().skip(1);

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--socket" => {
                socket_path = PathBuf::from(args.next().ok_or("missing value for --socket")?);
            }
            "--config-dir" => {
                config_dir = PathBuf::from(args.next().ok_or("missing value for --config-dir")?);
            }
            "-h" | "--help" => {
                println!(
                    "soundpiped {} - headless PipeWire audio tunnel daemon\n\
                     Usage: soundpiped [--socket PATH] [--config-dir PATH]",
                    env!("CARGO_PKG_VERSION")
                );
                std::process::exit(0);
            }
            other => return Err(format!("unknown option: {other}")),
        }
    }

    Ok(DaemonArgs {
        socket_path,
        config_dir,
    })
}

#[tokio::main]
async fn main() {
    let args = match parse_args() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("soundpiped: {e}");
            std::process::exit(2);
        }
    };

    if connect_local_ipc(&args.socket_path).await.is_ok() {
        eprintln!(
            "soundpiped: another instance is already listening on {}",
            args.socket_path.display()
        );
        std::process::exit(1);
    }

    let state = match DaemonState::new(args.config_dir) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("soundpiped: failed to load state: {e}");
            std::process::exit(1);
        }
    };
    let runtime = DaemonRuntime::new(state);
    runtime.start_discovery().await;

    let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
    let ipc =
        match IpcServerHandle::bind(args.socket_path.clone(), runtime.clone(), shutdown_tx).await {
            Ok(h) => h,
            Err(e) => {
                eprintln!("soundpiped: failed to bind IPC socket: {e}");
                std::process::exit(1);
            }
        };

    // Zero-touch boot resume: retry up to 12x while PipeWire/WirePlumber finishes cold-boot init
    let boot_rt = runtime.clone();
    tokio::spawn(async move {
        let (boot_role, boot_rx, boot_sink, auto_peer) = {
            let guard = boot_rt.state.inner.read().await;
            (
                guard.config.role,
                guard.config.receiver_autostart,
                guard.config.output_sink.clone(),
                guard
                    .peers
                    .iter()
                    .find(|p| p.auto_connect)
                    .map(|p| p.peer_id.clone()),
            )
        };
        for attempt in 0..12u32 {
            let resp = if boot_role == soundpipe_proto::ipc::DaemonRole::Receiver && boot_rx {
                Some(
                    boot_rt
                        .handle_request(soundpipe_proto::ipc::IpcRequest::StartReceiver {
                            target_sink: boot_sink.clone(),
                        })
                        .await,
                )
            } else if boot_role == soundpipe_proto::ipc::DaemonRole::Sender {
                if let Some(ref peer_id) = auto_peer {
                    Some(
                        boot_rt
                            .handle_request(soundpipe_proto::ipc::IpcRequest::Connect {
                                peer_id: peer_id.clone(),
                                mode: None,
                                jitter_ms: None,
                            })
                            .await,
                    )
                } else {
                    None
                }
            } else {
                None
            };
            match resp {
                None | Some(soundpipe_proto::ipc::IpcResponse::State(_)) => break,
                Some(_) if attempt < 11 => {
                    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                }
                Some(_) => break,
            }
        }
    });

    #[cfg(unix)]
    let mut sigterm =
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();

    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = async {
            #[cfg(unix)]
            {
                if let Some(ref mut s) = sigterm {
                    s.recv().await;
                } else {
                    std::future::pending::<()>().await;
                }
            }
            #[cfg(not(unix))]
            {
                std::future::pending::<()>().await;
            }
        } => {}
        _ = shutdown_rx.changed() => {}
    }

    runtime.shutdown().await;
    ipc.shutdown();
}
