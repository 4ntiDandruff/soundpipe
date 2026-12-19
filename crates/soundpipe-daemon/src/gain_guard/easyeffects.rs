use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::AudioError;

pub fn default_easyeffects_config_path() -> Option<PathBuf> {
    let home = std::env::var("HOME").ok()?;
    let candidates = [
        PathBuf::from(&home).join(".config/easyeffects/db/easyeffectsrc"),
        PathBuf::from(&home).join(".config/easyeffects/easyeffectsrc"),
    ];
    candidates.into_iter().find(|p| p.exists())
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
