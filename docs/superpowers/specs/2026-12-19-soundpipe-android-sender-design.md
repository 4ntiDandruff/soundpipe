# SoundPipe Android Sender Design Spec

Date: 2026-12-19
Package ID: `id.web.megapass.soundpipe`
Target ABI: `arm64-v8a` (`aarch64-linux-android`, minSdk 29 / Android 10, targetSdk 34 / Android 14+, verified on Android 16/17)
Build Architecture: Zero-Gradle CLI (`aapt2` + `javac` + `d8` + `zipalign` + `apksigner` + Cargo NDK)

## 1. Purpose & Scope

Build an Android Sender-only client inside the existing `soundpipe` monorepo so an Android smartphone streams live audio into any existing Linux SoundPipe Receiver (`soundpiped`) over LAN (uncompressed 16-bit PCM) or Tailscale/WAN (Opus 160 kbps with In-Band FEC), including simultaneous multi-sender mixing alongside Linux desktop senders.

### In Scope
- Sender-only role (no Receiver mode on Android).
- Two mutually exclusive audio sources selectable from the hero screen:
  - `Media` (default): internal app playback via Android 10+ `AudioPlaybackCaptureConfiguration` (`USAGE_MEDIA`, `USAGE_GAME`, `USAGE_UNKNOWN`, 48 kHz stereo `ENCODING_PCM_16BIT`).
  - `Mic`: device microphone via `AudioRecord` (`MediaRecorder.AudioSource.MIC`, 48 kHz mono `ENCODING_PCM_16BIT`, upmixed cleanly to stereo L=R in Rust).
- Full wire compatibility with Linux `soundpiped`:
  - mDNS discovery (`_soundpipe._tcp.`) via Android `NsdManager` + manual LAN / Tailscale `IP:Port`.
  - SPAKE2 + 6-digit PIN pairing over TCP `47100` (`PairStart` / `PairChallenge` / `PairProof` / `PairResult`).
  - HMAC-SHA256 authentication (`AuthHello` / `AuthChallenge` / `AuthVerify` / `StreamOpen` / `StreamReady`) + TCP `Ping`/`Pong` keepalive.
  - ChaCha20-Poly1305 AEAD UDP media (`47101`) with `LanPcm` (5 ms / 240 frames) and `WanOpus` (10 ms / 480 frames, In-Band FEC, 160 kbps default).
  - Live `-12 dBFS` L -> R -> Stereo `Test Sound` calibration tone (works both while streaming and while idle with a paired receiver).
- Background 24/7 streaming resilience:
  - `SoundPipeService` foreground service declaring `mediaProjection|microphone`.
  - `PARTIAL_WAKE_LOCK` + `WifiManager.WIFI_MODE_FULL_LOW_LATENCY` while streaming.
  - Persistent notification with direct `Stop` action button.
  - Shortcut inside Settings & Details to open Android Battery Optimization exemption (`ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS`).
  - Automatic exponential-backoff reconnect (`1s -> 10s`) on temporary Wi-Fi / Tailscale disruption.
- Hero-First WebView UI matching Linux desktop SoundPipe:
  - Identical borderless solid matte design system (`#000000` OLED dark default + `#f8fafc` light theme, zero borders/shadows/blurs/CDNs).
  - Dominant `You are Sender` / `Anda sebagai Pengirim` identity, central circular Start/Stop button with dual translucent green breathing rings when ON, `Media | Mic` source pill switcher, compact L/R live audio bar, Receiver selector sheet/dropdown + Pair dialog, `LAN PCM | Tailscale Opus` toggle, `Test Sound`, Settings & Details sheet (live telemetry, buffer/bitrate, battery optimization shortcut, paired devices with direct-action Revoke + inline Undo), and About Developer sheet with allowlisted native link button opening `https://megapass.web.id/teknisi/`.
  - Full `en` / `id` i18n parity, `100dvh` + `env(safe-area-inset-*)` mobile thumb ergonomics, zero vertical scroll on main hero screen.

### Out of Scope
- Receiver role on Android.
- Gradle, Android Studio, Jetpack/AndroidX bloat, Kotlin stdlib, or external CDN dependencies.
- Bypassing Android DRM (`ALLOW_CAPTURE_BY_NONE` apps such as banking/DRM video apps naturally yield silence in `AudioPlaybackCapture` per Android OS policy).

## 2. Architecture

```text
[ Local WebView UI (assets/ui/: HTML + Tailwind v4 CSS + Alpine.js) ]
                        | JavascriptInterface ("SoundPipeBridge")
                        v
[ MainActivity.java ] <---> [ SoundPipeService.java (Foreground Service) ]
                                 |                        |
                   AudioCaptureEngine.java         DiscoveryManager.java
                   (AudioPlaybackCapture /         (Android NsdManager
                    AudioRecord 48kHz PCM16)        _soundpipe._tcp.)
                                 |
                                 v JNI (NativeBridge.java)
                [ libsoundpipe_android.so (crates/soundpipe-android-jni) ]
                    |                                |
           crates/soundpipe-proto           crates/soundpipe-dsp
           (SPAKE2, HMAC, ChaCha20,         (Opus static libopus.a,
            TCP Control, UDP Media)          LevelMeter, TestTone)
```

### Module Boundaries
1. **`crates/soundpipe-dsp/build.rs`** (modify):
   - When `CARGO_CFG_TARGET_OS == "android"`, read `SOUNDPIPE_OPUS_LIB_DIR`, emit `cargo:rustc-link-search=native=<dir>` and `cargo:rustc-link-lib=static=opus`.
   - Keep existing `pkg-config` path completely unchanged on Linux hosts.
2. **`crates/soundpipe-android-jni/`** (new workspace crate, `crate-type = ["cdylib", "rlib"]`):
   - `src/engine.rs`: Pure Rust Android Sender core (fully unit-tested on Linux x86_64 via `cargo test --workspace`):
     - `FrameAccumulator`: converts `i16` mono/stereo chunks into exact stereo `f32` frames (`240` for `LanPcm`, `480` for `WanOpus`) without dropping remainder samples.
     - `pair_with_receiver(addr, pin, device_name) -> Result<PeerRecord, String>`: SPAKE2 6-digit PIN handshake identical to Linux `SenderControlClient::pair`.
     - `SenderEngine`: manages single-thread/multi-thread Tokio runtime, TCP auth + `StreamOpen` + `Ping`/`Pong` keepalive, UDP encrypted media transmit, exponential backoff reconnect, live `LevelMeter` telemetry snapshot, and `play_test_tone()` (both live overlay and one-shot standalone test tone).
   - `src/lib.rs`: Thin `jni` C-ABI exports mapped to `id.web.megapass.soundpipe.NativeBridge`:
     - `nativePair(hostPort, pin, deviceName) -> String` (JSON `{ok, peer?, error?}`)
     - `nativeStartSession(peerJson, mode, jitterMs, bitrateKbps) -> long` (opaque handle, 0 on error)
     - `nativeStopSession(handle)`
     - `nativePushPcm16(handle, samples: short[], count: int, channels: int) -> int`
     - `nativeTriggerTestTone(handle) -> String` (JSON `{ok, error?}`)
     - `nativePlayStandaloneTestTone(peerJson, mode, jitterMs, bitrateKbps) -> String` (JSON `{ok, error?}`)
     - `nativeGetTelemetryJson(handle) -> String` (JSON `{connected, rms_l_db, rms_r_db, peak_l_db, peak_r_db, clipped_samples, frames_sent, latency_ms, last_error}`)
3. **`apps/android-sender/`** (new Zero-Gradle Android app):
   - `AndroidManifest.xml`: permissions, `MainActivity`, `SoundPipeService` (`mediaProjection|microphone`), `usesCleartextTraffic="false"`.
   - `src/id/web/megapass/soundpipe/`:
     - `NativeBridge.java`: `System.loadLibrary("soundpipe_android")` + `native` method declarations.
     - `PeerStore.java`: atomic JSON persistence in `context.getFilesDir()/peers.json` + `SharedPreferences` (`soundpipe_prefs`: `source_mode`, `transport_mode`, `lan_buffer_ms`, `wan_buffer_ms`, `wan_bitrate_kbps`, `selected_peer_id`, `theme`, `lang`).
     - `DiscoveryManager.java`: Android `NsdManager` browser for `_soundpipe._tcp.` with `WifiManager.MulticastLock` while activity is visible, pushing JSON list updates.
     - `AudioCaptureEngine.java`: wraps `AudioRecord` at 48 kHz `ENCODING_PCM_16BIT` for `Media` (stereo via `AudioPlaybackCaptureConfiguration`) or `Mic` (mono via `MediaRecorder.AudioSource.MIC`), running a `THREAD_PRIORITY_URGENT_AUDIO` capture thread that feeds `NativeBridge.nativePushPcm16`.
     - `SoundPipeService.java`: foreground service holding `PARTIAL_WAKE_LOCK` + `WIFI_MODE_FULL_LOW_LATENCY`, managing `MediaProjection` lifecycle + callback (strictly calling `startForeground(..., type)` before `getMediaProjection()`), `AudioCaptureEngine`, Rust session handle, notification channel with Stop PendingIntent, and state listener callbacks to `MainActivity`.
     - `MainActivity.java`: fullscreen edge-to-edge `WebView` host loading `file:///android_asset/ui/index.html`, exposing `SoundPipeBridge` (`@JavascriptInterface`), handling runtime permission requests (`RECORD_AUDIO`, `POST_NOTIFICATIONS`), `MediaProjection` consent intent, Battery Optimization settings intent, and allowlisted `openDeveloperUrl()` (`https://megapass.web.id/teknisi/`).
   - `assets/ui/`: Tailwind v4 Standalone CSS (`css/input.css` -> `css/app.css`), vendored `vendor/alpine.min.js`, `js/i18n.js`, `js/app.js`, `index.html`, `scripts/check_ui.py`.
   - `res/`: mipmap launcher icons (resized from desktop `icon.png`), monochrome notification icon XML, dark splash/window background theme (zero white flash on startup).
   - `build-apk.sh`: Zero-Gradle build pipeline with `trap cleanup EXIT`, Tailwind compile + UI check, Cargo NDK release build (`-Wl,-z,max-page-size=16384`), `aapt2` compile/link, `javac -source 11 -target 11`, `d8 --release --min-api 29`, uncompressed `.so` packaging, `zipalign -f -p 4`, `apksigner sign`, and `apksigner verify` + `zipalign -c -p 4` verification.

## 3. Global Constraints
- `minSdkVersion = 29`, `targetSdkVersion = 34`, ABI `arm64-v8a`.
- Sample rate strictly `48000 Hz`, stereo on wire (`CHANNELS = 2`), `LanPcm = 240` frames (5 ms), `WanOpus = 480` frames (10 ms).
- Zero Gradle, zero AndroidX/Kotlin bloat, zero external CDN URLs.
- 100% borderless solid matte UI: zero `border-*` (except `border-radius`), `outline-*`, `ring-*`, `backdrop-blur`, `backdrop-filter`, `box-shadow`, `shadow-`, `linearGradient`, `bg-clip-text`, `transition-all`, `animate-pulse`, `confirm(`, `text-[10px]`, `text-[11px]`, `stroke="currentColor"`.
- Touch targets `>= 44x44px` (`min-h-11`), adjacent gap `>= 8px` (`gap-2`), input font-size `>= 16px`, main hero screen zero vertical scroll on 1080x2400 (`360x800` dp) portrait.
- Direct-action delete with inline Undo bar for revoking paired receivers (no blocking confirm dialogs).
- Full `en` / `id` i18n parity.
- OPSEC clean: no hardcoded keystore passwords, private IPs, home paths, or hardware serials in committed files.
