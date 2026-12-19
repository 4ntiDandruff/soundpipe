# SoundPipe - Brief Operasional Proyek

Dokumen kerja ringkas berbasis kode aktual (`v0.3.0`), riwayat git, dan runtime mesin nyata.

## Masalah Nyata & Pengguna

- **Masalah**: Menyalurkan audio desktop Linux, Windows 10/11, dan ponsel Android ke speaker Bluetooth/ALSA atau speaker PC terpusat sering terkendala volume kecil (double-DSP EasyEffects atau dead-knob sink), distorsi notifikasi awal, bunyi "jeduk" saat DAC/Bluetooth bangun dari suspend idle, klip digital saat beberapa perangkat mengirim bersamaan, serta konfigurasi manual ROC/PipeWire yang rapuh.
- **Pengguna**: Operator meja kerja / sysadmin yang memakai satu node speaker terpusat untuk beberapa PC Linux, PC Windows 10/11, dan ponsel Android lewat LAN maupun Tailscale.

## Lingkup (In Scope)

- **Linux Daemon (`soundpiped`)**: Layanan `systemd --user` headless dengan stream native PipeWire (`soundpipe_out` sebagai `Audio/Sink` dan `soundpipe_rx` sebagai `Stream/Output/Audio`), TCP control (`47100`), UDP media (`47101`), dan mDNS `_soundpipe._tcp.`.
- **Windows 10/11 Backend (`soundpiped.exe`)**: Backend WASAPI native tanpa driver virtual pihak ketiga (Process Loopback Sender + auto-mute speaker lokal, event-driven WASAPI Render Receiver dengan `AUTOCONVERTPCM`, `IAudioEndpointVolume` 2-arah, MMCSS `Pro Audio`, dan IPC Windows Named Pipe `\\.\pipe\soundpipe-<user>`), dibungkus installer NSIS (`SoundPipe_0.3.0_x64-setup.exe`, `3.1 MB`) plus bundel headless `.zip` (`1.9 MB`).
- **CLI Lintas OS (`soundpipe-ctl`)**: Kendali penuh via Unix socket (Linux) atau Named Pipe (Windows) - status, pairing, connect/disconnect, volume 2-arah, trim/mute, Gain-Guard, dan test-tone.
- **Desktop GUI (`soundpipe`)**: Shell Tauri v2 tipis + Tailwind v4 Standalone + Alpine.js vendor lokal (Hero-First `560x680` tanpa scroll, Dark OLED & Light, EN/ID, system tray, autostart `--minimized`, tab non-destruktif, kontrol volume speaker 2-arah di tab Sender maupun Receiver).
- **Android Sender Ramah M-Banking (`id.web.megapass.soundpipe`)**: APK Zero-Gradle (`arm64-v8a`, `1.8 MB`, `versionCode=6`), WebView UI lokal dengan haptics `VibratorManager`, Foreground Service `MediaStyle` anti-kill (`Media` auto-mute speaker HP via `AudioPlaybackCapture` & `Mic` via `AudioRecord`), tombol `-5%`/`+5%` di notifikasi/lockscreen, tanpa izin `BIND_ACCESSIBILITY_SERVICE`, dan core Rust JNI + static `libopus.a`.
- **Keamanan, Ketahanan, QoS & DSP**: Pairing PIN 6 digit sekali pakai (SPAKE2 Ed25519), PSK 256-bit (`peers.json` & `.bak` atomik izin `0600`), enkripsi UDP ChaCha20-Poly1305 AEAD, UDP socket buffer `512 KiB` + DSCP EF (`0xB8`), profil `LAN PCM` (5 ms) & `Tailscale Opus` (10 ms, In-Band FEC + PLC), auto-reconnect event-driven saat idle, test chime studio `-18 dBFS`, mixer multi-sender dengan slew de-click 5 ms dan brickwall limiter `-0.5 dBFS`, sinkronisasi volume speaker 2-arah lintas node, serta Gain-Guard + WirePlumber anti-suspend.

## Bukan Lingkup (Out of Scope)

- Peran Receiver pada aplikasi Android.
- Dukungan Windows 7 / 32-bit dan driver kernel audio virtual pihak ketiga (seperti VB-Cable).
- Izin `BIND_ACCESSIBILITY_SERVICE` pada Android Sender (dihapus demi kompatibilitas aplikasi m-banking/e-wallet).
- Runtime Electron, Node.js, Gradle, Kotlin stdlib, AndroidX, atau ketergantungan `libroc`.
- Mem-bypass proteksi DRM Android (`ALLOW_CAPTURE_BY_NONE` tetap menghasilkan hening sesuai kebijakan OS).

## Batasan Keras

- Format audio baku `48000 Hz` stereo; paket `LAN PCM` maks `<= 1028 B` agar aman dalam MTU Tailscale `1280 B`.
- Jejak memori daemon Linux terukur `~8.2-16.4 MB` RSS (`MemoryLow=32M`, `OOMScoreAdjust=100`, `OOMPolicy=continue`).
- Seluruh UI 100% borderless solid matte, target sentuh `>= 44x44 px`, nol CDN eksternal, dan bebas kebocoran OPSEC.

## Asumsi Belum Terverifikasi

- Uji dengar audio fisik WASAPI, perilaku auto-mute speaker fisik lokal saat Process Loopback, dan eksekusi installer NSIS `SoundPipe_0.3.0_x64-setup.exe` pada mesin Windows 10/11 fisik belum dijalankan (kompilasi MSVC, `41/41` tes otomatis, Clippy, dan build NSIS sudah lolos di GitHub Actions `windows-latest`).
- Ketahanan streaming Android Sender durasi panjang (>8 jam nonstop) di jaringan seluler WAN/4G berfluktuasi belum diuji lapangan (uji live terverifikasi pada LAN Wi-Fi dan mesh Tailscale lokal).

## Kriteria Hijau Manual Operator

- Uji studio chime L -> R -> Stereo (`-18 dBFS`) dari PC Linux dan ponsel Android terdengar hangat, bersih, seimbang, dan tanpa "jeduk" pada speaker Bluetooth penerima.
- Pengiriman audio bersamaan dari PC Linux dan ponsel Android terdengar mulus tanpa distorsi (`clips=0`).
- Perubahan volume dari slider/CLI Linux Sender, tombol fisik/slider/notifikasi Android, maupun Receiver tersinkronisasi 2-arah secara real-time di seluruh node aktif.
- Streaming dari Android tetap berjalan mulus saat layar dimatikan tanpa mengaktifkan layanan Accessibility (aplikasi m-banking tetap berjalan normal).
- Setelah reboot penuh atau restart layanan di node Penerima (bahkan saat Pengirim hening), `soundpiped.service` otomatis aktif dan tersambung ulang tanpa intervensi manual.
