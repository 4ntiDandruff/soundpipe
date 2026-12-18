# SoundPipe v1 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build SoundPipe v1 - a zero-bloat Linux desktop audio tunneling suite (headless Rust PipeWire daemon `soundpiped`, CLI `soundpipe-ctl`, and Tauri v2 GUI `soundpipe`) supporting multi-sender LAN lossless PCM and Tailscale/WAN Opus+FEC streaming with SPAKE2 pairing, ChaCha20-Poly1305 encryption, Gain-Guard, and transparent brickwall limiting.

**Architecture:** A single Cargo workspace separates wire protocol and cryptography (`soundpipe-proto`), real-time DSP (`soundpipe-dsp`), the PipeWire/network/BlueZ daemon (`soundpipe-daemon`), headless CLI (`soundpipe-ctl`), and the Tauri v2 GUI (`apps/desktop`). Audio never traverses the GUI process; `soundpiped` runs independently via `systemd --user` (or auto-spawned on AppImage launch) and talks to UI/CLI clients over `$XDG_RUNTIME_DIR/soundpipe.sock`.

**Tech Stack:** Rust (`rustc 1.100+`, Tokio, `pipewire`, `audiopus`/`opus`, `spake2`, `chacha20poly1305`, `hkdf`, `hmac`, `sha2`, `mdns-sd`, `zbus`), Tauri v2 (`tauri-cli 2.11+`), HTML5 + Tailwind v4 Standalone CLI (`--minify`) + vendored Alpine.js.

**Spec:** `docs/superpowers/specs/2026-12-18-soundpipe-design.md`

## Global Constraints

- Linux-to-Linux PipeWire native first; OS-neutral big-endian wire protocol with `direction` bit reserved for v1.1 capture/mic-back.
- Zero Electron, zero Node.js runtime, zero `libroc` dependency, zero hidden adaptive codec/latency switching.
- Fixed 48000 Hz stereo audio; `LAN_PCM` uses 5 ms S16LE frames (960 B payload, total <= 1028 B for 1280 B Tailscale MTU safety); `WAN_OPUS` uses 10/20 ms Opus with `OPUS_SET_INBAND_FEC(1)` and PLC.
- Always-on `ChaCha20-Poly1305` AEAD per UDP packet with 24-byte header AAD, 12-byte deterministic nonce, 64-packet sliding replay window, and SPAKE2 6-digit PIN pairing (120 s TTL, 5-attempt/60 s IP lockout).
- Brickwall safety limiter at receiver mixer output: `threshold = -0.5 dBFS`, `lookahead = 5 ms`, `attack = 5 ms`, `release = 50 ms`, stereo-linked, `alr = false`, `gainBoost = false` (`0.00 dB` change below `-0.5 dBFS`, `0` clips on multi-sender sum).
- Sender uses native `pw_stream` (`PW_DIRECTION_INPUT`, `media.class = "Audio/Sink"`), never `support.null-audio-sink`.
- UI is 100% borderless solid matte OLED dark (`#000000`/`#15171E`/`#1F222C`) + light solid matte toggle (`#FFFFFF`/`#EAEEF3`), concentric radii, `>=44x44px` hit targets, `font-mono` strictly for numeric/IP/PIN/port, inline Undo (no `confirm()`), English default + Indonesian (`en`/`id`) toggle.
- Atomic config persistence (`0600` on `peers.json` and Unix socket); never mutate user PipeWire/EasyEffects files without explicit user action and automatic backup; public repo must pass OPSEC sanitizer with zero leaks.

## Review Focus

- Tailscale 1280 B MTU fragmentation or oversized (>16 KiB) control frames from untrusted peers -> pinned in Task 1 (`test_lan_pcm_packet_fits_tailscale_mtu`, `test_oversized_control_frame_rejected`).
- Two or more simultaneous senders playing full-scale `0 dBFS` audio summing to `+6 dBFS` -> pinned in Task 2 (`test_two_fullscale_senders_sum_zero_clipping`).
- Sender sleep or Wi-Fi drop leaving ghost sender slots on receiver or stranding client default sink -> pinned in Task 3 (`test_tcp_timeout_cleans_ghost_sender_slot`) and Task 4 (`test_sender_disconnect_restores_previous_default_sink`).
- Client EasyEffects bypass accidentally erasing microphone `[StreamInputs]` settings or failing to back up original file -> pinned in Task 4 (`test_easyeffects_bypass_preserves_inputs_and_backs_up`).
- Self-loop routing (`soundpipe_rx` -> `soundpipe_out`) or cold AppImage launch without `systemd` service enabled -> pinned in Task 4 (`test_receiver_rejects_self_loop_sink`) and Task 6 (`test_bootstrap_spawns_daemon_when_socket_missing`).

---

## File Map

- `Cargo.toml` - Cargo workspace manifest + shared dependency versions
- `crates/soundpipe-proto/src/{lib.rs, packet.rs, crypto.rs, pairing.rs, control.rs, ipc.rs, config.rs}` - Wire packet format, AEAD + replay window, SPAKE2 PIN pairing + rate limiter, TCP control framing, Unix-socket IPC schemas, atomic config/peers persistence
- `crates/soundpipe-dsp/src/{lib.rs, meter.rs, limiter.rs, jitter.rs, mixer.rs, codec.rs}` - RMS/Peak dBFS meter, transparent lookahead brickwall limiter, per-sender jitter buffer + drift resampler, multi-sender F32 mixer, PCM S16LE & Opus+FEC codecs
- `crates/soundpipe-daemon/src/{main.rs, state.rs, net_control.rs, net_media.rs, discovery.rs, pw_sender.rs, pw_receiver.rs, gain_guard.rs, bluez_guard.rs, ipc_server.rs}` - Headless `soundpiped` service
- `crates/soundpipe-ctl/src/main.rs` - Headless CLI talking to `$XDG_RUNTIME_DIR/soundpipe.sock`
- `apps/desktop/src-tauri/{Cargo.toml, tauri.conf.json, capabilities/default.json, src/main.rs, src/lib.rs, src/ipc_client.rs, src/tray.rs}` - Tauri v2 desktop wrapper, daemon auto-bootstrap, system tray
- `apps/desktop/ui/{index.html, css/input.css, css/app.css, js/i18n.js, js/app.js, vendor/alpine.min.js}` - Matte OLED/Light dual-mode frontend (`en`/`id`)
- `packaging/{systemd/soundpiped.service, icons/*, scripts/build-headless.sh}` - Packaging assets, `LICENSE`, `README.md`

---

### Task 1: Workspace Scaffold, Wire Protocol, SPAKE2 Pairing & Config Persistence (`soundpipe-proto`)

**Files:**
- Create: `Cargo.toml`, `.gitignore`, `crates/soundpipe-proto/Cargo.toml`
- Create: `crates/soundpipe-proto/src/{lib.rs, packet.rs, crypto.rs, pairing.rs, control.rs, ipc.rs, config.rs}`
- Test: `crates/soundpipe-proto/tests/proto_tests.rs`

**Interfaces:**
- Consumes: none (root library crate)
- Produces:
  - `packet`: `MediaHeader { version: u8, flags: MediaFlags, sender_id: u32, session_epoch: u32, seq: u32, timestamp_samples: u64 }`, `HEADER_LEN = 24`, `TAG_LEN = 16`, `LAN_PCM_FRAME_SAMPLES = 240`, `LAN_PCM_PAYLOAD_BYTES = 960`, `encode_header(&MediaHeader) -> [u8; 24]`, `decode_header(&[u8]) -> Result<MediaHeader, ProtoError>`
  - `crypto`: `SessionCipher::new(key: [u8; 32])`, `seal_media(&self, hdr: &MediaHeader, plaintext: &[u8], out: &mut Vec<u8>) -> Result<(), ProtoError>`, `open_media(&self, pkt: &[u8], out: &mut Vec<u8>) -> Result<MediaHeader, ProtoError>`, `ReplayWindow::check_and_accept(&mut self, seq: u32) -> bool`, `derive_session_key(psk: &[u8; 32], client_nonce: &[u8; 32], server_nonce: &[u8; 32]) -> [u8; 32]`
  - `pairing`: `PinRateLimiter::check_and_record(&mut self, ip: IpAddr, now: Instant, success: bool) -> Result<(), Duration>`, `Spake2Session::start_server(pin: &str) -> (Self, Vec<u8>)`, `Spake2Session::start_client(pin: &str) -> (Self, Vec<u8>)`, `Spake2Session::finish(self, peer_msg: &[u8]) -> Result<[u8; 32], ProtoError>`
  - `control`: `MAX_CONTROL_FRAME = 16_384`, `ControlMsg` enum (`PairStart`, `PairProof`, `PairResult`, `AuthHello`, `AuthChallenge`, `AuthVerify`, `StreamOpen`, `StreamReady`, `Ping`, `Pong`, `Error`), `write_frame<W: AsyncWrite>`, `read_frame<R: AsyncRead>`
  - `ipc`: `IpcRequest`, `IpcResponse`, `TelemetryTick`, `SenderTelemetry`, `GainGuardAlert`, `TransportMode` (`LanPcm`, `WanOpus`), `StreamDirection` (`Playback`, `Capture`)
  - `config`: `AppConfig`, `PeerRecord`, `load_config(path)`, `save_config_atomic(path, &AppConfig)`, `load_peers(path)`, `save_peers_atomic(path, &[PeerRecord])` (enforces `0600` mode on Unix)

- [ ] **Step 1: Initialize Cargo workspace and write failing protocol & security tests**

Create root `Cargo.toml` (workspace members `crates/soundpipe-proto` first, expanding as crates are added), `.gitignore`, `crates/soundpipe-proto/Cargo.toml`, stub `src/` modules, and `crates/soundpipe-proto/tests/proto_tests.rs` asserting:
- `test_lan_pcm_packet_fits_tailscale_mtu`: sealing 960 B `LAN_PCM` frame yields `<= 1000 B` UDP payload (`+ 28 B IP/UDP = 1028 B <= 1280 B` Tailscale MTU).
- `test_aead_roundtrip_and_tamper_rejection`: flipping 1 bit in header (AAD) or ciphertext returns `Err(ProtoError::AuthFailed)`.
- `test_replay_window_64_packet_boundary`: accepts out-of-order within 64, rejects duplicate `seq`, rejects `seq` older than `max - 64`.
- `test_spake2_pairing_valid_and_wrong_pin`: matching 6-digit PIN yields identical 32-byte key; 1-digit mismatch fails confirmation tag.
- `test_pin_rate_limiter_locks_after_5_failures`: 5 failures from same IP return `Err(cooldown <= 60s)` on 6th attempt.
- `test_oversized_control_frame_rejected`: 4-byte length prefix `16385` returns `Err(ProtoError::FrameTooLarge)` without allocating.
- `test_peers_atomic_save_sets_0600`: saved `peers.json` has `mode & 0o777 == 0o600` and round-trips `PeerRecord`.

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test -p soundpipe-proto`
Expected: FAIL (unimplemented stubs).

- [ ] **Step 3: Implement `packet.rs`, `crypto.rs`, `pairing.rs`, `control.rs`, `ipc.rs`, and `config.rs`**

Implement exact big-endian 24-byte header, 12-byte nonce `epoch(4) || ((dir<<31)|(sender_id & 0x7fff_ffff))(4) || seq(4)`, `ChaCha20Poly1305`, 64-bit bitmask `ReplayWindow`, `spake2::Ed25519Group` handshake + key confirmation MAC, bounded length-prefixed JSON `control.rs`, `ipc.rs` schemas, and temp-file + `fsync` + `chmod 0600` + atomic `rename` in `config.rs`.

- [ ] **Step 4: Run tests and clippy**

Run: `cargo test -p soundpipe-proto && cargo clippy -p soundpipe-proto --all-targets -- -D warnings`
Expected: PASS (all 7+ tests green, 0 warnings).

- [ ] **Step 5: Commit**

```bash
git add Cargo.toml .gitignore crates/soundpipe-proto
git commit -m "[proto] add wire protocol, ChaCha20 AEAD, SPAKE2 pairing, and atomic config"
```

---

### Task 2: Real-Time DSP Engine, Multi-Sender Mixer, Brickwall Limiter & Codecs (`soundpipe-dsp`)

**Files:**
- Modify: `Cargo.toml` (add `crates/soundpipe-dsp` to workspace)
- Create: `crates/soundpipe-dsp/Cargo.toml`
- Create: `crates/soundpipe-dsp/src/{lib.rs, meter.rs, limiter.rs, jitter.rs, mixer.rs, codec.rs}`
- Test: `crates/soundpipe-dsp/tests/dsp_tests.rs`

**Interfaces:**
- Consumes: `soundpipe_proto::ipc::TransportMode`, `soundpipe_proto::packet::LAN_PCM_FRAME_SAMPLES`
- Produces:
  - `meter`: `LevelMeter::process_interleaved(&mut self, samples: &[f32]) -> LevelSnapshot { rms_l_db, rms_r_db, peak_l_db, peak_r_db, clipped_samples: u64 }`
  - `limiter`: `BrickwallLimiter::new(sample_rate: u32, threshold_db: f32, lookahead_ms: f32, release_ms: f32)`, `process_interleaved(&mut self, buf: &mut [f32]) -> f32` (returns max gain reduction in dB; default `-0.5 dBFS`, `5.0 ms` lookahead/attack, `50.0 ms` release, stereo-linked, `alr=false`, `gainBoost=false`)
  - `jitter`: `JitterBuffer::new(sample_rate: u32, target_ms: u32, max_ms: u32)`, `push(&mut self, seq: u32, pcm_f32: &[f32])`, `pop_resampled(&mut self, out: &mut [f32]) -> JitterStats { fill_ms, drift_ppm, underruns, lost_packets }`
  - `mixer`: `MultiSenderMixer::new(sample_rate: u32)`, `upsert_sender(sender_id: u32, target_ms: u32)`, `remove_sender(sender_id: u32)`, `set_trim(sender_id: u32, cubic_vol: f32)`, `set_mute(sender_id: u32, muted: bool)`, `push_audio(sender_id: u32, seq: u32, pcm: &[f32])`, `mix_block(&mut self, out: &mut [f32]) -> MixTelemetry`
  - `codec`: `AudioEncoder::new(mode: TransportMode, bitrate_kbps: u32)`, `encode(&mut self, pcm_f32: &[f32], out: &mut Vec<u8>) -> Result<(), DspError>`, `AudioDecoder::new(mode: TransportMode)`, `decode(&mut self, payload: &[u8], out_f32: &mut Vec<f32>) -> Result<(), DspError>`, `decode_plc(&mut self, frame_samples: usize, out_f32: &mut Vec<f32>) -> Result<(), DspError>`

- [ ] **Step 1: Ensure `libopus-dev` is installed on build host and write failing DSP tests**

Install `libopus-dev` (and `libpipewire-0.3-dev libspa-0.2-dev libclang-dev` once for the workspace) on the build host, add `crates/soundpipe-dsp` to workspace, and write `crates/soundpipe-dsp/tests/dsp_tests.rs` asserting:
- `test_limiter_unity_below_threshold`: 1 kHz `-12.00 dBFS` sine through `BrickwallLimiter(-0.5, 5.0, 50.0)` produces RMS delta `< 0.01 dB` and peak `<= -11.99 dBFS` (`0.00 dB` gain reduction).
- `test_two_fullscale_senders_sum_zero_clipping`: two senders in `MultiSenderMixer` each pushing `0.00 dBFS` 1 kHz / 60 Hz sine (sum = `+6.02 dBFS`) produce `0` samples with `|x| > 0.945` (`<= -0.50 dBFS` peak) and zero NaN/Inf.
- `test_cubic_trim_50_percent_is_minus_18db`: `set_trim(id, 0.50)` attenuates RMS by `-18.06 ± 0.10 dB`.
- `test_jitter_buffer_reorders_and_conceals_loss`: pushing `seq` `0, 2, 1, 4` (missing `3`) reorders `1, 2` cleanly and conceals `3` with smooth fade (no discontinuity spike > 0.25).
- `test_drift_resampler_tracks_50ppm_without_overflow`: feeding 500 blocks at +50 ppm rate keeps `fill_ms` bounded within `target_ms ± 5 ms` and reports non-zero `drift_ppm`.
- `test_pcm_and_opus_codec_roundtrip_and_plc`: `LanPcm` 240-frame round-trip has RMS error `< 0.01 dB`; `WanOpus` 480-frame (10 ms) encode/decode + PLC produces finite audio within `±0.5 dB` on 1 kHz tone.

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test -p soundpipe-dsp`
Expected: FAIL (unimplemented stubs).

- [ ] **Step 3: Implement `meter.rs`, `limiter.rs`, `jitter.rs`, `mixer.rs`, and `codec.rs`**

Implement sliding-window peak-hold lookahead envelope for `BrickwallLimiter` (delay line of 240 stereo frames + rolling max over lookahead window + linear attack ramp matching lookahead + exponential 50 ms release -> exact zero-overshoot brickwall), `JitterBuffer` with fractional linear resampler (`rate = 1.0 + clamp(kp * err, -200e-6, 200e-6)` outside `±1.5 ms` deadband), `MultiSenderMixer` applying `trim.powi(3)` per sender before summing into `BrickwallLimiter`, and S16LE + Opus (`OPUS_SET_INBAND_FEC(1)`, `OPUS_SET_PACKET_LOSS_PERC(5)`) codecs.

- [ ] **Step 4: Run tests and clippy**

Run: `cargo test -p soundpipe-dsp && cargo clippy -p soundpipe-dsp --all-targets -- -D warnings`
Expected: PASS (all 6+ tests green, 0 warnings).

- [ ] **Step 5: Commit**

```bash
git add Cargo.toml crates/soundpipe-dsp
git commit -m "[dsp] add jitter buffer, drift resampler, multi-sender mixer, brickwall limiter, and Opus/PCM codecs"
```

---

### Task 3: Network Control, Pairing, Multi-Sender UDP Media & mDNS Discovery (`soundpipe-daemon` net layer)

**Files:**
- Modify: `Cargo.toml` (add `crates/soundpipe-daemon`)
- Create: `crates/soundpipe-daemon/Cargo.toml`
- Create: `crates/soundpipe-daemon/src/{lib.rs, state.rs, net_control.rs, net_media.rs, discovery.rs}`
- Test: `crates/soundpipe-daemon/tests/net_integration.rs`

**Interfaces:**
- Consumes: `soundpipe_proto::*`, `soundpipe_dsp::{MultiSenderMixer, AudioEncoder, AudioDecoder}`
- Produces:
  - `state`: `DaemonState` (shared `Arc<RwLock<...>>` holding `AppConfig`, `Vec<PeerRecord>`, active pairing PIN state, connected senders, telemetry snapshot)
  - `net_control`: `ReceiverControlServer::bind(addr, state, mixer)`, `SenderControlClient::pair(addr, pin, device_name) -> Result<PeerRecord>`, `SenderControlClient::connect(peer, mode, jitter_ms, cancel) -> Result<ActiveSession>`
  - `net_media`: `UdpMediaReceiver::bind(addr, sessions, mixer)` (matches packets by `(sender_id, session_epoch)`, enforces `ReplayWindow`, feeds `MultiSenderMixer`), `UdpMediaSender::new(target_addr, session, mode)`
  - `discovery`: `MdnsService::advertise(name, control_port, media_port)`, `MdnsService::browse() -> watch::Receiver<Vec<DiscoveredServer>>`

- [ ] **Step 1: Write failing loopback integration tests**

Create `crates/soundpipe-daemon/tests/net_integration.rs` testing on ephemeral localhost ports (`127.0.0.1:0`):
- `test_spake2_pair_then_multi_sender_udp_audio`: receiver starts pairing -> client 1 & client 2 pair via 6-digit PIN -> bad PIN rejected & 5th failure locks IP -> both clients connect & stream 1 kHz + 440 Hz encrypted `LAN_PCM` UDP -> receiver mixer outputs combined signal with `0` clips and expected RMS.
- `test_udp_roaming_survives_source_port_change`: client rebinds to a new local UDP port mid-session -> receiver still decrypts and mixes frames seamlessly via `(sender_id, session_epoch)`.
- `test_tcp_timeout_cleans_ghost_sender_slot`: drop client TCP stream abruptly -> receiver removes sender slot after configured keepalive timeout (use short 300 ms test timeout parameter).
- `test_revoke_peer_drops_active_session_immediately`: revoking client 2 removes its `PeerRecord` and rejects subsequent UDP frames from client 2.

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test -p soundpipe-daemon --test net_integration`
Expected: FAIL.

- [ ] **Step 3: Implement `state.rs`, `net_control.rs`, `net_media.rs`, and `discovery.rs`**

Implement Tokio TCP control listener + keepalive (`5s` Ping / `15s` timeout, parameterized for fast tests), SPAKE2 pairing with `PinRateLimiter`, UDP session table keyed by `(sender_id, session_epoch)` with per-sender `AudioDecoder` + `ReplayWindow`, UDP sender with 5 ms `LAN_PCM` / 10 ms `WAN_OPUS` pacing, and `mdns-sd` `_soundpipe._tcp.local.` advertiser/browser (zero secrets in TXT).

- [ ] **Step 4: Run tests and clippy**

Run: `cargo test -p soundpipe-daemon --test net_integration && cargo clippy -p soundpipe-daemon --all-targets -- -D warnings`
Expected: PASS (all 4 integration tests green).

- [ ] **Step 5: Commit**

```bash
git add Cargo.toml crates/soundpipe-daemon
git commit -m "[daemon] add TCP control, SPAKE2 pairing, encrypted multi-sender UDP media, and mDNS discovery"
```

---

### Task 4: Native PipeWire Audio Nodes & Gain-Guard Subsystem (`soundpipe-daemon` audio layer)

**Files:**
- Create: `crates/soundpipe-daemon/src/{pw_sender.rs, pw_receiver.rs, gain_guard.rs, bluez_guard.rs}`
- Modify: `crates/soundpipe-daemon/src/lib.rs`, `crates/soundpipe-daemon/Cargo.toml` (add `pipewire`, `zbus`)
- Test: `crates/soundpipe-daemon/tests/gain_guard_tests.rs`

**Interfaces:**
- Consumes: `soundpipe_dsp::MultiSenderMixer`, `soundpipe_proto::ipc::GainGuardAlert`
- Produces:
  - `pw_sender`: `PwSenderHandle::start(server_name: &str, auto_default: bool, frame_tx: mpsc::Sender<Vec<f32>>) -> Result<Self>`, `stop(self)` (restores prior default sink if `auto_default` changed it)
  - `pw_receiver`: `PwReceiverHandle::start(target_sink: Option<String>, mixer: Arc<Mutex<MultiSenderMixer>>) -> Result<Self>`, `validate_target_sink(sink_name: &str) -> Result<(), AudioError>` (rejects `"soundpipe_out"`)
  - `gain_guard`: `inspect_client_graph(pw_dump_json: &str) -> Vec<GainGuardAlert>`, `inspect_receiver_graph(pw_dump_json: &str, target_sink: &str) -> ReceiverAudioInfo`, `bypass_client_easyeffects(config_path: &Path, backup_dir: &Path) -> Result<PathBuf, AudioError>`
  - `bluez_guard`: `get_avrcp_volume(mac: &str) -> Result<u16>`, `set_sink_unity_and_avrcp(sink_node_name: &str) -> Result<()>`, `switch_bt_profile_sbc_xq(device_name: &str) -> Result<bool>`

- [ ] **Step 1: Write failing Gain-Guard & self-loop tests**

Create `crates/soundpipe-daemon/tests/gain_guard_tests.rs` asserting:
- `test_receiver_rejects_self_loop_sink`: `validate_target_sink("soundpipe_out")` returns `Err(AudioError::SelfLoopBlocked)`.
- `test_client_gain_guard_detects_easyeffects_hijack`: fixture `pw-dump` JSON with stream linked `app -> easyeffects_sink -> ee_soe_output_level -> soundpipe_out` produces `GainGuardAlert::DoubleDspDetected`.
- `test_receiver_gain_guard_follows_dead_knob_to_bluez_sink`: fixture `pw-dump` JSON with `easyeffects_sink` (`monitor.channel-volumes=false`, vol `0.43`) feeding `bluez_output` (`vol 0.28`) resolves underlying sink `bluez_output` and flags `OutputVolumeLow { volume_pct: 28 }`.
- `test_easyeffects_bypass_preserves_inputs_and_backs_up`: running `bypass_client_easyeffects` on temp `easyeffectsrc` creates timestamped backup, sets `[EffectsPipelines] processAllOutputs=false`, and leaves `[StreamInputs]` byte-for-byte intact.
- `test_sender_disconnect_restores_previous_default_sink`: mock default-sink switcher records prior sink on connect and restores exact prior sink ID on `stop()`.

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test -p soundpipe-daemon --test gain_guard_tests`
Expected: FAIL.

- [ ] **Step 3: Implement `pw_sender.rs`, `pw_receiver.rs`, `gain_guard.rs`, and `bluez_guard.rs`**

Implement dedicated PipeWire main-loop thread per stream handle:
- `pw_sender`: `pw_stream` with `Direction::Input`, `media.class = "Audio/Sink"`, `node.name = "soundpipe_out"`, `audio.rate = "48000"`, `audio.channels = "2"`, `F32LE` interleaved callback forwarding 240/480-frame chunks over bounded lock-free/try_send channel (never blocks RT thread!).
- `pw_receiver`: `pw_stream` with `Direction::Output`, `media.class = "Stream/Output/Audio"`, `node.name = "soundpipe_rx"`, `state.restore-props = "false"`, `state.default-volume = "1.0"`, pulling mixed+limited frames from `MultiSenderMixer` in RT callback (outputs silence on empty buffer).
- `gain_guard` & `bluez_guard`: PipeWire graph inspection, safe EasyEffects backup+patch, `zbus` D-Bus `org.bluez.MediaTransport1` inspection + `wpctl` unity/SBC-XQ control, plus `pw-mon` / D-Bus event listener for reconnect re-enforcement (0% idle polling).

- [ ] **Step 4: Run unit tests + live PipeWire smoke test**

Run: `cargo test -p soundpipe-daemon --test gain_guard_tests && cargo clippy -p soundpipe-daemon --all-targets -- -D warnings`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/soundpipe-daemon
git commit -m "[audio] add native PipeWire sender/receiver streams and Gain-Guard/BlueZ guards"
```

---

### Task 5: Daemon Main Binary, Unix IPC Server, systemd Unit & Headless CLI (`soundpiped` + `soundpipe-ctl`)

**Files:**
- Modify: `Cargo.toml` (add `crates/soundpipe-ctl`)
- Create: `crates/soundpipe-daemon/src/{main.rs, ipc_server.rs}`
- Create: `crates/soundpipe-ctl/{Cargo.toml, src/main.rs}`
- Create: `packaging/systemd/soundpiped.service`
- Test: `crates/soundpipe-daemon/tests/ipc_tests.rs`

**Interfaces:**
- Consumes: `soundpipe_proto::ipc::*`, `soundpipe_daemon::*`
- Produces:
  - Binary `soundpiped`: listens on `$XDG_RUNTIME_DIR/soundpipe.sock` (`0600`), manages active role (`Sender`/`Receiver`), pushes 15 Hz `TelemetryTick` only while >=1 subscriber attached, handles `SIGTERM`/`SIGINT` cleanly.
  - Binary `soundpipe-ctl`: CLI subcommands `status`, `mode <sender|receiver>`, `start-receiver`, `stop-receiver`, `pair [--pin N --addr HOST:PORT]`, `connect <peer-id> [--mode lan-pcm|wan-opus]`, `disconnect`, `trim <sender-id> <0..100>`, `mute <sender-id> <on|off>`, `peers`, `revoke <peer-id>`, `gain-guard`.

- [ ] **Step 1: Write failing Unix socket IPC & CLI tests**

Create `crates/soundpipe-daemon/tests/ipc_tests.rs` asserting:
- `test_ipc_socket_permissions_0600_and_get_state`: starting `ipc_server` on temp socket sets `0600`, `GetState` returns valid `IpcResponse::State`, and invalid JSON returns structured `IpcResponse::Error` without dropping server.
- `test_telemetry_stops_when_no_subscribers`: subscribing receives `TelemetryTick` frames; dropping subscriber stops tick emission.
- `test_cli_status_json_output`: running `soundpipe-ctl --socket <tmp> status --json` exits `0` and parses cleanly.

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test -p soundpipe-daemon --test ipc_tests`
Expected: FAIL.

- [ ] **Step 3: Implement `ipc_server.rs`, `soundpiped` `main.rs`, `soundpipe-ctl`, and `soundpiped.service`**

Wire all IPC requests (`GetState`, `SetMode`, `StartReceiver`, `StopReceiver`, `StartPairing`, `PairWithServer`, `Connect`, `Disconnect`, `SetSenderTrim`, `SetSenderMute`, `RevokePeer`, `RunGainGuardFix`, `ListSinks`, `SwitchBtSbcXq`, `SubscribeTelemetry`) cleanly into `DaemonState` + audio/net handles, and write `packaging/systemd/soundpiped.service` (`After=pipewire.service wireplumber.service`, `Restart=on-failure`, `RestartSec=3`).

- [ ] **Step 4: Run tests and clippy**

Run: `cargo test -p soundpipe-daemon -p soundpipe-ctl && cargo clippy -p soundpipe-daemon -p soundpipe-ctl --all-targets -- -D warnings`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add Cargo.toml crates/soundpipe-daemon crates/soundpipe-ctl packaging/systemd/soundpiped.service
git commit -m "[cli] add soundpiped Unix IPC server, systemd unit, and soundpipe-ctl"
```

---

### Task 6: Tauri v2 Desktop App Shell, Auto-Bootstrap & System Tray (`apps/desktop/src-tauri`)

**Files:**
- Modify: `Cargo.toml` (add `apps/desktop/src-tauri`)
- Create: `apps/desktop/src-tauri/{Cargo.toml, build.rs, tauri.conf.json, capabilities/default.json}`
- Create: `apps/desktop/src-tauri/src/{main.rs, lib.rs, ipc_client.rs, tray.rs}`
- Test: `apps/desktop/src-tauri/tests/bootstrap_tests.rs`

**Interfaces:**
- Consumes: `soundpipe_proto::ipc::*`
- Produces:
  - Tauri IPC commands: `ipc_call(req: IpcRequest) -> Result<IpcResponse, String>`, `set_telemetry_active(active: bool)`
  - Tauri events emitted to `"main"` window: `"telemetry-tick"` (`TelemetryTick`), `"daemon-status"` (`connected` | `reconnecting`)
  - Daemon bootstrap: `ensure_daemon_running(socket_path: &Path, spawn_cmd: &Path, timeout: Duration) -> Result<(), String>`

- [ ] **Step 1: Write failing daemon bootstrap & IPC client tests**

Create `apps/desktop/src-tauri/tests/bootstrap_tests.rs` asserting:
- `test_bootstrap_spawns_daemon_when_socket_missing`: when temp socket is absent, `ensure_daemon_running` spawns mock helper script that creates socket within 200 ms and returns `Ok(())`; if socket never appears within timeout, returns descriptive `Err`.
- `test_ipc_client_reconnects_after_daemon_restart`: closing mock Unix server and restarting it causes `IpcClient` to reconnect cleanly on next command.

- [ ] **Step 2: Run tests to verify failure**

Run: `cargo test -p soundpipe-desktop --test bootstrap_tests`
Expected: FAIL.

- [ ] **Step 3: Implement Tauri v2 shell, `ipc_client.rs`, `tray.rs`, and `capabilities/default.json`**

Configure `tauri.conf.json` (`identifier: "id.megapass.soundpipe"`, `frontendDist: "../ui"`, `targets: ["deb", "appimage"]`, strict CSP, window `960x680` min `760x560`), capabilities minimal permissions (`core:default`, `core:event:default`, `core:window:default`), close-to-tray intercept (`CloseRequested` hides window and pauses telemetry subscription), tray menu (`Open SoundPipe`, `Toggle Active`, `Quit UI (Keep Audio)`, `Stop Daemon & Quit`), and `ensure_daemon_running` auto-spawning sidecar/PATH `soundpiped` when socket is missing.

- [ ] **Step 4: Run tests and clippy**

Run: `cargo test -p soundpipe-desktop && cargo clippy -p soundpipe-desktop --all-targets -- -D warnings`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add Cargo.toml apps/desktop/src-tauri
git commit -m "[desktop] add Tauri v2 shell, daemon auto-bootstrap, IPC bridge, and system tray"
```

---

### Task 7: Borderless Solid Matte Desktop UI (`apps/desktop/ui` - Tailwind v4 Standalone + Alpine.js + EN/ID)

**Files:**
- Create: `apps/desktop/ui/{index.html, css/input.css, css/app.css, js/i18n.js, js/app.js, vendor/alpine.min.js}`
- Create: `packaging/icons/{soundpipe.svg, 32x32.png, 128x128.png, 256x256.png, icon.ico}`
- Create: `apps/desktop/ui/scripts/check_ui.py` (or test script run in verification)

**Interfaces:**
- Consumes: Tauri `window.__TAURI__.core.invoke("ipc_call", { req })`, `window.__TAURI__.event.listen("telemetry-tick", ...)`
- Produces: Complete single-window dual-mode desktop UI (`Sender` / `Receiver` tabs, LAN discovery + Add IP/Tailscale `<dialog>`, 6-digit PIN pairing `<dialog>`, `LAN PCM | WAN Opus` selector, live flat solid dBFS meters + jitter/latency/codec readouts, multi-sender mixer with per-sender trim & mute, Gain-Guard banner + 1-click fix, inline Undo bar on peer revoke, `EN/ID` toggle, dark/light matte theme toggle).

- [ ] **Step 1: Generate solid matte icon set & vendor Alpine.js locally**

Create crisp solid matte flat SVG icon (`packaging/icons/soundpipe.svg`) and render PNGs/ICO (`32, 128, 256, icon.ico`) using Python/Pillow/CairoSVG without Node.js; vendor minified Alpine.js v3 locally into `apps/desktop/ui/vendor/alpine.min.js`.

- [ ] **Step 2: Build `css/input.css`, `js/i18n.js`, `js/app.js`, and `index.html`**

Follow strict borderless solid matte design:
- Dark OLED default (`#000000` canvas, `#15171E` cards, `#1F222C` inputs/controls, `#F5F5F7` primary text, `#A1A1A6` secondary text, `#22C55E` signal meter / `#F59E0B` warm / `#EF4444` peak).
- Light solid matte toggle (`#FFFFFF` canvas, `#EAEEF3` cards, `#DCE2EA` controls, `#111318` primary text).
- Zero `border`/`stroke`/`outline`/`box-shadow`/`backdrop-filter`/`animate-pulse`/`bg-clip-text`/decorative pills; concentric radii (`rounded-2xl` card -> `rounded-xl` inner control); all interactive controls `min-h-11 min-w-11` (`>=44px`); `font-mono` strictly on dBFS/ms/IP/PIN/port; inline Undo bar (5 s timeout) for peer revocation.
- Compile CSS: `~/.local/bin/tailwindcss -i apps/desktop/ui/css/input.css -o apps/desktop/ui/css/app.css --minify`.

- [ ] **Step 3: Run automated UI static & i18n checks**

Run a verification command checking:
1. `tailwindcss` compiles with exit `0` and produces non-empty `css/app.css`.
2. `js/i18n.js` `en` and `id` dictionaries have 100% matching key sets (`0` missing keys).
3. Zero `backdrop-filter`, `box-shadow`, `animate-pulse`, `confirm(`, or external CDN URLs in `apps/desktop/ui/{index.html,css/input.css,js/*.js}`.
Expected: PASS (exit `0`).

- [ ] **Step 4: Commit**

```bash
git add apps/desktop/ui packaging/icons
git commit -m "[ui] add borderless solid matte Tauri UI with EN/ID i18n and Tailwind v4"
```

---

### Task 8: Packaging, Live Two-Node E2E Audio Verification & Public Repo Polish

**Files:**
- Create: `LICENSE` (MIT © Hizam Nahari / Megapass Intra Solusindo + third-party attributions), `README.md`, `packaging/scripts/build-headless.sh`
- Modify: `apps/desktop/src-tauri/tauri.conf.json` (ensure `soundpiped`, `soundpipe-ctl`, and `soundpiped.service` bundled cleanly in `.deb` & `.AppImage`)

**Interfaces:**
- Consumes: all workspace crates + compiled `apps/desktop/ui/css/app.css`
- Produces:
  - `.deb` and `.AppImage` bundles via `cargo tauri build`
  - `soundpipe-headless-linux-x86_64.tar.gz` via `packaging/scripts/build-headless.sh`

- [ ] **Step 1: Add MIT `LICENSE`, concise `README.md`, and headless packaging script**

Write concise public `README.md` (1-second hero, ASCII topology, tech stack, build/install steps, smoke test, license & third-party attributions; zero private paths/IPs/hostnames).

- [ ] **Step 2: Build full workspace + `.deb` / `.AppImage` + headless tarball**

Run:
- `cargo test --workspace`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cd apps/desktop && cargo tauri build`
- `./packaging/scripts/build-headless.sh`
Expected: all exit `0`, `.deb`, `.AppImage`, and `.tar.gz` artifacts present.

- [ ] **Step 3: Live two-node E2E audio & footprint verification (Sender <-> Receiver)**

Deploy `soundpiped` + `soundpipe-ctl` to the test receiver node (leaving existing PipeWire ROC setup stopped only during the test or using clean test sink/ports, then restoring cleanly if desired by operator):
1. Pair Sender & Receiver via 6-digit PIN (`soundpipe-ctl pair`).
2. Test `LAN_PCM` (wired LAN) and `WAN_OPUS` (Tailscale IP) with identical 1 kHz `-12 dBFS`, 60 Hz `-2 dBFS`, and hot `-10 dBFS RMS` pink noise + 2 simultaneous full-scale senders -> confirm **`0` clipped samples**, `<= -0.50 dBFS` brickwall ceiling, clean parity, and measured latency.
3. Verify `soundpiped` idle RSS `<15 MB`, `0%` idle CPU when disconnected, and automatic reconnect after `systemctl --user restart soundpiped`.
4. Clean up all `/tmp/` test files on both nodes.

- [ ] **Step 4: OPSEC pre-flight scan & final commit**

Run pre-commit OPSEC sanitization scan across all staged files before public push.
Expected: `PASS: Zero OPSEC leaks detected.`

```bash
git commit -m "[release] add MIT license, README, headless tarball builder, and Tauri bundles"
```
