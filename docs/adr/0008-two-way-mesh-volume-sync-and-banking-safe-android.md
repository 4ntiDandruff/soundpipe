# ADR 0008 - Sinkronisasi Volume Output 2-Arah Lewat TCP Control dan Android Ramah M-Banking Tanpa Accessibility

- **Status**: Accepted
- **Tanggal**: 2026-12-19
- **Bukti**: `crates/soundpipe-daemon/src/{net_control/client.rs,net_control/server.rs,gain_guard/graph.rs,runtime/mod.rs}`, `apps/desktop/ui/{index.html,js/app.js}`, `apps/android-sender/{AndroidManifest.xml,src/id/web/megapass/soundpipe/MainActivity.java}`, commit `4496f9e`, `a00ee8c`, `ac19fc0`

## Konteks

Pada penggunaan harian dengan amplifier/speaker terpusat, mengunci volume Receiver ke `100%` memaksa operator memutar knob fisik setiap kali ingin mengecilkan suara dari PC Linux atau ponsel Android. Pada PipeWire 1.6 / WirePlumber 0.5, volume BlueZ5 loopback berada di `PipeWire:Interface:Device` output `Route` (bukan properti node filter yang tetap `1.0`). Sementara di Android, menambahkan `VolumeKeyAccessibilityService` (`BIND_ACCESSIBILITY_SERVICE`) demi menangkap tombol volume fisik dari dalam aplikasi lain berisiko memicu peringatan atau blokir pada aplikasi perbankan (m-banking / e-wallet).

## Keputusan

Jadikan volume output speaker Receiver dinamis (`lock_output_unity` default `false`) dan sinkronkan 2-arah secara real-time lintas Receiver, Linux Sender (GUI slider/`[-]`/`[+]` & `soundpipe-ctl volume`), dan Android Sender lewat pesan TCP control `SetOutputVolume`, `GetOutputVolume`, dan `OutputVolumeChanged` (baik saat sesi streaming aktif maupun standalone saat idle). Hapus total `VolumeKeyAccessibilityService` dan deklarasi `BIND_ACCESSIBILITY_SERVICE` dari APK Android; pertahankan anti-kill lewat `ForegroundService` (`MediaStyle`), `deviceidle whitelist`, dan `standby_bucket=5`, serta kontrol volume lewat slider app, tombol fisik di dalam app/lockscreen (`MediaSession`), dan tombol `-5%`/`+5%` pada notifikasi.

## Alternatif yang Ditolak

- **Mengunci volume Receiver permanen di `100%` + mengatur volume lewat trim per-sender**: ditolak karena tidak menyinkronkan tingkat volume master antar node dan menyulitkan kontrol cepat dari beberapa perangkat sekaligus.
- **Mempertahankan `VolumeKeyAccessibilityService` aktif di Android**: ditolak karena menyalakan layanan Accessibility dari APK sideload sering memicu blokir keamanan pada aplikasi perbankan dan e-wallet.
- **Menambahkan Firebase Cloud Messaging (FCM) untuk anti-kill Android**: ditolak karena SoundPipe memompa audio secara kontinu di `ForegroundService` aktif (bukan aplikasi pasif yang dibekukan OEM seperti notifikasi push), sehingga FCM menambah dependensi pihak ketiga tanpa menyelesaikan masalah audio streaming.

## Konsekuensi

- Satu kali geser volume dari Linux Sender, Receiver, atau ponsel Android langsung menyelaraskan seluruh perangkat terhubung dalam hitungan puluhan milidetik.
- APK Android (`versionCode=6`) bebas dari izin Accessibility sehingga aman dipasang berdampingan dengan aplikasi m-banking.
- Keterbatasan sadar: saat layar Android sedang membuka aplikasi media lain (mis. YouTube), tombol volume fisik mengikuti stream aplikasi tersebut; operator memakai tombol `-5%`/`+5%` di notifikasi/lockscreen atau slider dari node lain.

## Syarat Tinjau Ulang

Tinjau ulang hanya jika Android menyediakan API publik non-Accessibility bagi `MediaSession` untuk mempertahankan fokus tombol volume fisik saat aplikasi video lain aktif di latar depan.
