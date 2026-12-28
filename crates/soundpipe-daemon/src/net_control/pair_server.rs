use std::net::IpAddr;
use std::time::{Duration, Instant};

use soundpipe_proto::config::PeerRecord;
use soundpipe_proto::control::{
    read_frame, write_frame, ControlMsg, PairingCredentials, DEFAULT_CONTROL_PORT,
};
use soundpipe_proto::ipc::TransportMode;
use soundpipe_proto::pairing::{
    compute_key_confirmation, generate_peer_id, generate_random_bytes, seal_pairing_payload,
    verify_key_confirmation, Spake2Session,
};
use tokio::net::TcpStream;

use super::decode_fixed_32;
use crate::state::DaemonState;
use crate::DaemonError;

pub(super) async fn handle_pair_server(
    stream: &mut TcpStream,
    peer_ip: IpAddr,
    media_port: u16,
    state: &DaemonState,
    device_name: String,
    client_msg_hex: String,
) -> Result<(), DaemonError> {
    let now = Instant::now();
    let (pin, server_name) = {
        let mut guard = state.inner.write().await;
        if let Err(wait) = guard.rate_limiter.check_locked(peer_ip, now) {
            let secs = wait.as_secs().max(1);
            let _ = write_frame(
                stream,
                &ControlMsg::Error {
                    code: "rate_limited".into(),
                    message: format!("too many failed attempts; retry in {secs}s"),
                },
            )
            .await;
            return Err(DaemonError::RateLimited(secs));
        }

        let active_pin = match &guard.pairing {
            Some(p) if p.expires_at > now => p.pin.clone(),
            _ => {
                guard.pairing = None;
                let _ = write_frame(
                    stream,
                    &ControlMsg::Error {
                        code: "pairing_inactive".into(),
                        message: "pairing mode is not active or expired".into(),
                    },
                )
                .await;
                return Err(DaemonError::Pairing("pairing inactive".into()));
            }
        };
        (active_pin, guard.config.device_name.clone())
    };

    let Ok(client_msg) = hex::decode(&client_msg_hex) else {
        record_pair_failure(stream, peer_ip, state).await?;
        return Err(DaemonError::Pairing("malformed client message".into()));
    };

    let (srv_spake, srv_msg) = Spake2Session::start_server(&pin);
    let Ok(shared_key) = srv_spake.finish(&client_msg) else {
        record_pair_failure(stream, peer_ip, state).await?;
        return Err(DaemonError::Pairing("spake2 finish failed".into()));
    };

    let mut transcript = Vec::with_capacity(client_msg.len() + srv_msg.len());
    transcript.extend_from_slice(&client_msg);
    transcript.extend_from_slice(&srv_msg);
    let srv_confirm = compute_key_confirmation(&shared_key, b"server", &transcript);

    write_frame(
        stream,
        &ControlMsg::PairChallenge {
            server_name: server_name.clone(),
            server_msg_hex: hex::encode(&srv_msg),
            server_confirm_hex: hex::encode(srv_confirm),
        },
    )
    .await?;

    let proof_msg = match tokio::time::timeout(Duration::from_secs(10), read_frame(stream)).await {
        Ok(Ok(ControlMsg::PairProof { client_confirm_hex })) => client_confirm_hex,
        _ => {
            // Early disconnect counts as failed PIN attempt to prevent offline/side-channel probing
            record_pair_failure(stream, peer_ip, state).await?;
            return Err(DaemonError::Pairing("missing client proof".into()));
        }
    };

    let proof_valid = decode_fixed_32(&proof_msg)
        .is_some_and(|tag| verify_key_confirmation(&shared_key, b"client", &transcript, &tag));

    if !proof_valid {
        record_pair_failure(stream, peer_ip, state).await?;
        return Err(DaemonError::Pairing("invalid PIN".into()));
    }

    // Atomically verify & consume single-use PIN so concurrent clients cannot reuse it
    let consumed = {
        let mut guard = state.inner.write().await;
        let now = Instant::now();
        let still_valid = guard
            .pairing
            .as_ref()
            .is_some_and(|p| p.pin == pin && p.expires_at > now);
        if still_valid {
            let _ = guard.rate_limiter.check_and_record(peer_ip, now, true);
            guard.pairing = None;
            true
        } else {
            false
        }
    };
    if !consumed {
        let _ = write_frame(
            stream,
            &ControlMsg::Error {
                code: "pairing_inactive".into(),
                message: "pairing PIN was already used or expired".into(),
            },
        )
        .await;
        return Err(DaemonError::Pairing("pairing PIN already consumed".into()));
    }

    let peer_id = generate_peer_id();
    let peer_psk = generate_random_bytes::<32>();
    let peer_psk_hex = hex::encode(peer_psk);
    let nonce = generate_random_bytes::<12>();

    let creds = PairingCredentials {
        peer_id: peer_id.clone(),
        peer_psk_hex: peer_psk_hex.clone(),
        server_name,
        media_port,
    };
    let creds_bytes = serde_json::to_vec(&creds).map_err(soundpipe_proto::ProtoError::from)?;
    let encrypted = seal_pairing_payload(&shared_key, &nonce, &creds_bytes)?;

    let peer_record = PeerRecord {
        peer_id,
        name: if device_name.trim().is_empty() {
            peer_ip.to_string()
        } else {
            device_name
        },
        last_addr: peer_ip.to_string(),
        control_port: DEFAULT_CONTROL_PORT,
        peer_psk_hex,
        preferred_mode: TransportMode::LanPcm,
        trim_pct: 100,
        auto_connect: false,
    };
    state.upsert_peer(peer_record).await?;

    write_frame(
        stream,
        &ControlMsg::PairResult {
            nonce_hex: hex::encode(nonce),
            encrypted_credentials_hex: hex::encode(encrypted),
        },
    )
    .await?;

    Ok(())
}

async fn record_pair_failure(
    stream: &mut TcpStream,
    peer_ip: IpAddr,
    state: &DaemonState,
) -> Result<(), DaemonError> {
    let res = {
        let mut guard = state.inner.write().await;
        guard
            .rate_limiter
            .check_and_record(peer_ip, Instant::now(), false)
    };
    match res {
        Err(wait) => {
            let secs = wait.as_secs().max(1);
            let _ = write_frame(
                stream,
                &ControlMsg::Error {
                    code: "rate_limited".into(),
                    message: format!("too many failed attempts; retry in {secs}s"),
                },
            )
            .await;
        }
        Ok(()) => {
            let _ = write_frame(
                stream,
                &ControlMsg::Error {
                    code: "invalid_pin".into(),
                    message: "pairing PIN verification failed".into(),
                },
            )
            .await;
        }
    }
    Ok(())
}
