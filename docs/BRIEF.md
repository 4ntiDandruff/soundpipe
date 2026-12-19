# SoundPipe - Brief Operasional Proyek

Dokumen kerja ringkas berbasis kode aktual, riwayat git, dan runtime mesin nyata.

## Masalah Nyata & Pengguna

- **Masalah**: Menyalurkan audio desktop Linux dan ponsel Android ke speaker Bluetooth/ALSA yang terpasang di node Linux lain sering terkendala volume kecil (double-DSP EasyEffects atau dead-knob sink), bunyi "jeduk" saat DAC/Bluetooth bangun dari suspend idle, klip digital saat beberapa perangkat mengirim bersamaan, serta konfigurasi manual ROC/PipeWire yang rapuh.
- **Pengguna**: Operator meja kerja / sysadmin Linux yang memakai satu node speaker terpusat untuk beberapa PC Linux dan ponsel Android lewat LAN maupun Tailscale.

## Lingkup (In Scope)

- **Linux Daemon (`soundpiped`)**: Layanan `systemd --user` headless dengan stream native PipeWire (`soundpipe_out` sebagai `Audio/Sink` dan `soundpipe_rx` sebagai `Stream/Output/Audio`), TCP control (`47100`), UDP media (`47101`), dan mDNS `_soundpipe._tcp.`.
- **Linux CLI (`soundpipe-ctl`)**: Kendali penuh via Unix socket `$XDG_RUNTIME_DIR/soundpipe.sock` (status, pairing, connect/disconnect, trim/mute, Gain-Guard, test-tone).
- **Linux Desktop GUI (`soundpipe`)**: Shell Tauri v2 tipis + Tailwind v4 Standalone + Alpine.js vendor lokal (Hero-First, Dark OLED & Light, EN/ID, system tray, autostart `--minimized`, tab non-destruktif).
- **Android Sender (`id.web.megapass.soundpipe`)**: APK Zero-Gradle (`arm64-v8a`, `1.7 MB`), WebView UI lokal selaras desktop, Foreground Service Java (`Media` via `AudioPlaybackCapture` & `Mic` via `AudioRecord`), dan core Rust JNI + static `libopus.a`.
- **Keamanan, Ketahanan & DSP**: Pairing PIN 6 digit sekali pakai (SPAKE2 Ed25519), PSK 256-bit (`peers.json` & cadangan otomatis `peers.json.bak` izin `0600`), enkripsi UDP ChaCha20-Poly1305 AEAD, profil `LAN PCM` (5 ms) & `Tailscale Opus` (10 ms, In-Band FEC + PLC), auto-reconnect event-driven saat idle, mixer multi-sender dengan slew de-click 5 ms dan brickwall limiter `-0.5 dBFS`, serta Gain-Guard otomatis + WirePlumber anti-suspend.

## Bukan Lingkup (Out of Scope)

- Peran Receiver pada aplikasi Android.
- Runtime Electron, Node.js, Gradle, Kotlin stdlib, AndroidX, atau ketergantungan `libroc`.
- Mem-bypass proteksi DRM Android (`ALLOW_CAPTURE_BY_NONE` tetap menghasilkan hening sesuai kebijakan OS).

## Batasan Keras

- Format audio baku `48000 Hz` stereo; paket `LAN PCM` maks `<= 1028 B` agar aman dalam MTU Tailscale `1280 B`.
- Jejak memori daemon terukur `~8.2-16.4 MB` RSS (`MemoryLow=32M`, `OOMScoreAdjust=100`, `OOMPolicy=continue`).
- Seluruh UI 100% borderless solid matte, target sentuh `>= 44x44 px`, nol CDN eksternal, dan bebas kebocoran OPSEC.

## Asumsi Belum Terverifikasi

- Ketahanan streaming Android Sender durasi panjang (>8 jam nonstop) di jaringan seluler WAN/4G berfluktuasi belum diuji lapangan (uji live terverifikasi pada LAN Wi-Fi dan mesh Tailscale lokal).

## Kriteria Hijau Manual Operator

- Uji suara L -> R -> Stereo dari PC Linux dan ponsel Android terdengar keras, bersih, seimbang, dan tanpa "jeduk" pada speaker Bluetooth penerima.
- Pengiriman audio bersamaan dari PC Linux dan ponsel Android terdengar mulus tanpa distorsi (`senders=2`, `clips=0`).
- Streaming dari Android tetap berjalan mulus saat layar ponsel dimatikan (mode Media dan Mic).
- Setelah reboot penuh atau restart layanan di node Penerima (bahkan saat Pengirim hening), `soundpiped.service` otomatis aktif dan tersambung ulang tanpa intervensi manual.
