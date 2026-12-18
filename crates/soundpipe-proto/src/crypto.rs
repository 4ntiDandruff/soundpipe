use chacha20poly1305::aead::AeadInPlace;
use chacha20poly1305::{ChaCha20Poly1305, KeyInit, Nonce, Tag};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use sha2::Sha256;

use crate::packet::{decode_header, encode_header, MediaHeader, HEADER_LEN, TAG_LEN};
use crate::ProtoError;

type HmacSha256 = Hmac<Sha256>;

pub struct SessionCipher {
    cipher: ChaCha20Poly1305,
}

impl SessionCipher {
    pub fn new(key: [u8; 32]) -> Self {
        Self {
            cipher: ChaCha20Poly1305::new((&key).into()),
        }
    }

    pub fn seal_media(
        &self,
        hdr: &MediaHeader,
        plaintext: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<(), ProtoError> {
        let aad = encode_header(hdr);
        let nonce_bytes = build_nonce(hdr);
        let nonce = Nonce::from(nonce_bytes);

        out.clear();
        out.reserve(HEADER_LEN + plaintext.len() + TAG_LEN);
        out.extend_from_slice(&aad);
        out.extend_from_slice(plaintext);

        let tag = self
            .cipher
            .encrypt_in_place_detached(&nonce, &aad, &mut out[HEADER_LEN..])
            .map_err(|_| ProtoError::AuthFailed)?;
        out.extend_from_slice(tag.as_slice());
        Ok(())
    }

    pub fn open_media(&self, pkt: &[u8], out: &mut Vec<u8>) -> Result<MediaHeader, ProtoError> {
        if pkt.len() < HEADER_LEN + TAG_LEN {
            return Err(ProtoError::PacketTooShort);
        }
        let hdr = decode_header(pkt)?;
        let aad = &pkt[..HEADER_LEN];
        let ct_end = pkt.len() - TAG_LEN;
        let ciphertext = &pkt[HEADER_LEN..ct_end];
        let tag = Tag::from_slice(&pkt[ct_end..]);
        let nonce = Nonce::from(build_nonce(&hdr));

        out.clear();
        out.extend_from_slice(ciphertext);
        if self
            .cipher
            .decrypt_in_place_detached(&nonce, aad, out, tag)
            .is_err()
        {
            out.clear();
            return Err(ProtoError::AuthFailed);
        }
        Ok(hdr)
    }
}

pub fn build_nonce(hdr: &MediaHeader) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    let dir_bit = u32::from(hdr.flags.is_capture()) << 31;
    let dir_sender = dir_bit | (hdr.sender_id & 0x7FFF_FFFF);
    nonce[0..4].copy_from_slice(&hdr.session_epoch.to_be_bytes());
    nonce[4..8].copy_from_slice(&dir_sender.to_be_bytes());
    nonce[8..12].copy_from_slice(&hdr.seq.to_be_bytes());
    nonce
}

#[derive(Debug, Default, Clone)]
pub struct ReplayWindow {
    initialized: bool,
    max_seq: u32,
    bitmap: u64,
}

impl ReplayWindow {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn check_and_accept(&mut self, seq: u32) -> bool {
        if !self.initialized {
            self.initialized = true;
            self.max_seq = seq;
            self.bitmap = 1;
            return true;
        }
        if seq > self.max_seq {
            let diff = u64::from(seq - self.max_seq);
            if diff >= 64 {
                self.bitmap = 1;
            } else {
                self.bitmap = (self.bitmap << diff) | 1;
            }
            self.max_seq = seq;
            return true;
        }
        let diff = u64::from(self.max_seq - seq);
        if diff >= 64 {
            return false;
        }
        let mask = 1u64 << diff;
        if (self.bitmap & mask) != 0 {
            return false;
        }
        self.bitmap |= mask;
        true
    }
}

pub fn derive_session_key(
    psk: &[u8; 32],
    client_nonce: &[u8; 32],
    server_nonce: &[u8; 32],
) -> [u8; 32] {
    let mut salt = [0u8; 64];
    salt[..32].copy_from_slice(client_nonce);
    salt[32..].copy_from_slice(server_nonce);
    let hk = Hkdf::<Sha256>::new(Some(&salt), psk);
    let mut okm = [0u8; 32];
    hk.expand(b"soundpipe-v1-session-key", &mut okm)
        .expect("32-byte HKDF output is always valid");
    okm
}

pub fn compute_auth_mac(
    psk: &[u8; 32],
    label: &[u8],
    peer_id: &str,
    client_nonce: &[u8; 32],
    server_nonce: &[u8; 32],
) -> [u8; 32] {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(psk).expect("HMAC key size is valid");
    mac.update(b"soundpipe-v1-auth");
    mac.update(label);
    mac.update(peer_id.as_bytes());
    mac.update(client_nonce);
    mac.update(server_nonce);
    let out = mac.finalize().into_bytes();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    arr
}

pub fn verify_auth_mac(
    psk: &[u8; 32],
    label: &[u8],
    peer_id: &str,
    client_nonce: &[u8; 32],
    server_nonce: &[u8; 32],
    expected: &[u8; 32],
) -> bool {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(psk).expect("HMAC key size is valid");
    mac.update(b"soundpipe-v1-auth");
    mac.update(label);
    mac.update(peer_id.as_bytes());
    mac.update(client_nonce);
    mac.update(server_nonce);
    mac.verify_slice(expected).is_ok()
}
