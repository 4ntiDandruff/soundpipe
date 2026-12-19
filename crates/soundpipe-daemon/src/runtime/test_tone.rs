use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use soundpipe_dsp::mixer::MultiSenderMixer;
use soundpipe_dsp::test_tone::generate_test_tone_blocks;
use soundpipe_proto::ipc::{DaemonRole, IpcResponse};
use soundpipe_proto::packet::{LAN_PCM_FRAME_SAMPLES, SAMPLE_RATE};

use crate::audio_platform::{start_receiver, validate_target_sink};

use super::{err_resp, DaemonRuntime};

impl DaemonRuntime {
    pub(super) async fn play_test_tone(&self) -> IpcResponse {
        let (role, receiver_running, output_sink) = {
            let guard = self.state.inner.read().await;
            let effective_role = if guard.receiver_running {
                DaemonRole::Receiver
            } else if guard.connected_peer_id.is_some() {
                DaemonRole::Sender
            } else {
                guard.config.role
            };
            (
                effective_role,
                guard.receiver_running,
                guard.config.output_sink.clone(),
            )
        };

        if role == DaemonRole::Sender {
            let sender_guard = self.sender.lock().await;
            let Some(live) = sender_guard.as_ref() else {
                return err_resp(
                    "not_connected",
                    "Connect to a receiver first to test the audio tunnel",
                );
            };
            let mut blocks = generate_test_tone_blocks(SAMPLE_RATE, live.frame_samples);
            // Append trailing silence frames so meters drop smoothly back to -inf when sink is idle
            let silence = vec![0.0f32; live.frame_samples * 2];
            for _ in 0..8 {
                blocks.push(silence.clone());
            }
            if let Ok(mut q) = live.test_overlay.lock() {
                q.clear();
                q.extend(blocks);
            }
            live.test_notify.notify_one();
            return IpcResponse::Ok {
                message: "Playing Left -> Right -> Stereo test tone over tunnel".into(),
            };
        }

        // Receiver mode: avoid overlapping local test tones
        if self
            .test_tone_active
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return IpcResponse::Ok {
                message: "Test tone already playing".into(),
            };
        }

        let flag = self.test_tone_active.clone();
        if receiver_running {
            let mixer = self.state.mixer.clone();
            tokio::spawn(async move {
                const TEST_ID: u32 = u32::MAX;
                let blocks = generate_test_tone_blocks(SAMPLE_RATE, LAN_PCM_FRAME_SAMPLES);
                {
                    let mut m = mixer.lock().expect("mixer lock poisoned");
                    m.upsert_sender(TEST_ID, 15);
                    m.set_trim(TEST_ID, 1.0);
                }
                let mut ticker = tokio::time::interval(Duration::from_millis(5));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Burst);
                for (seq, blk) in blocks.iter().enumerate() {
                    ticker.tick().await;
                    let mut m = mixer.lock().expect("mixer lock poisoned");
                    m.push_audio(TEST_ID, seq as u32, blk);
                }
                tokio::time::sleep(Duration::from_millis(80)).await;
                mixer
                    .lock()
                    .expect("mixer lock poisoned")
                    .remove_sender(TEST_ID);
                flag.store(false, Ordering::Release);
            });
            return IpcResponse::Ok {
                message: "Playing Left -> Right -> Stereo speaker test".into(),
            };
        }

        if let Some(ref sink) = output_sink {
            if !sink.trim().is_empty() {
                if let Err(e) = validate_target_sink(sink) {
                    self.test_tone_active.store(false, Ordering::Release);
                    return err_resp("self_loop_blocked", &e.to_string());
                }
            }
        }

        let temp_mixer = Arc::new(StdMutex::new(MultiSenderMixer::new(SAMPLE_RATE)));
        let pw = match start_receiver(output_sink, temp_mixer.clone()) {
            Ok(h) => h,
            Err(e) => {
                self.test_tone_active.store(false, Ordering::Release);
                return err_resp("pipewire_failed", &e.to_string());
            }
        };

        tokio::spawn(async move {
            const TEST_ID: u32 = 1;
            let blocks = generate_test_tone_blocks(SAMPLE_RATE, LAN_PCM_FRAME_SAMPLES);
            {
                let mut m = temp_mixer.lock().expect("mixer lock poisoned");
                m.upsert_sender(TEST_ID, 15);
                m.set_trim(TEST_ID, 1.0);
            }
            let mut ticker = tokio::time::interval(Duration::from_millis(5));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Burst);
            for (seq, blk) in blocks.iter().enumerate() {
                ticker.tick().await;
                let mut m = temp_mixer.lock().expect("mixer lock poisoned");
                m.push_audio(TEST_ID, seq as u32, blk);
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
            pw.stop();
            flag.store(false, Ordering::Release);
        });

        IpcResponse::Ok {
            message: "Playing Left -> Right -> Stereo speaker test".into(),
        }
    }
}
