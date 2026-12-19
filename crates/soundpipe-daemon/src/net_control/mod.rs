mod client;
mod pair_server;
mod server;

use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub use client::{ActiveSenderControl, SenderControlClient};
pub(crate) use server::apply_local_output_mute;
pub use server::ReceiverControlServer;

#[derive(Debug, Clone, Copy)]
pub struct KeepaliveConfig {
    pub ping_interval: Duration,
    pub timeout: Duration,
}

impl Default for KeepaliveConfig {
    fn default() -> Self {
        Self {
            ping_interval: Duration::from_secs(5),
            timeout: Duration::from_secs(15),
        }
    }
}

pub(super) fn decode_fixed_32(hex_str: &str) -> Option<[u8; 32]> {
    let bytes = hex::decode(hex_str).ok()?;
    if bytes.len() != 32 {
        return None;
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&bytes);
    Some(out)
}

pub(super) fn decode_fixed_12(hex_str: &str) -> Option<[u8; 12]> {
    let bytes = hex::decode(hex_str).ok()?;
    if bytes.len() != 12 {
        return None;
    }
    let mut out = [0u8; 12];
    out.copy_from_slice(&bytes);
    Some(out)
}

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
