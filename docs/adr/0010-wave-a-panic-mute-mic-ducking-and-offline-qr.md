# ADR 0010 - Panic Mute 2-Arah, Auto-Ducking Mic -12 dB, Pairing QR Offline, dan Pemisahan Label Gain Lokal

- **Status**: Accepted
- **Tanggal**: 2026-12-28
- **Bukti**: `crates/soundpipe-proto/src/{control.rs,qr.rs}`, `crates/soundpipe-dsp/src/mixer.rs`, `crates/soundpipe-daemon/src/{runtime/mod.rs,net_control/server.rs}`, `crates/soundpipe-ctl/src/main.rs`, `crates/soundpipe-android-jni/src/qr_scan.rs`, `apps/android-sender/src/id/web/megapass/soundpipe/QrScannerActivity.java`, `apps/desktop/ui/{index.html,js/i18n.js}`, commit `306a64f`, `715a9ce`, `6add60e`, `3a1f4ad`, `5b1871e`, `a21e675`, `d57a518`, `31af073`

## Konteks
Operasi meja kerja membutuhkan mute darurat instan tanpa bunyi pop dan tanpa menghilangkan level volume sebelumnya, penurunan otomatis volume musik saat mikrofon bicara masuk, serta pairing cepat antar node tanpa mengetik alamat IP dan PIN secara manual. Selain itu, uji live 20 Desember 2026 menunjukkan slider peer di UI Desktop Receiver (`trim_pct`) sering disalahartikan sebagai volume sink OS milik pengirim.

## Keputusan
1. **Panic Mute 2-Arah**: Tambahkan `ControlMsg::SetOutputMute`, `mute_output` di `OutputVolumeChanged`, ramp slew 5 ms anti-pop di `MultiSenderMixer`, perintah `soundpipe-ctl mute-output <on|off|toggle>`, serta hotkey global `Ctrl+Alt+M` di Desktop. Menaikkan volume output di atas `0%` otomatis melepas status mute.
2. **Auto-Ducking Mic -12 dB**: Tambahkan bendera `is_mic` pada `ControlMsg::StreamOpen` agar `MultiSenderMixer` menurunkan kanal musik sebesar `-12 dB` (hold `700 ms`) saat aliran mikrofon aktif, tanpa memerlukan plugin DSP eksternal.
3. **Pairing QR Offline**: Gunakan `qrcodegen` (render SVG inline di penerima) dan `rqrr` pada `soundpipe-android-jni` (dekode luma Y-plane dari Camera2) dengan skema URI `soundpipe://pair?addr=<host:port>&pin=<6digit>` tanpa layanan cloud atau library ZXing/Play Services.
4. **Pemisahan Eksplisit Gain Lokal vs Volume Pengirim**: Pertahankan `trim_pct` sebagai gain input lokal mixer penerima (`0-100%`) tanpa mengubah protokol audio, lalu beri label eksplisit `Gain input lokal penerima` dan catatan `Volume pengirim tidak dikirim` pada kartu peer UI Desktop.

## Alternatif yang Ditolak
- **Memakai Play Services ML Kit / CameraX untuk QR**: Ditolak karena melanggar arsitektur Zero-Gradle tanpa AndroidX dan membengkakkan ukuran APK.
- **Menambahkan transmisi volume sink OS pengirim ke `ControlMsg`**: Ditolak pada perbaikan `31af073` agar jalur audio dan protokol pairing yang sudah stabil tidak berubah; ketidakjelasan diselesaikan di label UI.

## Konsekuensi
- **Lebih mudah**: Mute darurat 1 tombol lintas node tanpa merusak level volume, suara mic terdengar jelas tanpa ducking manual, pairing LAN/Tailscale cukup pindai QR offline, dan arti slider peer tidak lagi ambigu.
- **Lebih sulit**: Menambah kode pemindaian Camera2/YUV manual di Android dan menuntut operator memahami bahwa volume lokal pengirim tetap dikontrol di sisi pengirim.

## Syarat Tinjau Ulang
Tinjau ulang keputusan label jika di masa depan protokol kontrol secara eksplisit membutuhkan sinkronisasi balik volume sink PipeWire/WASAPI pengirim ke UI penerima.
