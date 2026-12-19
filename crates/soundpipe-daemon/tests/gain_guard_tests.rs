#![cfg(target_os = "linux")]

use std::sync::{Arc, Mutex};

use soundpipe_daemon::gain_guard::{
    bypass_client_easyeffects, ensure_easyeffects_bypassed, inspect_client_graph,
    inspect_receiver_graph, is_easyeffects_output_bypassed,
};
use soundpipe_daemon::pw_receiver::validate_target_sink;
use soundpipe_daemon::pw_sender::{DefaultSinkGuard, DefaultSinkSwitcher};
use soundpipe_daemon::AudioError;
use soundpipe_proto::ipc::GainGuardAlert;
use tempfile::tempdir;

#[test]
fn test_receiver_rejects_self_loop_sink() {
    let err = validate_target_sink("soundpipe_out").unwrap_err();
    assert!(matches!(err, AudioError::SelfLoopBlocked));
    assert!(validate_target_sink("bluez_output.00_11_22_33_44_55.1").is_ok());
}

#[test]
fn test_client_gain_guard_detects_easyeffects_hijack() {
    let pw_dump = r#"[
        {
            "id": 40,
            "type": "PipeWire:Interface:Node",
            "info": {
                "props": {
                    "node.name": "easyeffects_sink",
                    "media.class": "Audio/Sink"
                },
                "params": {
                    "Props": [{ "mute": false, "channelVolumes": [1.0, 1.0] }]
                }
            }
        },
        {
            "id": 41,
            "type": "PipeWire:Interface:Node",
            "info": {
                "props": {
                    "node.name": "ee_soe_output_level",
                    "media.class": "Stream/Output/Audio",
                    "application.name": "Easy Effects"
                }
            }
        },
        {
            "id": 50,
            "type": "PipeWire:Interface:Node",
            "info": {
                "props": {
                    "node.name": "soundpipe_out",
                    "media.class": "Audio/Sink"
                },
                "params": {
                    "Props": [{ "mute": false, "channelVolumes": [1.0, 1.0] }]
                }
            }
        },
        {
            "id": 100,
            "type": "PipeWire:Interface:Link",
            "info": {
                "output-node-id": 40,
                "input-node-id": 41,
                "state": "active"
            }
        },
        {
            "id": 101,
            "type": "PipeWire:Interface:Link",
            "info": {
                "output-node-id": 41,
                "input-node-id": 50,
                "state": "active"
            }
        }
    ]"#;

    let alerts = inspect_client_graph(pw_dump);
    assert!(
        alerts.iter().any(|a| matches!(
            a,
            GainGuardAlert::DoubleDspDetected { target_sink, .. } if target_sink == "soundpipe_out"
        )),
        "expected DoubleDspDetected alert, got {alerts:?}"
    );
}

#[test]
fn test_receiver_gain_guard_follows_dead_knob_to_bluez_sink() {
    // 0.43^3 = 0.079507, 0.28^3 = 0.021952 (PipeWire stores linear cubic volume)
    let pw_dump = r#"[
        {
            "id": 60,
            "type": "PipeWire:Interface:Node",
            "info": {
                "props": {
                    "node.name": "easyeffects_sink",
                    "media.class": "Audio/Sink",
                    "monitor.channel-volumes": false
                },
                "params": {
                    "Props": [{ "mute": false, "channelVolumes": [0.079507, 0.079507] }]
                }
            }
        },
        {
            "id": 61,
            "type": "PipeWire:Interface:Node",
            "info": {
                "props": {
                    "node.name": "ee_soe_output_level",
                    "media.class": "Stream/Output/Audio"
                }
            }
        },
        {
            "id": 70,
            "type": "PipeWire:Interface:Node",
            "info": {
                "props": {
                    "node.name": "bluez_output.00_11_22_33_44_55.1",
                    "media.class": "Audio/Sink",
                    "api.bluez5.codec": "sbc",
                    "device.id": 90
                },
                "params": {
                    "Props": [{ "mute": false, "channelVolumes": [0.021952, 0.021952] }]
                }
            }
        },
        {
            "id": 200,
            "type": "PipeWire:Interface:Link",
            "info": {
                "output-node-id": 60,
                "input-node-id": 61,
                "state": "active"
            }
        },
        {
            "id": 201,
            "type": "PipeWire:Interface:Link",
            "info": {
                "output-node-id": 61,
                "input-node-id": 70,
                "state": "active"
            }
        }
    ]"#;

    let info = inspect_receiver_graph(pw_dump, "easyeffects_sink", Some(36));
    assert_eq!(info.resolved_sink, "bluez_output.00_11_22_33_44_55.1");
    assert_eq!(info.volume_pct, 28);
    assert!(
        info.alerts
            .iter()
            .any(|a| matches!(a, GainGuardAlert::OutputVolumeLow { volume_pct: 28, .. })),
        "expected OutputVolumeLow(28%), got {:?}",
        info.alerts
    );
}

#[test]
fn test_easyeffects_bypass_preserves_inputs_and_backs_up() {
    let dir = tempdir().unwrap();
    let cfg_path = dir.path().join("easyeffectsrc");
    let backup_dir = dir.path().join("backups");

    let original = "\
[EffectsPipelines]
processAllInputs=true
processAllOutputs=true

[StreamInputs]
blocklist=alsa_input.usb-mic
usedPresets=CleanVoice

[Window]
width=1200
";
    std::fs::write(&cfg_path, original).unwrap();

    let backup_path = bypass_client_easyeffects(&cfg_path, &backup_dir).unwrap();
    assert!(backup_path.exists());
    assert_eq!(std::fs::read_to_string(&backup_path).unwrap(), original);

    let updated = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(updated.contains("processAllOutputs=false"));
    assert!(updated.contains("processAllInputs=true"));
    assert!(
        updated.contains("[StreamInputs]\nblocklist=alsa_input.usb-mic\nusedPresets=CleanVoice\n")
    );
    assert!(updated.contains("[Window]\nwidth=1200\n"));
}

#[derive(Clone)]
struct MockSinkSwitcher {
    current: Arc<Mutex<Option<String>>>,
    history: Arc<Mutex<Vec<String>>>,
}

impl DefaultSinkSwitcher for MockSinkSwitcher {
    fn get_default_sink(&self) -> Result<Option<String>, AudioError> {
        Ok(self.current.lock().unwrap().clone())
    }

    fn set_default_sink(&self, sink_name: &str) -> Result<(), AudioError> {
        *self.current.lock().unwrap() = Some(sink_name.to_string());
        self.history.lock().unwrap().push(sink_name.to_string());
        Ok(())
    }
}

#[test]
fn test_sender_disconnect_restores_previous_default_sink() {
    let mock = MockSinkSwitcher {
        current: Arc::new(Mutex::new(Some("alsa_output.pci-analog".to_string()))),
        history: Arc::new(Mutex::new(Vec::new())),
    };

    {
        let guard = DefaultSinkGuard::activate(mock.clone(), "soundpipe_out").unwrap();
        assert_eq!(
            mock.current.lock().unwrap().as_deref(),
            Some("soundpipe_out")
        );
        guard.restore().unwrap();
    }

    assert_eq!(
        mock.current.lock().unwrap().as_deref(),
        Some("alsa_output.pci-analog")
    );
    assert_eq!(
        *mock.history.lock().unwrap(),
        vec![
            "soundpipe_out".to_string(),
            "alsa_output.pci-analog".to_string()
        ]
    );
}

#[test]
fn test_extract_bt_mac_colons_and_device_profile_codec() {
    assert_eq!(
        soundpipe_daemon::bluez_guard::extract_bt_mac_from_sink("bluez_output.AA:BB:CC:DD:EE:FF")
            .as_deref(),
        Some("AA_BB_CC_DD_EE_FF")
    );
    assert_eq!(
        soundpipe_daemon::bluez_guard::extract_bt_mac_from_sink("bluez_output.00_11_22_33_44_55.1")
            .as_deref(),
        Some("00_11_22_33_44_55")
    );

    let pw_dump = r#"[
        {
            "id": 111,
            "type": "PipeWire:Interface:Device",
            "info": {
                "props": { "device.name": "bluez_card.AA_BB_CC_DD_EE_FF" },
                "params": {
                    "Profile": [{ "index": 131074, "name": "a2dp-sink-sbc_xq" }]
                }
            }
        },
        {
            "id": 114,
            "type": "PipeWire:Interface:Node",
            "info": {
                "props": {
                    "node.name": "bluez_output.AA:BB:CC:DD:EE:FF",
                    "node.description": "BT-Speaker-Test",
                    "media.class": "Audio/Sink",
                    "device.id": 111
                },
                "params": {
                    "Props": [{ "mute": false, "channelVolumes": [1.0, 1.0] }]
                }
            }
        }
    ]"#;
    let sinks = soundpipe_daemon::gain_guard::list_sinks_from_pw_dump(pw_dump);
    assert_eq!(sinks.len(), 1);
    assert_eq!(sinks[0].bt_codec.as_deref(), Some("sbc_xq"));
    let rx_info = inspect_receiver_graph(pw_dump, "bluez_output.AA:BB:CC:DD:EE:FF", Some(127));
    assert_eq!(rx_info.bt_codec.as_deref(), Some("sbc_xq"));
    assert!(rx_info.alerts.is_empty());
}

#[test]
fn test_ensure_easyeffects_bypassed_is_idempotent_without_duplicate_backups() {
    let dir = tempdir().unwrap();
    let cfg_path = dir.path().join("easyeffectsrc");
    let backup_dir = dir.path().join("backups");

    std::fs::write(
        &cfg_path,
        "[EffectsPipelines]\nprocessAllOutputs=true\n\n[StreamInputs]\nblocklist=mic\n",
    )
    .unwrap();

    assert!(!is_easyeffects_output_bypassed(&cfg_path));
    let first = ensure_easyeffects_bypassed(&cfg_path, &backup_dir).unwrap();
    assert!(first.is_some());
    assert!(is_easyeffects_output_bypassed(&cfg_path));

    let second = ensure_easyeffects_bypassed(&cfg_path, &backup_dir).unwrap();
    assert!(second.is_none());

    let bak_count = std::fs::read_dir(&backup_dir).unwrap().count();
    assert_eq!(
        bak_count, 1,
        "expected exactly 1 backup file, not duplicate spam"
    );
}

#[test]
fn test_receiver_gain_guard_reads_pipewire_16_bluez_device_route_volume() {
    let pw_dump = r#"[
        {
            "id": 101,
            "type": "PipeWire:Interface:Device",
            "info": {
                "props": {
                    "device.name": "bluez_card.AA_BB_CC_DD_EE_FF"
                },
                "params": {
                    "Profile": [{ "index": 2, "name": "a2dp-sink-sbc_xq" }],
                    "Route": [
                        {
                            "index": 0,
                            "direction": "Input",
                            "device": 0,
                            "props": { "mute": false, "channelVolumes": [1.0] }
                        },
                        {
                            "index": 1,
                            "direction": "Output",
                            "device": 1,
                            "props": { "mute": false, "channelVolumes": [0.274625, 0.274625] }
                        }
                    ]
                }
            }
        },
        {
            "id": 107,
            "type": "PipeWire:Interface:Node",
            "info": {
                "props": {
                    "node.name": "bluez_output.AA:BB:CC:DD:EE:FF",
                    "node.description": "BT-Speaker-Test",
                    "media.class": "Audio/Sink",
                    "device.id": 101,
                    "card.profile.device": 1
                },
                "params": {
                    "Props": [{ "mute": false, "channelVolumes": [1.0, 1.0] }]
                }
            }
        }
    ]"#;
    let rx_info = inspect_receiver_graph(pw_dump, "bluez_output.AA:BB:CC:DD:EE:FF", Some(127));
    assert_eq!(rx_info.volume_pct, 65);
    assert!(!rx_info.muted);
    assert_eq!(rx_info.bt_codec.as_deref(), Some("sbc_xq"));

    let muted_dump = pw_dump.replace(
        r#""props": { "mute": false, "channelVolumes": [0.274625, 0.274625] }"#,
        r#""props": { "mute": true, "channelVolumes": [0.274625, 0.274625] }"#,
    );
    let muted_info =
        inspect_receiver_graph(&muted_dump, "bluez_output.AA:BB:CC:DD:EE:FF", Some(127));
    assert!(muted_info.muted);
}
