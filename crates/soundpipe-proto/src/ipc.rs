use serde::{Deserialize, Serialize};

use crate::config::{AppConfig, PeerRecord};

#[derive(Copy, Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TransportMode {
    #[default]
    LanPcm,
    WanOpus,
}

#[derive(Copy, Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StreamDirection {
    #[default]
    Playback,
    Capture,
}

#[derive(Copy, Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DaemonRole {
    #[default]
    Sender,
    Receiver,
}

#[derive(Copy, Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UiTheme {
    #[default]
    Dark,
    Light,
}

#[derive(Copy, Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum UiLang {
    #[default]
    En,
    Id,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GainGuardAlert {
    DoubleDspDetected {
        source_sink: String,
        target_sink: String,
        easyeffects_config: Option<String>,
    },
    ClientVolumeLowOrMuted {
        sink_name: String,
        volume_pct: u8,
        muted: bool,
    },
    OutputVolumeLow {
        sink_name: String,
        volume_pct: u8,
        avrcp_volume: Option<u16>,
    },
    BluetoothSuboptimalCodec {
        device_name: String,
        active_codec: String,
        recommended_codec: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiscoveredServer {
    pub name: String,
    pub host: String,
    pub addr: String,
    pub control_port: u16,
    pub media_port: u16,
    pub version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SinkInfo {
    pub id: u32,
    pub name: String,
    pub description: String,
    pub volume_pct: u8,
    pub muted: bool,
    pub is_default: bool,
    pub is_virtual: bool,
    pub is_bluetooth: bool,
    pub bt_codec: Option<String>,
    pub bt_device_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReceiverAudioInfo {
    pub requested_sink: String,
    pub resolved_sink: String,
    pub volume_pct: u8,
    pub muted: bool,
    pub avrcp_volume: Option<u16>,
    pub bt_codec: Option<String>,
    pub bt_device_name: Option<String>,
    pub alerts: Vec<GainGuardAlert>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SenderTelemetry {
    pub sender_id: u32,
    pub peer_id: String,
    pub name: String,
    pub mode: TransportMode,
    pub trim_pct: u8,
    pub muted: bool,
    pub rms_l_db: f32,
    pub rms_r_db: f32,
    pub peak_l_db: f32,
    pub peak_r_db: f32,
    pub jitter_ms: f32,
    pub fill_ms: f32,
    pub drift_ppm: f32,
    pub packet_loss_pct: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TelemetryTick {
    pub role: DaemonRole,
    pub connected: bool,
    pub receiver_running: bool,
    pub active_peer_name: Option<String>,
    pub mode: TransportMode,
    pub mixer_rms_l_db: f32,
    pub mixer_rms_r_db: f32,
    pub mixer_peak_l_db: f32,
    pub mixer_peak_r_db: f32,
    pub limiter_gr_db: f32,
    pub clipped_samples: u64,
    pub latency_ms: f32,
    pub jitter_ms: f32,
    pub packet_loss_pct: f32,
    pub active_bt_codec: Option<String>,
    #[serde(default = "default_output_volume_pct")]
    pub output_volume_pct: u8,
    #[serde(default)]
    pub output_muted: bool,
    pub senders: Vec<SenderTelemetry>,
    pub alerts: Vec<GainGuardAlert>,
}

impl Default for TelemetryTick {
    fn default() -> Self {
        Self {
            role: DaemonRole::default(),
            connected: false,
            receiver_running: false,
            active_peer_name: None,
            mode: TransportMode::default(),
            mixer_rms_l_db: -120.0,
            mixer_rms_r_db: -120.0,
            mixer_peak_l_db: -120.0,
            mixer_peak_r_db: -120.0,
            limiter_gr_db: 0.0,
            clipped_samples: 0,
            latency_ms: 0.0,
            jitter_ms: 0.0,
            packet_loss_pct: 0.0,
            active_bt_codec: None,
            output_volume_pct: 100,
            output_muted: false,
            senders: Vec::new(),
            alerts: Vec::new(),
        }
    }
}

fn default_output_volume_pct() -> u8 {
    100
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PairingStatus {
    pub active: bool,
    pub pin: Option<String>,
    pub expires_in_secs: u64,
    #[serde(default)]
    pub qr_svg: Option<String>,
    #[serde(default)]
    pub pair_uri: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PublicPeer {
    pub peer_id: String,
    pub name: String,
    pub last_addr: String,
    pub control_port: u16,
    pub preferred_mode: TransportMode,
    pub trim_pct: u8,
    pub auto_connect: bool,
}

impl From<&PeerRecord> for PublicPeer {
    fn from(p: &PeerRecord) -> Self {
        Self {
            peer_id: p.peer_id.clone(),
            name: p.name.clone(),
            last_addr: p.last_addr.clone(),
            control_port: p.control_port,
            preferred_mode: p.preferred_mode,
            trim_pct: p.trim_pct,
            auto_connect: p.auto_connect,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DaemonStateSnapshot {
    pub role: DaemonRole,
    pub config: AppConfig,
    pub peers: Vec<PublicPeer>,
    pub discovered: Vec<DiscoveredServer>,
    pub pairing: PairingStatus,
    pub connected_peer_id: Option<String>,
    pub receiver_running: bool,
    pub telemetry: TelemetryTick,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum IpcRequest {
    GetState,
    SetMode {
        role: DaemonRole,
    },
    UpdateConfig {
        config: AppConfig,
    },
    StartReceiver {
        target_sink: Option<String>,
    },
    StopReceiver,
    StartPairing,
    StopPairing,
    PairWithServer {
        addr: String,
        pin: String,
    },
    Connect {
        peer_id: String,
        mode: Option<TransportMode>,
        jitter_ms: Option<u16>,
    },
    Disconnect,
    SetSenderTrim {
        sender_id: u32,
        trim_pct: u8,
    },
    SetSenderMute {
        sender_id: u32,
        muted: bool,
    },
    SetOutputVolume {
        volume_pct: u8,
    },
    SetOutputMute {
        muted: bool,
    },
    ToggleOutputMute,
    RevokePeer {
        peer_id: String,
    },
    UndoRevokePeer {
        peer_id: String,
    },
    RunGainGuardFix {
        action: String,
    },
    ListSinks,
    SwitchBtSbcXq {
        device_name: String,
    },
    PlayTestTone,
    SubscribeTelemetry,
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum IpcResponse {
    State(Box<DaemonStateSnapshot>),
    Ok { message: String },
    PairingStarted {
        pin: String,
        expires_in_secs: u64,
        #[serde(default)]
        qr_svg: Option<String>,
        #[serde(default)]
        pair_uri: Option<String>,
    },
    Paired { peer: PublicPeer },
    Sinks { sinks: Vec<SinkInfo> },
    Telemetry(Box<TelemetryTick>),
    Error { code: String, message: String },
}
