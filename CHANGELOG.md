# Changelog

All notable changes to SoundPipe are documented in this file.
Format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [0.5.0] - 2026-12-28

### Added
- **Public About & Documentation Pages**: Static `site/` with About page, user documentation, dark/light solid matte theme, deployed to GitHub Pages via `.github/workflows/pages.yml`.
- **Android Receiver Mode (Wave B)**: Dual-role Sender/Receiver UI, low-latency AudioTrack receiver runner, NsdManager mDNS advertiser, offline QR pairing, and live meters.
- **Android OTA Update Checker**: Zero-bloat GitHub Releases checker with SHA-256 verification and in-app APK installer.

### Changed
- PipeWire sender uses null-sink monitor with `monitor.channel-volumes=false` so captured PCM stays bit-exact unity while KDE/panel volume and mute stay 2-way synced, with a 600 ms anti-echo guard suppressing stale remote volume echoes.
- Android APK bumped to `versionCode=14`; zero control port falls back to default `47100` on daemon and Android clients.
- Audio signal meters are now real-time: daemon telemetry broadcasts at ~60 Hz (16 ms), sender meters process every PCM block, Android sender/receiver telemetry loops poll every 16 ms, and the 75 ms CSS width transition is removed. Android receiver L/R bars now use live output peak instead of RMS.

### Fixed
- Peer `control_port=0` from pairing is treated as default `47100` in daemon `resolve_host_port` and Android `parse_host_port`; pairing server stores `DEFAULT_CONTROL_PORT`.
- `run_pw_dump` now runs `pw-dump` under a 2-second timeout plus 1-second kill-after guard so a hung PipeWire registry cannot block IPC state reads, sender volume sync, or pile up ghost `pw-dump` children and duplicate sender slots.
- Desktop GUI delegates daemon startup to `systemctl --user start soundpiped.service` when the systemd user unit is installed, preventing GUI-spawned duplicate daemons and systemd restart loops.
- Receiver shutdown now awaits the UDP media task before rebinding, eliminating `Address already in use` when changing receiver output sink while running.
- Linux sender moves existing active playback streams to `soundpipe_out` on start/connect so long-running browser and music apps enter the tunnel automatically.
- Desktop window is now fixed at `620x800` (non-resizable/maximizable) with a compact 2-column sender mixer and paired-device grid, so Sender/Receiver views and dialogs fit without vertical scrolling or truncated labels.
- Receiver gain slider removed on Desktop and Android Receiver; every active sender is mixed at fixed 100% input trim (`trim_pct`).
- Per-sender Mute/Unmute buttons removed from Receiver sender cards on Desktop and Android.
- Receiver sender cards align the sender name and `LAN PCM`/`Opus` mode label on one baseline row, with the name wrapping instead of pushing the mode label; the mode label uses a fixed `w-16` right-aligned column and a single active sender spans the full receiver width.

## [0.4.0] - 2026-12-20

### Added
- **2-Way Instant Panic Mute & Global Hotkey (`Ctrl+Alt+M`)**:
  - Added `ControlMsg::SetOutputMute`, `OutputVolumeChanged.muted`, `IpcRequest::{SetOutputMute, ToggleOutputMute}`, `TelemetryTick.output_muted`, and `soundpipe-ctl mute-output <on|off|toggle>` with backward-compatible `#[serde(default)]` wire defaults.
  - Added 5 ms post-limiter anti-pop linear slew ramp (`MultiSenderMixer::set_master_muted`) ordered before OS sink mute (and OS unmute before DSP fade-in) so subwoofers/amplifiers never pop while preserving the exact prior volume percentage across unmute.
  - Added Desktop global shortcut `Ctrl+Alt+M` via `tauri-plugin-global-shortcut` (with non-fatal Wayland/headless fallback + tray menu fallback + Settings toggle) and `44x44px` Panic Mute buttons across Desktop Sender/Receiver and Android Sender UI + lockscreen `MediaStyle` notification.
- **Auto-Ducking for Mic / Intercom Mode**:
  - Added `ControlMsg::StreamOpen.is_mic` and per-frame smooth `-12 dB` ducking envelope inside `MultiSenderMixer` (`-42 dBFS` voice gate, `20 ms` attack, `700 ms` anti-pumping hold, `300 ms` release), automatically enabled when Android streams in `Mic` mode and toggleable in Desktop Settings (`auto_ducking_enabled`).
- **Offline Pairing QR Code (Zero ML Kit / Zero Play Services)**:
  - Added `soundpipe-proto::qr` (`soundpipe://pair?addr=...&pin=...` URI codec + flat zero-stroke SVG generator via `qrcodegen`) rendered inline beside the 6-digit PIN in the Desktop Receiver modal.
  - Added pure-Rust `rqrr` (with `default-features = false`) Y-plane luma decoder inside `soundpipe-android-jni` (`nativeDecodeQrLuma`) paired with native Android `Camera2` `QrScannerActivity` (on-demand `CAMERA` permission only when tapping **Scan QR Code**; `BIND_ACCESSIBILITY_SERVICE` remains absent).

### Fixed
- Preserved underlying sink volume level when OS sink is muted in Linux PipeWire (`bluez_guard`, `linux_guard`) and Windows WASAPI (`win_audio/devices`, `windows_guard`), and automatically unmuted the master mixer when output volume is raised above `0%`.

## [0.3.0] - 2026-12-19

### Added
- **Native Windows 10/11 (x64) Support (`crates/soundpipe-daemon/src/win_audio/`)**: Full Sender + Receiver parity on Windows using native WASAPI without third-party virtual audio drivers:
  - **Windows Sender**: WASAPI Process Loopback (`EXCLUDE_TARGET_PROCESS_TREE`) with automatic local speaker mute guard (and restore on stop/exit) plus classic endpoint loopback fallback.
  - **Windows Receiver**: Event-driven shared-mode WASAPI Render (`AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM`) with active endpoint listing (`IMMDeviceEnumerator`) and 2-way real-time speaker volume sync (`IAudioEndpointVolume` + background volume watcher).
  - **Anti-Stutter & Power Guard**: MMCSS `Pro Audio` thread elevation (`AvSetMmThreadCharacteristicsW`) and `SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED)` while streaming.
- **Cross-Platform Local IPC (`crates/soundpipe-proto/src/ipc_transport.rs`)**: Unified Unix domain socket (Linux) and Windows Named Pipe (`\\.\pipe\soundpipe-<user>`) transport shared across `soundpiped`, `soundpipe-ctl`, and the Tauri v2 desktop app (zero Windows Firewall popups for local IPC).
- **Windows WinSock2 QoS & Static Opus**: Native WinSock2 `SO_RCVBUF`/`SO_SNDBUF` (`512 KiB`) + `IP_TOS` DSCP EF (`0xB8`) socket tuning and static MSVC `opus.lib` linking via `SOUNDPIPE_OPUS_LIB_DIR`.
- **Windows NSIS Installer & CI Pipeline**: Added `SoundPipe_0.3.0_x64-setup.exe` (NSIS `perMachine`, bundles `soundpipe.exe`, `soundpiped.exe`, `soundpipe-ctl.exe`, Windows Firewall rules for TCP `47100`/UDP `47101`/mDNS `5353`, and login tray autostart) plus `soundpipe-headless-windows-x86_64.zip`, built and verified automatically on GitHub Actions `windows-latest` (`41/41` Windows tests, `0` Clippy warnings).

### Changed
- Extracted `crates/soundpipe-daemon/src/audio_platform.rs` so Linux PipeWire/EasyEffects/BlueZ and Windows WASAPI share one runtime with `0` Linux regression (`54/54` Linux tests).
- Updated `apps/desktop/ui/scripts/check_ui.py` to support precompiled CSS verification cleanly in CI environments without a global Tailwind binary.

### Removed
- Removed `VolumeKeyAccessibilityService` (`BIND_ACCESSIBILITY_SERVICE`) from the Android Sender APK (`versionCode=6`) so sideloaded installs stay 100% banking-app friendly (keeping Foreground Service anti-kill, native `MediaSession` remote volume routing, in-app hardware volume keys, and `-5%`/`+5%` `MediaStyle` notification/lockscreen controls).

## [0.2.0] - 2026-12-19

### Added
- **2-Way Real-Time Speaker Volume Sync (4-Node Mesh)**: Synchronized Receiver output speaker volume in real time across the Receiver daemon, Linux Sender (`soundpiped`, `soundpipe-ctl volume`, and Desktop UI slider + `[-]`/`[+]` step buttons in both streaming and idle states), and Android Sender (`SetOutputVolume`/`GetOutputVolume`/`OutputVolumeChanged` over TCP control).
- **Android Global Volume Key Priority & Anti-Kill**: Added `RemoteSessionCallback` on Android `MediaSession` (`20` steps / `5%` resolution), `Notification.MediaStyle` foreground service (`FOREGROUND_SERVICE_IMMEDIATE`, `android:stopWithTask="false"`), and passive-when-idle `VolumeKeyAccessibilityService` (`FLAG_REQUEST_FILTER_KEY_EVENTS`) so physical phone volume buttons control the server speaker consistently from any app or screen-off while streaming.
- **Android Anti-Leak Phone Speaker Mute Guard**: Automatically mutes the local phone speaker during `Media` capture mode while keeping remote server speaker volume dynamic.
- **Tactile UI Motion & Native Android Haptics**: Added `.sp-ink` touch waves, spring button transitions, `@starting-style` animated `<dialog>`/`::backdrop`, solid matte `--pct` slider tracks, and native `VibratorManager` haptic feedback (`EFFECT_CLICK`, `EFFECT_TICK`, `EFFECT_HEAVY_CLICK`).
- **Wi-Fi QoS & Socket Buffering (`soundpipe-proto/src/net_opt.rs`)**: Added zero-dependency UDP `SO_RCVBUF`/`SO_SNDBUF` (`512 KiB` request -> `1 MiB` kernel) and `IP_TOS = 0xB8` (DSCP EF / WMM `AC_VO`) prioritization for LAN/Wi-Fi streaming.

### Changed
- Replaced the continuous `-12 dBFS` sine test tone with a warm `-18 dBFS` stereo studio chime (`C4 -> E4 -> C4+G4+C5`) and removed the green test-tone popup banner in favor of live L/R audio signal meter animation during test playback.
- Changed `lock_output_unity` default to `false` so speaker volume stays dynamic across all nodes while keeping zero-power-saving audio guards active.
- Upgraded `JitterBuffer` to handle Wi-Fi packet reordering up to 6 packets, `1500 ppm` clock drift tracking, time-reversed waveform-repeat PLC on 1-2 lost packets, 5 ms crossfade overflow trimming, and Android defaults (`lan_buffer_ms = 35`, `4x` `AudioRecord` buffer).

### Fixed
- Eliminated startup and notification-burst audio distortion by cleanly re-priming the jitter buffer after idle silence gaps and hardening audio anti-suspend paths.
- Fixed PipeWire 1.6 / WirePlumber 0.5 BlueZ5 loopback volume readback in `gain_guard/graph.rs` by reading authoritative `PipeWire:Interface:Device` output `Route` volume instead of static `[1.0, 1.0]` filter node props.
- Fixed `idle_pace` double-pumping test tones during live streaming via a `60 ms` live-frame inactivity cutoff.
- Fixed live L/R `LevelMeter` telemetry staying idle during Android standalone `Test Sound`.
- Tightened Desktop UI vertical spacing so both Sender and Receiver tabs fit `560x680` with `0` vertical overflow and `>= 44x44px` interactive controls.

## [0.1.0] - 2026-12-19

### Added
- **Core Protocol & DSP (`soundpipe-proto`, `soundpipe-dsp`)**: Native encrypted UDP audio transport with `LAN PCM` (48 kHz stereo S16LE, 5 ms frames, `<= 1028 B` MTU-safe) and `WAN Opus + FEC` (128-192 kbps), SPAKE2 6-digit PIN pairing, `ChaCha20-Poly1305` AEAD, 64-packet replay window, multi-sender mixer with 5 ms slew de-click ramp, and `-0.5 dBFS` lookahead brickwall limiter (`0` clips at full scale).
- **Headless Linux Daemon & CLI (`soundpiped`, `soundpipe-ctl`)**: Native PipeWire `Audio/Sink` and `Stream/Output/Audio` streams, mDNS `_soundpipe._tcp.` discovery, Unix socket IPC (`$XDG_RUNTIME_DIR/soundpipe.sock`), Left-Right-Stereo `-12.0 dBFS` test-tone generator, and Gain-Guard (EasyEffects output-only bypass with backup, dead-knob traversal, BlueZ AVRCP unity lock, and `SBC-XQ` upgrade).
- **24/7 Production Packaging**: `systemd --user` service with OOM hardening (`MemoryLow=32M`, `OOMScoreAdjust=100`, `OOMPolicy=continue`), `90-soundpipe.preset`, XDG tray autostart (`soundpipe --minimized`), WirePlumber `51-soundpipe-no-suspend.conf` anti-pop rule, Debian `.deb` bundle, and headless x86_64 tarball builder.
- **Desktop GUI (`apps/desktop`)**: Tauri v2 shell with Hero-First borderless solid matte UI (Tailwind v4 Standalone + vendored Alpine.js, Dark OLED / Light, EN / ID), system tray, non-destructive role-tab browsing, green breathing active indicator, zero-scroll dialogs, and About Developer link.
- **Zero-Gradle Android Sender (`crates/soundpipe-android-jni`, `apps/android-sender`)**: 1.7 MB `arm64-v8a` APK combining a pure-Java Foreground Service (`Media` via `AudioPlaybackCapture` + `Mic` via `AudioRecord`), local WebView Hero-First UI, and shared Rust JNI core linked against static ARM64 NEON `libopus.a`.
- **Automatic Atomic Config/Peer Backup**: `save_config_atomic()` and `save_peers_atomic()` maintain atomic `.bak` snapshots (`0644` / `0600`) with automatic fallback recovery in `load_config()` / `load_peers()` if primary files are missing or corrupted.
- **Working Documentation (`docs/`)**: Operational `BRIEF.md`, `RUNBOOK.md`, and numbered ADRs (`0001`-`0006`).

### Changed
- Modularized `gain_guard/`, `net_control/`, and `soundpipe-android-jni/` into focused submodules without altering public IPC, wire, or CLI contracts.
- Hardened `.gitignore`, workspace formatting (`rustfmt`), Python UI validator (`ruff`), removed verified dead code and circular `gain_guard`/`pw_sender` module imports, and retired early transition specs/plans.

### Fixed
- Added event-driven `wait_closed()` TCP disconnect detection in both Linux Sender (`runtime.rs`) and Android Sender (`engine.rs`) so idle Senders automatically detect Receiver restarts and reconnect within seconds without needing new audio frames.
- Eliminated JNI raw-pointer use-after-free risk via `OnceLock<RwLock<HashMap<u64, Arc<SenderEngine>>>>` handle table.
- Fixed Receiver ghost sender leak on `StreamReady` write failure, single-use pairing PIN race, config poisoning on invalid runtime inputs, jitter buffer stall/recursion on large packet gaps, and non-blocking BlueZ `pw-dump`/`wpctl` debouncing.
- Fixed WebKitGTK DMABUF black screen on legacy GPUs, EasyEffects auto-bypass IPC stall, idle PipeWire drift windup, and silent-meter flush after `test-tone`.
- Fixed Android 14+ single-app `MediaProjection` prompt via `MediaProjectionConfig.createConfigForDefaultDisplay()`, moved status toast to non-blocking top slot, removed browser default focus ring, and intercepted Android Back key to dismiss open bottom sheets.
