use std::ffi::{c_int, c_uchar};
use std::ptr;

use soundpipe_proto::ipc::TransportMode;
use soundpipe_proto::packet::{CHANNELS, SAMPLE_RATE};

use crate::DspError;

const OPUS_OK: c_int = 0;
const OPUS_APPLICATION_AUDIO: c_int = 2049;
const OPUS_SET_BITRATE_REQUEST: c_int = 4002;
const OPUS_SET_COMPLEXITY_REQUEST: c_int = 4010;
const OPUS_SET_INBAND_FEC_REQUEST: c_int = 4012;
const OPUS_SET_PACKET_LOSS_PERC_REQUEST: c_int = 4014;
const OPUS_SET_SIGNAL_REQUEST: c_int = 4024;
const OPUS_SIGNAL_MUSIC: c_int = 3002;

const MAX_OPUS_PACKET: usize = 1200;
const MAX_OPUS_DECODE_FRAMES: usize = 960;

#[repr(C)]
struct OpusEncoderRaw {
    _private: [u8; 0],
}

#[repr(C)]
struct OpusDecoderRaw {
    _private: [u8; 0],
}

unsafe extern "C" {
    fn opus_encoder_create(
        fs: i32,
        channels: c_int,
        application: c_int,
        error: *mut c_int,
    ) -> *mut OpusEncoderRaw;
    fn opus_encoder_ctl(st: *mut OpusEncoderRaw, request: c_int, ...) -> c_int;
    fn opus_encode_float(
        st: *mut OpusEncoderRaw,
        pcm: *const f32,
        frame_size: c_int,
        data: *mut c_uchar,
        max_data_bytes: i32,
    ) -> i32;
    fn opus_encoder_destroy(st: *mut OpusEncoderRaw);

    fn opus_decoder_create(fs: i32, channels: c_int, error: *mut c_int) -> *mut OpusDecoderRaw;
    fn opus_decode_float(
        st: *mut OpusDecoderRaw,
        data: *const c_uchar,
        len: i32,
        pcm: *mut f32,
        frame_size: c_int,
        decode_fec: c_int,
    ) -> c_int;
    fn opus_decoder_destroy(st: *mut OpusDecoderRaw);
}

struct SafeOpusEncoder(*mut OpusEncoderRaw);
// SAFETY: Each OpusEncoderRaw instance is exclusively owned with no shared global mutable state.
unsafe impl Send for SafeOpusEncoder {}

impl Drop for SafeOpusEncoder {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { opus_encoder_destroy(self.0) };
        }
    }
}

struct SafeOpusDecoder(*mut OpusDecoderRaw);
// SAFETY: Each OpusDecoderRaw instance is exclusively owned with no shared global mutable state.
unsafe impl Send for SafeOpusDecoder {}

impl Drop for SafeOpusDecoder {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { opus_decoder_destroy(self.0) };
        }
    }
}

enum EncoderInner {
    Pcm,
    Opus(SafeOpusEncoder),
}

pub struct AudioEncoder {
    inner: EncoderInner,
}

impl AudioEncoder {
    pub fn new(mode: TransportMode, bitrate_kbps: u32) -> Result<Self, DspError> {
        match mode {
            TransportMode::LanPcm => Ok(Self {
                inner: EncoderInner::Pcm,
            }),
            TransportMode::WanOpus => {
                let mut err: c_int = 0;
                let ptr = unsafe {
                    opus_encoder_create(
                        SAMPLE_RATE as i32,
                        c_int::from(CHANNELS),
                        OPUS_APPLICATION_AUDIO,
                        &mut err,
                    )
                };
                if err != OPUS_OK || ptr.is_null() {
                    return Err(DspError::Opus(err));
                }
                let enc = SafeOpusEncoder(ptr);
                let bitrate = (bitrate_kbps.clamp(32, 510) * 1000) as c_int;
                unsafe {
                    let r1 = opus_encoder_ctl(enc.0, OPUS_SET_BITRATE_REQUEST, bitrate);
                    let r2 = opus_encoder_ctl(enc.0, OPUS_SET_INBAND_FEC_REQUEST, 1 as c_int);
                    let r3 =
                        opus_encoder_ctl(enc.0, OPUS_SET_PACKET_LOSS_PERC_REQUEST, 5 as c_int);
                    let r4 = opus_encoder_ctl(enc.0, OPUS_SET_COMPLEXITY_REQUEST, 8 as c_int);
                    let r5 = opus_encoder_ctl(enc.0, OPUS_SET_SIGNAL_REQUEST, OPUS_SIGNAL_MUSIC);
                    for rc in [r1, r2, r3, r4, r5] {
                        if rc != OPUS_OK {
                            return Err(DspError::Opus(rc));
                        }
                    }
                }
                Ok(Self {
                    inner: EncoderInner::Opus(enc),
                })
            }
        }
    }

    pub fn encode(&mut self, pcm_f32: &[f32], out: &mut Vec<u8>) -> Result<(), DspError> {
        if pcm_f32.is_empty() || !pcm_f32.len().is_multiple_of(2) {
            return Err(DspError::InvalidFrameLen(pcm_f32.len()));
        }
        match &self.inner {
            EncoderInner::Pcm => {
                out.clear();
                out.reserve(pcm_f32.len() * 2);
                for &sample in pcm_f32 {
                    let clamped = if sample.is_finite() {
                        sample.clamp(-1.0, 1.0)
                    } else {
                        0.0
                    };
                    let s16 = (clamped * 32767.0).round() as i16;
                    out.extend_from_slice(&s16.to_le_bytes());
                }
                Ok(())
            }
            EncoderInner::Opus(enc) => {
                let frame_samples = (pcm_f32.len() / 2) as c_int;
                out.resize(MAX_OPUS_PACKET, 0);
                let written = unsafe {
                    opus_encode_float(
                        enc.0,
                        pcm_f32.as_ptr(),
                        frame_samples,
                        out.as_mut_ptr(),
                        MAX_OPUS_PACKET as i32,
                    )
                };
                if written < 0 {
                    out.clear();
                    return Err(DspError::Opus(written));
                }
                out.truncate(written as usize);
                Ok(())
            }
        }
    }
}

enum DecoderInner {
    Pcm,
    Opus(SafeOpusDecoder),
}

pub struct AudioDecoder {
    inner: DecoderInner,
}

impl AudioDecoder {
    pub fn new(mode: TransportMode) -> Result<Self, DspError> {
        match mode {
            TransportMode::LanPcm => Ok(Self {
                inner: DecoderInner::Pcm,
            }),
            TransportMode::WanOpus => {
                let mut err: c_int = 0;
                let ptr = unsafe {
                    opus_decoder_create(SAMPLE_RATE as i32, c_int::from(CHANNELS), &mut err)
                };
                if err != OPUS_OK || ptr.is_null() {
                    return Err(DspError::Opus(err));
                }
                Ok(Self {
                    inner: DecoderInner::Opus(SafeOpusDecoder(ptr)),
                })
            }
        }
    }

    pub fn decode(&mut self, payload: &[u8], out_f32: &mut Vec<f32>) -> Result<(), DspError> {
        match &self.inner {
            DecoderInner::Pcm => {
                if !payload.len().is_multiple_of(4) {
                    return Err(DspError::InvalidFrameLen(payload.len()));
                }
                out_f32.clear();
                out_f32.reserve(payload.len() / 2);
                for bytes in payload.as_chunks::<2>().0 {
                    let s16 = i16::from_le_bytes([bytes[0], bytes[1]]);
                    out_f32.push(f32::from(s16) / 32768.0);
                }
                Ok(())
            }
            DecoderInner::Opus(dec) => {
                out_f32.resize(MAX_OPUS_DECODE_FRAMES * 2, 0.0);
                let decoded = unsafe {
                    opus_decode_float(
                        dec.0,
                        payload.as_ptr(),
                        payload.len() as i32,
                        out_f32.as_mut_ptr(),
                        MAX_OPUS_DECODE_FRAMES as c_int,
                        0,
                    )
                };
                if decoded < 0 {
                    out_f32.clear();
                    return Err(DspError::Opus(decoded));
                }
                out_f32.truncate((decoded as usize) * 2);
                Ok(())
            }
        }
    }

    pub fn decode_fec(
        &mut self,
        next_payload: &[u8],
        frame_samples: usize,
        out_f32: &mut Vec<f32>,
    ) -> Result<(), DspError> {
        match &self.inner {
            DecoderInner::Pcm => {
                out_f32.clear();
                out_f32.resize(frame_samples * 2, 0.0);
                Ok(())
            }
            DecoderInner::Opus(dec) => {
                out_f32.resize(frame_samples * 2, 0.0);
                let decoded = unsafe {
                    opus_decode_float(
                        dec.0,
                        next_payload.as_ptr(),
                        next_payload.len() as i32,
                        out_f32.as_mut_ptr(),
                        frame_samples as c_int,
                        1,
                    )
                };
                if decoded < 0 {
                    out_f32.clear();
                    return Err(DspError::Opus(decoded));
                }
                out_f32.truncate((decoded as usize) * 2);
                Ok(())
            }
        }
    }

    pub fn decode_plc(
        &mut self,
        frame_samples: usize,
        out_f32: &mut Vec<f32>,
    ) -> Result<(), DspError> {
        match &self.inner {
            DecoderInner::Pcm => {
                out_f32.clear();
                out_f32.resize(frame_samples * 2, 0.0);
                Ok(())
            }
            DecoderInner::Opus(dec) => {
                out_f32.resize(frame_samples * 2, 0.0);
                let decoded = unsafe {
                    opus_decode_float(
                        dec.0,
                        ptr::null(),
                        0,
                        out_f32.as_mut_ptr(),
                        frame_samples as c_int,
                        0,
                    )
                };
                if decoded < 0 {
                    out_f32.clear();
                    return Err(DspError::Opus(decoded));
                }
                out_f32.truncate((decoded as usize) * 2);
                Ok(())
            }
        }
    }
}
