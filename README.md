# SoundPipe

Alat streaming audio lintas perangkat untuk menyalurkan suara desktop Linux, Windows 10/11, dan ponsel Android ke speaker atau Bluetooth di PC lain lewat LAN maupun Tailscale. Dibangun berbasis daemon Rust (`soundpiped` - PipeWire di Linux, WASAPI di Windows), CLI (`soundpipe-ctl`), GUI desktop Tauri v2 (`soundpipe`), dan APK Android Sender/Receiver tanpa Node.js maupun Gradle.

- Halaman Tentang: [4ntidandruff.github.io/soundpipe](https://4ntidandruff.github.io/soundpipe/)
- Dokumentasi pengguna: [4ntidandruff.github.io/soundpipe/docs.html](https://4ntidandruff.github.io/soundpipe/docs.html)

## Topologi

```text
[Linux/Win Sender] --(PipeWire / WASAPI)----> [soundpiped] ===(ChaCha20-Poly1305 UDP)==+
[Android Sender]   --(Media/Mic + Rust JNI)-> [APK FGS]    ===(LAN PCM / WAN Opus+FEC)=+--> [soundpiped Receiver]
                                                                                                    |
                                                                                      [Multi-Sender Mixer + -0.5 dBFS]
                                                                                                    v
                                                                                      [Speaker / DAC / Bluetooth SBC-XQ]
```

## Fitur Utama (`v0.5.0`)

- **Dua Profil Transpor Eksplisit**: `LAN PCM` (`5 ms`, tak terkompresi) dan `Tailscale Opus` (`10 ms`, `In-Band FEC` + `PLC`, UDP buffer `512 KiB`, DSCP `EF 0xB8`).
- **Keamanan & Pairing Offline**: PIN 6 digit sekali pakai (SPAKE2 Ed25519) atau pindai QR SVG offline (`qrcodegen` + Camera2/`rqrr`), PSK 256-bit (`peers.json` + `.bak` atomik izin `0600`), dan enkripsi UDP ChaCha20-Poly1305 AEAD.
- **Panic Mute & Auto-Ducking Mic**: Mute darurat 2-arah dengan ramp `5 ms` anti-pop (hotkey `Ctrl+Alt+M` di Desktop, `soundpipe-ctl mute-output <on|off|toggle>` di CLI) yang menjaga level volume sebelumnya, serta auto-ducking `-12 dB` saat kanal mikrofon aktif.
- **Kontrol Volume & Mixer Jelas**: Volume speaker output penerima tersinkronisasi 2-arah antar node. Gain input setiap sender dikunci 100% (tanpa slider gain lokal di UI) sehingga mixer tidak menurunkan level audio pengirim.
- **Android Sender/Receiver Ramah M-Banking**: APK `arm64-v8a` (`versionCode=14`, minSdk 29 / targetSdk 34) dengan mode Sender + Receiver ganda, gain sender dikunci 100%, OTA checker SHA-256, tanpa izin `BIND_ACCESSIBILITY_SERVICE`, Foreground Service `MediaStyle` dengan kontrol `-5%`/`+5%`/mute di notifikasi dan lockscreen.

## Stack & Struktur

- **Daemon & CLI**: Rust (`tokio`, `pipewire`/`zbus` Linux, `windows` WASAPI + Named Pipe, `libopus` statis, `spake2`, `chacha20poly1305`, `qrcodegen`, `mdns-sd`).
- **GUI Desktop**: Tauri v2 + HTML statis + Tailwind v4 Standalone CLI (`--minify`) + Alpine.js vendor lokal (tema gelap/terang, ID/EN).
- **Android Sender**: Java murni (`aapt2`, `d8`, `apksigner`) + WebView + `crates/soundpipe-android-jni` (`rqrr` QR decode).
- **Rilis**: Artefak biner tersedia di [GitHub Releases](https://github.com/4ntiDandruff/soundpipe/releases/tag/v0.5.0).

```text
soundpipe/
  Cargo.toml
  crates/
    soundpipe-proto/        # Paket, AEAD, SPAKE2, QR SVG codec, IPC, config .bak
    soundpipe-dsp/          # Meter dBFS, limiter, jitter/drift buffer, mixer, PCM/Opus
    soundpipe-daemon/       # soundpiped (PipeWire/WASAPI, TCP/UDP, mDNS, Gain-Guard)
    soundpipe-ctl/          # CLI lintas OS (Unix socket / Named Pipe)
    soundpipe-android-jni/  # Sender Rust JNI + libopus + rqrr QR luma decoder
  apps/
    desktop/                # Tauri v2 + UI borderless matte (Tailwind v4 + Alpine.js)
    android-sender/         # APK Android Zero-Gradle (Java FGS + Camera2 QR + WebView)
  packaging/                # Systemd, WirePlumber no-suspend, NSIS hooks, ikon, build script
  site/                     # Halaman Tentang dan Dokumentasi statis (GitHub Pages)
  docs/                     # BRIEF, ADR (0001-0010), dan RUNBOOK operasional
```

## Verifikasi & Build Cepat

```bash
CARGO_INCREMENTAL=0 cargo test --workspace --exclude soundpipe-desktop
CARGO_INCREMENTAL=0 cargo clippy --workspace --all-targets -- -D warnings
python3 apps/desktop/ui/scripts/check_ui.py
python3 apps/android-sender/assets/ui/scripts/check_ui.py
./apps/android-sender/build-apk.sh
```

## Dokumentasi Kerja

- [Brief Proyek](docs/BRIEF.md): Masalah, lingkup, batasan keras, dan kriteria uji manual.
- [Runbook Operasional](docs/RUNBOOK.md): Pagar merah insiden, restart, rollback cepat, cek sehat/data, dan batas sadar.
- [Catatan Keputusan Arsitektur (ADR)](docs/adr/): Keputusan teknis bernomor `0001` sampai `0010`.
- [Riwayat Rilis](CHANGELOG.md): Catatan perubahan terukur per versi.

## Lisensi

Lisensi MIT - Copyright (c) 2026 Hizam Nahari / Megapass Intra Solusindo. Lihat `LICENSE` untuk teks lengkap dan atribusi pihak ketiga.
