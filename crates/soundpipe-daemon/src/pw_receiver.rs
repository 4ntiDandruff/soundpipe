use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use pipewire as pw;
use pw::{properties::properties, spa};
use soundpipe_dsp::mixer::MultiSenderMixer;
use soundpipe_proto::packet::CHANNELS;
use spa::pod::Pod;

use crate::pw_sender::{build_f32_stereo_format_pod, ensure_pw_init, SENDER_NODE_NAME};
use crate::AudioError;

pub const RECEIVER_NODE_NAME: &str = "soundpipe_rx";

pub fn validate_target_sink(sink_name: &str) -> Result<(), AudioError> {
    let trimmed = sink_name.trim();
    if trimmed == SENDER_NODE_NAME || trimmed.contains(SENDER_NODE_NAME) {
        return Err(AudioError::SelfLoopBlocked);
    }
    Ok(())
}

struct ReceiverCallbackState {
    mixer: Arc<Mutex<MultiSenderMixer>>,
    scratch: Vec<f32>,
}

pub struct PwReceiverHandle {
    quit_tx: pw::channel::Sender<()>,
    thread: Option<JoinHandle<()>>,
}

impl PwReceiverHandle {
    pub fn start(
        target_sink: Option<String>,
        mixer: Arc<Mutex<MultiSenderMixer>>,
    ) -> Result<Self, AudioError> {
        if let Some(ref sink) = target_sink {
            if !sink.trim().is_empty() {
                validate_target_sink(sink)?;
            }
        }

        ensure_pw_init();
        let (quit_tx, quit_rx) = pw::channel::channel::<()>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();

        let thread = thread::Builder::new()
            .name("soundpipe-pw-receiver".into())
            .spawn(move || {
                let run_res = (|| -> Result<(), String> {
                    let mainloop = pw::main_loop::MainLoopRc::new(None)
                        .map_err(|e| format!("MainLoopRc::new failed: {e}"))?;
                    let context = pw::context::ContextRc::new(&mainloop, None)
                        .map_err(|e| format!("ContextRc::new failed: {e}"))?;
                    let core = context
                        .connect_rc(None)
                        .map_err(|e| format!("connect_rc failed: {e}"))?;

                    let mut props = properties! {
                        *pw::keys::MEDIA_TYPE => "Audio",
                        *pw::keys::MEDIA_CATEGORY => "Playback",
                        *pw::keys::MEDIA_ROLE => "Music",
                        *pw::keys::MEDIA_CLASS => "Stream/Output/Audio",
                        *pw::keys::NODE_NAME => RECEIVER_NODE_NAME,
                        *pw::keys::NODE_DESCRIPTION => "SoundPipe Receiver",
                        "audio.rate" => "48000",
                        *pw::keys::AUDIO_CHANNELS => "2",
                        "node.latency" => "240/48000",
                        "state.restore-props" => "false",
                        "state.default-volume" => "1.0",
                        "node.pause-on-idle" => "false",
                        "session.suspend-timeout-seconds" => "0",
                        "node.always-process" => "true",
                    };
                    if let Some(ref sink) = target_sink {
                        let s = sink.trim();
                        if !s.is_empty() {
                            props.insert("target.object", s);
                        }
                    }

                    let stream = pw::stream::StreamBox::new(&core, RECEIVER_NODE_NAME, props)
                        .map_err(|e| format!("StreamBox::new failed: {e}"))?;

                    let cb_state = ReceiverCallbackState {
                        mixer,
                        scratch: vec![0.0; 2048 * usize::from(CHANNELS)],
                    };

                    let _listener = stream
                        .add_local_listener_with_user_data(cb_state)
                        .process(|stream, st| {
                            let Some(mut buffer) = stream.dequeue_buffer() else {
                                return;
                            };
                            let req = buffer.requested() as usize;
                            let datas = buffer.datas_mut();
                            if datas.is_empty() {
                                return;
                            }
                            let stride = std::mem::size_of::<f32>() * usize::from(CHANNELS);
                            let data = &mut datas[0];
                            let n_frames = if let Some(slice) = data.data() {
                                let max_frames = slice.len() / stride;
                                let frames = if req > 0 {
                                    req.min(max_frames)
                                } else {
                                    max_frames.min(240)
                                };
                                let total_floats = frames * usize::from(CHANNELS);
                                st.scratch.resize(total_floats, 0.0);
                                if let Ok(mut guard) = st.mixer.try_lock() {
                                    guard.mix_block(&mut st.scratch[..total_floats]);
                                } else {
                                    st.scratch[..total_floats].fill(0.0);
                                }
                                for (dst, &sample) in slice[..frames * stride]
                                    .as_chunks_mut::<4>()
                                    .0
                                    .iter_mut()
                                    .zip(st.scratch[..total_floats].iter())
                                {
                                    *dst = sample.to_le_bytes();
                                }
                                frames
                            } else {
                                0
                            };
                            let chunk = data.chunk_mut();
                            *chunk.offset_mut() = 0;
                            *chunk.stride_mut() = stride as i32;
                            *chunk.size_mut() = (stride * n_frames) as u32;
                        })
                        .register()
                        .map_err(|e| format!("listener register failed: {e}"))?;

                    let pod_bytes = build_f32_stereo_format_pod();
                    let mut params = [Pod::from_bytes(&pod_bytes)
                        .ok_or_else(|| "invalid SPA format pod".to_string())?];

                    stream
                        .connect(
                            spa::utils::Direction::Output,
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
                    "PipeWire receiver startup timeout".into(),
                ));
            }
        }

        Ok(Self {
            quit_tx,
            thread: Some(thread),
        })
    }

    pub fn stop(mut self) {
        self.shutdown_inner();
    }

    fn shutdown_inner(&mut self) {
        let _ = self.quit_tx.send(());
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for PwReceiverHandle {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}
