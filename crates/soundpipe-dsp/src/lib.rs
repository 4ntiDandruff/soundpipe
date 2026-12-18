pub mod codec;
pub mod jitter;
pub mod limiter;
pub mod meter;
pub mod mixer;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum DspError {
    #[error("invalid audio frame length: {0}")]
    InvalidFrameLen(usize),
    #[error("opus error code: {0}")]
    Opus(i32),
}
