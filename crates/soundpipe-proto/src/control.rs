use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::ipc::{StreamDirection, TransportMode};
use crate::ProtoError;

pub const DEFAULT_CONTROL_PORT: u16 = 47100;
pub const DEFAULT_MEDIA_PORT: u16 = 47101;
pub const MAX_CONTROL_FRAME: usize = 16_384;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ControlMsg {
    PairStart {
        device_name: String,
        client_msg_hex: String,
    },
    PairChallenge {
        server_name: String,
        server_msg_hex: String,
        server_confirm_hex: String,
    },
    PairProof {
        client_confirm_hex: String,
    },
    PairResult {
        nonce_hex: String,
        encrypted_credentials_hex: String,
    },
    AuthHello {
        peer_id: String,
        client_nonce_hex: String,
    },
    AuthChallenge {
        server_nonce_hex: String,
        server_mac_hex: String,
    },
    AuthVerify {
        client_mac_hex: String,
    },
    StreamOpen {
        direction: StreamDirection,
        mode: TransportMode,
        sample_rate: u32,
        channels: u16,
        frame_ms: u16,
        target_jitter_ms: u16,
        bitrate_kbps: u16,
        #[serde(default)]
        is_mic: bool,
    },
    StreamReady {
        sender_id: u32,
        session_epoch: u32,
        udp_port: u16,
    },
    Ping {
        ts_ms: u64,
    },
    Pong {
        ts_ms: u64,
    },
    SetOutputVolume {
        volume_pct: u8,
    },
    SetOutputMute {
        muted: bool,
    },
    GetOutputVolume,
    OutputVolumeChanged {
        volume_pct: u8,
        #[serde(default)]
        muted: bool,
    },
    Error {
        code: String,
        message: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PairingCredentials {
    pub peer_id: String,
    pub peer_psk_hex: String,
    pub server_name: String,
    pub media_port: u16,
}

pub async fn write_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    msg: &ControlMsg,
) -> Result<(), ProtoError> {
    let payload = serde_json::to_vec(msg)?;
    if payload.len() > MAX_CONTROL_FRAME {
        return Err(ProtoError::FrameTooLarge(payload.len()));
    }
    let len = payload.len() as u32;
    writer.write_all(&len.to_be_bytes()).await?;
    writer.write_all(&payload).await?;
    writer.flush().await?;
    Ok(())
}

pub async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> Result<ControlMsg, ProtoError> {
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
            return Err(ProtoError::UnexpectedEof);
        }
        Err(e) => return Err(ProtoError::Io(e)),
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 {
        return Err(ProtoError::InvalidFrame("empty control frame".into()));
    }
    if len > MAX_CONTROL_FRAME {
        return Err(ProtoError::FrameTooLarge(len));
    }
    let mut payload = vec![0u8; len];
    match reader.read_exact(&mut payload).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
            return Err(ProtoError::UnexpectedEof);
        }
        Err(e) => return Err(ProtoError::Io(e)),
    }
    let msg = serde_json::from_slice(&payload)?;
    Ok(msg)
}
