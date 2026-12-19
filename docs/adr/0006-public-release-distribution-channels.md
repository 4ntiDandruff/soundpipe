# ADR 0006 - Distribusikan Artefak Biner Rilis Lewat GitHub Releases Tanpa Commit Biner ke Main

- **Status**: Proposed
- **Tanggal**: 2026-12-19
- **Bukti**: `packaging/scripts/build-headless.sh`, `apps/desktop/src-tauri/tauri.conf.json`, `apps/android-sender/build-apk.sh`

## Konteks

Repositori menghasilkan tiga artefak biner (`SoundPipe_0.1.0_amd64.deb`, `soundpipe-headless-linux-x86_64.tar.gz`, dan `soundpipe-sender-android-arm64.apk`) di bawah `target/` yang di-gitignore, namun `git remote -v` saat ini masih kosong.

## Keputusan

Seluruh artefak biner rilis akan diunggah ke GitHub Releases (`gh release create`) alih-alih di-commit ke cabang `main` atau membuat repositori clone lokal terpisah.

## Alternatif yang Ditolak

- Tidak tercatat di repo - lihat daftar pertanyaan operator.

## Konsekuensi

- Riwayat git tetap ringan dan steril dari biner besar, sementara pengguna/node lain bisa mengunduh paket siap pakai per versi tag.
- Memerlukan penentuan URL remote GitHub resmi dan autentikasi `gh` CLI sebelum rilis pertama.

## Syarat Tinjau Ulang

Saat operator menautkan remote GitHub resmi dan memutuskan apakah rilis publik memakai repo utama atau repo `*-releases` terpisah.
