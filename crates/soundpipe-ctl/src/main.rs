use std::path::{Path, PathBuf};
use std::time::Duration;

use soundpipe_proto::config::default_socket_path;
use soundpipe_proto::ipc::{DaemonRole, IpcRequest, IpcResponse, TransportMode};
use soundpipe_proto::ipc_transport::send_request_sync;

fn usage() {
    println!(
        "soundpipe-ctl {} - control CLI for soundpiped\n\n\
         Usage: soundpipe-ctl [--socket PATH] [--json] <command> [args]\n\n\
         Commands:\n  \
           status\n  \
           mode <sender|receiver>\n  \
           start-receiver [--sink NAME]\n  \
           stop-receiver\n  \
           pair [start|stop|--pin PIN --addr HOST:PORT]\n  \
           connect <peer-id> [--mode lan-pcm|wan-opus] [--jitter MS]\n  \
           disconnect\n  \
           trim <sender-id> <0..100>\n  \
           mute <sender-id> <on|off>\n  \
           volume <0..100>\n  \
           mute-output <on|off|toggle>\n  \
           peers\n  \
           revoke <peer-id>\n  \
           undo-revoke <peer-id>\n  \
           sinks\n  \
           gain-guard [fix <bypass_easyeffects|lock_unity|unmute_sender>]\n  \
           bt-sbc-xq <device-name>\n  \
           test-tone\n  \
           shutdown",
        env!("CARGO_PKG_VERSION")
    );
}

fn send_request(socket: &Path, req: &IpcRequest) -> Result<IpcResponse, String> {
    let mut line = serde_json::to_string(req).map_err(|e| e.to_string())?;
    line.push('\n');
    let resp_line = send_request_sync(socket, &line, Duration::from_secs(15))?;
    serde_json::from_str(&resp_line).map_err(|e| format!("invalid daemon response: {e}"))
}

fn parse_mode(s: &str) -> Result<TransportMode, String> {
    match s {
        "lan-pcm" | "lan_pcm" | "pcm" => Ok(TransportMode::LanPcm),
        "wan-opus" | "wan_opus" | "opus" => Ok(TransportMode::WanOpus),
        other => Err(format!("unknown transport mode: {other}")),
    }
}

fn main() {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    if raw_args.is_empty() {
        usage();
        std::process::exit(0);
    }

    let mut socket = default_socket_path();
    let mut json_output = false;
    let mut pos = Vec::new();
    let mut i = 0;

    while i < raw_args.len() {
        match raw_args[i].as_str() {
            "--socket" => {
                i += 1;
                if i >= raw_args.len() {
                    eprintln!("soundpipe-ctl: missing value for --socket");
                    std::process::exit(2);
                }
                socket = PathBuf::from(&raw_args[i]);
            }
            "--json" => json_output = true,
            "-h" | "--help" => {
                usage();
                std::process::exit(0);
            }
            _ => pos.push(raw_args[i].clone()),
        }
        i += 1;
    }

    if pos.is_empty() {
        usage();
        std::process::exit(0);
    }

    let req = match build_request(&pos) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("soundpipe-ctl: {e}");
            std::process::exit(2);
        }
    };

    let resp = match send_request(&socket, &req) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("soundpipe-ctl: {e}");
            std::process::exit(1);
        }
    };

    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&resp).expect("serialize response")
        );
    } else {
        print_human(&pos[0], &resp);
    }

    if matches!(resp, IpcResponse::Error { .. }) {
        std::process::exit(1);
    }
}

fn build_request(args: &[String]) -> Result<IpcRequest, String> {
    match args[0].as_str() {
        "status" | "peers" => Ok(IpcRequest::GetState),
        "mode" => {
            let role = match args.get(1).map(String::as_str) {
                Some("sender") => DaemonRole::Sender,
                Some("receiver") => DaemonRole::Receiver,
                _ => return Err("usage: mode <sender|receiver>".into()),
            };
            Ok(IpcRequest::SetMode { role })
        }
        "start-receiver" => {
            let mut sink = None;
            let mut idx = 1;
            while idx < args.len() {
                match args[idx].as_str() {
                    "--sink" => {
                        idx += 1;
                        let val = args.get(idx).cloned().ok_or("missing value for --sink")?;
                        sink = Some(val);
                    }
                    other => return Err(format!("unknown start-receiver flag: {other}")),
                }
                idx += 1;
            }
            Ok(IpcRequest::StartReceiver { target_sink: sink })
        }
        "stop-receiver" => Ok(IpcRequest::StopReceiver),
        "pair" => {
            if args.len() == 1 || args.get(1).map(String::as_str) == Some("start") {
                return Ok(IpcRequest::StartPairing);
            }
            if args.get(1).map(String::as_str) == Some("stop") {
                return Ok(IpcRequest::StopPairing);
            }
            let mut pin = None;
            let mut addr = None;
            let mut idx = 1;
            while idx < args.len() {
                match args[idx].as_str() {
                    "--pin" => {
                        idx += 1;
                        pin = args.get(idx).cloned();
                    }
                    "--addr" => {
                        idx += 1;
                        addr = args.get(idx).cloned();
                    }
                    v if addr.is_none() => addr = Some(v.to_string()),
                    v if pin.is_none() => pin = Some(v.to_string()),
                    other => return Err(format!("unexpected pair arg: {other}")),
                }
                idx += 1;
            }
            let (Some(addr), Some(pin)) = (addr, pin) else {
                return Err("usage: pair [start|stop|--pin PIN --addr HOST:PORT]".into());
            };
            Ok(IpcRequest::PairWithServer { addr, pin })
        }
        "connect" => {
            let peer_id = args
                .get(1)
                .cloned()
                .ok_or("usage: connect <peer-id> [--mode lan-pcm|wan-opus] [--jitter MS]")?;
            let mut mode = None;
            let mut jitter_ms = None;
            let mut idx = 2;
            while idx < args.len() {
                match args[idx].as_str() {
                    "--mode" => {
                        idx += 1;
                        let m = args.get(idx).ok_or("missing --mode value")?;
                        mode = Some(parse_mode(m)?);
                    }
                    "--jitter" => {
                        idx += 1;
                        let j = args.get(idx).ok_or("missing --jitter value")?;
                        jitter_ms = Some(
                            j.parse::<u16>()
                                .map_err(|_| "invalid --jitter value".to_string())?,
                        );
                    }
                    other => return Err(format!("unknown connect flag: {other}")),
                }
                idx += 1;
            }
            Ok(IpcRequest::Connect {
                peer_id,
                mode,
                jitter_ms,
            })
        }
        "disconnect" => Ok(IpcRequest::Disconnect),
        "trim" => {
            let sender_id = args
                .get(1)
                .and_then(|s| s.parse::<u32>().ok())
                .ok_or("usage: trim <sender-id> <0..100>")?;
            let trim_pct = args
                .get(2)
                .and_then(|s| s.parse::<u8>().ok())
                .filter(|&v| v <= 100)
                .ok_or("usage: trim <sender-id> <0..100>")?;
            Ok(IpcRequest::SetSenderTrim {
                sender_id,
                trim_pct,
            })
        }
        "mute" => {
            let sender_id = args
                .get(1)
                .and_then(|s| s.parse::<u32>().ok())
                .ok_or("usage: mute <sender-id> <on|off>")?;
            let muted = match args.get(2).map(String::as_str) {
                Some("on" | "true" | "1") => true,
                Some("off" | "false" | "0") => false,
                _ => return Err("usage: mute <sender-id> <on|off>".into()),
            };
            Ok(IpcRequest::SetSenderMute { sender_id, muted })
        }
        "volume" => {
            let volume_pct = args
                .get(1)
                .and_then(|s| s.parse::<u8>().ok())
                .filter(|&v| v <= 100)
                .ok_or("usage: volume <0..100>")?;
            Ok(IpcRequest::SetOutputVolume { volume_pct })
        }
        "mute-output" => match args.get(1).map(String::as_str) {
            Some("on" | "true" | "1") => Ok(IpcRequest::SetOutputMute { muted: true }),
            Some("off" | "false" | "0") => Ok(IpcRequest::SetOutputMute { muted: false }),
            Some("toggle") | None => Ok(IpcRequest::ToggleOutputMute),
            _ => Err("usage: mute-output <on|off|toggle>".into()),
        },
        "revoke" => {
            let peer_id = args.get(1).cloned().ok_or("usage: revoke <peer-id>")?;
            Ok(IpcRequest::RevokePeer { peer_id })
        }
        "undo-revoke" => {
            let peer_id = args.get(1).cloned().ok_or("usage: undo-revoke <peer-id>")?;
            Ok(IpcRequest::UndoRevokePeer { peer_id })
        }
        "sinks" => Ok(IpcRequest::ListSinks),
        "gain-guard" => {
            if args.get(1).map(String::as_str) == Some("fix") {
                let action = args
                    .get(2)
                    .cloned()
                    .ok_or("usage: gain-guard fix <bypass_easyeffects|lock_unity|unmute_sender>")?;
                Ok(IpcRequest::RunGainGuardFix { action })
            } else {
                Ok(IpcRequest::GetState)
            }
        }
        "bt-sbc-xq" => {
            let device_name = args
                .get(1)
                .cloned()
                .ok_or("usage: bt-sbc-xq <device-name>")?;
            Ok(IpcRequest::SwitchBtSbcXq { device_name })
        }
        "test-tone" => Ok(IpcRequest::PlayTestTone),
        "shutdown" => Ok(IpcRequest::Shutdown),
        other => Err(format!("unknown command: {other}")),
    }
}

fn print_human(cmd: &str, resp: &IpcResponse) {
    match resp {
        IpcResponse::State(st) => {
            if cmd == "peers" {
                if st.peers.is_empty() {
                    println!("No paired peers.");
                } else {
                    for p in &st.peers {
                        println!(
                            "{}  {}  {}:{}  mode={:?}  trim={}%",
                            p.peer_id,
                            p.name,
                            p.last_addr,
                            p.control_port,
                            p.preferred_mode,
                            p.trim_pct
                        );
                    }
                }
                return;
            }
            if cmd == "gain-guard" {
                if st.telemetry.alerts.is_empty() {
                    println!("[+] Gain-Guard: clean (0 warnings)");
                } else {
                    for a in &st.telemetry.alerts {
                        println!("[!] {a:?}");
                    }
                }
                return;
            }
            println!(
                "role={:?} receiver_running={} connected={} mode={:?} vol={}% muted={} senders={} alerts={}",
                st.role,
                st.receiver_running,
                st.telemetry.connected,
                st.telemetry.mode,
                st.telemetry.output_volume_pct,
                st.telemetry.output_muted,
                st.telemetry.senders.len(),
                st.telemetry.alerts.len()
            );
            println!(
                "out_rms=({:.1},{:.1}) dBFS  out_peak=({:.1},{:.1}) dBFS  gr={:.2} dB  clips={}",
                st.telemetry.mixer_rms_l_db,
                st.telemetry.mixer_rms_r_db,
                st.telemetry.mixer_peak_l_db,
                st.telemetry.mixer_peak_r_db,
                st.telemetry.limiter_gr_db,
                st.telemetry.clipped_samples
            );
        }
        IpcResponse::Ok { message } => println!("[+] {message}"),
        IpcResponse::PairingStarted {
            pin,
            expires_in_secs,
            pair_uri,
            ..
        } => {
            println!("[+] Pairing PIN: {pin} (expires in {expires_in_secs}s)");
            if let Some(uri) = pair_uri {
                println!("[*] Pair URI: {uri}");
            }
        }
        IpcResponse::Paired { peer } => {
            println!(
                "[+] Paired: {} ({}) at {}:{}",
                peer.name, peer.peer_id, peer.last_addr, peer.control_port
            );
        }
        IpcResponse::Sinks { sinks } => {
            for s in sinks {
                let def = if s.is_default { "*" } else { " " };
                println!(
                    "{def} [{}] {} ({}) vol={}% muted={} bt={}",
                    s.id, s.name, s.description, s.volume_pct, s.muted, s.is_bluetooth
                );
            }
        }
        IpcResponse::Telemetry(t) => println!("{t:?}"),
        IpcResponse::Error { code, message } => eprintln!("[-] {code}: {message}"),
    }
}
