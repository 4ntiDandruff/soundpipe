# ADR 0005 - Bangun Android Sender dengan Pipeline Zero-Gradle, WebView Lokal, dan Rust JNI

- **Status**: Accepted
- **Tanggal**: 2026-12-19
- **Bukti**: `crates/soundpipe-android-jni/`, `apps/android-sender/{build-apk.sh,src/,assets/ui/}`, commit `fcf5f5a`, `63198dd`, `bd93b47`, `bb91764`

## Konteks

Operator memerlukan aplikasi Android Sender-only (`Media` dan `Mic`) yang berbagi protokol SPAKE2/ChaCha20/Opus 100% identik dengan Linux tanpa menyiksa RAM workstation oleh Android Studio/Gradle dan tanpa bug `MediaCodec` Opus lintas ROM pabrikan.

## Keputusan

Aplikasi Android (`id.web.megapass.soundpipe`, `arm64-v8a`, minSdk 29, targetSdk 34) dirakit lewat skrip CLI Zero-Gradle (`aapt2` + `javac -source 8` + `d8` + `zipalign -p 4` + `apksigner`). Lapisan UI memakai WebView lokal (Tailwind v4 + Alpine.js), layanan latar belakang memakai Java Foreground Service murni (`mediaProjection|microphone`, `MediaProjectionConfig.createConfigForDefaultDisplay()`, `PARTIAL_WAKE_LOCK`, `WIFI_MODE_FULL_LOW_LATENCY`), dan mesin jaringan/DSP memakai ulang `soundpipe-proto` + `soundpipe-dsp` + static ARM64 `libopus.a` lewat registry handle `Arc<SenderEngine>` aman di JNI.

## Alternatif yang Ditolak

- **Gradle + Android Studio + Kotlin/Compose**: ditolak karena beban RAM 4-8 GB, ukuran APK besar, dan overhead dependensi.
- **Encoder Opus bawaan `MediaCodec` Android**: ditolak karena konsistensi In-Band FEC dan framing 10 ms tidak seragam antar perangkat.

## Konsekuensi

- Ukuran APK rilis terjaga `~1.6-1.7 MB` dengan protokol identik ke receiver Linux dan build ulang cepat dari terminal SSH.
- Membutuhkan Android SDK `build-tools/34.0.0`, `platforms/android-34`, Android NDK r27c, dan `libopus.a` statis satu kali pada mesin build.

## Syarat Tinjau Ulang

Jika aplikasi Android diperluas menjadi Receiver dua arah atau harus mendukung arsitektur 32-bit (`armeabi-v7a`) dan Play Store App Bundle (`.aab`).
