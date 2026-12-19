mod accumulator;
pub mod engine;
mod pairing_client;
pub mod qr_scan;
mod session_client;
mod standalone_ops;

use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

use jni::objects::{JByteArray, JClass, JShortArray, JString};
use jni::sys::{jboolean, jfloat, jint, jlong, jstring};
use jni::JNIEnv;
use serde::Serialize;
use soundpipe_proto::config::PeerRecord;

use crate::engine::{
    get_remote_output_state_sync, pair_with_receiver_sync, parse_transport_mode,
    play_standalone_test_tone_sync, set_remote_output_mute_sync,
    set_remote_output_volume_state_sync, standalone_test_telemetry, SenderEngine,
};
use crate::qr_scan::decode_pairing_qr_luma;

static NEXT_HANDLE: AtomicU64 = AtomicU64::new(1);
static SESSIONS: OnceLock<RwLock<HashMap<u64, Arc<SenderEngine>>>> = OnceLock::new();

fn session_registry() -> &'static RwLock<HashMap<u64, Arc<SenderEngine>>> {
    SESSIONS.get_or_init(|| RwLock::new(HashMap::new()))
}

pub fn register_session(engine: SenderEngine) -> u64 {
    let id = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed).max(1);
    if let Ok(mut map) = session_registry().write() {
        map.insert(id, Arc::new(engine));
    }
    id
}

pub fn lookup_session(handle: u64) -> Option<Arc<SenderEngine>> {
    if handle == 0 {
        return None;
    }
    session_registry()
        .read()
        .ok()
        .and_then(|map| map.get(&handle).cloned())
}

pub fn remove_and_stop_session(handle: u64) {
    if handle == 0 {
        return;
    }
    let removed = session_registry()
        .write()
        .ok()
        .and_then(|mut map| map.remove(&handle));
    if let Some(engine) = removed {
        engine.stop();
    }
}

#[derive(Serialize)]
struct PairResponse {
    ok: bool,
    peer: Option<PeerRecord>,
    error: Option<String>,
}

#[derive(Serialize)]
struct ActionResponse {
    ok: bool,
    error: Option<String>,
}

fn to_jstring(env: &JNIEnv, value: &str) -> jstring {
    match env.new_string(value) {
        Ok(s) => s.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

fn get_string(env: &mut JNIEnv, input: &JString) -> Result<String, String> {
    env.get_string(input)
        .map(Into::into)
        .map_err(|e| format!("JNI string error: {e}"))
}

#[no_mangle]
pub extern "system" fn Java_id_web_megapass_soundpipe_NativeBridge_nativePair(
    mut env: JNIEnv,
    _class: JClass,
    host_port: JString,
    pin: JString,
    device_name: JString,
) -> jstring {
    let resp = catch_unwind(AssertUnwindSafe(|| {
        let host = get_string(&mut env, &host_port)?;
        let pin_s = get_string(&mut env, &pin)?;
        let dev = get_string(&mut env, &device_name)?;
        pair_with_receiver_sync(&host, &pin_s, &dev)
    }));

    let payload = match resp {
        Ok(Ok(peer)) => PairResponse {
            ok: true,
            peer: Some(peer),
            error: None,
        },
        Ok(Err(err)) => PairResponse {
            ok: false,
            peer: None,
            error: Some(err),
        },
        Err(_) => PairResponse {
            ok: false,
            peer: None,
            error: Some("Internal native panic during pairing".to_string()),
        },
    };
    let json = serde_json::to_string(&payload).unwrap_or_else(|_| "{\"ok\":false}".to_string());
    to_jstring(&env, &json)
}

#[no_mangle]
pub extern "system" fn Java_id_web_megapass_soundpipe_NativeBridge_nativeStartSession(
    mut env: JNIEnv,
    _class: JClass,
    peer_json: JString,
    mode_str: JString,
    jitter_ms: jint,
    bitrate_kbps: jint,
    is_mic: jboolean,
) -> jlong {
    let res = catch_unwind(AssertUnwindSafe(|| {
        let raw_peer = get_string(&mut env, &peer_json)?;
        let raw_mode = get_string(&mut env, &mode_str)?;
        let peer: PeerRecord =
            serde_json::from_str(&raw_peer).map_err(|e| format!("Invalid peer JSON: {e}"))?;
        let mode = parse_transport_mode(&raw_mode);
        let jitter = jitter_ms.clamp(10, 120) as u16;
        let bitrate = bitrate_kbps.clamp(64, 320) as u16;
        SenderEngine::start_with_mic(peer, mode, jitter, bitrate, is_mic != 0)
    }));

    match res {
        Ok(Ok(engine)) => register_session(engine) as jlong,
        _ => 0,
    }
}

#[no_mangle]
pub extern "system" fn Java_id_web_megapass_soundpipe_NativeBridge_nativeStopSession(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
) {
    if handle <= 0 {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        remove_and_stop_session(handle as u64);
    }));
}

#[derive(Serialize)]
struct VolumeResponse {
    ok: bool,
    volume_pct: Option<u8>,
    muted: Option<bool>,
    error: Option<String>,
}

#[derive(Serialize)]
struct QrDecodeResult {
    addr: String,
    pin: String,
}

#[no_mangle]
pub extern "system" fn Java_id_web_megapass_soundpipe_NativeBridge_nativeSetRemoteOutputVolume(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    volume_pct: jint,
) {
    if handle <= 0 {
        return;
    }
    let pct = volume_pct.clamp(0, 100) as u8;
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if let Some(engine) = lookup_session(handle as u64) {
            engine.set_remote_output_volume(pct);
        }
    }));
}

#[no_mangle]
pub extern "system" fn Java_id_web_megapass_soundpipe_NativeBridge_nativeSetRemoteMute(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    muted: jboolean,
) {
    if handle <= 0 {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if let Some(engine) = lookup_session(handle as u64) {
            engine.set_remote_output_mute(muted != 0);
        }
    }));
}

#[no_mangle]
pub extern "system" fn Java_id_web_megapass_soundpipe_NativeBridge_nativeSetRemoteOutputVolumeStandalone(
    mut env: JNIEnv,
    _class: JClass,
    peer_json: JString,
    volume_pct: jint,
) -> jstring {
    let pct = volume_pct.clamp(0, 100) as u8;
    let res = catch_unwind(AssertUnwindSafe(|| {
        let raw = get_string(&mut env, &peer_json)?;
        let peer: PeerRecord =
            serde_json::from_str(&raw).map_err(|e| format!("Invalid peer record: {e}"))?;
        set_remote_output_volume_state_sync(peer, pct)
    }));
    let payload = match res {
        Ok(Ok((v, m))) => VolumeResponse {
            ok: true,
            volume_pct: Some(v),
            muted: Some(m),
            error: None,
        },
        Ok(Err(e)) => VolumeResponse {
            ok: false,
            volume_pct: None,
            muted: None,
            error: Some(e),
        },
        Err(_) => VolumeResponse {
            ok: false,
            volume_pct: None,
            muted: None,
            error: Some("Internal native panic".into()),
        },
    };
    let json = serde_json::to_string(&payload).unwrap_or_else(|_| r#"{"ok":false}"#.to_string());
    to_jstring(&env, &json)
}

#[no_mangle]
pub extern "system" fn Java_id_web_megapass_soundpipe_NativeBridge_nativeSetRemoteMuteStandalone(
    mut env: JNIEnv,
    _class: JClass,
    peer_json: JString,
    muted: jboolean,
) -> jstring {
    let want_muted = muted != 0;
    let res = catch_unwind(AssertUnwindSafe(|| {
        let raw = get_string(&mut env, &peer_json)?;
        let peer: PeerRecord =
            serde_json::from_str(&raw).map_err(|e| format!("Invalid peer record: {e}"))?;
        set_remote_output_mute_sync(peer, want_muted)
    }));
    let payload = match res {
        Ok(Ok((v, m))) => VolumeResponse {
            ok: true,
            volume_pct: Some(v),
            muted: Some(m),
            error: None,
        },
        Ok(Err(e)) => VolumeResponse {
            ok: false,
            volume_pct: None,
            muted: None,
            error: Some(e),
        },
        Err(_) => VolumeResponse {
            ok: false,
            volume_pct: None,
            muted: None,
            error: Some("Internal native panic".into()),
        },
    };
    let json = serde_json::to_string(&payload).unwrap_or_else(|_| r#"{"ok":false}"#.to_string());
    to_jstring(&env, &json)
}

#[no_mangle]
pub extern "system" fn Java_id_web_megapass_soundpipe_NativeBridge_nativeGetRemoteOutputVolumeStandalone(
    mut env: JNIEnv,
    _class: JClass,
    peer_json: JString,
) -> jstring {
    let res = catch_unwind(AssertUnwindSafe(|| {
        let raw = get_string(&mut env, &peer_json)?;
        let peer: PeerRecord =
            serde_json::from_str(&raw).map_err(|e| format!("Invalid peer record: {e}"))?;
        get_remote_output_state_sync(peer)
    }));
    let payload = match res {
        Ok(Ok((v, m))) => VolumeResponse {
            ok: true,
            volume_pct: Some(v),
            muted: Some(m),
            error: None,
        },
        Ok(Err(e)) => VolumeResponse {
            ok: false,
            volume_pct: None,
            muted: None,
            error: Some(e),
        },
        Err(_) => VolumeResponse {
            ok: false,
            volume_pct: None,
            muted: None,
            error: Some("Internal native panic".into()),
        },
    };
    let json = serde_json::to_string(&payload).unwrap_or_else(|_| r#"{"ok":false}"#.to_string());
    to_jstring(&env, &json)
}

#[no_mangle]
pub extern "system" fn Java_id_web_megapass_soundpipe_NativeBridge_nativeDecodeQrLuma(
    env: JNIEnv,
    _class: JClass,
    y_plane: JByteArray,
    width: jint,
    height: jint,
    row_stride: jint,
) -> jstring {
    if width <= 0 || height <= 0 || row_stride <= 0 {
        return to_jstring(&env, "");
    }
    let decoded = catch_unwind(AssertUnwindSafe(|| -> Option<String> {
        let raw_bytes = env.convert_byte_array(&y_plane).ok()?;
        let (addr, pin) = decode_pairing_qr_luma(
            &raw_bytes,
            width as usize,
            height as usize,
            row_stride as usize,
        )?;
        serde_json::to_string(&QrDecodeResult { addr, pin }).ok()
    }))
    .ok()
    .flatten()
    .unwrap_or_default();
    to_jstring(&env, &decoded)
}

#[no_mangle]
pub extern "system" fn Java_id_web_megapass_soundpipe_NativeBridge_nativeSetGain(
    _env: JNIEnv,
    _class: JClass,
    handle: jlong,
    gain: jfloat,
) {
    if handle <= 0 {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if let Some(engine) = lookup_session(handle as u64) {
            engine.set_gain(gain);
        }
    }));
}

#[no_mangle]
pub extern "system" fn Java_id_web_megapass_soundpipe_NativeBridge_nativePushPcm16(
    env: JNIEnv,
    _class: JClass,
    handle: jlong,
    samples: JShortArray,
    count: jint,
    channels: jint,
) -> jint {
    if handle <= 0 || count <= 0 {
        return 0;
    }
    let res = catch_unwind(AssertUnwindSafe(|| {
        let Some(engine) = lookup_session(handle as u64) else {
            return 0;
        };
        let len = count as usize;
        let mut buf = vec![0i16; len];
        if env.get_short_array_region(&samples, 0, &mut buf).is_err() {
            return 0;
        }
        engine.push_pcm16(&buf, channels.max(1) as usize) as jint
    }));
    res.unwrap_or(0)
}

#[no_mangle]
pub extern "system" fn Java_id_web_megapass_soundpipe_NativeBridge_nativeTriggerTestTone(
    env: JNIEnv,
    _class: JClass,
    handle: jlong,
) -> jstring {
    let payload = if handle <= 0 {
        ActionResponse {
            ok: false,
            error: Some("No active session".to_string()),
        }
    } else {
        let res = catch_unwind(AssertUnwindSafe(|| {
            let Some(engine) = lookup_session(handle as u64) else {
                return Err("Session already closed".to_string());
            };
            engine.trigger_test_tone()
        }));
        match res {
            Ok(Ok(())) => ActionResponse {
                ok: true,
                error: None,
            },
            Ok(Err(e)) => ActionResponse {
                ok: false,
                error: Some(e),
            },
            Err(_) => ActionResponse {
                ok: false,
                error: Some("Internal native panic".to_string()),
            },
        }
    };
    let json = serde_json::to_string(&payload).unwrap_or_else(|_| "{\"ok\":false}".to_string());
    to_jstring(&env, &json)
}

#[no_mangle]
pub extern "system" fn Java_id_web_megapass_soundpipe_NativeBridge_nativePlayStandaloneTestTone(
    mut env: JNIEnv,
    _class: JClass,
    peer_json: JString,
    mode_str: JString,
    jitter_ms: jint,
    bitrate_kbps: jint,
) -> jstring {
    let res = catch_unwind(AssertUnwindSafe(|| {
        let raw_peer = get_string(&mut env, &peer_json)?;
        let raw_mode = get_string(&mut env, &mode_str)?;
        let peer: PeerRecord =
            serde_json::from_str(&raw_peer).map_err(|e| format!("Invalid peer JSON: {e}"))?;
        let mode = parse_transport_mode(&raw_mode);
        let jitter = jitter_ms.clamp(10, 120) as u16;
        let bitrate = bitrate_kbps.clamp(64, 320) as u16;
        play_standalone_test_tone_sync(peer, mode, jitter, bitrate)
    }));

    let payload = match res {
        Ok(Ok(())) => ActionResponse {
            ok: true,
            error: None,
        },
        Ok(Err(e)) => ActionResponse {
            ok: false,
            error: Some(e),
        },
        Err(_) => ActionResponse {
            ok: false,
            error: Some("Internal native panic during test tone".to_string()),
        },
    };
    let json = serde_json::to_string(&payload).unwrap_or_else(|_| "{\"ok\":false}".to_string());
    to_jstring(&env, &json)
}

#[no_mangle]
pub extern "system" fn Java_id_web_megapass_soundpipe_NativeBridge_nativeGetTelemetryJson(
    env: JNIEnv,
    _class: JClass,
    handle: jlong,
) -> jstring {
    let telem = if handle <= 0 {
        standalone_test_telemetry()
    } else {
        catch_unwind(AssertUnwindSafe(|| {
            lookup_session(handle as u64)
                .map(|engine| engine.telemetry())
                .unwrap_or_default()
        }))
        .unwrap_or_default()
    };
    let json = serde_json::to_string(&telem).unwrap_or_else(|_| "{}".to_string());
    to_jstring(&env, &json)
}

#[cfg(test)]
mod registry_tests {
    use super::*;
    use soundpipe_proto::ipc::TransportMode;

    #[test]
    fn test_session_registry_double_stop_and_stale_lookup_safe() {
        let peer = PeerRecord {
            peer_id: "test-peer".into(),
            name: "test".into(),
            last_addr: "127.0.0.1".into(),
            control_port: 1,
            peer_psk_hex: "00".repeat(32),
            preferred_mode: TransportMode::LanPcm,
            trim_pct: 100,
            auto_connect: false,
        };
        let eng = SenderEngine::start(peer, TransportMode::LanPcm, 15, 160).expect("start");
        let handle = register_session(eng);
        assert!(lookup_session(handle).is_some());
        remove_and_stop_session(handle);
        // Second stop & stale lookup must be safe no-ops
        remove_and_stop_session(handle);
        assert!(lookup_session(handle).is_none());
    }
}
