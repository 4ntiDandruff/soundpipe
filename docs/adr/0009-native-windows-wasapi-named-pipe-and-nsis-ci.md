# ADR 0009 - Port Native Windows 10/11 Berbasis WASAPI, Named Pipe IPC, dan Installer NSIS CI

- **Status**: Accepted
- **Tanggal**: 2026-12-19
- **Bukti**: `crates/soundpipe-proto/src/{ipc_transport.rs,net_opt.rs,config.rs}`, `crates/soundpipe-daemon/src/{audio_platform/,win_audio/}`, `apps/desktop/src-tauri/{tauri.windows.bundle.json,src/ipc_client.rs}`, `packaging/windows/nsis-hooks.nsh`, `.github/workflows/windows-build.yml`, commit `028c290`, `018ddcb`, `44dcb8c`

## Konteks

Operator memerlukan versi Windows yang memiliki paritas fitur penuh dengan Linux (Sender + Receiver, LAN PCM + WAN Opus, sinkronisasi volume 2-arah, dan installer `.exe` standar) tanpa memecah repositori, tanpa menambah runtime Node.js/Electron, dan tanpa memaksa pengguna memasang driver kernel virtual audio pihak ketiga.

## Keputusan

Pertahankan satu repositori lintas-platform dengan façade `audio_platform/` dan `ipc_transport.rs`: gunakan WASAPI native pada Windows 10 (21H2+) / Windows 11 (`Process Loopback` dengan auto-mute speaker lokal + fallback endpoint loopback untuk Sender, event-driven shared-mode `AUTOCONVERTPCM` Render + `IAudioEndpointVolume` untuk Receiver, MMCSS `Pro Audio`, dan `SetThreadExecutionState`), gunakan Windows Named Pipe (`\\.\pipe\soundpipe-<user>`) untuk IPC lokal agar bebas popup Windows Firewall, tautkan `opus.lib` statis MSVC, serta bangun dan uji installer NSIS (`SoundPipe_*_x64-setup.exe` dengan hook Firewall & autostart tray) secara otomatis lewat GitHub Actions `windows-latest`.

## Alternatif yang Ditolak

- **Driver audio virtual kernel pihak ketiga (VB-Cable / virtual driver custom)**: ditolak karena menambah dependensi eksternal/penandatanganan driver kernel dan melanggar prinsip Zero-Bloat & Zero-Friction.
- **Arsitektur single-binary all-in-one (menanam daemon langsung di dalam `soundpipe.exe`)**: ditolak karena crash/restart WebView2 memutus aliran audio, menghilangkan CLI `soundpipe-ctl.exe` untuk diagnosa headless/SSH, dan memecah arsitektur berbeda dari Linux.
- **Mendukung Windows 7 / 32-bit**: ditolak karena WebView2 Tauri v2 dan WASAPI Process Loopback tidak tersedia pada Windows 7.

## Konsekuensi

- Satu protokol dan satu kode UI Desktop (`apps/desktop/ui/`) berjalan seragam di Linux maupun Windows 10/11 dengan `0` regresi Linux (`54/54` tes Linux + `41/41` tes Windows CI + installer NSIS `3.1 MB`).
- Perubahan pada jalur IPC atau audio daemon wajib menjaga isolasi `#[cfg(target_os = ...)]` agar kedua target OS tetap lolos CI tanpa warning.

## Syarat Tinjau Ulang

Tinjau ulang strategi auto-mute speaker lokal apabila uji fisik pada driver audio Windows tertentu (mis. Realtek/Bluetooth tertentu) menunjukkan master endpoint mute ikut mematikan sinyal `Process Loopback`.
