# SoundPipe - Brief Operasional Proyek

Dokumen kerja ringkas berbasis kode aktual (`v0.4.0` + perbaikan label `31af073`), riwayat git, dan runtime mesin nyata.

## Masalah Nyata & Pengguna

- **Masalah**: Menyalurkan audio desktop Linux, Windows 10/11, dan ponsel Android ke speaker Bluetooth/ALSA atau speaker PC terpusat sering terkendala volume kecil (double-DSP EasyEffects atau dead-knob sink), distorsi notifikasi awal, bunyi "jeduk" saat DAC/Bluetooth bangun dari suspend idle, klip digital saat beberapa perangkat mengirim bersamaan, serta konfigurasi manual ROC/PipeWire yang rapuh.
- **Pengguna**: Operator meja kerja / sysadmin yang memakai satu node speaker terpusat untuk beberapa PC Linux, PC Windows 10/11, dan ponsel Android lewat LAN maupun Tailscale.

## Lingkup (In Scope)

- **Linux Daemon (`soundpiped`)**: Layanan `systemd --user` headless dengan stream native PipeWire (`soundpipe_out` sebagai `Audio/Sink` dan `soundpipe_rx` sebagai `Stream/Output/Audio`), TCP control (`47100`), UDP media (`47101`), dan mDNS `_soundpipe._tcp.`.
- **Windows 10/11 Backend (`soundpiped.exe`)**: Backend WASAPI native tanpa driver virtual pihak ketiga (Process Loopback Sender + auto-mute speaker lokal, event-driven WASAPI Render Receiver dengan `AUTOCONVERTPCM`, `IAudioEndpointVolume` 2-arah, MMCSS `Pro Audio`, dan IPC Windows Named Pipe `\\.\pipe\soundpipe-<user>`), dibungkus installer NSIS dan bundel headless `.zip` lewat CI `windows-latest`.
- **CLI Lintas OS (`soundpipe-ctl`)**: Kendali penuh via Unix socket (Linux) atau Named Pipe (Windows) - status, pairing, connect/disconnect, volume 2-arah, `mute-output <on|off|toggle>`, trim/mute per sender, Gain-Guard, dan test-tone.
- **Desktop GUI (`soundpipe`)**: Shell Tauri v2 tipis + Tailwind v4 Standalone + Alpine.js vendor lokal (jendela tetap `620x800` tanpa scroll, Dark OLED & Light, EN/ID, system tray, autostart `--minimized`, tab non-destruktif, kontrol volume & Panic Mute 2-arah + hotkey `Ctrl+Alt+M`, toggle auto-ducking mic, QR pairing SVG offline, dan gain input sender dikunci 100% tanpa slider gain lokal).
- **Android Sender/Receiver Ramah M-Banking (`id.web.megapass.soundpipe`)**: APK Zero-Gradle (`arm64-v8a`, `versionCode=14`, `0.5.0`), WebView UI lokal dengan haptics `VibratorManager`, Foreground Service `MediaStyle` anti-kill (`Media` auto-mute speaker HP via `AudioPlaybackCapture` & `Mic` via `AudioRecord` dengan bendera `is_mic`), pemindai QR offline Camera2 + `rqrr`, kontrol `-5%`/`+5%`/mute di notifikasi/lockscreen, tanpa izin `BIND_ACCESSIBILITY_SERVICE`, core Rust JNI + static `libopus.a`, dan gain input sender dikunci 100%.
- **Keamanan, Ketahanan, QoS & DSP**: Pairing PIN 6 digit sekali pakai (SPAKE2 Ed25519) + QR offline (`soundpipe://pair?...`), PSK 256-bit (`peers.json` & `.bak` atomik izin `0600`), enkripsi UDP ChaCha20-Poly1305 AEAD, UDP socket buffer `512 KiB` + DSCP EF (`0xB8`), profil `LAN PCM` (5 ms) & `Tailscale Opus` (10 ms, In-Band FEC + PLC), auto-reconnect event-driven saat idle, test chime studio `-18 dBFS`, mixer multi-sender dengan slew de-click/panic-mute 5 ms, auto-ducking mic `-12 dB` (hold `700 ms`), brickwall limiter `-0.5 dBFS`, sinkronisasi volume & mute speaker 2-arah lintas node, serta Gain-Guard + WirePlumber anti-suspend.

## Bukan Lingkup (Out of Scope)

- Peran Receiver pada aplikasi Android di branch `main`/`v0.4.0` (implementasi Gelombang B `v0.5.0` terpisah di branch `feat/wave-b-v0.5.0-android-receiver` dan belum di-merge).
- Dukungan Windows 7 / 32-bit dan driver kernel audio virtual pihak ketiga (seperti VB-Cable).
- Transmisi balik volume sink PipeWire/WASAPI pengirim ke UI penerima; gain input sender dikunci 100% (`trim_pct`).
- Izin `BIND_ACCESSIBILITY_SERVICE` pada Android Sender (dihapus demi kompatibilitas aplikasi m-banking/e-wallet).
- Runtime Electron, Node.js, Gradle, atau AndroidX.

## Batasan Keras

- Latensi target rendah pada profil `LAN PCM` (`5 ms`) dan `Tailscale Opus` (`10 ms`).
- Nol klip digital (`0` clips) pada dua atau lebih pengirim skala penuh.
- Kepatuhan UI solid matte borderless tanpa `box-shadow`, `backdrop-filter`, atau aset CDN.
- Berkas rahasia (`peers.json` dan `peers.json.bak`) wajib berizin `0600` di Linux.

## Kriteria Hijau Manual Operator

- `hizam` Sender + `Michael` Receiver: pairing PIN atau QR offline berhasil, audio `LAN PCM` dan `Tailscale Opus` jernih tanpa pop, dan `Ctrl+Alt+M` / `soundpipe-ctl mute-output toggle` membisukan serta mengembalikan level volume semula di kedua sisi.
- Mic auto-ducking menurunkan musik saat mic aktif dan kembali normal sesudah jeda.
- Kartu sender aktif pada Receiver hanya menampilkan nama dan mode transpor (tanpa slider gain dan tanpa tombol mute per sender).
- Android Sender terpasang (`versionCode=14`), tanpa izin Accessibility, dan tetap mengalirkan audio saat layar terkunci.
