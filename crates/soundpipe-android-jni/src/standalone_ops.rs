use std::sync::atomic::AtomicI16;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use soundpipe_dsp::meter::LevelMeter;
use soundpipe_dsp::test_tone::generate_test_tone_blocks;
use soundpipe_proto::config::PeerRecord;
use soundpipe_proto::ipc::TransportMode;
use soundpipe_proto::packet::SAMPLE_RATE;
use tokio::runtime::Builder;
use tokio::sync::watch;

use crate::engine::AndroidTelemetry;
use crate::pairing_client::{frame_samples_for_mode, parse_host_port};
use crate::session_client::{
    open_control_session, send_standalone_volume_cmd, UdpPusher, VolumeSync,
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
        let srv_vol = Arc::new(AtomicI16::new(-1));
        let sess = open_control_session(
            addr,
            &peer,
            mode,
            jitter_ms,
            bitrate_kbps,
            cancel_rx,
            VolumeSync {
                out_vol_rx: vol_rx,
                server_vol_out: srv_vol,
            },
        )
        .await?;
        let mut udp = UdpPusher::new(&sess, mode, u32::from(bitrate_kbps)).await?;
        let mut blocks = generate_test_tone_blocks(SAMPLE_RATE, frame_samples);
        let silence = vec![0.0f32; frame_samples * 2];
        for _ in 0..8 {
            blocks.push(silence.clone());
        }
        let _reset_guard = ResetStandaloneMeter;
        let mut meter = LevelMeter::new();
        let frame_dur = Duration::from_millis(if frame_samples <= 240 { 5 } else { 10 });
        let mut pace = tokio::time::interval(frame_dur);
        pace.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        for (idx, block) in blocks.iter().enumerate() {
            pace.tick().await;
            if sess.is_finished() {
                sess.shutdown();
                return Err("Receiver closed connection during test tone".to_string());
            }
            udp.send_frame(block).await?;
            let lv = meter.process_interleaved(block);
            if idx.is_multiple_of(2) {
                if let Ok(mut t) = standalone_meter_cell().lock() {
                    t.rms_l_db = lv.rms_l_db;
                    t.rms_r_db = lv.rms_r_db;
                    t.peak_l_db = lv.peak_l_db;
                    t.peak_r_db = lv.peak_r_db;
                    t.clipped_samples = meter.total_clipped;
                }
            }
        }
        // Small drain window so receiver plays final block before control teardown
        tokio::time::sleep(Duration::from_millis(80)).await;
        sess.shutdown();
        Ok(())
    })
}

pub fn set_remote_output_volume_sync(peer: PeerRecord, volume_pct: u8) -> Result<u8, String> {
    let addr = parse_host_port(&format!("{}:{}", peer.last_addr, peer.control_port))?;
    let rt = Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("runtime init failed: {e}"))?;
    rt.block_on(send_standalone_volume_cmd(
        addr,
        &peer,
        Some(volume_pct.min(100)),
    ))
}

pub fn get_remote_output_volume_sync(peer: PeerRecord) -> Result<u8, String> {
    let addr = parse_host_port(&format!("{}:{}", peer.last_addr, peer.control_port))?;
    let rt = Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("runtime init failed: {e}"))?;
    rt.block_on(send_standalone_volume_cmd(addr, &peer, None))
}
