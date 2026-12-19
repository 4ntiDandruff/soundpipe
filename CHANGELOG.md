# Changelog

All notable changes to SoundPipe are documented in this file.
Format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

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
