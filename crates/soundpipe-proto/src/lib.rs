pub mod config;
pub mod control;
pub mod crypto;
pub mod ipc;
pub mod ipc_transport;
pub mod net_opt;
pub mod packet;
pub mod pairing;
pub mod qr;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum ProtoError {
    #[error("invalid packet magic")]
    InvalidMagic,
    #[error("unsupported protocol version: {0}")]
    UnsupportedVersion(u8),
    #[error("packet too short")]
    PacketTooShort,
    #[error("authentication failed")]
    AuthFailed,
    #[error("spake2 handshake failed")]
    Spake2Failed,
    #[error("control frame too large: {0} bytes")]
    FrameTooLarge(usize),
    #[error("unexpected EOF")]
    UnexpectedEof,
    #[error("invalid frame: {0}")]
    InvalidFrame(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("toml decode error: {0}")]
    TomlDe(#[from] toml::de::Error),
    #[error("toml encode error: {0}")]
    TomlSer(#[from] toml::ser::Error),
    #[error("qr encode error: {0}")]
    QrEncode(String),
}
