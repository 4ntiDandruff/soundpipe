use std::net::{SocketAddr, ToSocketAddrs};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use soundpipe_proto::config::PeerRecord;
use soundpipe_proto::control::{
    read_frame, write_frame, ControlMsg, PairingCredentials, DEFAULT_CONTROL_PORT,
};
use soundpipe_proto::ipc::TransportMode;
use soundpipe_proto::packet::LAN_PCM_FRAME_SAMPLES;
use soundpipe_proto::pairing::{
    compute_key_confirmation, open_pairing_payload, verify_key_confirmation, Spake2Session,
};
use tokio::net::TcpStream;
use tokio::runtime::Builder;

pub fn parse_host_port(raw: &str) -> Result<SocketAddr, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Host or IP is required".to_string());
    }

    let candidate = if trimmed.starts_with("[") {
        if trimmed.contains("]:") {
            trimmed.to_string()
        } else {
            format!("{trimmed}:{DEFAULT_CONTROL_PORT}")
        }
    } else if trimmed.matches(":").count() == 1 {
        trimmed.to_string()
    } else if trimmed.matches(":").count() > 1 {
        format!("[{trimmed}]:{DEFAULT_CONTROL_PORT}")
    } else {
        format!("{trimmed}:{DEFAULT_CONTROL_PORT}")
    };

    if let Ok(mut sock) = candidate.parse::<SocketAddr>() {
        if sock.port() == 0 {
            sock.set_port(DEFAULT_CONTROL_PORT);
        }
        return Ok(sock);
    }

    let addrs: Vec<SocketAddr> = candidate
        .to_socket_addrs()
        .map_err(|e| format!("Invalid host {trimmed}: {e}"))?
        .collect();

    let mut resolved = addrs
        .iter()
        .copied()
        .find(SocketAddr::is_ipv4)
        .or_else(|| addrs.first().copied())
        .ok_or_else(|| format!("Could not resolve host {trimmed}"))?;
    if resolved.port() == 0 {
        resolved.set_port(DEFAULT_CONTROL_PORT);
    }
    Ok(resolved)
}

pub fn parse_transport_mode(raw: &str) -> TransportMode {
    match raw.trim().to_ascii_lowercase().as_str() {
        "wan_opus" | "opus" | "wan" => TransportMode::WanOpus,
        _ => TransportMode::LanPcm,
    }
}

pub fn frame_samples_for_mode(mode: TransportMode) -> usize {
    match mode {
        TransportMode::LanPcm => LAN_PCM_FRAME_SAMPLES,
        TransportMode::WanOpus => 480,
    }
}

pub fn pair_with_receiver_sync(
    host_port: &str,
    pin: &str,
    device_name: &str,
) -> Result<PeerRecord, String> {
    let pin_clean = pin.trim();
    if pin_clean.len() != 6 || !pin_clean.bytes().all(|b| b.is_ascii_digit()) {
        return Err("PIN must be exactly 6 digits".to_string());
    }
    let addr = parse_host_port(host_port)?;
    let dev = if device_name.trim().is_empty() {
        "android-sender".to_string()
    } else {
        device_name.trim().to_string()
    };

    let rt = Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("runtime init failed: {e}"))?;

    rt.block_on(pair_async(addr, pin_clean, &dev))
}

async fn pair_async(addr: SocketAddr, pin: &str, device_name: &str) -> Result<PeerRecord, String> {
    let mut stream = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(addr))
        .await
        .map_err(|_| "Connection timed out. Check Receiver IP and port.".to_string())?
        .map_err(|e| format!("Cannot reach receiver: {e}"))?;
    let _ = stream.set_nodelay(true);

    let (cli_spake, cli_msg) = Spake2Session::start_client(pin);
    write_frame(
        &mut stream,
        &ControlMsg::PairStart {
            device_name: device_name.to_string(),
            client_msg_hex: hex::encode(&cli_msg),
        },
    )
    .await
    .map_err(|e| format!("PairStart send failed: {e}"))?;

    let challenge = tokio::time::timeout(Duration::from_secs(10), read_frame(&mut stream))
        .await
        .map_err(|_| "Pairing timed out waiting for receiver".to_string())?
        .map_err(|e| format!("PairChallenge read failed: {e}"))?;

    let (server_name, srv_msg_hex, srv_confirm_hex) = match challenge {
        ControlMsg::PairChallenge {
            server_name,
            server_msg_hex,
            server_confirm_hex,
        } => (server_name, server_msg_hex, server_confirm_hex),
        ControlMsg::Error { code, message } => {
            return Err(format!("{code}: {message}"));
        }
        _ => return Err("Unexpected response to PairStart".to_string()),
    };

    let srv_msg = hex::decode(&srv_msg_hex)
        .map_err(|_| "Invalid server_msg_hex from receiver".to_string())?;
    let srv_confirm = decode_fixed_32(&srv_confirm_hex)
        .ok_or_else(|| "Invalid server_confirm_hex from receiver".to_string())?;
    let shared_key = cli_spake
        .finish(&srv_msg)
        .map_err(|e| format!("SPAKE2 failed: {e}"))?;

    let mut transcript = Vec::with_capacity(cli_msg.len() + srv_msg.len());
    transcript.extend_from_slice(&cli_msg);
    transcript.extend_from_slice(&srv_msg);

    let server_verified =
        verify_key_confirmation(&shared_key, b"server", &transcript, &srv_confirm);
    let cli_confirm = if server_verified {
        compute_key_confirmation(&shared_key, b"client", &transcript)
    } else {
        [0u8; 32]
    };

    write_frame(
        &mut stream,
        &ControlMsg::PairProof {
            client_confirm_hex: hex::encode(cli_confirm),
        },
    )
    .await
    .map_err(|e| format!("PairProof send failed: {e}"))?;

    let result_msg = tokio::time::timeout(Duration::from_secs(10), read_frame(&mut stream))
        .await
        .map_err(|_| "Timed out waiting for pairing confirmation".to_string())?
        .map_err(|e| format!("PairResult read failed: {e}"))?;

    match result_msg {
        ControlMsg::PairResult {
            nonce_hex,
            encrypted_credentials_hex,
        } => {
            if !server_verified {
                return Err("Wrong PIN or receiver key mismatch".to_string());
            }
            let nonce = decode_fixed_12(&nonce_hex)
                .ok_or_else(|| "Invalid pairing nonce from receiver".to_string())?;
            let ct = hex::decode(&encrypted_credentials_hex)
                .map_err(|_| "Invalid encrypted credentials".to_string())?;
            let pt = open_pairing_payload(&shared_key, &nonce, &ct)
                .map_err(|_| "Failed to decrypt pairing credentials".to_string())?;
            let creds: PairingCredentials = serde_json::from_slice(&pt)
                .map_err(|e| format!("Invalid credentials JSON: {e}"))?;

            Ok(PeerRecord {
                peer_id: creds.peer_id,
                name: if creds.server_name.is_empty() {
                    server_name
                } else {
                    creds.server_name
                },
                last_addr: addr.ip().to_string(),
                control_port: addr.port(),
                peer_psk_hex: creds.peer_psk_hex,
                preferred_mode: TransportMode::LanPcm,
                trim_pct: 100,
                auto_connect: false,
            })
        }
        ControlMsg::Error { code, message } => Err(format!("{code}: {message}")),
        _ => Err("Unexpected response to PairProof".to_string()),
    }
}

pub(crate) fn decode_fixed_32(hex_str: &str) -> Option<[u8; 32]> {
    let bytes = hex::decode(hex_str).ok()?;
    if bytes.len() != 32 {
        return None;
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&bytes);
    Some(out)
}

pub(crate) fn decode_fixed_12(hex_str: &str) -> Option<[u8; 12]> {
    let bytes = hex::decode(hex_str).ok()?;
    if bytes.len() != 12 {
        return None;
    }
    let mut out = [0u8; 12];
    out.copy_from_slice(&bytes);
    Some(out)
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_host_port_parser_defaults_and_ipv6() {
        let a = parse_host_port("192.0.2.10").expect("ipv4 default port");
        assert_eq!(a.to_string(), "192.0.2.10:47100");

        let b = parse_host_port("192.0.2.10:48000").expect("ipv4 custom port");
        let z = parse_host_port("192.0.2.10:0").expect("ipv4 zero port defaults");
        assert_eq!(z.to_string(), "192.0.2.10:47100");
        assert_eq!(b.to_string(), "192.0.2.10:48000");

        let c = parse_host_port("[::1]:47100").expect("ipv6 bracketed");
        assert_eq!(c.port(), 47100);

        assert!(parse_host_port("   ").is_err());
    }
}
