# ADR 0004 - Otomatiskan Gain-Guard, De-Click 5 ms, dan Zero-Suspend untuk Operasi 24/7

- **Status**: Accepted
- **Tanggal**: 2026-12-19
- **Bukti**: `crates/soundpipe-daemon/src/{gain_guard/,bluez_guard.rs}`, `crates/soundpipe-dsp/src/mixer.rs`, `packaging/{systemd/soundpiped.service,wireplumber/51-soundpipe-no-suspend.conf}`, commit `1e8a7e8`, `2847b65`

## Konteks

Pengujian lapangan menunjukkan tiga sumber gangguan berulang: pembajakan output oleh EasyEffects di pengirim (double-DSP), penurunan volume/profil Bluetooth AVRCP saat reconnect, dan bunyi "jeduk" saat WirePlumber 0.5 menangguhkan node idle setelah 5 detik.

## Keputusan

Daemon menjalankan Gain-Guard non-blocking (`spawn_blocking` + debounce BlueZ 1.5 dtk) untuk mem-bypass EasyEffects output-only secara idempoten (efek mikrofon tetap utuh), mengunci sink/AVRCP 100%, serta menawarkan SBC-XQ. Mixer menerapkan gain slew linear 5 ms, paket `.deb` memasang aturan WirePlumber 0.5 `session.suspend-timeout-seconds = 0`, dan `soundpiped.service` dikeraskan dengan `Restart=always`, `OOMPolicy=continue`, `OOMScoreAdjust=100`, `MemoryLow=32M`, serta auto-reconnect saat boot.

## Alternatif yang Ditolak

- **Mematikan layanan EasyEffects secara total**: ditolak karena menghilangkan filter mikrofon operator.
- **Menyetel kunci WirePlumber 0.4 lama (`session.suspend-on-idle`)**: ditolak karena diabaikan oleh skrip `suspend-node.lua` pada WirePlumber 0.5+.

## Konsekuensi

- Audio tetap bersih, keras konsisten, bebas bunyi jeduk, dan pulih otomatis setelah reboot tanpa campur tangan manual.
- Node audio ALSA/Bluetooth tidak pernah masuk mode hemat daya idle selama aturan WirePlumber aktif.

## Syarat Tinjau Ulang

Jika perangkat target menggunakan laptop bertenaga baterai yang memprioritaskan penghematan daya DAC dibandingkan bebas latensi bangun.
