use std::collections::HashMap;
use std::process::Command;

use serde_json::Value;

use crate::AudioError;

pub(super) struct PwNode {
    pub(super) id: u32,
    pub(super) name: String,
    pub(super) description: String,
    pub(super) media_class: String,
    app_name: String,
    factory_name: String,
    monitor_channel_volumes: Option<bool>,
    pub(super) device_id: Option<u32>,
    pub(super) bt_codec: Option<String>,
    pub(super) volume_pct: u8,
    pub(super) muted: bool,
}

#[derive(Debug, Clone)]
pub(super) struct PwLink {
    pub(super) out_node: u32,
    pub(super) in_node: u32,
}

pub(super) struct PwGraph {
    pub(super) nodes: HashMap<u32, PwNode>,
    pub(super) devices: HashMap<u32, String>,
    pub(super) device_codecs: HashMap<u32, String>,
    pub(super) links: Vec<PwLink>,
    pub(super) default_sink: Option<String>,
}

pub(super) fn parse_pw_graph(pw_dump_json: &str) -> PwGraph {
    let mut nodes = HashMap::new();
    let mut devices = HashMap::new();
    let mut device_codecs = HashMap::new();
    let mut links = Vec::new();
    let mut default_sink = None;

    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(pw_dump_json) else {
        return PwGraph {
            nodes,
            devices,
            device_codecs,
            links,
            default_sink,
        };
    };

    for item in items {
        let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
        let id = item.get("id").and_then(Value::as_u64).unwrap_or(0) as u32;

        match kind {
            "PipeWire:Interface:Node" => {
                let info = match item.get("info") {
                    Some(v) => v,
                    None => continue,
                };
                let props = info.get("props").unwrap_or(&Value::Null);
                let name = props
                    .get("node.name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let description = props
                    .get("node.description")
                    .or_else(|| props.get("node.nick"))
                    .and_then(Value::as_str)
                    .unwrap_or(&name)
                    .to_string();
                let media_class = props
                    .get("media.class")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let app_name = props
                    .get("application.name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let factory_name = props
                    .get("factory.name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let monitor_channel_volumes = props.get("monitor.channel-volumes").and_then(|v| {
                    v.as_bool()
                        .or_else(|| v.as_str().map(|s| s.eq_ignore_ascii_case("true")))
                });
                let device_id = props
                    .get("device.id")
                    .and_then(|v| {
                        v.as_u64()
                            .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
                    })
                    .map(|v| v as u32);
                let bt_codec = props
                    .get("api.bluez5.codec")
                    .and_then(Value::as_str)
                    .map(std::string::ToString::to_string);

                let (volume_pct, muted) = extract_node_volume(info);
                nodes.insert(
                    id,
                    PwNode {
                        id,
                        name,
                        description,
                        media_class,
                        app_name,
                        factory_name,
                        monitor_channel_volumes,
                        device_id,
                        bt_codec,
                        volume_pct,
                        muted,
                    },
                );
            }
            "PipeWire:Interface:Device" => {
                if let Some(dev_name) = item
                    .pointer("/info/props/device.name")
                    .and_then(Value::as_str)
                {
                    devices.insert(id, dev_name.to_string());
                }
                if let Some(prof_name) = item
                    .pointer("/info/params/Profile/0/name")
                    .and_then(Value::as_str)
                {
                    if let Some(codec) = parse_bt_profile_codec(prof_name) {
                        device_codecs.insert(id, codec);
                    }
                }
            }
            "PipeWire:Interface:Link" => {
                let Some(info) = item.get("info") else {
                    continue;
                };
                let state = info
                    .get("state")
                    .and_then(Value::as_str)
                    .unwrap_or("active");
                if state == "error" {
                    continue;
                }
                let out_node = info
                    .get("output-node-id")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as u32;
                let in_node = info
                    .get("input-node-id")
                    .and_then(Value::as_u64)
                    .unwrap_or(0) as u32;
                if out_node > 0 && in_node > 0 {
                    links.push(PwLink { out_node, in_node });
                }
            }
            "PipeWire:Interface:Metadata" => {
                let meta_name = item
                    .pointer("/props/metadata.name")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if meta_name == "default" {
                    if let Some(entries) = item.get("metadata").and_then(Value::as_array) {
                        for entry in entries {
                            let key = entry.get("key").and_then(Value::as_str).unwrap_or("");
                            if key == "default.audio.sink" {
                                if let Some(sink_name) = entry
                                    .pointer("/value/name")
                                    .and_then(Value::as_str)
                                    .map(std::string::ToString::to_string)
                                {
                                    default_sink = Some(sink_name);
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    PwGraph {
        nodes,
        devices,
        device_codecs,
        links,
        default_sink,
    }
}

fn parse_bt_profile_codec(profile_name: &str) -> Option<String> {
    if let Some(rest) = profile_name.strip_prefix("a2dp-sink-") {
        if !rest.is_empty() {
            return Some(rest.to_string());
        }
    } else if profile_name == "a2dp-sink" {
        return Some("sbc".to_string());
    }
    None
}

fn extract_node_volume(info: &Value) -> (u8, bool) {
    let Some(props_arr) = info.pointer("/params/Props").and_then(Value::as_array) else {
        return (100, false);
    };
    let mut vol_pct = 100u8;
    let mut muted = false;

    for entry in props_arr {
        if let Some(m) = entry.get("mute").and_then(Value::as_bool) {
            muted = m;
        }
        if let Some(ch_vols) = entry.get("channelVolumes").and_then(Value::as_array) {
            let max_lin = ch_vols
                .iter()
                .filter_map(Value::as_f64)
                .fold(0.0f64, f64::max);
            if !ch_vols.is_empty() {
                let cubic = max_lin.max(0.0).cbrt();
                vol_pct = (cubic * 100.0).round().clamp(0.0, 150.0) as u8;
            }
        } else if let Some(v) = entry.get("volume").and_then(Value::as_f64) {
            let cubic = v.max(0.0).cbrt();
            vol_pct = (cubic * 100.0).round().clamp(0.0, 150.0) as u8;
        }
    }
    (vol_pct, muted)
}

pub(super) fn is_virtual_dead_knob_sink(node: &PwNode) -> bool {
    node.monitor_channel_volumes == Some(false)
        || node.name == "easyeffects_sink"
        || node.factory_name.contains("null-audio-sink")
}

pub(super) fn is_easyeffects_node(node: &PwNode) -> bool {
    node.name == "easyeffects_sink"
        || node.name.starts_with("ee_soe_")
        || node.app_name.eq_ignore_ascii_case("easy effects")
        || node.app_name.to_ascii_lowercase().contains("easyeffects")
}

pub fn run_pw_dump() -> Result<String, AudioError> {
    let out = Command::new("pw-dump").output()?;
    if !out.status.success() {
        return Err(AudioError::PipeWire(format!(
            "pw-dump exited with {}",
            out.status
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}
