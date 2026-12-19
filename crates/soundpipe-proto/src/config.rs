use std::fs::{self, OpenOptions};
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use rand::rngs::OsRng;
use rand::Rng;
use serde::{Deserialize, Serialize};

use crate::control::{DEFAULT_CONTROL_PORT, DEFAULT_MEDIA_PORT};
use crate::ipc::{DaemonRole, TransportMode, UiLang, UiTheme};
use crate::ProtoError;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct AppConfig {
    pub device_name: String,
    pub role: DaemonRole,
    pub control_port: u16,
    pub media_port: u16,
    pub output_sink: Option<String>,
    pub lock_output_unity: bool,
    pub receiver_autostart: bool,
    pub auto_set_default_sink: bool,
    pub default_mode: TransportMode,
    pub lan_buffer_ms: u16,
    pub wan_buffer_ms: u16,
    pub wan_bitrate_kbps: u16,
    pub ui_theme: UiTheme,
    pub ui_lang: UiLang,
    pub auto_ducking_enabled: bool,
    pub panic_mute_hotkey_enabled: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            device_name: default_hostname(),
            role: DaemonRole::Sender,
            control_port: DEFAULT_CONTROL_PORT,
            media_port: DEFAULT_MEDIA_PORT,
            output_sink: None,
            lock_output_unity: false,
            receiver_autostart: false,
            auto_set_default_sink: true,
            default_mode: TransportMode::LanPcm,
            lan_buffer_ms: 25,
            wan_buffer_ms: 40,
            wan_bitrate_kbps: 160,
            ui_theme: UiTheme::Dark,
            ui_lang: UiLang::En,
            auto_ducking_enabled: true,
            panic_mute_hotkey_enabled: true,
        }
    }
}

fn default_hostname() -> String {
    #[cfg(windows)]
    {
        if let Ok(name) = std::env::var("COMPUTERNAME") {
            if !name.trim().is_empty() {
                return name.trim().to_string();
            }
        }
    }
    std::env::var("HOSTNAME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            fs::read_to_string("/etc/hostname")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| {
            if cfg!(windows) {
                "windows-host".to_string()
            } else {
                "linux-host".to_string()
            }
        })
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PeerRecord {
    pub peer_id: String,
    pub name: String,
    pub last_addr: String,
    pub control_port: u16,
    pub peer_psk_hex: String,
    pub preferred_mode: TransportMode,
    pub trim_pct: u8,
    pub auto_connect: bool,
}

impl PeerRecord {
    pub fn decode_psk(&self) -> Result<[u8; 32], ProtoError> {
        let bytes = hex::decode(&self.peer_psk_hex)
            .map_err(|_| ProtoError::InvalidFrame("invalid peer_psk_hex".into()))?;
        if bytes.len() != 32 {
            return Err(ProtoError::InvalidFrame("peer_psk must be 32 bytes".into()));
        }
        let mut key = [0u8; 32];
        key.copy_from_slice(&bytes);
        Ok(key)
    }
}

pub fn default_config_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            if !local.trim().is_empty() {
                return PathBuf::from(local).join("SoundPipe");
            }
        }
        if let Ok(roaming) = std::env::var("APPDATA") {
            if !roaming.trim().is_empty() {
                return PathBuf::from(roaming).join("SoundPipe");
            }
        }
        std::env::temp_dir().join("SoundPipe")
    }
    #[cfg(not(windows))]
    {
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            if !xdg.trim().is_empty() {
                return PathBuf::from(xdg).join("soundpipe");
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(".config").join("soundpipe");
        }
        PathBuf::from("/tmp/soundpipe-config")
    }
}

pub fn default_state_dir() -> PathBuf {
    #[cfg(windows)]
    {
        default_config_dir()
    }
    #[cfg(not(windows))]
    {
        if let Ok(xdg) = std::env::var("XDG_STATE_HOME") {
            if !xdg.trim().is_empty() {
                return PathBuf::from(xdg).join("soundpipe");
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home)
                .join(".local")
                .join("state")
                .join("soundpipe");
        }
        PathBuf::from("/tmp/soundpipe-state")
    }
}

pub fn default_socket_path() -> PathBuf {
    #[cfg(windows)]
    {
        let user = std::env::var("USERNAME")
            .unwrap_or_else(|_| "user".to_string())
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .collect::<String>();
        let suffix = if user.is_empty() { "user" } else { &user };
        PathBuf::from(format!(r"\\.\pipe\soundpipe-{suffix}"))
    }
    #[cfg(not(windows))]
    {
        if let Ok(runtime) = std::env::var("XDG_RUNTIME_DIR") {
            if !runtime.trim().is_empty() {
                return PathBuf::from(runtime).join("soundpipe.sock");
            }
        }
        PathBuf::from("/tmp/soundpipe.sock")
    }
}

pub fn backup_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".bak");
    PathBuf::from(os)
}

pub fn load_config(path: &Path) -> Result<AppConfig, ProtoError> {
    let bak = backup_path(path);
    if path.exists() {
        let primary = fs::read_to_string(path)
            .map_err(ProtoError::from)
            .and_then(|raw| toml::from_str::<AppConfig>(&raw).map_err(ProtoError::from));
        match primary {
            Ok(cfg) => return Ok(cfg),
            Err(err) => {
                if bak.exists() {
                    if let Ok(raw) = fs::read_to_string(&bak) {
                        if let Ok(cfg) = toml::from_str::<AppConfig>(&raw) {
                            return Ok(cfg);
                        }
                    }
                }
                return Err(err);
            }
        }
    }
    if bak.exists() {
        if let Ok(raw) = fs::read_to_string(&bak) {
            if let Ok(cfg) = toml::from_str::<AppConfig>(&raw) {
                return Ok(cfg);
            }
        }
    }
    Ok(AppConfig::default())
}

pub fn save_config_atomic(path: &Path, cfg: &AppConfig) -> Result<(), ProtoError> {
    let serialized = toml::to_string_pretty(cfg)?;
    let bak = backup_path(path);
    let mut backed_up_prev = false;
    if let Ok(prev) = fs::read_to_string(path) {
        if toml::from_str::<AppConfig>(&prev).is_ok() {
            let _ = write_atomic(&bak, prev.as_bytes(), 0o644);
            backed_up_prev = true;
        }
    }
    write_atomic(path, serialized.as_bytes(), 0o644)?;
    if !backed_up_prev {
        let _ = write_atomic(&bak, serialized.as_bytes(), 0o644);
    }
    Ok(())
}

pub fn load_peers(path: &Path) -> Result<Vec<PeerRecord>, ProtoError> {
    let bak = backup_path(path);
    if path.exists() {
        let primary = fs::read_to_string(path)
            .map_err(ProtoError::from)
            .and_then(|raw| {
                serde_json::from_str::<Vec<PeerRecord>>(&raw).map_err(ProtoError::from)
            });
        match primary {
            Ok(peers) => return Ok(peers),
            Err(err) => {
                if bak.exists() {
                    if let Ok(raw) = fs::read_to_string(&bak) {
                        if let Ok(peers) = serde_json::from_str::<Vec<PeerRecord>>(&raw) {
                            return Ok(peers);
                        }
                    }
                }
                return Err(err);
            }
        }
    }
    if bak.exists() {
        if let Ok(raw) = fs::read_to_string(&bak) {
            if let Ok(peers) = serde_json::from_str::<Vec<PeerRecord>>(&raw) {
                return Ok(peers);
            }
        }
    }
    Ok(Vec::new())
}

pub fn save_peers_atomic(path: &Path, peers: &[PeerRecord]) -> Result<(), ProtoError> {
    let serialized = serde_json::to_vec_pretty(peers)?;
    let bak = backup_path(path);
    let mut backed_up_prev = false;
    if let Ok(prev) = fs::read(path) {
        if serde_json::from_slice::<Vec<PeerRecord>>(&prev).is_ok() {
            let _ = write_atomic(&bak, &prev, 0o600);
            backed_up_prev = true;
        }
    }
    write_atomic(path, &serialized, 0o600)?;
    if !backed_up_prev {
        let _ = write_atomic(&bak, &serialized, 0o600);
    }
    Ok(())
}

fn write_atomic(path: &Path, content: &[u8], mode: u32) -> Result<(), ProtoError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("soundpipe");
    let suffix: u64 = OsRng.gen();
    let tmp_path = parent.join(format!(".{file_name}.tmp.{suffix:016x}"));

    #[cfg(unix)]
    let mut file = {
        let f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&tmp_path)?;
        f.set_permissions(fs::Permissions::from_mode(mode))?;
        f
    };
    #[cfg(not(unix))]
    let mut file = {
        let _ = mode;
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?
    };
    file.write_all(content)?;
    file.sync_all()?;
    drop(file);

    #[cfg(windows)]
    {
        if fs::rename(&tmp_path, path).is_err() {
            if path.exists() {
                let _ = fs::remove_file(path);
            }
            fs::rename(&tmp_path, path)?;
        }
    }
    #[cfg(not(windows))]
    {
        fs::rename(&tmp_path, path)?;
    }
    Ok(())
}
