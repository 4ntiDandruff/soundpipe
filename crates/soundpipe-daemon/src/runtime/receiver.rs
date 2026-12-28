use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use soundpipe_proto::ipc::{DaemonRole, IpcResponse};
use tokio::sync::watch;

use crate::audio_platform::{
    set_sink_unity_and_avrcp, spawn_output_guard, start_receiver, validate_target_sink,
};
use crate::discovery::MdnsService;
use crate::net_control::{KeepaliveConfig, ReceiverControlServer};
use crate::net_media::UdpMediaReceiver;

use super::{err_resp, DaemonRuntime, LiveReceiver};

impl DaemonRuntime {
    pub(super) async fn start_receiver(&self, target_sink: Option<String>) -> IpcResponse {
        let (cfg, effective_sink) = {
            let guard = self.state.inner.read().await;
            let mut next_cfg = guard.config.clone();
            if let Some(sink) = target_sink {
                next_cfg.output_sink = if sink.trim().is_empty() {
                    None
                } else {
                    Some(sink)
                };
            }
            let eff = next_cfg.output_sink.clone();
            (next_cfg, eff)
        };

        if let Some(ref sink) = effective_sink {
            if let Err(e) = validate_target_sink(sink) {
                return err_resp("self_loop_blocked", &e.to_string());
            }
        }

        self.stop_sender_inner().await;
        self.stop_receiver_inner().await;

        let media_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), cfg.media_port);
        let mut media = match UdpMediaReceiver::bind(
            media_addr,
            self.state.sessions.clone(),
            self.state.mixer.clone(),
        )
        .await
        {
            Ok(m) => m,
            Err(e) => return err_resp("media_bind_failed", &e.to_string()),
        };

        let ctrl_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), cfg.control_port);
        let ctrl = match ReceiverControlServer::bind(
            ctrl_addr,
            media.local_addr().port(),
            self.state.clone(),
            KeepaliveConfig::default(),
        )
        .await
        {
            Ok(c) => c,
            Err(e) => {
                media.shutdown();
                return err_resp("control_bind_failed", &e.to_string());
            }
        };

        let pw = match start_receiver(effective_sink.clone(), self.state.mixer.clone()) {
            Ok(h) => h,
            Err(e) => {
                ctrl.shutdown();
                media.shutdown();
                return err_resp("pipewire_failed", &e.to_string());
            }
        };

        let mdns = MdnsService::advertise(
            &cfg.device_name,
            ctrl.local_addr().port(),
            media.local_addr().port(),
        )
        .ok();

        let (bluez_cancel, bluez_rx) = watch::channel(false);
        let bluez_task = spawn_output_guard(self.state.clone(), bluez_rx);

        {
            let mut guard = self.state.inner.write().await;
            guard.config.output_sink = effective_sink.clone();
            guard.config.role = DaemonRole::Receiver;
            guard.config.receiver_autostart = true;
            guard.receiver_running = true;
        }
        let _ = self.state.save_config().await;
        *self.receiver.lock().await = Some(LiveReceiver {
            ctrl,
            media,
            pw,
            mdns,
            bluez_cancel,
            bluez_task,
        });

        if cfg.lock_output_unity {
            let sink_str = effective_sink.unwrap_or_default();
            let _ = set_sink_unity_and_avrcp(&sink_str).await;
        }
        self.refresh_gain_guard().await;

        IpcResponse::State(Box::new(self.state.snapshot().await))
    }

    pub(super) async fn stop_receiver_inner(&self) {
        if let Some(rx) = self.receiver.lock().await.take() {
            rx.stop().await;
        }
        self.state.sessions.write().await.clear();
        {
            let mut guard = self.state.inner.write().await;
            guard.receiver_running = false;
            let ids: Vec<u32> = guard.active_senders.keys().copied().collect();
            for (_, meta) in guard.active_senders.drain() {
                let _ = meta.cancel_tx.send(true);
            }
            let mut mixer = self.state.mixer.lock().expect("mixer lock poisoned");
            for sid in ids {
                mixer.remove_sender(sid);
            }
        }
    }
}
