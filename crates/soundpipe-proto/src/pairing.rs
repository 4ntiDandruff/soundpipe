use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{ChaCha20Poly1305, KeyInit, Nonce};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use rand::rngs::OsRng;
use rand::{Rng, RngCore};
use sha2::Sha256;
use spake2::{Ed25519Group, Identity, Password, Spake2};
use uuid::Uuid;

use crate::ProtoError;

type HmacSha256 = Hmac<Sha256>;

const SPAKE2_ID_CLIENT: &[u8] = b"soundpipe-client-v1";
const SPAKE2_ID_SERVER: &[u8] = b"soundpipe-server-v1";
const PAIR_CREDS_AAD: &[u8] = b"soundpipe-v1-pair-creds";

#[derive(Debug, Clone)]
struct AttemptState {
    failures: u32,
    locked_until: Option<Instant>,
}

pub struct PinRateLimiter {
    max_attempts: u32,
    cooldown: Duration,
    entries: HashMap<IpAddr, AttemptState>,
}

impl PinRateLimiter {
    pub fn new() -> Self {
        Self::with_limits(5, Duration::from_secs(60))
    }

    pub fn with_limits(max_attempts: u32, cooldown: Duration) -> Self {
        Self {
            max_attempts,
            cooldown,
            entries: HashMap::new(),
        }
    }

    pub fn check_locked(&mut self, ip: IpAddr, now: Instant) -> Result<(), Duration> {
        if let Some(state) = self.entries.get(&ip) {
            if let Some(until) = state.locked_until {
                if now < until {
                    return Err(until.saturating_duration_since(now));
                }
            }
        }
        if let Some(state) = self.entries.get(&ip) {
            if state.locked_until.is_some_and(|u| now >= u) {
                self.entries.remove(&ip);
            }
        }
        Ok(())
    }

    pub fn check_and_record(
        &mut self,
        ip: IpAddr,
        now: Instant,
        success: bool,
    ) -> Result<(), Duration> {
        self.check_locked(ip, now)?;

        if success {
            self.entries.remove(&ip);
            return Ok(());
        }

        if self.entries.len() > 1024 {
            self.entries
                .retain(|_, v| v.locked_until.is_none_or(|u| now < u));
        }

        let entry = self.entries.entry(ip).or_insert(AttemptState {
            failures: 0,
            locked_until: None,
        });
        entry.failures = entry.failures.saturating_add(1);
        if entry.failures >= self.max_attempts {
            entry.locked_until = Some(now + self.cooldown);
            return Err(self.cooldown);
        }
        Ok(())
    }
}

impl Default for PinRateLimiter {
    fn default() -> Self {
        Self::new()
    }
}

pub struct Spake2Session {
    inner: Spake2<Ed25519Group>,
}

impl Spake2Session {
    pub fn start_client(pin: &str) -> (Self, Vec<u8>) {
        let (state, msg) = Spake2::<Ed25519Group>::start_a(
            &Password::new(pin.as_bytes()),
            &Identity::new(SPAKE2_ID_CLIENT),
            &Identity::new(SPAKE2_ID_SERVER),
        );
        (Self { inner: state }, msg)
    }

    pub fn start_server(pin: &str) -> (Self, Vec<u8>) {
        let (state, msg) = Spake2::<Ed25519Group>::start_b(
            &Password::new(pin.as_bytes()),
            &Identity::new(SPAKE2_ID_CLIENT),
            &Identity::new(SPAKE2_ID_SERVER),
        );
        (Self { inner: state }, msg)
    }

    pub fn finish(self, peer_msg: &[u8]) -> Result<[u8; 32], ProtoError> {
        let raw_key = self
            .inner
            .finish(peer_msg)
            .map_err(|_| ProtoError::Spake2Failed)?;
        let hk = Hkdf::<Sha256>::new(None, &raw_key);
        let mut derived = [0u8; 32];
        hk.expand(b"soundpipe-v1-spake2-key", &mut derived)
            .expect("32-byte HKDF output is always valid");
        Ok(derived)
    }
}

pub fn compute_key_confirmation(
    shared_key: &[u8; 32],
    role_label: &[u8],
    transcript: &[u8],
) -> [u8; 32] {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(shared_key).expect("HMAC key size is valid");
    mac.update(b"soundpipe-v1-confirm");
    mac.update(role_label);
    mac.update(transcript);
    let out = mac.finalize().into_bytes();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    arr
}

pub fn verify_key_confirmation(
    shared_key: &[u8; 32],
    role_label: &[u8],
    transcript: &[u8],
    tag: &[u8; 32],
) -> bool {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(shared_key).expect("HMAC key size is valid");
    mac.update(b"soundpipe-v1-confirm");
    mac.update(role_label);
    mac.update(transcript);
    mac.verify_slice(tag).is_ok()
}

pub fn seal_pairing_payload(
    shared_key: &[u8; 32],
    nonce: &[u8; 12],
    plaintext: &[u8],
) -> Result<Vec<u8>, ProtoError> {
    let cipher = ChaCha20Poly1305::new(shared_key.into());
    cipher
        .encrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: plaintext,
                aad: PAIR_CREDS_AAD,
            },
        )
        .map_err(|_| ProtoError::AuthFailed)
}

pub fn open_pairing_payload(
    shared_key: &[u8; 32],
    nonce: &[u8; 12],
    ciphertext: &[u8],
) -> Result<Vec<u8>, ProtoError> {
    let cipher = ChaCha20Poly1305::new(shared_key.into());
    cipher
        .decrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: ciphertext,
                aad: PAIR_CREDS_AAD,
            },
        )
        .map_err(|_| ProtoError::AuthFailed)
}

pub fn generate_pin_6() -> String {
    let n: u32 = OsRng.gen_range(0..1_000_000);
    format!("{n:06}")
}

pub fn generate_peer_id() -> String {
    Uuid::new_v4().to_string()
}

pub fn generate_random_bytes<const N: usize>() -> [u8; N] {
    let mut buf = [0u8; N];
    OsRng.fill_bytes(&mut buf);
    buf
}
