mod easyeffects;
mod graph;

use std::collections::{HashSet, VecDeque};

use soundpipe_proto::ipc::{GainGuardAlert, ReceiverAudioInfo, SinkInfo};

use crate::SENDER_NODE_NAME;
use graph::{is_easyeffects_node, is_virtual_dead_knob_sink, parse_pw_graph};

pub use easyeffects::{
    bypass_client_easyeffects, default_easyeffects_config_path, ensure_easyeffects_bypassed,
    is_easyeffects_output_bypassed, restart_easyeffects_user_service,
};
pub use graph::run_pw_dump;

pub fn find_default_sink_name(pw_dump_json: &str) -> Option<String> {
    parse_pw_graph(pw_dump_json).default_sink
}

pub fn find_node_id_by_name(pw_dump_json: &str, node_name: &str) -> Option<u32> {
    let graph = parse_pw_graph(pw_dump_json);
    graph
        .nodes
        .values()
        .find(|n| n.name == node_name)
        .map(|n| n.id)
}

pub fn inspect_client_graph(pw_dump_json: &str) -> Vec<GainGuardAlert> {
    let graph = parse_pw_graph(pw_dump_json);
    let mut alerts = Vec::new();

    let Some(sp_node) = graph.nodes.values().find(|n| n.name == SENDER_NODE_NAME) else {
        return alerts;
    };

    if sp_node.muted || sp_node.volume_pct < 10 {
        alerts.push(GainGuardAlert::ClientVolumeLowOrMuted {
            sink_name: sp_node.name.clone(),
            volume_pct: sp_node.volume_pct,
            muted: sp_node.muted,
        });
    }

    // Traverse upstream links into soundpipe_out to detect EasyEffects double-DSP hijacking
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    queue.push_back(sp_node.id);
    visited.insert(sp_node.id);

    while let Some(curr) = queue.pop_front() {
        for link in &graph.links {
            if link.in_node == curr && visited.insert(link.out_node) {
                if let Some(upstream) = graph.nodes.get(&link.out_node) {
                    if is_easyeffects_node(upstream) {
                        alerts.push(GainGuardAlert::DoubleDspDetected {
                            source_sink: upstream.name.clone(),
                            target_sink: sp_node.name.clone(),
                            easyeffects_config: default_easyeffects_config_path()
                                .map(|p| p.to_string_lossy().to_string()),
                        });
                        return alerts;
                    }
                    queue.push_back(link.out_node);
                }
            }
        }
    }

    alerts
}

pub fn inspect_receiver_graph(
    pw_dump_json: &str,
    target_sink: &str,
    avrcp_volume: Option<u16>,
) -> ReceiverAudioInfo {
    let graph = parse_pw_graph(pw_dump_json);
    let requested = if target_sink.trim().is_empty() {
        graph.default_sink.clone().unwrap_or_default()
    } else {
        target_sink.trim().to_string()
    };

    let start_node = graph.nodes.values().find(|n| n.name == requested);
    let Some(start_node) = start_node else {
        return ReceiverAudioInfo {
            requested_sink: requested.clone(),
            resolved_sink: requested,
            volume_pct: 100,
            muted: false,
            avrcp_volume,
            bt_codec: None,
            bt_device_name: None,
            alerts: Vec::new(),
        };
    };

    let mut resolved = start_node;
    if is_virtual_dead_knob_sink(start_node) {
        // Follow downstream PipeWire links from virtual dead-knob sink to underlying hardware/BT sink
        let mut visited = HashSet::new();
        let mut queue = VecDeque::new();
        queue.push_back(start_node.id);
        visited.insert(start_node.id);

        while let Some(curr) = queue.pop_front() {
            for link in &graph.links {
                if link.out_node == curr && visited.insert(link.in_node) {
                    if let Some(next_node) = graph.nodes.get(&link.in_node) {
                        if next_node.media_class == "Audio/Sink"
                            && !is_virtual_dead_knob_sink(next_node)
                            && next_node.name != SENDER_NODE_NAME
                        {
                            resolved = next_node;
                            queue.clear();
                            break;
                        }
                        queue.push_back(link.in_node);
                    }
                }
            }
        }
    }

    let bt_device_name = resolved
        .device_id
        .and_then(|did| graph.devices.get(&did).cloned());
    let resolved_codec = resolved.bt_codec.clone().or_else(|| {
        resolved
            .device_id
            .and_then(|did| graph.device_codecs.get(&did).cloned())
    });
    let mut alerts = Vec::new();

    if resolved.muted || resolved.volume_pct < 95 || avrcp_volume.is_some_and(|v| v < 120) {
        alerts.push(GainGuardAlert::OutputVolumeLow {
            sink_name: resolved.name.clone(),
            volume_pct: resolved.volume_pct,
            avrcp_volume,
        });
    }

    if let Some(ref codec) = resolved_codec {
        if codec.eq_ignore_ascii_case("sbc") {
            alerts.push(GainGuardAlert::BluetoothSuboptimalCodec {
                device_name: bt_device_name
                    .clone()
                    .unwrap_or_else(|| resolved.name.clone()),
                active_codec: codec.clone(),
                recommended_codec: "a2dp-sink-sbc_xq".to_string(),
            });
        }
    }

    ReceiverAudioInfo {
        requested_sink: requested,
        resolved_sink: resolved.name.clone(),
        volume_pct: resolved.volume_pct,
        muted: resolved.muted,
        avrcp_volume,
        bt_codec: resolved_codec,
        bt_device_name,
        alerts,
    }
}

pub fn list_sinks_from_pw_dump(pw_dump_json: &str) -> Vec<SinkInfo> {
    let graph = parse_pw_graph(pw_dump_json);
    let mut sinks: Vec<SinkInfo> = graph
        .nodes
        .values()
        .filter(|n| n.media_class == "Audio/Sink" && n.name != SENDER_NODE_NAME)
        .map(|n| {
            let codec = n.bt_codec.clone().or_else(|| {
                n.device_id
                    .and_then(|did| graph.device_codecs.get(&did).cloned())
            });
            let is_bt = n.name.starts_with("bluez_output.") || codec.is_some();
            let bt_device_name = n.device_id.and_then(|did| graph.devices.get(&did).cloned());
            SinkInfo {
                id: n.id,
                name: n.name.clone(),
                description: n.description.clone(),
                volume_pct: n.volume_pct,
                muted: n.muted,
                is_default: graph.default_sink.as_deref() == Some(n.name.as_str()),
                is_virtual: is_virtual_dead_knob_sink(n),
                is_bluetooth: is_bt,
                bt_codec: codec,
                bt_device_name,
            }
        })
        .collect();
    sinks.sort_by(|a, b| b.is_default.cmp(&a.is_default).then(a.name.cmp(&b.name)));
    sinks
}
