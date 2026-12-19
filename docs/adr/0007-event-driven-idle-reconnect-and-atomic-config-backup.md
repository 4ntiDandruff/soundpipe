# ADR 0007 - Deteksi Putus TCP Saat Hening Berbasis Event dan Cadangan Atomik .bak Otomatis

- **Status**: Accepted
- **Tanggal**: 2026-12-19
- **Bukti**: `crates/soundpipe-daemon/src/{net_control/client.rs,runtime.rs}`, `crates/soundpipe-android-jni/src/{session_client.rs,engine.rs}`, `crates/soundpipe-proto/src/config.rs`, commit `67b1fe2`

## Konteks

Dua celah ketahanan 24/7 ditemukan pada audit operasional pasca-deploy: (1) loop pengirim Linux dan Android yang sedang hening memblokir di `frame_rx.recv()`, sehingga restart Receiver baru terdeteksi ketika frame audio baru masuk; (2) kerusakan mendadak pada `config.toml` atau `peers.json` saat listrik padam dapat memutus seluruh perangkat terdaftar jika tidak ada salinan cadangan otomatis.

## Keputusan

Tambahkan sinyal `wait_closed()` berbasis `tokio::sync::watch` pada `ActiveSenderControl` dan `OpenedSession` agar cabang `tokio::select!` di `runtime.rs` dan `engine.rs` langsung bangun seketika saat sesi TCP berakhir tanpa polling berkala (`0%` CPU idle). Di lapisan penyimpanan, `save_config_atomic()` (`0644`) dan `save_peers_atomic()` (`0600`) otomatis memelihara salinan atomik `.bak` berizin sama, sedangkan `load_config()` dan `load_peers()` memulihkan otomatis dari `.bak` bila berkas utama hilang atau korup (tetap mengembalikan error jika keduanya korup).

## Alternatif yang Ditolak

- **Polling timer periodik (`recv_timeout` / interval 500 ms)**: ditolak karena membangunkan CPU terus-menerus saat idle dan masih menambah jeda deteksi.
- **Cronjob backup eksternal untuk `peers.json`**: ditolak karena menambah komponen OS baru yang rawan drift dan tetap berisiko kehilangan peer yang baru di-pair sebelum jadwal cron berjalan.

## Konsekuensi

- Pengirim Linux dan Android pulih otomatis dalam `<= 3 detik` setelah Receiver di-restart meskipun audio benar-benar hening (`-120.0 dBFS`).
- `peers.json.bak` tersimpan di direktori konfigurasi yang sama (`0600`), sehingga penghapusan direktori penuh atau kerusakan disk tetap memerlukan cadangan luar-mesin.

## Syarat Tinjau Ulang

Jika jumlah perangkat terdaftar berkembang ke skala multi-host terpusat sehingga memerlukan penyimpanan SQLite WAL dengan riwayat snapshot berlapis.
