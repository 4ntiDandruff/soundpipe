use std::collections::HashMap;
use std::process::Command;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use serde_json::Value;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value as ZValue};
use zbus::{Connection, MatchRule, MessageStream, Proxy};

use crate::gain_guard::{find_node_id_by_name, inspect_receiver_graph, run_pw_dump};
use crate::state::DaemonState;
use crate::AudioError;

type ManagedObjects = HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>>;

pub fn extract_bt_mac_from_sink(sink_name: &str) -> Option<String> {
    let rest = sink_name.strip_prefix("bluez_output.")?;
    let mac = rest.split('.').next()?;
    if mac.len() == 17
        && mac
            .chars()
            .all(|c| c.is_ascii_hexdigit() || c == '_' || c == ':')
    {
        Some(mac.replace(':', "_").to_ascii_uppercase())
    } else {
        None
    }
}

pub async fn get_avrcp_volume(mac: &str) -> Result<Option<u16>, AudioError> {
    let conn = Connection::system()
        .await
        .map_err(|e| AudioError::Dbus(e.to_string()))?;
    let proxy = Proxy::new(
        &conn,
        "org.bluez",
        "/",
        "org.freedesktop.DBus.ObjectManager",
    )
    .await
    .map_err(|e| AudioError::Dbus(e.to_string()))?;

    let objects: ManagedObjects = proxy
        .call("GetManagedObjects", &())
        .await
        .map_err(|e| AudioError::Dbus(e.to_string()))?;

    let mac_needle = format!("dev_{}", mac.replace(':', "_").to_ascii_uppercase());
    for (path, ifaces) in objects {
        if !path.as_str().contains(&mac_needle) {
            continue;
        }
        if let Some(props) = ifaces.get("org.bluez.MediaTransport1") {
            if let Some(val) = props.get("Volume") {
                if let Ok(v) = u16::try_from(val) {
                    return Ok(Some(v));
                }
            }
        }
    }
    Ok(None)
}

pub async fn set_avrcp_volume_max(mac: &str) -> Result<bool, AudioError> {
    let conn = Connection::system()
        .await
        .map_err(|e| AudioError::Dbus(e.to_string()))?;
    let proxy = Proxy::new(
        &conn,
        "org.bluez",
        "/",
        "org.freedesktop.DBus.ObjectManager",
    )
    .await
    .map_err(|e| AudioError::Dbus(e.to_string()))?;

    let objects: ManagedObjects = proxy
        .call("GetManagedObjects", &())
        .await
        .map_err(|e| AudioError::Dbus(e.to_string()))?;

    let mac_needle = format!("dev_{}", mac.replace(':', "_").to_ascii_uppercase());
    for (path, ifaces) in objects {
        if !path.as_str().contains(&mac_needle) {
            continue;
        }
        if ifaces.contains_key("org.bluez.MediaTransport1") {
            let prop_proxy = Proxy::new(
                &conn,
                "org.bluez",
                path.as_str(),
                "org.freedesktop.DBus.Properties",
            )
            .await
            .map_err(|e| AudioError::Dbus(e.to_string()))?;

            let _: () = prop_proxy
                .call(
                    "Set",
                    &("org.bluez.MediaTransport1", "Volume", ZValue::U16(127)),
                )
                .await
                .map_err(|e| AudioError::Dbus(e.to_string()))?;
            return Ok(true);
        }
    }
    Ok(false)
}

pub async fn set_sink_unity_and_avrcp(sink_node_name: &str) -> Result<(), AudioError> {
    let sink_owned = sink_node_name.to_string();
    let target = tokio::task::spawn_blocking(move || -> Result<String, AudioError> {
        let dump = run_pw_dump()?;
        let resolved = inspect_receiver_graph(&dump, &sink_owned, None).resolved_sink;
        let target = if resolved.is_empty() {
            sink_owned
        } else {
            resolved
        };
        if let Some(id) = find_node_id_by_name(&dump, &target) {
            let id_str = id.to_string();
            let _ = Command::new("wpctl")
                .args(["set-mute", &id_str, "0"])
                .status();
            let _ = Command::new("wpctl")
                .args(["set-volume", &id_str, "1.0"])
                .status();
        }
        Ok(target)
    })
    .await
    .map_err(|e| AudioError::PipeWire(format!("spawn_blocking failed: {e}")))??;

    if let Some(mac) = extract_bt_mac_from_sink(&target) {
        let _ = set_avrcp_volume_max(&mac).await;
    }
    Ok(())
}

pub async fn read_sink_volume_and_mute(sink_node_name: &str) -> Result<(u8, bool), AudioError> {
    let sink_owned = sink_node_name.to_string();
    tokio::task::spawn_blocking(move || -> Result<(u8, bool), AudioError> {
        let dump = run_pw_dump()?;
        let info = inspect_receiver_graph(&dump, &sink_owned, None);
        Ok((info.volume_pct.min(100), info.muted))
    })
    .await
    .map_err(|e| AudioError::PipeWire(format!("spawn_blocking failed: {e}")))?
}

pub async fn read_sink_volume_pct(sink_node_name: &str) -> Result<u8, AudioError> {
    let (vol, _) = read_sink_volume_and_mute(sink_node_name).await?;
    Ok(vol)
}

pub async fn set_sink_mute(sink_node_name: &str, muted: bool) -> Result<bool, AudioError> {
    let sink_owned = sink_node_name.to_string();
    tokio::task::spawn_blocking(move || -> Result<bool, AudioError> {
        let dump = run_pw_dump()?;
        let resolved = inspect_receiver_graph(&dump, &sink_owned, None).resolved_sink;
        let target = if resolved.is_empty() {
            sink_owned
        } else {
            resolved
        };
        let Some(id) = find_node_id_by_name(&dump, &target) else {
            return Err(AudioError::PipeWire(format!(
                "output sink '{target}' not found"
            )));
        };
        let id_str = id.to_string();
        let arg = if muted { "1" } else { "0" };
        let _ = Command::new("wpctl")
            .args(["set-mute", &id_str, arg])
            .status();
        Ok(muted)
    })
    .await
    .map_err(|e| AudioError::PipeWire(format!("spawn_blocking failed: {e}")))?
}

pub async fn set_sink_volume_pct(sink_node_name: &str, volume_pct: u8) -> Result<u8, AudioError> {
    let clamped = volume_pct.min(100);
    let sink_owned = sink_node_name.to_string();
    tokio::task::spawn_blocking(move || -> Result<u8, AudioError> {
        let dump = run_pw_dump()?;
        let resolved = inspect_receiver_graph(&dump, &sink_owned, None).resolved_sink;
        let target = if resolved.is_empty() {
            sink_owned
        } else {
            resolved
        };
        let Some(id) = find_node_id_by_name(&dump, &target) else {
            return Err(AudioError::PipeWire(format!(
                "output sink '{target}' not found"
            )));
        };
        let id_str = id.to_string();
        if clamped == 0 {
            let _ = Command::new("wpctl")
                .args(["set-volume", &id_str, "0.0"])
                .status();
            let _ = Command::new("wpctl")
                .args(["set-mute", &id_str, "1"])
                .status();
        } else {
            let _ = Command::new("wpctl")
                .args(["set-mute", &id_str, "0"])
                .status();
            let vol_arg = format!("{:.2}", f32::from(clamped) / 100.0);
            let _ = Command::new("wpctl")
                .args(["set-volume", &id_str, &vol_arg])
                .status();
        }
        Ok(clamped)
    })
    .await
    .map_err(|e| AudioError::PipeWire(format!("spawn_blocking failed: {e}")))?
}

pub fn switch_bt_profile_sbc_xq(device_name: &str) -> Result<bool, AudioError> {
    let dump = run_pw_dump()?;
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&dump) else {
        return Ok(false);
    };

    for item in items {
        if item.get("type").and_then(Value::as_str) != Some("PipeWire:Interface:Device") {
            continue;
        }
        let dev_id = item.get("id").and_then(Value::as_u64).unwrap_or(0);
        let name = item
            .pointer("/info/props/device.name")
            .and_then(Value::as_str)
            .unwrap_or("");
        if name != device_name && !name.contains(device_name) {
            continue;
        }
        if let Some(profiles) = item
            .pointer("/info/params/EnumProfile")
            .and_then(Value::as_array)
        {
            for prof in profiles {
                if prof.get("name").and_then(Value::as_str) == Some("a2dp-sink-sbc_xq") {
                    if let Some(idx) = prof.get("index").and_then(Value::as_u64) {
                        let status = Command::new("wpctl")
                            .args(["set-profile", &dev_id.to_string(), &idx.to_string()])
                            .status()?;
                        return Ok(status.success());
                    }
                }
            }
        }
    }
    Ok(false)
}

/// Event-driven D-Bus listener on org.bluez (0% idle polling) that re-enforces receiver
/// output unity and AVRCP 127/127 whenever a Bluetooth audio transport connects or changes.
pub fn spawn_bluez_reconnect_guard(
    state: DaemonState,
    mut cancel_rx: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let Ok(conn) = Connection::system().await else {
            return;
        };
        let rule = match MatchRule::builder()
            .msg_type(zbus::message::Type::Signal)
            .sender("org.bluez")
        {
            Ok(b) => b.build(),
            Err(_) => return,
        };
        let Ok(mut stream) = MessageStream::for_match_rule(rule, &conn, Some(16)).await else {
            return;
        };

        let mut last_enforced: Option<Instant> = None;
        loop {
            let msg = tokio::select! {
                biased;
                _ = cancel_rx.changed() => {
                    if *cancel_rx.borrow() {
                        break;
                    }
                    continue;
                }
                next = stream.next() => match next {
                    Some(Ok(m)) => m,
                    Some(Err(_)) => continue,
                    None => break,
                }
            };

            // Only react to newly connected BlueZ interfaces (InterfacesAdded), NEVER to
            // PropertiesChanged, so user-initiated volume adjustments are never fought back to 100%.
            let member = msg.header().member().map(|m| m.as_str().to_string());
            if member.as_deref() != Some("InterfacesAdded") {
                continue;
            }

            let (should_guard, sink_opt) = {
                let guard = state.inner.read().await;
                (
                    guard.receiver_running && guard.config.lock_output_unity,
                    guard.config.output_sink.clone(),
                )
            };
            if should_guard
                && last_enforced.is_none_or(|t| t.elapsed() >= Duration::from_millis(1500))
            {
                last_enforced = Some(Instant::now());
                let target = sink_opt.unwrap_or_default();
                let _ = set_sink_unity_and_avrcp(&target).await;
            }
        }
    })
}
