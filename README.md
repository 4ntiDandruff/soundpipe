# SoundPipe

Zero-bloat audio tunneling suite for streaming Linux desktop and Android audio to speakers or Bluetooth devices hosted on another Linux PC over LAN or Tailscale/WAN.

Built with a headless Rust + PipeWire daemon (`soundpiped`), CLI (`soundpipe-ctl`), Tauri v2 desktop GUI (`soundpipe`), and a Zero-Gradle Android Sender APK (`id.web.megapass.soundpipe`). No Electron, no Node.js runtime, no Gradle, no `libroc` dependency, and zero digital clipping on multi-sender mixes.

## Topology

```text
[Linux Sender PC] --(Audio/Sink pw_stream)--> [soundpiped] ===(ChaCha20-Poly1305 UDP)===\
                                                                                        +--> [soundpiped Receiver]
[Android Sender]  --(Media/Mic + Rust JNI)--> [APK FGS]    ===(LAN PCM or WAN Opus+FEC)=/      |
                                                                                               v
                                                                                 [Multi-Sender Mixer + -0.5 dBFS Brickwall]
                                                                                               |
                                                                                               v
                                                                                 [PipeWire Output / Bluetooth SBC-XQ + AVRCP 100%]
```

## Highlights

- **Explicit Transport Profiles**: `LAN Lossless PCM` (48 kHz stereo S16LE, 5 ms frames, `<= 1028 B` IP/UDP safe inside 1280 B Tailscale MTU) and `Tailscale / WAN Opus + FEC` (128-192 kbps with in-band FEC and PLC).
- **Secure Zero-Friction Pairing**: One-time 6-digit PIN via **SPAKE2** (Ed25519, 120 s TTL, 5-attempt/60 s IP lockout) exchanging a persistent 256-bit PSK (`0600` atomic `peers.json`), with always-on `ChaCha20-Poly1305` AEAD and a 64-packet replay window.
- **Multi-Sender Mixer & Anti-Pop DSP**: Simultaneous Linux + Android streams with per-sender cubic trim, mute, 5 ms slew de-click ramp, live dBFS meters, and a lookahead `-0.5 dBFS` brickwall limiter (`0` clips at full scale).
- **24/7 Resilience & Gain-Guard**: Auto-bypasses client EasyEffects output hijacking (with backup, keeping mic effects intact), traverses receiver dead-knob sinks, locks BlueZ AVRCP to `127/127`, upgrades to `SBC-XQ`, disables WirePlumber idle suspend (`51-soundpipe-no-suspend.conf`), and survives OOM pressure (`MemoryLow=32M`, `OOMScoreAdjust=100`).
- **Zero-Gradle Android Sender**: 1.7 MB `arm64-v8a` APK (minSdk 29 / targetSdk 34) pairing a local WebView Hero-First UI and pure-Java Foreground Service (`Media` via `AudioPlaybackCapture` + `Mic`) with the shared Rust JNI core and static ARM64 NEON `libopus.a`.

## Tech Stack

- **Core / Daemon / CLI**: Rust (`tokio`, `pipewire`, `libopus` FFI, `spake2`, `chacha20poly1305`, `mdns-sd`, `zbus`)
- **Desktop UI**: Tauri v2 + static HTML + Tailwind v4 Standalone CLI (`--minify`) + vendored Alpine.js v3 (`en`/`id`, borderless dark OLED matte + light matte)
- **Android Sender**: Pure Java (`javac -source 8 -target 8`, `aapt2`, `d8`, `apksigner`) + WebView + Rust `cdylib` JNI (`crates/soundpipe-android-jni`)

## Workspace Layout

```text
soundpipe/
  Cargo.toml
  crates/
    soundpipe-proto/        # Wire packet format, AEAD, replay window, SPAKE2, IPC, atomic config
    soundpipe-dsp/          # dBFS meter, lookahead brickwall limiter, jitter/drift buffer, mixer, PCM/Opus
    soundpipe-daemon/       # soundpiped binary: PipeWire native streams, TCP/UDP, mDNS, Gain-Guard, IPC
    soundpipe-ctl/          # Thin headless CLI client over $XDG_RUNTIME_DIR/soundpipe.sock
    soundpipe-android-jni/  # Rust JNI sender engine + static ARM64 libopus bridge
  apps/
    desktop/
      src-tauri/            # Tauri v2 shell, daemon auto-bootstrap, system tray
      ui/                   # Borderless matte UI (Tailwind v4 + Alpine.js + EN/ID)
    android-sender/         # Zero-Gradle Android Sender (Java FGS, WebView UI, build-apk.sh)
  packaging/
    autostart/              # XDG tray autostart (soundpipe --minimized)
    icons/                  # Solid matte SVG/PNG/ICO set
    scripts/                # Headless server tarball builder
    systemd/                # soundpiped.service user unit + 90-soundpipe.preset
    wireplumber/            # 51-soundpipe-no-suspend.conf anti-pop rule
  docs/                     # Working BRIEF, numbered ADRs, and operational RUNBOOK
```

## Build & Verify

Install Linux build dependencies on Debian/Ubuntu:

```bash
sudo apt-get install -y libpipewire-0.3-dev libspa-0.2-dev libopus-dev libclang-dev libwebkit2gtk-4.1-dev libayatana-appindicator3-dev
```

Run tests, linter, UI checks, and build bundles:

```bash
CARGO_INCREMENTAL=0 cargo test --workspace
CARGO_INCREMENTAL=0 cargo clippy --workspace --all-targets -- -D warnings
python3 apps/desktop/ui/scripts/check_ui.py
python3 apps/android-sender/assets/ui/scripts/check_ui.py
(cd apps/desktop/src-tauri && CARGO_INCREMENTAL=0 cargo tauri build --bundles deb)
CARGO_INCREMENTAL=0 ./packaging/scripts/build-headless.sh
./apps/android-sender/build-apk.sh
```

## Quick Headless Smoke Test

```bash
# Receiver host
systemctl --user is-active soundpiped.service
soundpipe-ctl start-receiver
soundpipe-ctl pair start

# Sender host
soundpipe-ctl pair --addr <RECEIVER_IP>:47100 --pin <6_DIGIT_PIN>
soundpipe-ctl peers
soundpipe-ctl connect <PEER_ID> --mode lan-pcm
soundpipe-ctl status && soundpipe-ctl gain-guard && soundpipe-ctl test-tone
```

## Documentation

- [Project Brief](docs/BRIEF.md): Operational scope, hard limits, and manual verification criteria.
- [Operational Runbook](docs/RUNBOOK.md): Incident redlines, deploy/rollback, health/data checks, and known limits.
- [Architecture Decision Records](docs/adr/): Numbered technical decisions (`0001` through `0006`).
- [Changelog](CHANGELOG.md): Release history and verified fixes.

## License

MIT License - Copyright (c) 2026 Hizam Nahari / Megapass Intra Solusindo. See `LICENSE` for full text and third-party attributions.
