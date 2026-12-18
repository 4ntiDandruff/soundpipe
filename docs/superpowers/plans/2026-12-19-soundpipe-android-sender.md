# SoundPipe Android Sender Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task natively (single-thread). Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build, sign, install, and live-verify a Zero-Gradle Android Sender APK (`id.web.megapass.soundpipe`) inside the `soundpipe` monorepo that streams `Media` or `Mic` audio cleanly to any Linux `soundpiped` Receiver over LAN PCM or Tailscale Opus.

**Architecture:** Reuse `crates/soundpipe-proto` and `crates/soundpipe-dsp` (with static Android `libopus.a`) inside a new `crates/soundpipe-android-jni` cdylib crate, driven by a lightweight pure-Java Foreground Service (`SoundPipeService` + `AudioCaptureEngine` + `DiscoveryManager`) and a local Hero-First Tailwind/Alpine WebView UI compiled without Gradle.

**Tech Stack:** Rust (`soundpipe-proto`, `soundpipe-dsp`, `jni`, `tokio`), Android NDK r27c + CMake (`libopus` 1.5.2 static), Pure Java 11 (`android-34/android.jar`, `aapt2`, `d8`, `zipalign`, `apksigner`), Tailwind v4 Standalone CLI, vendored Alpine.js.

**Spec:** `docs/superpowers/specs/2026-12-19-soundpipe-android-sender-design.md`

## Global Constraints
- `minSdkVersion = 29`, `targetSdkVersion = 34`, ABI `arm64-v8a` (`aarch64-linux-android`).
- Audio wire format: `48000 Hz`, stereo (`CHANNELS = 2`), `LanPcm = 240` frames (5 ms), `WanOpus = 480` frames (10 ms, In-Band FEC, 160 kbps default).
- Zero Gradle, zero Kotlin/AndroidX bloat, zero external CDN URLs.
- 100% borderless solid matte UI passing `apps/android-sender/assets/ui/scripts/check_ui.py` (0 violations, 100% EN/ID key parity).
- Touch targets `>= 44x44px`, gap `>= 8px`, inputs `font-size: 16px`, `100dvh` + safe-area insets, zero vertical scroll on main hero viewport.
- OPSEC clean across all staged and tracked files (`sanitize.py`).

## Review Focus
1. Android 14-17 `MediaProjection` ordering: `startForeground(NOTIF_ID, notif, FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION)` MUST run before `getMediaProjection()`, and `MediaProjection.Callback` MUST be registered before `AudioRecord.startRecording()` — verified via runtime logcat & live Media capture on Android 17 hardware.
2. Arbitrary `AudioRecord.read()` chunk sizes & mono-to-stereo upmix: `FrameAccumulator` must handle non-aligned chunk sizes and mono inputs without dropping samples or shifting channels — pinned by unit tests in `crates/soundpipe-android-jni/src/engine.rs`.
3. Clean error recovery when MediaProjection / Mic permission is denied or receiver is unreachable: UI returns to idle with clear inline error banner and zero leaked `AudioRecord`/`WakeLock`/`WifiLock` handles — pinned by unit tests + live ADB test.
4. Standalone `Test Sound` vs live-stream `Test Sound`: tapping Test Sound works cleanly both when idle (ephemeral connect -> L/R/Stereo tone -> disconnect) and when streaming (inline overlay without cutting capture) — pinned by loopback integration test in `crates/soundpipe-android-jni/tests/engine_integration.rs`.
5. Screen-off persistence & simultaneous multi-sender mixing: streaming from Android while screen is locked/off AND while Linux `hizam` PC is connected to `pchibah` produces `senders=2`, `clips=0`, and non-silent RMS on `pchibah` — verified live via `soundpipe-ctl status` & ADB.

---

### Task 1: One-Time Android NDK, Rust Target & Static `libopus.a` Toolchain Setup

**Files:**
- Modify: `.gitignore` (ignore `apps/android-sender/libs/` and `apps/android-sender/build/` generated artifacts)
- Modify: `crates/soundpipe-dsp/build.rs`

**Interfaces:**
- Produces:
  - `/opt/Android/Sdk/ndk/r27c` (Android NDK r27c toolchain)
  - `aarch64-linux-android` installed in `rustup`
  - `target/android-deps/arm64-v8a/libopus.a` (static ARM64 Opus library)
  - `crates/soundpipe-dsp/build.rs` supporting `SOUNDPIPE_OPUS_LIB_DIR` when `CARGO_CFG_TARGET_OS == "android"`

- [ ] **Step 1:** Download and extract Android NDK r27c into `/opt/Android/Sdk/ndk/r27c`, delete the archive immediately to preserve disk space, and run `rustup target add aarch64-linux-android`.
- [ ] **Step 2:** Download `opus-1.5.2.tar.gz` into `/tmp`, cross-compile static `libopus.a` with NDK CMake (`ANDROID_ABI=arm64-v8a`, `ANDROID_PLATFORM=android-29`), install to `target/android-deps/arm64-v8a/libopus.a`, verify with `file` and `llvm-nm` (`opus_encoder_create`), and remove `/tmp/opus-*`.
- [ ] **Step 3:** Update `crates/soundpipe-dsp/build.rs` to check `std::env::var("CARGO_CFG_TARGET_OS")` and link static `opus` from `SOUNDPIPE_OPUS_LIB_DIR` on Android while preserving `pkg-config` on Linux; update `.gitignore`.
- [ ] **Step 4:** Verify `CARGO_INCREMENTAL=0 cargo test -p soundpipe-dsp` (Linux host) AND `SOUNDPIPE_OPUS_LIB_DIR=... cargo check --target aarch64-linux-android -p soundpipe-dsp` both exit 0.
- [ ] **Step 5:** Commit `crates/soundpipe-dsp/build.rs` and `.gitignore`.

---

### Task 2: `crates/soundpipe-android-jni` Rust Core & JNI Bridge

**Files:**
- Modify: `Cargo.toml` (add `"crates/soundpipe-android-jni"` to workspace members)
- Create: `crates/soundpipe-android-jni/Cargo.toml`
- Create: `crates/soundpipe-android-jni/src/lib.rs`
- Create: `crates/soundpipe-android-jni/src/engine.rs`
- Create: `crates/soundpipe-android-jni/tests/engine_integration.rs`

**Interfaces:**
- Consumes: `soundpipe_proto::{config::PeerRecord, control::*, crypto::*, ipc::*, packet::*, pairing::*}`, `soundpipe_dsp::{codec::AudioEncoder, meter::LevelMeter, test_tone::generate_test_tone_blocks}`.
- Produces:
  - `FrameAccumulator::new(frame_samples: usize)` + `push_pcm16(&mut self, samples: &[i16], channels: usize, on_frame: impl FnMut(&[f32]))`
  - `pair_with_receiver_sync(host_port: &str, pin: &str, device_name: &str) -> Result<PeerRecord, String>`
  - `SenderEngine::start(peer: PeerRecord, mode: TransportMode, jitter_ms: u16, bitrate_kbps: u16) -> Result<Self, String>`
  - `SenderEngine::push_pcm16(&self, samples: &[i16], channels: usize)`
  - `SenderEngine::trigger_test_tone(&self) -> Result<(), String>`
  - `SenderEngine::telemetry(&self) -> AndroidTelemetry`
  - `play_standalone_test_tone_sync(peer: PeerRecord, mode: TransportMode, jitter_ms: u16, bitrate_kbps: u16) -> Result<(), String>`
  - JNI functions matching `id.web.megapass.soundpipe.NativeBridge`: `nativePair`, `nativeStartSession`, `nativeStopSession`, `nativePushPcm16`, `nativeTriggerTestTone`, `nativePlayStandaloneTestTone`, `nativeGetTelemetryJson`.

- [ ] **Step 1:** Write unit tests in `engine.rs` (`test_frame_accumulator_mono_upmix_and_remainder`, `test_frame_accumulator_stereo_exact_and_split`, `test_host_port_parser_defaults_and_ipv6`) and loopback integration test in `tests/engine_integration.rs` (`test_android_pair_stream_and_standalone_test_tone_against_real_receiver` using `ReceiverControlServer` + `UdpMediaReceiver` from `soundpipe-daemon` dev-dependency).
- [ ] **Step 2:** Verify tests fail before implementation.
- [ ] **Step 3:** Implement `engine.rs` and `lib.rs` cleanly with zero panics across JNI FFI boundaries (`catch_unwind` or `Result` -> JSON error envelope).
- [ ] **Step 4:** Run `CARGO_INCREMENTAL=0 cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings`, then cross-compile `libsoundpipe_android.so` for `aarch64-linux-android` with `-Wl,-z,max-page-size=16384` and verify ELF ARM64 via `file`.
- [ ] **Step 5:** Commit `Cargo.toml`, `Cargo.lock`, and `crates/soundpipe-android-jni/`.

---

### Task 3: Android WebView Hero-First UI (`apps/android-sender/assets/ui/`)

**Files:**
- Create: `apps/android-sender/assets/ui/css/input.css`
- Create: `apps/android-sender/assets/ui/vendor/alpine.min.js` (copied from `apps/desktop/ui/vendor/alpine.min.js`)
- Create: `apps/android-sender/assets/ui/js/i18n.js`
- Create: `apps/android-sender/assets/ui/js/app.js`
- Create: `apps/android-sender/assets/ui/index.html`
- Create: `apps/android-sender/assets/ui/scripts/check_ui.py`

**Interfaces:**
- Consumes: `window.SoundPipeBridge` JavaScript interface provided by `MainActivity.java`:
  - `getStateJson() -> string`
  - `startStreaming(peerId, sourceMode, transportMode)`
  - `stopStreaming()`
  - `setSourceMode(sourceMode)` (`"media"` | `"mic"`)
  - `setTransportMode(transportMode)` (`"lan_pcm"` | `"wan_opus"`)
  - `selectPeer(peerId)`
  - `pairReceiver(hostPort, pin)`
  - `revokePeer(peerId)`
  - `restorePeer(peerJson)` (for inline Undo bar)
  - `triggerTestTone()`
  - `setPreferences(theme, lang, lanBufMs, wanBufMs, wanBitrateKbps)`
  - `refreshDiscovery()`
  - `openBatteryOptimization()`
  - `openDeveloperPage()`
- Produces: `window.__soundpipeOnState(jsonString)`, `window.__soundpipeOnTelemetry(jsonString)`, `window.__soundpipeOnPairResult(jsonString)`, `window.__soundpipeOnToast(type, message)`.

- [ ] **Step 1:** Create `check_ui.py` (mirroring desktop anti-slop gate + mobile thumb ergonomics checks: `100dvh`, `viewport-fit=cover`, `font-size: 16px`, zero forbidden border/blur/shadow/CDN patterns, 100% EN/ID parity).
- [ ] **Step 2:** Create `css/input.css`, `vendor/alpine.min.js`, `js/i18n.js`, `js/app.js`, and `index.html` implementing Hero-First Sender-only UI (`You are Sender`, giant circular Start/Stop button with dual green breathing rings, `Media | Mic` pill switcher, L/R signal bar, Receiver selector bottom sheet + Pair bottom sheet, `LAN PCM | Tailscale Opus`, `Test Sound`, Settings & Details bottom sheet with Battery Optimization shortcut + live telemetry + Paired Devices with inline Undo, About Developer bottom sheet with `megapass.web.id/teknisi` button).
- [ ] **Step 3:** Run `python3 apps/android-sender/assets/ui/scripts/check_ui.py` and verify Tailwind compiles `css/app.css` cleanly with 0 violations and 100% EN/ID key parity.
- [ ] **Step 4:** Commit `apps/android-sender/assets/ui/`.

---

### Task 4: Pure-Java Android App, Foreground Service, Resources & Zero-Gradle Build Script

**Files:**
- Create: `apps/android-sender/AndroidManifest.xml`
- Create: `apps/android-sender/res/values/styles.xml`
- Create: `apps/android-sender/res/values/strings.xml`
- Create: `apps/android-sender/res/drawable/ic_stat_soundpipe.xml`
- Create: `apps/android-sender/res/mipmap-xxhdpi/ic_launcher.png` (from desktop `icon.png`)
- Create: `apps/android-sender/src/id/web/megapass/soundpipe/NativeBridge.java`
- Create: `apps/android-sender/src/id/web/megapass/soundpipe/PeerStore.java`
- Create: `apps/android-sender/src/id/web/megapass/soundpipe/DiscoveryManager.java`
- Create: `apps/android-sender/src/id/web/megapass/soundpipe/AudioCaptureEngine.java`
- Create: `apps/android-sender/src/id/web/megapass/soundpipe/SoundPipeService.java`
- Create: `apps/android-sender/src/id/web/megapass/soundpipe/MainActivity.java`
- Create: `apps/android-sender/build-apk.sh`

**Interfaces:**
- Consumes: `libsoundpipe_android.so` (Task 2), `assets/ui/` (Task 3).
- Produces: signed, zipaligned `target/dist/soundpipe-sender-android-arm64.apk`.

- [ ] **Step 1:** Create `AndroidManifest.xml` and `res/` assets (`styles.xml` with pitch-black OLED `#000000` window background, monochrome notification vector `ic_stat_soundpipe.xml`, launcher icon).
- [ ] **Step 2:** Implement `NativeBridge.java`, `PeerStore.java`, `DiscoveryManager.java`, `AudioCaptureEngine.java`, `SoundPipeService.java`, and `MainActivity.java`.
- [ ] **Step 3:** Implement `build-apk.sh` using `aapt2`, `javac -source 11 -target 11`, `d8 --release --min-api 29`, uncompressed `.so` storage, `zipalign -f -p 4`, `apksigner sign` (env-driven keystore credentials, zero hardcoded secrets), and `apksigner verify` + `zipalign -c -p 4` checks.
- [ ] **Step 4:** Run `./apps/android-sender/build-apk.sh`, confirm exit 0, verify APK size, verify `apksigner verify --verbose` and `zipalign -c -p -v 4`, and run OPSEC scan (`sanitize.py --scan .`).
- [ ] **Step 5:** Commit `apps/android-sender/` after OPSEC check.

---

### Task 5: End-to-End Live Hardware Verification on Android Wireless ADB

- [ ] **Step 1:** Apply R2 Android ADB safeguards on `Infinix X678B` (`<phone-ip>:5555`): record original `screen_off_timeout`, set `screen_off_timeout 1800000`, lock `accelerometer_rotation 0` / `user_rotation 0`, verify `service.adb.tcp.port=5555`, NEVER disable Wi-Fi/Airplane Mode.
- [ ] **Step 2:** Copy `target/dist/soundpipe-sender-android-arm64.apk` to `/tmp/soundpipe-sender.apk` on `pchibah`, install via `adb -s <phone-ip>:5555 install -r`, launch `id.web.megapass.soundpipe/.MainActivity`, verify zero crashes in `logcat`, capture & visually inspect screenshots of Hero Dark, Hero Light, Settings & Details, About Developer, and Pair sheet via `read_file`.
- [ ] **Step 3:** Start real 6-digit PIN pairing on `pchibah` (`soundpipe-ctl start-pairing`), pair from the Android phone UI (verifying mDNS discovery + SPAKE2 handshake), and confirm `pchibah` registers the Android peer.
- [ ] **Step 4:** Run live **Test Sound**, **Mic** streaming, and **Media** streaming (including simultaneously while `hizam` PC is connected), verify `soundpipe-ctl status` on `pchibah` shows `senders=2`, non-silent RMS, `clips=0`, `alerts=0`, AND verify screen-off background persistence while streaming.
- [ ] **Step 5:** Restore phone `screen_off_timeout` to original value, return phone cleanly (leaving app installed and paired for Cak), delete ALL `/tmp/` scratch files on both nodes, and run final workspace test + OPSEC check.
