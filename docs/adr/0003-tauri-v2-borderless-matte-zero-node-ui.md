# ADR 0003 - Pisahkan UI Desktop Tauri v2 Tipis dari Daemon Headless Tanpa Runtime Node.js

- **Status**: Accepted
- **Tanggal**: 2026-12-18
- **Bukti**: `apps/desktop/src-tauri/`, `apps/desktop/ui/{index.html,css/input.css,scripts/check_ui.py}`, commit `0106dd9`, `4b0d923`, `90f9eb6`, `5fb47df`

## Konteks

Node meja kerja mencakup perangkat hemat resource (i3/Ryzen) yang menjalankan audio 24/7 meskipun jendela GUI ditutup ke tray atau sesi SSH headless.

## Keputusan

Seluruh mesin audio hidup di proses `soundpiped` terpisah, sementara GUI desktop memakai shell Tauri v2 ringan atas Unix socket IPC (`$XDG_RUNTIME_DIR/soundpipe.sock`) dengan UI Hero-First borderless solid matte memakai Tailwind v4 Standalone CLI (`--minify`) dan Alpine.js vendor lokal tanpa Node.js. Telemetri 15 Hz dijeda otomatis saat UI tersembunyi di tray, dan perpindahan tab peran tidak menghentikan sesi aktif.

## Alternatif yang Ditolak

- **Electron + bundler Node.js**: ditolak karena beban RAM tinggi dan bloat `node_modules`.
- **Menyatukan mesin audio di dalam proses GUI**: ditolak karena menutup GUI akan memutus aliran audio dan menghalangi kontrol headless via SSH.

## Konsekuensi

- Daemon tetap berjalan dengan `< 17 MB` RSS saat GUI ditutup, dan kontrol penuh tetap tersedia lewat `soundpipe-ctl`.
- Perubahan UI memerlukan kompilasi ulang `check_ui.py` (Tailwind v4 Standalone) sebelum bundle Tauri.

## Syarat Tinjau Ulang

Jika jumlah layar dan state interaktif GUI tumbuh jauh melampaui single-page Hero-First sehingga membutuhkan komponen terkompilasi.
