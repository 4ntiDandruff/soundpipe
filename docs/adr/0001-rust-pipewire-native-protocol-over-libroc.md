# ADR 0001 - Gunakan Daemon Rust Native PipeWire dengan Profil Eksplisit LAN PCM dan WAN Opus

- **Status**: Accepted
- **Tanggal**: 2026-12-18
- **Bukti**: `crates/soundpipe-proto/`, `crates/soundpipe-dsp/`, `crates/soundpipe-daemon/src/{pw_sender.rs,pw_receiver.rs}`, commit `21e52f3`, `0d6489c`, `5015a50`

## Konteks

Jalur audio PipeWire ROC UDP sebelumnya memerlukan konfigurasi manual di kedua node, tidak terenkripsi, tidak mendukung mixer multi-sender dengan perlindungan klip, dan rentan putus-putus saat melewati jaringan Tailscale/WAN.

## Keputusan

SoundPipe berjalan sebagai daemon Rust native (`soundpiped`) yang menempel langsung ke PipeWire (`Audio/Sink` di pengirim dan `Stream/Output/Audio` di penerima) pada `48000 Hz` stereo, dengan dua profil transpor eksplisit: `LAN PCM` (S16LE 5 ms, `<= 1028 B`) dan `Tailscale Opus` (10 ms, In-Band FEC + PLC, 160 kbps default), disertai mixer multi-sender dan brickwall limiter `-0.5 dBFS`.

## Alternatif yang Ditolak

- **Mempertahankan konfigurasi PipeWire ROC manual (`libroc`)**: ditolak karena tidak mendukung autentikasi/enkripsi, tidak memiliki mixer per-sender atau proteksi klip, dan menambah dependensi eksternal `libroc`.

## Konsekuensi

- Pengaturan harian lebih sederhana (satu kendali volume jelas, nol klip, mudah didebug lewat CLI/UI).
- Membutuhkan toolchain Rust dan header `libpipewire`/`libopus` saat kompilasi.

## Syarat Tinjau Ulang

Jika suatu saat dibutuhkan dukungan codec lossless terkompresi selain PCM/Opus atau audio lebih dari 2 kanal (surround >2ch).
