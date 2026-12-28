use std::process::Command;
use std::sync::Once;
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Mutex;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use pipewire as pw;
use pw::{properties::properties, spa};
use soundpipe_proto::packet::{CHANNELS, SAMPLE_RATE};
use spa::pod::Pod;
use tokio::sync::mpsc;

use crate::gain_guard::{find_default_sink_name, find_node_id_by_name, run_pw_dump};
use crate::AudioError;

pub use crate::SENDER_NODE_NAME;
static PW_INIT: Once = Once::new();

pub fn ensure_pw_init() {
    PW_INIT.call_once(|| {
        pw::init();
    });
}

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

pub(crate) fn pct_to_pw_cubic(pct: u8) -> f32 {
    (f32::from(pct.min(100)) / 100.0).powi(3)
}

pub(crate) fn pw_cubic_to_pct(cubic: f32) -> u8 {
    (cubic.clamp(0.0, 1.0).cbrt() * 100.0).round() as u8
}

struct SenderCallbackState {
    frame_samples: usize,
    pending: Vec<f32>,
    tx: mpsc::Sender<Vec<f32>>,
    applied_vol: Rc<Cell<Option<u8>>>,
    applied_mute: Rc<Cell<Option<bool>>>,
    seeded: Rc<Cell<bool>>,
    local_vol_tx: mpsc::Sender<(Option<u8>, Option<bool>)>,
}

pub struct PwSenderHandle {
    quit_tx: pw::channel::Sender<()>,
    vol_cmd_tx: pw::channel::Sender<(u8, bool)>,
    local_vol_rx: Mutex<Option<mpsc::Receiver<LocalVolumeChange>>>,
    thread: Option<JoinHandle<()>>,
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
        let (quit_tx, quit_rx) = pw::channel::channel::<()>();
        let (vol_cmd_tx, vol_cmd_rx) = pw::channel::channel::<(u8, bool)>();
        let (local_vol_tx, local_vol_rx) = mpsc::channel::<(Option<u8>, Option<bool>)>(16);
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let desc = format!("SoundPipe ({server_name})");
        let chunk_frames = frame_samples.max(240);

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

                    // Native Audio/Sink pw_stream guarantees OS volume slider applies channelVolumes cleanly
                    let props = properties! {
                        *pw::keys::MEDIA_TYPE => "Audio",
                        *pw::keys::MEDIA_CLASS => "Audio/Sink",
                        *pw::keys::NODE_NAME => SENDER_NODE_NAME,
                        *pw::keys::NODE_DESCRIPTION => desc.as_str(),
                        "audio.rate" => "48000",
                        *pw::keys::AUDIO_CHANNELS => "2",
                        "audio.position" => "FL,FR",
                        "node.latency" => "512/48000",
                        "state.default-volume" => "1.0",
                        "node.pause-on-idle" => "false",
                        "session.suspend-timeout-seconds" => "0",
                        "node.always-process" => "true",
                    };

                    let stream = pw::stream::StreamRc::new(core.clone(), SENDER_NODE_NAME, props)
                        .map_err(|e| format!("StreamRc::new failed: {e}"))?;
                    let applied_vol = Rc::new(Cell::new(None));
                    let applied_mute = Rc::new(Cell::new(None));
                    let seeded = Rc::new(Cell::new(false));

                    let cb_state = SenderCallbackState {
                        frame_samples: chunk_frames,
                        pending: Vec::with_capacity(chunk_frames * 4),
                        tx: frame_tx,
                        applied_vol: applied_vol.clone(),
                        applied_mute: applied_mute.clone(),
                        seeded: seeded.clone(),
                        local_vol_tx,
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
                        .control_info(|_stream, st, id, control| {
                            if !st.seeded.get() || control.is_null() {
                                return;
                            }
                            let (n_values, values_ptr) = unsafe {
                                ((*control).n_values, (*control).values)
                            };
                            if n_values == 0 || values_ptr.is_null() {
                                return;
                            }
                            let val = unsafe { *values_ptr };
                            if id == spa::sys::SPA_PROP_channelVolumes {
                                let pct = pw_cubic_to_pct(val);
                                if st.applied_vol.get() != Some(pct) {
                                    st.applied_vol.set(Some(pct));
                                    let _ = st.local_vol_tx.try_send((Some(pct), None));
                                }
                            } else if id == spa::sys::SPA_PROP_mute {
                                let muted = val >= 0.5;
                                if st.applied_mute.get() != Some(muted) {
                                    st.applied_mute.set(Some(muted));
                                    let _ = st.local_vol_tx.try_send((None, Some(muted)));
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
                            pw::stream::StreamFlags::MAP_BUFFERS
                                | pw::stream::StreamFlags::RT_PROCESS,
                            &mut params,
                        )
                        .map_err(|e| format!("stream.connect failed: {e}"))?;

                    let ml_clone = mainloop.clone();
                    let _attached = quit_rx.attach(mainloop.loop_(), move |_| {
                        ml_clone.quit();
                    });
                    let stream_vol = stream.clone();
                    let _vol_attached = vol_cmd_rx.attach(mainloop.loop_(), move |(vol_pct, muted)| {
                        let clamped = vol_pct.min(100);
                        applied_vol.set(Some(clamped));
                        applied_mute.set(Some(muted));
                        seeded.set(true);
                        let cubic = pct_to_pw_cubic(clamped);
                        let _ = stream_vol.set_control(
                            spa::sys::SPA_PROP_channelVolumes,
                            &[cubic, cubic],
                        );
                        let _ = stream_vol.set_control(
                            spa::sys::SPA_PROP_mute,
                            &[if muted { 1.0 } else { 0.0 }],
                        );
                    });

                    let _ = ready_tx.send(Ok(()));
                    mainloop.run();
                    Ok(())
                })();

                if let Err(err) = run_res {
                    let _ = ready_tx.send(Err(err));
                }
            })
            .map_err(|e| AudioError::PipeWire(e.to_string()))?;

        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                let _ = thread.join();
                return Err(AudioError::PipeWire(e));
            }
            Err(_) => {
                let _ = quit_tx.send(());
                let _ = thread.join();
                return Err(AudioError::PipeWire(
                    "PipeWire sender startup timeout".into(),
                ));
            }
        }

        let default_guard = if auto_default {
            DefaultSinkGuard::activate(WpctlSinkSwitcher, SENDER_NODE_NAME).ok()
        } else {
            None
        };

        Ok(Self {
            quit_tx,
            vol_cmd_tx,
            local_vol_rx: Mutex::new(Some(local_vol_rx)),
            thread: Some(thread),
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
        if let Some(guard) = self.default_guard.take() {
            let _ = guard.restore();
        }
        let _ = self.quit_tx.send(());
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for PwSenderHandle {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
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
    fn test_pw_cubic_volume_roundtrip() {
        for pct in [0u8, 10, 25, 50, 65, 75, 90, 100] {
            let cubic = pct_to_pw_cubic(pct);
            assert!((0.0..=1.0).contains(&cubic));
            assert_eq!(pw_cubic_to_pct(cubic), pct);
        }
        assert_eq!(pct_to_pw_cubic(50), 0.125);
        assert_eq!(pw_cubic_to_pct(0.125), 50);
    }
}
