use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use pipewire as pw;
use pw::spa;
use pipewire::properties::properties;
use spa::pod::Pod;
use soundpipe_proto::packet::{CHANNELS, SAMPLE_RATE};
use tokio::sync::mpsc;

use crate::gain_guard::{find_default_sink_name, find_node_id_by_name, run_pw_dump};
use crate::AudioError;

pub const SENDER_NODE_NAME: &str = "soundpipe_out";
const CAPTURE_NODE_NAME: &str = "soundpipe_out_cap";


pub trait DefaultSinkSwitcher: Send + Sync {
    fn get_default_sink(&self) -> Result<Option<String>, AudioError>;
    fn set_default_sink(&self, sink_name: &str) -> Result<(), AudioError>;
}

#[derive(Clone, Default)]
pub struct WpctlSinkSwitcher;

impl DefaultSinkSwitcher for WpctlSinkSwitcher {
    fn get_default_sink(&self) -> Result<Option<String>, AudioError> {
        let dump = run_pw_dump()?;
        Ok(find_default_sink_name(&dump))
    }

    fn set_default_sink(&self, sink_name: &str) -> Result<(), AudioError> {
        let mut node_id = None;
        for _ in 0..10 {
            if let Ok(dump) = run_pw_dump() {
                if let Some(id) = find_node_id_by_name(&dump, sink_name) {
                    node_id = Some(id);
                    break;
                }
            }
            thread::sleep(Duration::from_millis(50));
        }
        let id = node_id.ok_or_else(|| {
            AudioError::PipeWire(format!("sink '{sink_name}' not found in PipeWire graph"))
        })?;
        let status = Command::new("wpctl")
            .args(["set-default", &id.to_string()])
            .status()?;
        if !status.success() {
            return Err(AudioError::PipeWire(format!(
                "wpctl set-default {id} exited with {status}"
            )));
        }
        Ok(())
    }
}

pub struct DefaultSinkGuard<S: DefaultSinkSwitcher> {
    switcher: S,
    previous: Option<String>,
    restored: bool,
}

impl<S: DefaultSinkSwitcher> DefaultSinkGuard<S> {
    pub fn activate(switcher: S, target_sink: &str) -> Result<Self, AudioError> {
        let current = switcher.get_default_sink()?;
        let previous = current.filter(|name| name != target_sink);
        switcher.set_default_sink(target_sink)?;
        Ok(Self {
            switcher,
            previous,
            restored: false,
        })
    }

    pub fn restore(mut self) -> Result<(), AudioError> {
        self.restore_inner()
    }

    fn restore_inner(&mut self) -> Result<(), AudioError> {
        if self.restored {
            return Ok(());
        }
        self.restored = true;
        if let Some(prev) = self.previous.take() {
            self.switcher.set_default_sink(&prev)?;
        }
        Ok(())
    }
}

impl<S: DefaultSinkSwitcher> Drop for DefaultSinkGuard<S> {
    fn drop(&mut self) {
        let _ = self.restore_inner();
    }
}

pub(crate) type LocalVolumeChange = (Option<u8>, Option<bool>);

pub(crate) fn parse_wpctl_volume_line(line: &str) -> Option<(u8, bool)> {
    // Format: "Volume: 0.50" or "Volume: 0.50 [MUTED]"
    let rest = line.trim().strip_prefix("Volume:")?.trim();
    let muted = rest.contains("[MUTED]");
    let num_str = rest.split_whitespace().next()?;
    let linear: f32 = num_str.parse().ok()?;
    let pct = (linear.clamp(0.0, 1.0) * 100.0).round() as u8;
    Some((pct, muted))
}

struct SenderCallbackState {
    frame_samples: usize,
    pending: Vec<f32>,
    tx: mpsc::Sender<Vec<f32>>,
}

const LOCAL_ECHO_SUPPRESS_MS: u64 = 600;

pub(crate) fn should_apply_remote_state(
    seeded: bool,
    last_local_change: Option<Instant>,
    now: Instant,
) -> bool {
    if !seeded {
        return true;
    }
    match last_local_change {
        Some(t) => now.saturating_duration_since(t) >= Duration::from_millis(LOCAL_ECHO_SUPPRESS_MS),
        None => true,
    }
}

struct SyncState {
    applied_vol: Option<u8>,
    applied_mute: Option<bool>,
    seeded: bool,
    last_local_change: Option<Instant>,
}

pub struct PwSenderHandle {
    quit_tx: pw::channel::Sender<()>,
    vol_cmd_tx: pw::channel::Sender<(u8, bool)>,
    local_vol_rx: Mutex<Option<mpsc::Receiver<LocalVolumeChange>>>,
    stop_flag: Arc<AtomicBool>,
    sub_child: Arc<Mutex<Option<Child>>>,
    null_module_id: Option<String>,
    thread: Option<JoinHandle<()>>,
    watch_thread: Option<JoinHandle<()>>,
    default_guard: Option<DefaultSinkGuard<WpctlSinkSwitcher>>,
}

impl PwSenderHandle {
    pub fn start(
        server_name: &str,
        auto_default: bool,
        frame_samples: usize,
        frame_tx: mpsc::Sender<Vec<f32>>,
    ) -> Result<Self, AudioError> {
        ensure_pw_init();

        // Load a null sink with monitor.channel-volumes=false so the KDE Audio Volume slider
        // stays 2-way synced while captured PCM stays bit-exact unity (zero double attenuation).
        let module_id = load_null_sink(server_name)?;
        let sink_id = match wait_for_sink_id(SENDER_NODE_NAME) {
            Ok(id) => id,
            Err(e) => {
                unload_module(&module_id);
                return Err(e);
            }
        };
        let _ = disable_monitor_channel_volumes(sink_id);

        let (quit_tx, quit_rx) = pw::channel::channel::<()>();
        let (vol_cmd_tx, vol_cmd_rx) = pw::channel::channel::<(u8, bool)>();
        let (local_vol_tx, local_vol_rx) = mpsc::channel::<LocalVolumeChange>(16);
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let sync_state = Arc::new(Mutex::new(SyncState {
            applied_vol: None,
            applied_mute: None,
            seeded: false,
            last_local_change: None,
        }));
        let stop_flag = Arc::new(AtomicBool::new(false));
        let sub_child: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
        let chunk_frames = frame_samples.max(240);

        let sync_for_cmd = sync_state.clone();
        let sink_id_str = sink_id.to_string();
        let thread = thread::Builder::new()
            .name("soundpipe-pw-sender".into())
            .spawn(move || {
                let run_res = (|| -> Result<(), String> {
                    let mainloop = pw::main_loop::MainLoopRc::new(None)
                        .map_err(|e| format!("MainLoopRc::new failed: {e}"))?;
                    let context = pw::context::ContextRc::new(&mainloop, None)
                        .map_err(|e| format!("ContextRc::new failed: {e}"))?;
                    let core = context
                        .connect_rc(None)
                        .map_err(|e| format!("connect_rc failed: {e}"))?;

                    let props = properties! {
                        *pw::keys::MEDIA_TYPE => "Audio",
                        *pw::keys::MEDIA_CATEGORY => "Capture",
                        *pw::keys::MEDIA_ROLE => "Music",
                        *pw::keys::MEDIA_CLASS => "Stream/Input/Audio",
                        *pw::keys::NODE_NAME => CAPTURE_NODE_NAME,
                        *pw::keys::TARGET_OBJECT => SENDER_NODE_NAME,
                        "stream.capture.sink" => "true",
                        "audio.rate" => "48000",
                        *pw::keys::AUDIO_CHANNELS => "2",
                        "audio.position" => "FL,FR",
                        "node.latency" => "512/48000",
                        "node.pause-on-idle" => "false",
                        "session.suspend-timeout-seconds" => "0",
                        "node.always-process" => "true",
                    };

                    let stream = pw::stream::StreamBox::new(&core, CAPTURE_NODE_NAME, props)
                        .map_err(|e| format!("StreamBox::new failed: {e}"))?;

                    let cb_state = SenderCallbackState {
                        frame_samples: chunk_frames,
                        pending: Vec::with_capacity(chunk_frames * 4),
                        tx: frame_tx,
                    };

                    let _listener = stream
                        .add_local_listener_with_user_data(cb_state)
                        .process(|stream, st| {
                            let Some(mut buffer) = stream.dequeue_buffer() else {
                                return;
                            };
                            let datas = buffer.datas_mut();
                            if datas.is_empty() {
                                return;
                            }
                            let data = &mut datas[0];
                            let offset = data.chunk().offset() as usize;
                            let size = data.chunk().size() as usize;
                            if size == 0 {
                                return;
                            }
                            if let Some(slice) = data.data() {
                                let end = offset.saturating_add(size).min(slice.len());
                                if end > offset {
                                    for bytes in slice[offset..end].as_chunks::<4>().0 {
                                        st.pending.push(f32::from_le_bytes(*bytes));
                                    }
                                    let chunk_floats = st.frame_samples * usize::from(CHANNELS);
                                    while st.pending.len() >= chunk_floats {
                                        let chunk: Vec<f32> =
                                            st.pending.drain(..chunk_floats).collect();
                                        let _ = st.tx.try_send(chunk);
                                    }
                                }
                            }
                        })
                        .register()
                        .map_err(|e| format!("listener register failed: {e}"))?;

                    let pod_bytes = build_f32_stereo_format_pod();
                    let mut params = [Pod::from_bytes(&pod_bytes)
                        .ok_or_else(|| "invalid SPA format pod".to_string())?];

                    stream
                        .connect(
                            spa::utils::Direction::Input,
                            None,
                            pw::stream::StreamFlags::AUTOCONNECT
                                | pw::stream::StreamFlags::MAP_BUFFERS
                                | pw::stream::StreamFlags::RT_PROCESS,
                            &mut params,
                        )
                        .map_err(|e| format!("stream.connect failed: {e}"))?;

                    let ml_clone = mainloop.clone();
                    let _attached = quit_rx.attach(mainloop.loop_(), move |_| {
                        ml_clone.quit();
                    });

                    let _vol_attached = vol_cmd_rx.attach(mainloop.loop_(), move |(vol_pct, muted)| {
                        let clamped = vol_pct.min(100);
                        let should_apply = if let Ok(mut st) = sync_for_cmd.lock() {
                            if !should_apply_remote_state(st.seeded, st.last_local_change, Instant::now()) {
                                false
                            } else {
                                st.applied_vol = Some(clamped);
                                st.applied_mute = Some(muted);
                                st.seeded = true;
                                true
                            }
                        } else {
                            false
                        };
                        if should_apply {
                            apply_wpctl_volume_and_mute(&sink_id_str, clamped, muted);
                        }
                    });

                    let _ = ready_tx.send(Ok(()));
                    mainloop.run();
                    Ok(())
                })();
                if let Err(err) = run_res {
                    let _ = ready_tx.send(Err(err));
                }
            })
            .map_err(|e| AudioError::PipeWire(format!("spawn sender thread failed: {e}")))?;

        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                unload_module(&module_id);
                return Err(AudioError::PipeWire(e));
            }
            Err(_) => {
                let _ = quit_tx.send(());
                unload_module(&module_id);
                return Err(AudioError::PipeWire("PipeWire sender init timed out".into()));
            }
        }

        // Event-driven watcher (0% idle CPU) forwarding KDE/wpctl slider changes to remote peer.
        let watch_stop = stop_flag.clone();
        let watch_sync = sync_state.clone();
        let watch_child = sub_child.clone();
        let watch_thread = thread::Builder::new()
            .name("soundpipe-pw-volwatch".into())
            .spawn(move || {
                let mut child = match Command::new("pactl")
                    .args(["subscribe"])
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .spawn()
                {
                    Ok(c) => c,
                    Err(_) => return,
                };
                let Some(stdout) = child.stdout.take() else {
                    let _ = child.kill();
                    return;
                };
                if let Ok(mut slot) = watch_child.lock() {
                    *slot = Some(child);
                }
                let sink_id_s = sink_id.to_string();
                let reader = BufReader::new(stdout);
                for line in reader.lines() {
                    if watch_stop.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(line) = line else { break; };
                    if !line.contains("change") || !line.contains("sink") {
                        continue;
                    }
                    let Some((pct, muted)) = read_wpctl_volume_and_mute(&sink_id_s) else {
                        continue;
                    };
                    let mut send_vol = None;
                    let mut send_mute = None;
                    if let Ok(mut st) = watch_sync.lock() {
                        if !st.seeded {
                            continue;
                        }
                        if st.applied_vol != Some(pct) {
                            st.applied_vol = Some(pct);
                            send_vol = Some(pct);
                        }
                        if st.applied_mute != Some(muted) {
                            st.applied_mute = Some(muted);
                            send_mute = Some(muted);
                        }
                    }
                    if send_vol.is_some() || send_mute.is_some() {
                        if let Ok(mut st) = watch_sync.lock() {
                            st.last_local_change = Some(Instant::now());
                        }
                        let _ = local_vol_tx.try_send((send_vol, send_mute));
                    }
                }
            })
            .ok();

        let default_guard = if auto_default {
            thread::sleep(Duration::from_millis(80));
            let guard = DefaultSinkGuard::activate(WpctlSinkSwitcher, SENDER_NODE_NAME).ok();
            if guard.is_some() {
                move_existing_streams_to_sender_sink();
            }
            guard
        } else {
            None
        };

        Ok(Self {
            quit_tx,
            vol_cmd_tx,
            local_vol_rx: Mutex::new(Some(local_vol_rx)),
            stop_flag,
            sub_child,
            null_module_id: Some(module_id),
            thread: Some(thread),
            watch_thread,
            default_guard,
        })
    }

    pub fn vol_cmd_sender(&self) -> pw::channel::Sender<(u8, bool)> {
        self.vol_cmd_tx.clone()
    }

    pub fn set_output_state(&self, volume_pct: u8, muted: bool) {
        let _ = self.vol_cmd_tx.send((volume_pct.min(100), muted));
    }

    pub fn take_local_volume_rx(&self) -> Option<mpsc::Receiver<LocalVolumeChange>> {
        self.local_vol_rx.lock().ok().and_then(|mut g| g.take())
    }

    pub fn stop(mut self) {
        self.shutdown_inner();
    }

    fn shutdown_inner(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        if let Ok(mut slot) = self.sub_child.lock() {
            if let Some(mut c) = slot.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
        if let Some(guard) = self.default_guard.take() {
            let _ = guard.restore();
        }
        let _ = self.quit_tx.send(());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        if let Some(t) = self.watch_thread.take() {
            let _ = t.join();
        }
        if let Some(mod_id) = self.null_module_id.take() {
            unload_module(&mod_id);
        }
    }
}

impl Drop for PwSenderHandle {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}

pub(crate) fn ensure_pw_init() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        pw::init();
    });
}

fn move_existing_streams_to_sender_sink() {
    let Ok(out) = Command::new("pactl")
        .args(["list", "short", "sink-inputs"])
        .output()
    else {
        return;
    };
    if !out.status.success() {
        return;
    }
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let Some(id) = line.split_whitespace().next() else {
            continue;
        };
        if id.bytes().all(|b| b.is_ascii_digit()) {
            let _ = Command::new("pactl")
                .args(["move-sink-input", id, SENDER_NODE_NAME])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

fn load_null_sink(server_name: &str) -> Result<String, AudioError> {
    let safe_desc: String = format!("SoundPipe ({server_name})")
        .chars()
        .map(|c| if c.is_alphanumeric() || " ()-_.".contains(c) { c } else { ' ' })
        .collect();
    let desc_prop = format!("sink_properties=node.description=\"{safe_desc}\"");
    let out = Command::new("pactl")
        .args([
            "load-module",
            "module-null-sink",
            &format!("sink_name={SENDER_NODE_NAME}"),
            &desc_prop,
            "rate=48000",
            "channels=2",
            "channel_map=front-left,front-right",
        ])
        .output()
        .map_err(|e| AudioError::PipeWire(format!("pactl load-module failed: {e}")))?;
    if !out.status.success() {
        return Err(AudioError::PipeWire(format!(
            "module-null-sink failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn unload_module(module_id: &str) {
    if module_id.trim().is_empty() {
        return;
    }
    let _ = Command::new("pactl")
        .args(["unload-module", module_id.trim()])
        .output();
}

fn wait_for_sink_id(node_name: &str) -> Result<u32, AudioError> {
    for _ in 0..20 {
        if let Ok(out) = Command::new("pw-dump").output() {
            if out.status.success() {
                if let Ok(dump) = String::from_utf8(out.stdout) {
                    if let Some(id) = find_node_id_by_name(&dump, node_name) {
                        return Ok(id);
                    }
                }
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
    Err(AudioError::PipeWire(format!(
        "null sink {node_name} did not appear in PipeWire"
    )))
}

fn disable_monitor_channel_volumes(sink_id: u32) -> Result<(), AudioError> {
    let out = Command::new("pw-cli")
        .args([
            "s",
            &sink_id.to_string(),
            "Props",
            r#"{ params = [ "monitor.channel-volumes" false ] }"#,
        ])
        .output()
        .map_err(|e| AudioError::PipeWire(format!("pw-cli set monitor.channel-volumes: {e}")))?;
    if !out.status.success() {
        return Err(AudioError::PipeWire(
            String::from_utf8_lossy(&out.stderr).trim().to_string(),
        ));
    }
    Ok(())
}

fn apply_wpctl_volume_and_mute(sink_id: &str, pct: u8, muted: bool) {
    let vol_arg = format!("{:.2}", f32::from(pct.min(100)) / 100.0);
    let _ = Command::new("wpctl")
        .args(["set-volume", sink_id, &vol_arg])
        .output();
    let _ = Command::new("wpctl")
        .args(["set-mute", sink_id, if muted { "1" } else { "0" }])
        .output();
}

fn read_wpctl_volume_and_mute(sink_id: &str) -> Option<(u8, bool)> {
    let out = Command::new("wpctl")
        .args(["get-volume", sink_id])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&out.stdout);
    parse_wpctl_volume_line(&line)
}

pub(crate) fn build_f32_stereo_format_pod() -> Vec<u8> {
    let mut audio_info = spa::param::audio::AudioInfoRaw::new();
    audio_info.set_format(spa::param::audio::AudioFormat::F32LE);
    audio_info.set_rate(SAMPLE_RATE);
    audio_info.set_channels(u32::from(CHANNELS));
    let mut position = [0; spa::param::audio::MAX_CHANNELS];
    position[0] = spa::sys::SPA_AUDIO_CHANNEL_FL;
    position[1] = spa::sys::SPA_AUDIO_CHANNEL_FR;
    audio_info.set_position(position);

    spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(spa::pod::Object {
            type_: spa::sys::SPA_TYPE_OBJECT_Format,
            id: spa::sys::SPA_PARAM_EnumFormat,
            properties: audio_info.into(),
        }),
    )
    .expect("SPA format pod serialization must succeed")
    .0
    .into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_wpctl_volume_line() {
        assert_eq!(parse_wpctl_volume_line("Volume: 0.50\n"), Some((50, false)));
        assert_eq!(parse_wpctl_volume_line("Volume: 0.72 [MUTED]\n"), Some((72, true)));
        assert_eq!(parse_wpctl_volume_line("Volume: 1.00"), Some((100, false)));
        assert_eq!(parse_wpctl_volume_line("invalid"), None);
    }

    #[test]
    fn test_echo_suppress_window() {
        let t0 = Instant::now();
        // Initial unseeded remote state must always apply
        assert!(should_apply_remote_state(false, Some(t0), t0));
        // Stale echo during active local scroll must be suppressed
        assert!(!should_apply_remote_state(true, Some(t0), t0 + Duration::from_millis(120)));
        assert!(!should_apply_remote_state(true, Some(t0), t0 + Duration::from_millis(599)));
        // Legitimate remote update after window must apply
        assert!(should_apply_remote_state(true, Some(t0), t0 + Duration::from_millis(600)));
        assert!(should_apply_remote_state(true, None, t0));
    }
}
