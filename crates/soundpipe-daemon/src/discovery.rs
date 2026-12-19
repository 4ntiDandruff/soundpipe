use std::collections::HashMap;

use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use soundpipe_proto::ipc::DiscoveredServer;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::DaemonError;

pub const MDNS_SERVICE_TYPE: &str = "_soundpipe._tcp.local.";

pub struct MdnsAdvertiser {
    daemon: ServiceDaemon,
    fullname: String,
}

impl MdnsAdvertiser {
    pub fn shutdown(self) {
        let _ = self.daemon.unregister(&self.fullname);
        let _ = self.daemon.shutdown();
    }
}

pub struct MdnsBrowser {
    daemon: ServiceDaemon,
    task: JoinHandle<()>,
}

impl MdnsBrowser {
    pub fn shutdown(self) {
        self.task.abort();
        let _ = self.daemon.stop_browse(MDNS_SERVICE_TYPE);
        let _ = self.daemon.shutdown();
    }
}

pub struct MdnsService;

impl MdnsService {
    pub fn advertise(
        name: &str,
        control_port: u16,
        media_port: u16,
    ) -> Result<MdnsAdvertiser, DaemonError> {
        let daemon = ServiceDaemon::new().map_err(|e| DaemonError::Mdns(e.to_string()))?;
        let host_label: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        let host = format!("{}.local.", host_label.trim_matches('-'));
        let media_str = media_port.to_string();
        let properties = [
            ("version", env!("CARGO_PKG_VERSION")),
            ("media_port", media_str.as_str()),
            ("capabilities", "pcm,opus,multi_sender"),
        ];

        let info = ServiceInfo::new(
            MDNS_SERVICE_TYPE,
            name,
            &host,
            "",
            control_port,
            &properties[..],
        )
        .map_err(|e| DaemonError::Mdns(e.to_string()))?
        .enable_addr_auto();

        let fullname = info.get_fullname().to_string();
        daemon
            .register(info)
            .map_err(|e| DaemonError::Mdns(e.to_string()))?;

        Ok(MdnsAdvertiser { daemon, fullname })
    }

    pub fn browse() -> Result<(MdnsBrowser, watch::Receiver<Vec<DiscoveredServer>>), DaemonError> {
        let daemon = ServiceDaemon::new().map_err(|e| DaemonError::Mdns(e.to_string()))?;
        let rx = daemon
            .browse(MDNS_SERVICE_TYPE)
            .map_err(|e| DaemonError::Mdns(e.to_string()))?;
        let (tx, watch_rx) = watch::channel(Vec::new());

        let task = tokio::spawn(async move {
            let mut map: HashMap<String, DiscoveredServer> = HashMap::new();
            while let Ok(event) = rx.recv_async().await {
                match event {
                    ServiceEvent::ServiceResolved(info) => {
                        let addr = info
                            .get_addresses_v4()
                            .into_iter()
                            .next()
                            .map(|ip| ip.to_string())
                            .or_else(|| {
                                info.get_addresses()
                                    .iter()
                                    .next()
                                    .map(std::string::ToString::to_string)
                            });
                        let Some(addr) = addr else {
                            continue;
                        };
                        let media_port = info
                            .get_property_val_str("media_port")
                            .and_then(|s| s.parse::<u16>().ok())
                            .unwrap_or(soundpipe_proto::control::DEFAULT_MEDIA_PORT);
                        let version = info
                            .get_property_val_str("version")
                            .unwrap_or(env!("CARGO_PKG_VERSION"))
                            .to_string();
                        let instance = info
                            .get_fullname()
                            .strip_suffix(&format!(".{MDNS_SERVICE_TYPE}"))
                            .unwrap_or_else(|| info.get_fullname())
                            .to_string();
                        map.insert(
                            info.get_fullname().to_string(),
                            DiscoveredServer {
                                name: instance,
                                host: info.get_hostname().trim_end_matches('.').to_string(),
                                addr,
                                control_port: info.get_port(),
                                media_port,
                                version,
                            },
                        );
                        let mut list: Vec<DiscoveredServer> = map.values().cloned().collect();
                        list.sort_by(|a, b| a.name.cmp(&b.name));
                        let _ = tx.send(list);
                    }
                    ServiceEvent::ServiceRemoved(_, fullname)
                        if map.remove(&fullname).is_some() =>
                    {
                        let mut list: Vec<DiscoveredServer> = map.values().cloned().collect();
                        list.sort_by(|a, b| a.name.cmp(&b.name));
                        let _ = tx.send(list);
                    }
                    _ => {}
                }
            }
        });

        Ok((MdnsBrowser { daemon, task }, watch_rx))
    }
}
