# SoundPipe - Runbook Operasional & Insiden

> [!CAUTION]
> **Pagar Merah Insiden (Baca Dulu Sebelum Eksekusi)**
> 1. **DILARANG menghapus `~/.config/soundpipe/peers.json`** pada node aktif tanpa cadangan (memutus seluruh perangkat terdaftar dan memaksa pairing PIN ulang).
> 2. **DILARANG mematikan Wi-Fi atau mengaktifkan Mode Pesawat** pada ponsel Android selama sesi ADB wireless (`:5555`) karena koneksi remote akan terputus permanen hingga disentuh fisik.
> 3. **DILARANG mengarahkan output Receiver ke `soundpipe_out`** (self-loop) atau menjalankan penghapusan massal proses layanan sistem.

---

## Proses Aktif, Port & Berkas Konfigurasi

- **Daemon Linux**: `soundpiped.service` (`systemd --user`, unit `/usr/lib/systemd/user/soundpiped.service`, biner `/usr/bin/soundpiped`).
- **IPC Lokal**: `$XDG_RUNTIME_DIR/soundpipe.sock` (izin `0600`).
- **Port Jaringan Receiver**: TCP `47100` (control/pairing/keepalive), UDP `47101` (media terenkripsi), mDNS `_soundpipe._tcp.`.
- **Konfigurasi & State**:
  - `~/.config/soundpipe/config.toml` (`0644`): peran, port, target sink, buffer, bitrate, tema/bahasa.
  - `~/.config/soundpipe/peers.json` (`0600`): daftar peer terdaftar beserta PSK dan flag `auto_connect`.
  - `~/.local/state/soundpipe/backups/`: cadangan otomatis konfigurasi EasyEffects sebelum bypass.
  - `/etc/wireplumber/wireplumber.conf.d/51-soundpipe-no-suspend.conf`: aturan anti-suspend ALSA & Bluetooth (WirePlumber 0.5+).
  - `/etc/xdg/autostart/soundpipe.desktop`: autostart GUI tray (`soundpipe --minimized`).
- **Android Sender**: paket `id.web.megapass.soundpipe`, layanan `SoundPipeService` (`mediaProjection|microphone`), simpanan internal `peers.json` dan `SharedPreferences`.

## Start, Restart, Deploy & Rollback Cepat

### Start & Restart Selektif (Linux)
```bash
systemctl --user daemon-reload
systemctl --user restart soundpiped.service
systemctl --user is-active soundpiped.service
```

### Build & Deploy Linux (`.deb` + Headless)
Jalankan dari root repositori:
```bash
CARGO_INCREMENTAL=0 cargo test --workspace --quiet
CARGO_INCREMENTAL=0 ./packaging/scripts/build-headless.sh
(cd apps/desktop/src-tauri && CARGO_INCREMENTAL=0 cargo tauri build --bundles deb)
sudo dpkg -i target/release/bundle/deb/SoundPipe_0.1.0_amd64.deb
systemctl --user daemon-reload && systemctl --user restart soundpiped.service
```

### Build & Deploy Android Sender (Zero-Gradle APK)
Jalankan dari root repositori pada mesin dengan Android SDK `34.0.0` & NDK `r27c`:
```bash
./apps/android-sender/build-apk.sh
adb -s <PHONE_IP>:5555 install -r target/dist/soundpipe-sender-android-arm64.apk
```

### Rollback Cepat
Jika pembaruan gagal atau memicu regresi audio:
```bash
# 1. Lihat commit kerja terakhir lalu revert commit bermasalah
git log --oneline -n 5
git revert --no-edit <BAD_COMMIT_HASH>

# 2. Bangun ulang & pasang paket target yang terdampak
(cd apps/desktop/src-tauri && CARGO_INCREMENTAL=0 cargo tauri build --bundles deb)
sudo dpkg -i target/release/bundle/deb/SoundPipe_0.1.0_amd64.deb
systemctl --user daemon-reload && systemctl --user restart soundpiped.service

# 3. Untuk Android (bila APK terdampak)
./apps/android-sender/build-apk.sh
adb -s <PHONE_IP>:5555 install -r target/dist/soundpipe-sender-android-arm64.apk

# 4. Verifikasi pasca-rollback
soundpipe-ctl status && soundpipe-ctl gain-guard && soundpipe-ctl test-tone
```

## Cek Sehat & Lokasi Log

```bash
# Status layanan systemd user (harus: active)
systemctl --user is-active soundpiped.service

# Status audio live (Receiver sehat: receiver_running=true ... alerts=0 ... clips=0)
soundpipe-ctl status

# Audit Gain-Guard (sehat: [+] Gain-Guard: clean (0 warnings))
soundpipe-ctl gain-guard

# Uji audio ujung-ke-ujung L -> R -> Stereo (-12.0 dBFS)
soundpipe-ctl test-tone

# Baca log daemon Linux
journalctl --user -u soundpiped.service -n 50 --no-pager

# Baca log error Android Sender via ADB
adb -s <PHONE_IP>:5555 logcat -d -s SoundPipe.Service:W SoundPipe.Activity:W SoundPipe.AudioCap:W AndroidRuntime:E
```

## Gejala Umum & Penanganan

- **Volume di pengirim kecil atau EasyEffects membajak output** -> Cek `soundpipe-ctl gain-guard` -> Jalankan `soundpipe-ctl gain-guard fix bypass_easyeffects` dan `soundpipe-ctl gain-guard fix unmute_sender`.
- **Bluetooth turun ke profil HFP (`msbc`) setelah restart WirePlumber** -> Cek profil di `wpctl status` -> Sambung ulang perangkat lewat `bluetoothctl`, lalu jalankan `soundpipe-ctl bt-sbc-xq <DEVICE_NAME>` dan `soundpipe-ctl gain-guard fix lock_unity`.
- **Sender Linux tetap menampilkan `connected=true` setelah Receiver restart saat hening** -> Cek `soundpipe-ctl status` di kedua sisi -> Jalankan `soundpipe-ctl test-tone` (memicu wakeup reconnect) atau `systemctl --user restart soundpiped.service` di node Sender.
- **Audio Android Media berhenti saat layar mati** -> Buka ikon Pengaturan di aplikasi Android -> ketuk **Disable Battery Limit** agar aplikasi bebas pembatasan hemat baterai OS.
- **Dialog Android Media hanya menawarkan 1 aplikasi** -> Pastikan APK yang terpasang adalah build terbaru (`MediaProjectionConfig.createConfigForDefaultDisplay()`), lalu pilih **Bagikan seluruh layar**.

## Backup, Pemulihan & Cek Integritas Data

Konfigurasi dan daftar peer saat ini menggunakan kebijakan backup **manual / on-demand** (tanpa cron otomatis):

```bash
# Backup aman ke /tmp atau media cadangan privat di luar repo git
mkdir -p /tmp/soundpipe-backup
cp -a ~/.config/soundpipe/config.toml ~/.config/soundpipe/peers.json /tmp/soundpipe-backup/
chmod 600 /tmp/soundpipe-backup/peers.json

# Restore aman (lalu restart daemon)
cp /tmp/soundpipe-backup/config.toml ~/.config/soundpipe/config.toml
install -m 600 /tmp/soundpipe-backup/peers.json ~/.config/soundpipe/peers.json
systemctl --user restart soundpiped.service
rm -rf /tmp/soundpipe-backup

# Cek integritas konfigurasi & peers.json (exit 0 = valid, exit 1 = rusak)
python3 -c 'import json, tomllib, pathlib; d = pathlib.Path.home() / ".config/soundpipe"; tomllib.loads((d / "config.toml").read_text()); assert isinstance(json.loads((d / "peers.json").read_text()), list); print("OK")'
```

## Batas Sadar (Known Limits)

- **Deteksi Putus Saat Hening (Linux Sender)**: Loop pengirim saat `soundpipe_out` benar-benar hening menunggu di `frame_rx.recv()`, sehingga putusnya TCP Receiver saat idle baru memicu reconnect begitu ada frame audio/test-tone baru.
- **Aplikasi Android Ber-DRM**: Aplikasi dengan bendera `ALLOW_CAPTURE_BY_NONE` tidak mengizinkan `AudioPlaybackCapture` dan menghasilkan audio hening sesuai aturan sistem Android.
- **Rate-Limiter Pairing In-Memory**: Batas 5 kegagalan PIN/60 detik per IP tersimpan di RAM dan reset bila `soundpiped` di-restart.
- **Backup Konfigurasi Manual**: Belum ada backup otomatis terjadwal untuk `~/.config/soundpipe/peers.json`.
- **Repositori Lokal**: Belum ditautkan ke remote GitHub (`git remote -v` kosong).
