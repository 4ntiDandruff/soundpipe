use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;
use soundpipe_proto::ipc::{GainGuardAlert, ReceiverAudioInfo, SinkInfo};

use crate::pw_sender::SENDER_NODE_NAME;
use crate::AudioError;

#[derive(Debug, Clone)]
struct PwNode {
    id: u32,
    name: String,
    description: String,
    media_class: String,
    app_name: String,
    factory_name: String,
    monitor_channel_volumes: Option<bool>,
    device_id: Option<u32>,
    bt_codec: Option<String>,
    volume_pct: u8,
    muted: bool,
}

#[derive(Debug, Clone)]
struct PwLink {
    out_node: u32,
    in_node: u32,
}

struct PwGraph {
    nodes: HashMap<u32, PwNode>,
    devices: HashMap<u32, String>,
    device_codecs: HashMap<u32, String>,
    links: Vec<PwLink>,
    default_sink: Option<String>,
}

fn parse_pw_graph(pw_dump_json: &str) -> PwGraph {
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
                let monitor_channel_volumes =
                    props.get("monitor.channel-volumes").and_then(|v| {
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
                let state = info.get("state").and_then(Value::as_str).unwrap_or("active");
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

fn is_virtual_dead_knob_sink(node: &PwNode) -> bool {
    node.monitor_channel_volumes == Some(false)
        || node.name == "easyeffects_sink"
        || node.factory_name.contains("null-audio-sink")
}

fn is_easyeffects_node(node: &PwNode) -> bool {
    node.name == "easyeffects_sink"
        || node.name.starts_with("ee_soe_")
        || node.app_name.eq_ignore_ascii_case("easy effects")
        || node.app_name.to_ascii_lowercase().contains("easyeffects")
}

pub fn default_easyeffects_config_path() -> Option<PathBuf> {
    let home = std::env::var("HOME").ok()?;
    let candidates = [
        PathBuf::from(&home).join(".config/easyeffects/db/easyeffectsrc"),
        PathBuf::from(&home).join(".config/easyeffects/easyeffectsrc"),
    ];
    candidates.into_iter().find(|p| p.exists())
}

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

    if resolved.muted
        || resolved.volume_pct < 95
        || avrcp_volume.is_some_and(|v| v < 120)
    {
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
                n.device_id.and_then(|did| graph.device_codecs.get(&did).cloned())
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

/// Safely disables EasyEffects global output interception (`processAllOutputs=false`)
/// after creating a timestamped backup, leaving `[StreamInputs]` and all other sections
/// byte-for-byte intact.
pub fn bypass_client_easyeffects(
    config_path: &Path,
    backup_dir: &Path,
) -> Result<PathBuf, AudioError> {
    if !config_path.exists() {
        return Err(AudioError::ConfigNotFound(
            config_path.to_string_lossy().to_string(),
        ));
    }
    fs::create_dir_all(backup_dir)?;

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let backup_path = backup_dir.join(format!("easyeffectsrc.{ts}.bak"));
    let original = fs::read_to_string(config_path)?;
    fs::write(&backup_path, &original)?;

    let mut out_lines: Vec<String> = Vec::new();
    let mut in_pipelines = false;
    let mut saw_pipelines = false;
    let mut replaced_key = false;

    for line in original.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if in_pipelines && !replaced_key {
                out_lines.push("processAllOutputs=false".to_string());
                replaced_key = true;
            }
            in_pipelines = trimmed == "[EffectsPipelines]";
            if in_pipelines {
                saw_pipelines = true;
            }
            out_lines.push(line.to_string());
            continue;
        }

        if in_pipelines && trimmed.starts_with("processAllOutputs=") {
            out_lines.push("processAllOutputs=false".to_string());
            replaced_key = true;
        } else {
            out_lines.push(line.to_string());
        }
    }

    if in_pipelines && !replaced_key {
        out_lines.push("processAllOutputs=false".to_string());
    } else if !saw_pipelines {
        if !out_lines.is_empty() && !out_lines.last().is_some_and(String::is_empty) {
            out_lines.push(String::new());
        }
        out_lines.push("[EffectsPipelines]".to_string());
        out_lines.push("processAllOutputs=false".to_string());
    }

    let mut updated = out_lines.join("\n");
    if original.ends_with('\n') || !updated.ends_with('\n') {
        updated.push('\n');
    }

    let parent = config_path.parent().unwrap_or_else(|| Path::new("."));
    let tmp_path = parent.join(format!(".easyeffectsrc.tmp.{ts}"));
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&tmp_path)?;
    f.write_all(updated.as_bytes())?;
    f.sync_all()?;
    drop(f);
    fs::rename(&tmp_path, config_path)?;

    Ok(backup_path)
}

pub fn is_easyeffects_output_bypassed(config_path: &Path) -> bool {
    let Ok(content) = fs::read_to_string(config_path) else {
        return false;
    };
    let mut in_pipelines = false;
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            in_pipelines = trimmed == "[EffectsPipelines]";
            continue;
        }
        if in_pipelines && trimmed.starts_with("processAllOutputs=") {
            return trimmed
                .trim_start_matches("processAllOutputs=")
                .trim()
                .eq_ignore_ascii_case("false");
        }
    }
    false
}

/// Idempotent zero-touch EasyEffects output bypass.
/// Returns `Ok(None)` when `processAllOutputs=false` is already active so repeated checks
/// never create duplicate backups or restart the service unnecessarily.
pub fn ensure_easyeffects_bypassed(
    config_path: &Path,
    backup_dir: &Path,
) -> Result<Option<PathBuf>, AudioError> {
    if !config_path.exists() {
        return Err(AudioError::ConfigNotFound(
            config_path.to_string_lossy().to_string(),
        ));
    }
    if is_easyeffects_output_bypassed(config_path) {
        return Ok(None);
    }
    bypass_client_easyeffects(config_path, backup_dir).map(Some)
}

pub fn restart_easyeffects_user_service() {
    // Use --no-block so systemd units with ExecStartPre=/bin/sleep never stall IPC or UI
    let _ = Command::new("systemctl")
        .args(["--user", "--no-block", "try-restart", "easyeffects.service"])
        .status();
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
