# SoundPipe

Alat streaming audio lintas perangkat untuk menyalurkan suara desktop Linux, Windows 10/11, dan ponsel Android ke speaker atau perangkat Bluetooth di PC lain lewat LAN maupun Tailscale. Dibangun berbasis daemon Rust (`soundpiped` - PipeWire di Linux, WASAPI di Windows), CLI (`soundpipe-ctl`), GUI desktop Tauri v2 (`soundpipe`), dan APK Android Sender (`1.8 MB`) tanpa Node.js maupun Gradle.

## Topologi

```text
[Linux Sender PC] --(Audio/Sink pw_stream)--> [soundpiped] ===(ChaCha20-Poly1305 UDP)===                                                                                        +--> [soundpiped Receiver]
[Android Sender]  --(Media/Mic + Rust JNI)--> [APK FGS]    ===(LAN PCM / WAN Opus+FEC)=/      |
                                                                                              v
                                                                                [Multi-Sender Mixer + -0.5 dBFS Brickwall]
                                                                                              |
                                                                                              v
                                                                                [PipeWire Output / Bluetooth SBC-XQ + AVRCP 100%]
```

## Kemampuan Utama

- **Dua Profil Transpor Eksplisit**: `LAN PCM` (48 kHz stereo S16LE, frame 5 ms, `<= 1028 B` aman di dalam MTU Tailscale 1280 B) dan `Tailscale / WAN Opus + FEC` (128-192 kbps dengan In-Band FEC dan PLC).
- **Pairing PIN Sekali Pakai & Enkripsi Penuh**: Pairing 6 digit lewat SPAKE2 Ed25519 (TTL 120 detik, kunci IP setelah 5 kali salah/60 detik) untuk menukar PSK 256-bit (`peers.json` izin `0600`), dilanjutkan enkripsi paket UDP `ChaCha20-Poly1305` AEAD dengan replay window 64 paket.
- **Mixer Multi-Sender Bebas Klip**: Menggabungkan aliran PC Linux dan ponsel Android bersamaan dengan trim kubik per pengirim, mute, ramp de-click 5 ms, meter dBFS langsung, serta lookahead brickwall limiter `-0.5 dBFS` (`0` clips pada skala penuh).
- **Sinkronisasi Volume 2-Arah & Ketahanan 24/7**: Volume speaker Receiver tersinkronisasi real-time antar Receiver, Linux Sender (GUI slider/`[-]`/`[+]` & `soundpipe-ctl volume`), dan Android Sender (termasuk tombol volume fisik global saat layar terkunci atau di aplikasi lain). Gain-Guard mem-bypass pembajakan output EasyEffects, menjaga profil `SBC-XQ`, mematikan suspend idle WirePlumber (`51-soundpipe-no-suspend.conf`), melakukan auto-reconnect berbasis event, serta menjaga cadangan atomik `.bak`.
- **Android Sender Ringkas & Ramah M-Banking**: APK `arm64-v8a` `1.8 MB` (minSdk 29 / targetSdk 34) tanpa izin Accessibility, memakai WebView UI lokal dengan haptics `VibratorManager`, Foreground Service `MediaStyle` anti-kill (`Media` auto-mute speaker HP via `AudioPlaybackCapture` + `Mic`, kontrol `-5%`/`+5%` di notifikasi/lockscreen), serta core Rust JNI + `libopus.a` statis.

## Stack & Spesifikasi Terukur

- **Daemon & CLI**: Rust (`tokio`, `pipewire`/`zbus` di Linux, `windows` WASAPI + Named Pipe di Windows, `libopus` FFI statis, `spake2`, `chacha20poly1305`, `mdns-sd`) - konsumsi RAM daemon terukur `~8.2-16.4 MB` RSS saat aktif.
- **GUI Desktop**: Tauri v2 + HTML statis + Tailwind v4 Standalone CLI (`--minify`) + Alpine.js v3 vendor lokal (tema gelap OLED & terang matte, bahasa ID/EN).
- **Android Sender**: Java murni (`javac -source 8 -target 8`, `aapt2`, `d8`, `apksigner`) + WebView + `crates/soundpipe-android-jni`.
- **Artefak Rilis `v0.3.0`**: `SoundPipe_0.3.0_amd64.deb` (`6.8 MB`), `soundpipe-headless-linux-x86_64.tar.gz` (`3.4 MB`), `SoundPipe_0.3.0_x64-setup.exe` (`3.1 MB`), `soundpipe-headless-windows-x86_64.zip` (`1.9 MB`), dan `soundpipe-sender-android-arm64.apk` (`1.8 MB`) tersedia di [GitHub Releases](https://github.com/4ntiDandruff/soundpipe/releases/tag/v0.3.0).

## Struktur Repositori

```text
soundpipe/
  Cargo.toml
  crates/
    soundpipe-proto/        # Format paket, AEAD, replay window, SPAKE2, IPC, config & backup atomik
    soundpipe-dsp/          # Meter dBFS, brickwall limiter, jitter/drift buffer, mixer, PCM/Opus
    soundpipe-daemon/       # Biner soundpiped: PipeWire native, TCP/UDP, mDNS, Gain-Guard, IPC
    soundpipe-ctl/          # Klien CLI tipis lewat $XDG_RUNTIME_DIR/soundpipe.sock
    soundpipe-android-jni/  # Mesin sender Rust JNI + bridge libopus ARM64 statis
  apps/
    desktop/
      src-tauri/            # Shell Tauri v2, auto-bootstrap daemon, system tray
      ui/                   # UI matte borderless (Tailwind v4 + Alpine.js + ID/EN)
    android-sender/         # APK Android Zero-Gradle (Java FGS, WebView UI, build-apk.sh)
  packaging/
    autostart/              # Autostart tray XDG (soundpipe --minimized)
    icons/                  # Set ikon solid matte SVG/PNG/ICO
    scripts/                # Pembuat tarball server headless
    systemd/                # Unit user soundpiped.service + 90-soundpipe.preset
    wireplumber/            # Aturan anti-pop 51-soundpipe-no-suspend.conf
  docs/                     # BRIEF proyek, ADR bernomor (0001-0007), dan RUNBOOK operasional
```

## Build & Verifikasi

Pasang dependensi build Linux pada Debian/Ubuntu:

```bash
sudo apt-get install -y libpipewire-0.3-dev libspa-0.2-dev libopus-dev libclang-dev libwebkit2gtk-4.1-dev libayatana-appindicator3-dev
```

Jalankan tes, linter, cek UI, dan rakit paket:

```bash
CARGO_INCREMENTAL=0 cargo test --workspace
CARGO_INCREMENTAL=0 cargo clippy --workspace --all-targets -- -D warnings
python3 apps/desktop/ui/scripts/check_ui.py
python3 apps/android-sender/assets/ui/scripts/check_ui.py
(cd apps/desktop/src-tauri && CARGO_INCREMENTAL=0 cargo tauri build --bundles deb)
CARGO_INCREMENTAL=0 ./packaging/scripts/build-headless.sh
./apps/android-sender/build-apk.sh
```

## Smoke Test Cepat (Headless)

```bash
# Node Receiver
systemctl --user is-active soundpiped.service
soundpipe-ctl start-receiver
soundpipe-ctl pair start

# Node Sender
soundpipe-ctl pair --addr <RECEIVER_IP>:47100 --pin <6_DIGIT_PIN>
soundpipe-ctl peers
soundpipe-ctl connect <PEER_ID> --mode lan-pcm
soundpipe-ctl status && soundpipe-ctl gain-guard && soundpipe-ctl test-tone
```

## Dokumentasi Kerja

- [Brief Proyek](docs/BRIEF.md): Masalah, lingkup, batasan keras, dan kriteria uji manual.
- [Runbook Operasional](docs/RUNBOOK.md): Pagar merah insiden, deploy, rollback cepat, cek sehat/data, dan batas sadar.
- [Catatan Keputusan Arsitektur (ADR)](docs/adr/): Keputusan teknis bernomor `0001` sampai `0007`.
- [Riwayat Rilis](CHANGELOG.md): Catatan perubahan terukur per versi.

## Lisensi

Lisensi MIT - Copyright (c) 2026 Hizam Nahari / Megapass Intra Solusindo. Lihat `LICENSE` untuk teks lengkap dan atribusi pihak ketiga.
