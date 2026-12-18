use crate::ProtoError;

pub const MAGIC: [u8; 2] = *b"SP";
pub const PROTOCOL_VERSION: u8 = 1;
pub const HEADER_LEN: usize = 24;
pub const TAG_LEN: usize = 16;
pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: u16 = 2;
pub const LAN_PCM_FRAME_SAMPLES: usize = 240;
pub const LAN_PCM_PAYLOAD_BYTES: usize = 960;

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct MediaFlags(pub u8);

impl MediaFlags {
    pub const DIRECTION_CAPTURE: u8 = 0b0000_0001;
    pub const CODEC_OPUS: u8 = 0b0000_0010;
    pub const FEC_ENABLED: u8 = 0b0000_0100;
    pub const SILENCE_DTX: u8 = 0b0000_1000;

    pub fn is_capture(self) -> bool {
        (self.0 & Self::DIRECTION_CAPTURE) != 0
    }

    pub fn is_opus(self) -> bool {
        (self.0 & Self::CODEC_OPUS) != 0
    }

    pub fn fec_enabled(self) -> bool {
        (self.0 & Self::FEC_ENABLED) != 0
    }

    pub fn is_silence(self) -> bool {
        (self.0 & Self::SILENCE_DTX) != 0
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct MediaHeader {
    pub version: u8,
    pub flags: MediaFlags,
    pub sender_id: u32,
    pub session_epoch: u32,
    pub seq: u32,
    pub timestamp_samples: u64,
}

pub fn encode_header(hdr: &MediaHeader) -> [u8; HEADER_LEN] {
    let mut out = [0u8; HEADER_LEN];
    out[0..2].copy_from_slice(&MAGIC);
    out[2] = hdr.version;
    out[3] = hdr.flags.0;
    out[4..8].copy_from_slice(&hdr.sender_id.to_be_bytes());
    out[8..12].copy_from_slice(&hdr.session_epoch.to_be_bytes());
    out[12..16].copy_from_slice(&hdr.seq.to_be_bytes());
    out[16..24].copy_from_slice(&hdr.timestamp_samples.to_be_bytes());
    out
}

pub fn decode_header(buf: &[u8]) -> Result<MediaHeader, ProtoError> {
    if buf.len() < HEADER_LEN {
        return Err(ProtoError::PacketTooShort);
    }
    if buf[0..2] != MAGIC {
        return Err(ProtoError::InvalidMagic);
    }
    let version = buf[2];
    if version != PROTOCOL_VERSION {
        return Err(ProtoError::UnsupportedVersion(version));
    }
    let flags = MediaFlags(buf[3]);
    let sender_id = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
    let session_epoch = u32::from_be_bytes([buf[8], buf[9], buf[10], buf[11]]);
    let seq = u32::from_be_bytes([buf[12], buf[13], buf[14], buf[15]]);
    let timestamp_samples = u64::from_be_bytes([
        buf[16], buf[17], buf[18], buf[19], buf[20], buf[21], buf[22], buf[23],
    ]);

    Ok(MediaHeader {
        version,
        flags,
        sender_id,
        session_epoch,
        seq,
        timestamp_samples,
    })
}
