# SoundPipe - Design Specification

Date: 2026-12-18
Status: Ready for Approval
Repository: `soundpipe` (MIT License)

---

## 1. Intent and Why

Linux desktop users frequently want to play audio through speakers or a Bluetooth audio device attached to another Linux machine over LAN or Tailscale (for example, a main workstation sharing a Bluetooth speaker hosted on a secondary Linux PC or homelab server).

Today, setting this up cleanly on Linux requires manual PipeWire module configuration (`roc-sink` / `roc-source`), distro-specific `libroc` packages, WirePlumber state debugging, and manual troubleshooting of subtle audio failure modes:

- **Stacked volume attenuation**: a software volume slider on the sender stacking on top of a low Bluetooth AVRCP hardware volume on the receiver (causing -30 to -50 dB total loss).
- **Dead null-sink volume knobs**: virtual sinks such as `easyeffects_sink` (`monitor.channel-volumes=false`) acting as the default sink while ignoring volume changes.
- **Double-DSP clipping**: running EasyEffects or EQ on both sender and receiver simultaneously, causing hard digital clipping before the Bluetooth `S16LE` stage.
- **No safe multi-sender or WAN path**: raw uncompressed PCM UDP without encryption or compression fails over Wi-Fi, Tailscale, or WAN and exposes speakers to unauthenticated LAN/WAN audio injection.

**SoundPipe** solves this with a single, zero-bloat Linux desktop application (plus a headless Rust daemon) that makes multi-sender LAN and Tailscale/WAN audio bridging effortless, secure, clipping-free, and transparent for both everyday and power Linux users.

---

## 2. Goals, Non-Goals, and Anti-Goals

### Goals (v1)
- Single Linux desktop installer (`.deb`, `AppImage`) plus a standalone headless daemon package (`soundpiped` + `soundpipe-ctl`) for monitorless servers.
- Dual-mode UI in one application (**Sender / Client** and **Receiver / Server**).
- Multi-sender speaker streaming: multiple senders connected to one receiver simultaneously, mixed cleanly with per-sender trim, mute, and live dBFS meters.
- Two explicit, user-selectable transport modes (open-circuit and predictable, no hidden adaptive switching):
  - **LAN Lossless (PCM)**: 48 kHz stereo S16LE, 0 transcode, 5 ms frames (MTU-safe), target latency 10-20 ms.
  - **Tailscale / Wi-Fi / WAN (Opus + FEC)**: 48 kHz stereo Opus at 128-192 kbps with in-band FEC and PLC, 10-20 ms frames, target latency 20-40 ms.
- Zero-friction discovery and secure pairing:
  - Auto-discovery on LAN (mDNS) + manual IP/hostname entry for Tailscale/WAN.
  - One-time 6-digit PIN pairing using SPAKE2 (immune to passive sniffing and active MITM offline dictionary attacks), exchanging a persistent 256-bit PSK for automatic reconnect thereafter.
  - Lightweight `ChaCha20-Poly1305` AEAD encryption always active on all networks (`<1%` CPU).
- Built-in **Gain-Guard** and **Anti-Clipping**:
  - Client OS volume slider on the SoundPipe virtual sink serves as the single primary daily volume control.
  - Client detects Double-DSP (such as EasyEffects intercepting output streams) and offers a 1-click safe bypass with automatic config backup (leaving microphone input effects untouched).
  - Receiver guards output sink / BlueZ AVRCP hardware headroom at 100% (toggleable, default ON) and runs a transparent lookahead brickwall safety limiter (`-0.5 dBFS`, `alr=false`, `gainBoost=false`) after multi-sender summing.
- Protocol forward-compatible with **v1.1/v2**: packet headers reserve `stream_direction` (`playback` / `capture`) for bidirectional mic-back and remain OS-neutral so Windows/Android clients can connect to the Linux server later without rewriting the server.
- Public-ready UX: English default + Indonesian (`EN/ID`) toggle, borderless solid matte dark OLED default theme + light theme toggle, close-to-tray with audio continuing uninterrupted in `soundpiped`.

### Non-Goals (Deferred to v1.1 / v2)
- Bidirectional microphone return (`capture` direction UI and PipeWire virtual source capture).
- Native Windows and Android client apps.
- Automatic cloud relay / STUN / TURN traversal (Tailscale or direct port-forward handles WAN routing).
- Full parametric EQ or DSP suite inside SoundPipe (SoundPipe keeps transport clean and interoperates with existing receiver DSP like EasyEffects).

### Anti-Goals (Failure Conditions Even If Audio Plays)
- No Electron or Node.js runtime dependency.
- No silent mutation of unrelated user PipeWire, WirePlumber, or EasyEffects configurations without explicit user action and automatic backup.
- No hidden adaptive algorithms that silently switch codecs or change latency without operator visibility.
- No digital clipping at 100% volume or when multiple senders play full-scale audio simultaneously.
- No background polling loops burning idle CPU when disconnected.

---

## 3. Approaches Considered

### Transport Engine
1. **Custom Rust UDP transport attaching natively to PipeWire (`PCM` + `Opus + FEC`) [CHOSEN]**
   - Pros: Zero dependency on distro `libroc` packages; supports both lossless LAN PCM and bandwidth-efficient Tailscale/WAN Opus+FEC; native built-in multi-sender mixing, SPAKE2 pairing auth, and per-packet AEAD encryption; clean OS-neutral wire protocol ready for future Windows/Android clients.
   - Trade-offs: Requires implementing and testing a compact jitter buffer, clock-drift resampler, and wire protocol in Rust (well-scoped across dedicated library crates).
2. **GUI orchestrator wrapping PipeWire ROC (`libpipewire-module-roc`) [REJECTED]**
   - Pros: Fast to prototype for Linux LAN-only.
   - Why rejected: Requires `libroc` installed per distro; raw ~3 Mbps PCM saturates Wi-Fi/WAN/cellular; no built-in authentication/encryption; awkward dynamic multi-sender mixing; blocks future Windows/Android clients.
3. **Hybrid (PipeWire ROC on LAN + custom Opus daemon on WAN) [REJECTED]**
   - Pros: Reuses ROC on LAN.
   - Why rejected: Doubles transport maintenance, debugging surface, and failure modes.

### Runtime and GUI Stack
1. **Headless Rust daemon (`soundpiped` via `systemd --user`) + Tauri v2 desktop GUI (`soundpipe`) [CHOSEN]**
   - Pros: Daemon uses ~5-10 MB RAM and runs 24/7 even when the GUI window is closed or on headless servers without a display; GUI uses system WebKitGTK + Tailwind v4 Standalone CSS + Alpine.js (~25-40 MB when open, 0 Node.js runtime); shares Rust protocol/IPC types in one Cargo workspace; builds native `.deb` and `AppImage` with `cargo tauri build`.
   - Trade-offs: GUI requires `libwebkit2gtk-4.1` on desktop Linux (standard on modern desktop distros); headless server binary has zero GUI library dependency.
2. **Pure-Rust native GUI (`egui` / `iced` / `GTK4`) [REJECTED]**
   - Why rejected: Slower to achieve crisp typography, responsive layout, and matte studio styling compared to Tailwind v4 + HTML.
3. **Localhost browser dashboard + thin tray [REJECTED]**
   - Why rejected: Feels less like a cohesive native desktop utility for everyday Linux users.

---

## 4. Workspace and Architecture

Single Cargo workspace:

```
soundpipe/
  Cargo.toml
  crates/
    soundpipe-proto/     # Wire framing, packet header, SPAKE2 pairing, AEAD, IPC schemas
    soundpipe-dsp/       # Jitter buffer, drift resampler, mixer, dBFS meter, brickwall limiter
    soundpipe-daemon/    # `soundpiped` binary: PipeWire I/O, UDP media, TCP control, mDNS, Gain-Guard
    soundpipe-ctl/       # Thin CLI client over local Unix socket for headless servers
  apps/
    desktop/
      src-tauri/         # Tauri v2 wrapper: IPC bridge to soundpiped, system tray, capabilities
      ui/                # Static HTML + Tailwind v4 Standalone (input.css -> app.css) + Alpine.js
  packaging/
    systemd/             # soundpiped.service user unit
    icons/               # Solid matte SVG & PNG/ICO set
  docs/
    superpowers/specs/   # Design documents
    superpowers/plans/   # Implementation plans
```

### Process Separation and Zero-Friction Bootstrapping
- **`soundpiped`** owns all real-time audio, networking, pairing state, and PipeWire/BlueZ interactions. It listens on `$XDG_RUNTIME_DIR/soundpipe.sock` (`0600`).
- **`soundpipe` (Tauri v2 GUI)** never touches UDP sockets or PipeWire audio buffers directly. On startup, if `$XDG_RUNTIME_DIR/soundpipe.sock` is absent (for example on first AppImage launch before enabling systemd), the GUI automatically spawns the bundled `soundpiped` binary (or starts `soundpiped.service` when installed via `.deb`) and waits up to 3 seconds for socket readiness.
- Telemetry push (15 Hz) streams only while a GUI window is visible; when closed to tray, telemetry serialization pauses so daemon overhead drops to near zero.
- **`soundpipe-ctl`** uses the exact same Unix socket protocol so headless servers can pair, inspect status, and adjust settings from SSH.

---

## 5. Wire Protocol and Security (`soundpipe-proto`)

### Ports and Discovery
- **Control channel**: TCP port `47100` (configurable), length-prefixed JSON control frames (strictly bounded max frame size 16 KiB). Remains connected as a lightweight keepalive (`Ping/Pong` every 5 s, timeout 15 s). If TCP drops, Receiver cleanly tears down the sender's mixer slot after timeout (no stuck ghost senders), and Client auto-reconnects with capped exponential backoff (`1s -> 2s -> 4s -> max 10s`).
- **Audio media channel**: UDP port `47101` (configurable), compact binary packets.
- **LAN discovery**: mDNS service `_soundpipe._tcp.local.` advertising `name`, `host`, `control_port`, `media_port`, `version`, and `capabilities` (`pcm`, `opus`, `multi_sender`). No secrets ever appear in mDNS TXT records.

### Pairing and Session Authentication
1. **One-time 6-digit PIN pairing (SPAKE2)**:
   - Operator enables Pairing Mode on Receiver (`soundpiped` generates a cryptographically random 6-digit numeric PIN valid for 120 seconds, single-use, rate-limited to 5 failed attempts per source IP with 60-second cooldown).
   - Client connects to TCP `47100` and executes a **SPAKE2** (Ed25519/Ristretto255) key agreement authenticated by the 6-digit PIN. The PIN is never transmitted in plaintext, and even an active MITM cannot perform offline dictionary attacks against the 6-digit PIN.
   - Using the derived SPAKE2 shared key, Receiver encrypts and delivers a freshly minted `peer_id` (UUID) and 256-bit `peer_psk`, persisting the peer record to `~/.config/soundpipe/peers.json` (`0600`, atomic write-rename).
2. **Normal session connect (Zero-Friction auto-reconnect)**:
   - Client connects to TCP `47100`, sends `AuthHello(peer_id, client_nonce)`.
   - Receiver responds with `AuthChallenge(server_nonce)`.
   - Both sides verify `HMAC-SHA256(peer_psk, transcript)` and derive a fresh 256-bit `session_key` + monotonic `session_epoch: u32` via `HKDF-SHA256(peer_psk, client_nonce || server_nonce)`.
   - Client sends `StreamOpen { direction: Playback, mode: LanPcm | WanOpus, sample_rate: 48000, channels: 2, frame_ms, target_jitter_ms, bitrate_kbps }`.
   - Receiver allocates a mixer slot (`sender_id: u32`) and replies `StreamReady { sender_id, udp_port }`.
   - Revoking a peer deletes its `peer_psk` and immediately tears down its active TCP control session, UDP media state, and mixer slot.

### UDP Media Packet Format (OS-Neutral, Big-Endian)
Fixed 24-byte cleartext header (authenticated as AEAD AAD) + encrypted payload + 16-byte Poly1305 tag:

- `magic`: `[u8; 2]` = `b"SP"` (bytes 0..2)
- `version`: `u8` = `1` (byte 2)
- `flags`: `u8` (byte 3)
  - bit 0: `direction` (`0` = Playback Client->Server, `1` = Capture Server->Client reserved for v1.1)
  - bit 1: `codec` (`0` = PCM S16LE interleaved, `1` = Opus)
  - bit 2: `fec_enabled` (`1` = Opus in-band FEC active)
  - bit 3: `silence_dtx` (`1` = digital silence keepalive frame, zero audio payload)
- `sender_id`: `u32` (bytes 4..8)
- `session_epoch`: `u32` (bytes 8..12)
- `seq`: `u32` (bytes 12..16) - strictly monotonic per session; session key rotates before counter exhaustion
- `timestamp_samples`: `u64` (bytes 16..24) - 48 kHz sample counter

**Session Lookup and Roaming**: Receiver looks up active sessions by authenticated `(sender_id, session_epoch)` rather than raw source IP/port, allowing seamless NAT/Tailscale port roaming.

**AEAD Nonce (12 bytes)**: `session_epoch (4B) || ((direction << 31) | (sender_id & 0x7FFF_FFFF)) (4B) || seq (4B)`.
Nonces are strictly unique per `(session_key, direction, sender_id, seq)`. Receiver maintains a 64-packet sliding replay window per sender and drops duplicates or stale packets.

**MTU Safety (Zero IP Fragmentation)**:
- `LAN_PCM`: 48 kHz stereo S16LE, **5 ms frame** = 240 sample-frames = **960 bytes** payload + 40 B SoundPipe header/tag + 28 B IP/UDP = **1028 bytes** (safely fits inside both 1500 B Ethernet MTU and 1280 B Tailscale WireGuard MTU).
- `WAN_OPUS`: 48 kHz stereo Opus, **10 ms or 20 ms frame** at 128-192 kbps = **160-480 bytes** payload + 68 B overhead = **<550 bytes**, with `OPUS_SET_INBAND_FEC(1)` and `OPUS_SET_PACKET_LOSS_PERC(5)`.

---

## 6. Audio Pipeline, Mixer, DSP, and Gain-Guard (`soundpipe-dsp` + `soundpiped`)

### PipeWire Native Nodes
- **Sender node**: Native `pw_stream` created with `PW_DIRECTION_INPUT` and `media.class = "Audio/Sink"` (`node.name = "soundpipe_out"`, `node.description = "SoundPipe (<Server Name>)"`, 48 kHz stereo F32). Using a native `Audio/Sink` stream (identical to `module-roc-sink`, NOT `support.null-audio-sink`) guarantees PipeWire's `libspa-audioconvert` applies `channelVolumes` and `mute` before the process callback, so the user's standard OS volume slider (KDE/GNOME/LXQt) controls sent volume cleanly without dead-knob bugs. Optional setting `auto_set_default_sink = true` (default ON): switches default sink on connect and restores the previous default sink on disconnect or clean shutdown.
- **Receiver node**: Native `pw_stream` (`PW_DIRECTION_OUTPUT`, `media.class = "Stream/Output/Audio"`, `node.name = "soundpipe_rx"`, `state.restore-props = false`, `state.default-volume = 1.0`) targeting the user-selected output sink.
- **Self-loop prevention**: Daemon and UI strictly reject routing `soundpipe_rx` into `soundpipe_out` on the same machine.

### Jitter Buffer and Clock Drift Compensation
- Explicit user-configured buffer target (default `15 ms` for `LAN_PCM`, `40 ms` for `WAN_OPUS`).
- Per-sender ring buffer absorbs network jitter; on missing `seq`, `WAN_OPUS` invokes Opus in-band FEC from the next packet or Opus PLC, while `LAN_PCM` applies a short 2.5 ms fade-to-zero concealment to prevent hard clicks.
- Clock drift between independent PC crystals (typically 10-50 ppm) is tracked via smoothed buffer fill error and compensated with a tiny fractional-sample resampler (`+-200 ppm` max rate nudge, only active outside a deadband). Current `drift_ppm`, `jitter_ms`, and `packet_loss_pct` are exposed directly in telemetry.

### Multi-Sender Mixer and Brickwall Safety Limiter
```
Sender 1 (F32 stereo) * trim_1 --\
Sender 2 (F32 stereo) * trim_2 ---+--> Sum (F32) --> Brickwall Limiter (-0.5 dBFS) --> PipeWire Output
Sender N (F32 stereo) * trim_N --/
```
- Each sender exposes live RMS/Peak dBFS meter, cubic trim slider (`0%..100%`, default `100%`), and Mute toggle.
- **Brickwall Safety Limiter** (`soundpipe-dsp`):
  - Threshold: `-0.5 dBFS` (`linear = 0.94406`).
  - Lookahead: `5 ms` (240 samples at 48 kHz), attack `5 ms` (matched to lookahead for zero overshoot), smooth release `50 ms`, stereo-linked (max of `|L|` and `|R|`), `gainBoost = false`, `alr = false`.
  - Guarantee: strictly `0.00 dB` gain change for all peaks `<= -0.5 dBFS`, and strictly `0` clipped samples (`<= -0.50 dBFS` output peak) even when multiple senders output full-scale `0 dBFS` audio simultaneously.

### Gain-Guard Subsystem
1. **Client Gain-Guard**:
   - Inspects active PipeWire graph via `pw_registry` / `pw-dump` metadata.
   - Detects if a client-side output DSP hijacker (specifically EasyEffects with `easyeffects_sink` intercepting streams routed to `soundpipe_out`) is active.
   - Surfaces a clear diagnostic banner in Sender UI with a **1-click "Bypass Client EasyEffects Output"** action: backs up `~/.config/easyeffects/db/easyeffectsrc` to `~/.local/state/soundpipe/backups/`, sets `[EffectsPipelines] processAllOutputs=false`, and restarts `easyeffects.service` while preserving microphone input (`easyeffects_source`).
   - Warns if `soundpipe_out` is muted or `<10%`.
2. **Receiver Gain-Guard**:
   - Inspects the chosen output sink and follows PipeWire links if it is a virtual sink with `monitor.channel-volumes=false` (such as `easyeffects_sink`) down to the underlying physical/Bluetooth sink.
   - When `lock_output_unity = true` (default ON): ensures the physical output sink and BlueZ AVRCP `MediaTransport1.Volume` (via `zbus`) stay at `1.00` (`127/127`), re-checking on PipeWire sink/Bluetooth reconnect events (event-driven, 0% idle polling).
   - Displays active Bluetooth codec (`SBC`, `SBC-XQ`, `AAC`, `LDAC`) if output is BlueZ, with a 1-click button to switch to `SBC-XQ` when supported by the device.

---

## 7. Persistence, IPC, and Packaging

### Configuration Files (`~/.config/soundpipe/`)
- `config.toml`: active role (`sender` | `receiver`), ports, selected output sink, `lock_output_unity`, `auto_set_default_sink`, default transport mode (`lan_pcm` | `wan_opus`), buffer ms, UI theme (`dark` | `light`), UI language (`en` | `id`).
- `peers.json` (`0600`): paired hosts/clients (`peer_id`, `name`, `last_addr`, `control_port`, `peer_psk`, `preferred_mode`, `trim_volume`, `auto_connect`).
- All config writes use temp-file + `fsync` + atomic `rename`.

### Local IPC (`$XDG_RUNTIME_DIR/soundpipe.sock`)
- Newline-delimited JSON commands (`GetState`, `SetMode`, `StartReceiver`, `StopReceiver`, `StartPairing`, `PairWithServer`, `Connect`, `Disconnect`, `SetSenderTrim`, `SetSenderMute`, `RevokePeer`, `RunGainGuardFix`, `SubscribeTelemetry`).
- Telemetry push stream (`TelemetryTick` at 15 Hz): per-sender dBFS RMS/Peak, mixer output RMS/Peak, limiter gain reduction dB, latency ms, jitter ms, packet loss %, active codec, Gain-Guard warnings.

### Desktop GUI (`apps/desktop`)
- Tauri v2 + static HTML + Tailwind v4 Standalone (`tailwindcss -i input.css -o app.css --minify`) + Alpine.js (vendored locally, zero external CDN or Node.js runtime).
- Visual rules: 100% borderless solid matte OLED dark (`#000000` canvas, `#15171E` cards, `#1F222C` inputs/controls, `#F5F5F7` / `#A1A1A6` text) + light solid matte toggle (`#FFFFFF` / `#EAEEF3`), concentric border radii, zero blur/glow/shadows/decorative pills, `>=44x44px` interactive targets, inline Undo bar instead of modal `confirm()`, `font-mono` strictly for numeric meters/IP/PIN/port.
- System tray: quick toggle Connect/Server, live status tooltip, Open Window, Quit GUI (keep daemon running) / Stop Daemon & Quit.
- i18n: English (`en`) default + Indonesian (`id`) switchable live without restart.

### Distribution and Packaging
- `cargo tauri build` targeting Linux `.deb` and `.AppImage` (bundling `soundpipe`, `soundpiped`, `soundpipe-ctl`, `soundpiped.service`, desktop entry, icons).
- Standalone headless release archive (`soundpipe-headless-linux-x86_64.tar.gz`) containing `soundpiped` + `soundpipe-ctl` + `soundpiped.service` for monitorless servers.
- License: MIT (© Hizam Nahari / Megapass Intra Solusindo) with third-party crate attributions; OPSEC-sanitized prior to any public commit.

---

## 8. Verification Strategy

1. **Automated Unit & DSP Tests (`cargo test`)**:
   - `soundpipe-proto`: binary header round-trip, nonce uniqueness, `ChaCha20-Poly1305` tamper rejection, 64-packet replay window drop, SPAKE2 pairing PIN verification and rate-limit lockout.
   - `soundpipe-dsp`: jitter buffer packet reorder/loss concealment, clock-drift resampler stability, multi-sender mixer linearity, and brickwall limiter proof (`0.00 dB` delta on `-12 dBFS` input, strictly `<= -0.50 dBFS` peak and `0` clipped samples on `+6 dBFS` multi-sender sum).
2. **Two-Node End-to-End Integration Test (Sender Host <-> Receiver Host with Bluetooth A2DP sink)**:
   - Measure 1 kHz `-12 dBFS`, 60 Hz `-2 dBFS`, and hot `-10 dBFS RMS` pink noise across both `LAN_PCM` (wired LAN) and `WAN_OPUS` (Tailscale), verifying `0` clipping, parity, latency, and clean reconnect after daemon restart.
3. **GUI & Footprint Verification**:
   - Verify `soundpiped` idle RAM `<15 MB` and `0%` idle CPU when disconnected; verify Tauri GUI renders cleanly in both dark/light themes and `EN/ID` languages.

---

## 9. Decisions Left to the Builder

- Exact Rust crate version selection compatible with system `rustc` and distro PipeWire/Opus libraries.
- Exact visual icon geometry (following solid matte flat icon rules).
- Specific Opus bitrate presets inside the 128-192 kbps `WAN_OPUS` range.
