pub mod audio_platform;
#[cfg(target_os = "linux")]
pub mod bluez_guard;
pub mod discovery;
#[cfg(target_os = "linux")]
pub mod gain_guard;
pub mod ipc_server;
pub mod net_control;
pub mod net_media;
#[cfg(target_os = "linux")]
pub mod pw_receiver;
#[cfg(target_os = "linux")]
pub mod pw_sender;
pub mod runtime;
pub mod state;
#[cfg(target_os = "windows")]
pub mod win_audio;

pub const SENDER_NODE_NAME: &str = "soundpipe_out";

use thiserror::Error;

#[derive(Debug, Error)]
pub enum AudioError {
    #[error("self-loop routing blocked: receiver cannot target soundpipe_out")]
    SelfLoopBlocked,
    #[error("pipewire error: {0}")]
    PipeWire(String),
    #[error("dbus error: {0}")]
    Dbus(String),
    #[error("config not found: {0}")]
    ConfigNotFound(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Error)]
pub enum DaemonError {
    #[error("protocol error: {0}")]
    Proto(#[from] soundpipe_proto::ProtoError),
    #[error("dsp error: {0}")]
    Dsp(#[from] soundpipe_dsp::DspError),
    #[error("audio error: {0}")]
    Audio(#[from] AudioError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("pairing failed: {0}")]
    Pairing(String),
    #[error("authentication rejected: {0}")]
    Auth(String),
    #[error("peer not found: {0}")]
    PeerNotFound(String),
    #[error("rate limited: retry in {0}s")]
    RateLimited(u64),
    #[error("mdns error: {0}")]
    Mdns(String),
}
