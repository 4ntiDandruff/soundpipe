# ADR 0006 - Distribusikan Artefak Biner Rilis Lewat GitHub Releases Tanpa Commit Biner ke Main

- **Status**: Accepted
- **Tanggal**: 2026-12-19
- **Bukti**: `Cargo.toml`, `packaging/scripts/build-headless.sh`, `apps/desktop/src-tauri/tauri.conf.json`, `apps/android-sender/build-apk.sh`, rilis publik `4ntiDandruff/soundpipe` (`v0.1.0`)

## Konteks

Repositori menghasilkan tiga artefak biner (`SoundPipe_0.1.0_amd64.deb`, `soundpipe-headless-linux-x86_64.tar.gz`, dan `soundpipe-sender-android-arm64.apk`) di bawah `target/` yang di-gitignore agar riwayat git tetap ringan tanpa bloat biner.

## Keputusan

Publikasikan kode sumber pada repositori GitHub publik `4ntiDandruff/soundpipe` (branch `main`) dan unggah ketiga artefak rilis beserta `SHA256SUMS.txt` secara remote lewat `gh release create <tag>` pada GitHub Releases repositori tersebut tanpa menyimpan berkas biner di dalam tree git maupun membuat clone repo terpisah.

## Konsekuensi

- **Positif**: Riwayat git tetap kecil dan cepat di-clone; pengguna akhir memperoleh `.deb`, tarball headless, dan APK Android bertanda tangan beserta checksum SHA-256 langsung dari halaman Releases.
- **Negatif**: Operator perlu menjaga lolosnya audit OPSEC (`sanitize.py`) sebelum setiap push dan rilis tag baru.
