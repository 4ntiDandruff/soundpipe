use std::sync::atomic::{AtomicI16, AtomicI8};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use soundpipe_dsp::meter::LevelMeter;
use soundpipe_dsp::test_tone::generate_test_tone_blocks;
use soundpipe_proto::config::PeerRecord;
use soundpipe_proto::control::ControlMsg;
use soundpipe_proto::ipc::TransportMode;
use soundpipe_proto::packet::SAMPLE_RATE;
use tokio::runtime::Builder;
use tokio::sync::watch;

use crate::engine::AndroidTelemetry;
use crate::pairing_client::{frame_samples_for_mode, parse_host_port};
use crate::session_client::{
    open_control_session, send_standalone_output_cmd, UdpPusher, VolumeSync,
};

static STANDALONE_TEST_METER: OnceLock<Mutex<AndroidTelemetry>> = OnceLock::new();

fn standalone_meter_cell() -> &'static Mutex<AndroidTelemetry> {
    STANDALONE_TEST_METER.get_or_init(|| Mutex::new(AndroidTelemetry::default()))
}

pub fn standalone_test_telemetry() -> AndroidTelemetry {
    standalone_meter_cell()
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

struct ResetStandaloneMeter;
impl Drop for ResetStandaloneMeter {
    fn drop(&mut self) {
        if let Ok(mut g) = standalone_meter_cell().lock() {
            *g = AndroidTelemetry::default();
        }
    }
}

pub fn play_standalone_test_tone_sync(
    peer: PeerRecord,
    mode: TransportMode,
    jitter_ms: u16,
    bitrate_kbps: u16,
) -> Result<(), String> {
    let addr = parse_host_port(&format!("{}:{}", peer.last_addr, peer.control_port))?;
    let frame_samples = frame_samples_for_mode(mode);
    let rt = Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("runtime init failed: {e}"))?;

    rt.block_on(async move {
        let (_cancel_tx, cancel_rx) = watch::channel(false);
        let (_vol_tx, vol_rx) = watch::channel::<Option<u8>>(None);
        let (_mute_tx, mute_rx) = watch::channel::<Option<bool>>(None);
        let dummy_vol = Arc::new(AtomicI16::new(-1));
        let dummy_mute = Arc::new(AtomicI8::new(-1));
        let sess = open_control_session(
            addr,
            &peer,
            mode,
            jitter_ms,
            bitrate_kbps,
            false,
            cancel_rx,
            VolumeSync {
                out_vol_rx: vol_rx,
                out_mute_rx: mute_rx,
                server_vol_out: dummy_vol,
                server_mute_out: dummy_mute,
            },
        )
        .await?;
        let mut udp = UdpPusher::new(&sess, mode, u32::from(bitrate_kbps)).await?;
        let blocks = generate_test_tone_blocks(SAMPLE_RATE, frame_samples);
        let frame_dur = Duration::from_millis(if frame_samples <= 240 { 5 } else { 10 });
        let mut pace = tokio::time::interval(frame_dur);
        pace.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        let _reset_guard = ResetStandaloneMeter;
        let mut meter = LevelMeter::new();
        let mut frames_sent = 0u64;
        for block in &blocks {
            pace.tick().await;
            udp.send_frame(block).await?;
            frames_sent += 1;
            if frames_sent.is_multiple_of(4) {
                let lv = meter.process_interleaved(block);
                if let Ok(mut g) = standalone_meter_cell().lock() {
                    g.connected = true;
                    g.rms_l_db = lv.rms_l_db;
                    g.rms_r_db = lv.rms_r_db;
                    g.peak_l_db = lv.peak_l_db;
                    g.peak_r_db = lv.peak_r_db;
                    g.frames_sent = frames_sent;
                }
            }
        }
        let silence = vec![0.0f32; frame_samples * 2];
        for _ in 0..8 {
            pace.tick().await;
            let _ = udp.send_frame(&silence).await;
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
        sess.shutdown();
        Ok(())
    })
}

fn run_standalone_output_cmd(peer: PeerRecord, msg: ControlMsg) -> Result<(u8, bool), String> {
    let addr = parse_host_port(&format!("{}:{}", peer.last_addr, peer.control_port))?;
    let rt = Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("runtime init failed: {e}"))?;
    rt.block_on(send_standalone_output_cmd(addr, &peer, msg))
}

pub fn set_remote_output_volume_sync(peer: PeerRecord, volume_pct: u8) -> Result<u8, String> {
    let (v, _) = run_standalone_output_cmd(
        peer,
        ControlMsg::SetOutputVolume {
            volume_pct: volume_pct.min(100),
        },
    )?;
    Ok(v)
}

pub fn set_remote_output_volume_state_sync(
    peer: PeerRecord,
    volume_pct: u8,
) -> Result<(u8, bool), String> {
    run_standalone_output_cmd(
        peer,
        ControlMsg::SetOutputVolume {
            volume_pct: volume_pct.min(100),
        },
    )
}

pub fn get_remote_output_volume_sync(peer: PeerRecord) -> Result<u8, String> {
    let (v, _) = run_standalone_output_cmd(peer, ControlMsg::GetOutputVolume)?;
    Ok(v)
}

pub fn get_remote_output_state_sync(peer: PeerRecord) -> Result<(u8, bool), String> {
    run_standalone_output_cmd(peer, ControlMsg::GetOutputVolume)
}

pub fn set_remote_output_mute_sync(peer: PeerRecord, muted: bool) -> Result<(u8, bool), String> {
    run_standalone_output_cmd(peer, ControlMsg::SetOutputMute { muted })
}
