# Changelog

All notable changes to SoundPipe are documented in this file.
Format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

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
