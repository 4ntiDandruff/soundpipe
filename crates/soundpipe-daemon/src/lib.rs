pub mod discovery;
pub mod net_control;
pub mod net_media;
pub mod state;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum DaemonError {
    #[error("protocol error: {0}")]
    Proto(#[from] soundpipe_proto::ProtoError),
    #[error("dsp error: {0}")]
    Dsp(#[from] soundpipe_dsp::DspError),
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
