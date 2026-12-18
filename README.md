# SoundPipe

Zero-bloat Linux audio tunneling suite for streaming desktop audio to speakers or Bluetooth devices hosted on another Linux PC over LAN or Tailscale/WAN.

Built with a headless Rust + PipeWire daemon (`soundpiped`), CLI (`soundpipe-ctl`), and Tauri v2 GUI (`soundpipe`). No Electron, no Node.js runtime, no `libroc` dependency, and no digital clipping on multi-sender mixes.

## Topology

```text
[Sender PC A] --(Audio/Sink pw_stream)--> [soundpiped] ===(ChaCha20-Poly1305 UDP)===\
                                                                                     +--> [soundpiped Receiver]
[Sender PC B] --(Audio/Sink pw_stream)--> [soundpiped] ===(LAN PCM or WAN Opus+FEC)=/      |
                                                                                            v
                                                                              [Multi-Sender Mixer + -0.5 dBFS Brickwall]
                                                                                            |
                                                                                            v
                                                                              [PipeWire Output / Bluetooth SBC-XQ + AVRCP 100%]
```

## Highlights

- **Explicit Transport Profiles**: `LAN Lossless PCM` (48 kHz stereo S16LE, 5 ms frames, `<= 1028 B` IP/UDP safe inside 1280 B Tailscale MTU) and `Tailscale / WAN Opus + FEC` (128-192 kbps with in-band FEC and PLC).
- **Secure Zero-Friction Pairing**: One-time 6-digit PIN via **SPAKE2** (Ed25519, 120 s TTL, 5-attempt/60 s IP lockout) exchanging a persistent 256-bit PSK (`0600` atomic `peers.json`), with always-on `ChaCha20-Poly1305` AEAD and a 64-packet replay window.
- **Multi-Sender Mixer & Transparent Brickwall Limiter**: Multiple PCs stream to one speaker host simultaneously with per-sender cubic trim, mute, live dBFS meters, and a lookahead `-0.5 dBFS` brickwall limiter (`alr=false`, `0.00 dB` delta below `-0.5 dBFS`, `0` clips at full scale).
- **Built-In Gain-Guard**: Detects client EasyEffects double-DSP hijacking (with 1-click backup + output-only bypass keeping microphone effects intact), traverses receiver virtual dead-knob sinks to hardware/Bluetooth sinks, locks BlueZ AVRCP to `127/127`, and offers 1-click `SBC-XQ` upgrade.
- **Zero-Bloat Footprint**: `soundpiped` runs independently via `systemd --user` (or auto-bootstrapped from AppImage), pauses 15 Hz telemetry when UI is closed to tray, and exposes full SSH control via `soundpipe-ctl`.

## Tech Stack

- **Core / Daemon / CLI**: Rust (`tokio`, `pipewire`, `libopus` FFI, `spake2`, `chacha20poly1305`, `mdns-sd`, `zbus`)
- **Desktop UI**: Tauri v2 + static HTML + Tailwind v4 Standalone CLI (`--minify`) + vendored Alpine.js v3 (`en`/`id`, dark OLED matte + light matte)

## Workspace Layout

```text
soundpipe/
  Cargo.toml
  crates/
    soundpipe-proto/   # Wire packet format, AEAD, replay window, SPAKE2, IPC, atomic config
    soundpipe-dsp/     # dBFS meter, lookahead brickwall limiter, jitter/drift buffer, mixer, PCM/Opus
    soundpipe-daemon/  # soundpiped binary: PipeWire native streams, TCP/UDP, mDNS, Gain-Guard, IPC
    soundpipe-ctl/     # Thin headless CLI client over $XDG_RUNTIME_DIR/soundpipe.sock
  apps/
    desktop/
      src-tauri/       # Tauri v2 shell, daemon auto-bootstrap, system tray
      ui/              # Matte OLED/Light UI (Tailwind v4 + Alpine.js + EN/ID)
  packaging/
    systemd/           # soundpiped.service user unit
    icons/             # Solid matte SVG/PNG/ICO set
    scripts/           # Headless server tarball builder
```

## Build & Verify

Install build dependencies on Debian/Ubuntu:

```bash
sudo apt-get install -y libpipewire-0.3-dev libspa-0.2-dev libopus-dev libclang-dev libwebkit2gtk-4.1-dev libayatana-appindicator3-dev
```

Run tests, linter, UI checks, and build bundles:

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
python3 apps/desktop/ui/scripts/check_ui.py
cd apps/desktop && cargo tauri build
./packaging/scripts/build-headless.sh
```

## Quick Headless Smoke Test

```bash
# Receiver host
soundpiped &
soundpipe-ctl start-receiver
soundpipe-ctl pair start

# Sender host
soundpiped &
soundpipe-ctl pair --addr <RECEIVER_IP>:47100 --pin <6_DIGIT_PIN>
soundpipe-ctl peers
soundpipe-ctl connect <PEER_ID> --mode lan-pcm
soundpipe-ctl status
```

## License

MIT License - Copyright (c) 2026 Hizam Nahari / Megapass Intra Solusindo. See `LICENSE` for full text and third-party attributions.
