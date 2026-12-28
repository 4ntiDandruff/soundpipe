# SoundPipe - Runbook Operasional

> **PAGAR MERAH INSIDEN**
> 1. DILARANG menghapus `~/.config/soundpipe/peers.json` atau `peers.json.bak` tanpa backup (menghapus PSK seluruh perangkat terdaftar dan memaksa pairing ulang fisik).
> 2. DILARANG mematikan Wi-Fi atau mengaktifkan mode pesawat pada sesi ADB wireless `:5555` (memutus akses remote perangkat secara permanen).
> 3. DILARANG melakukan `git push --force` ke branch `main`.

---

## Proses Aktif / Cara Menjalankan

- **Linux (`soundpiped`)**: `systemd --user` service `soundpiped.service`, IPC socket `$XDG_RUNTIME_DIR/soundpipe.sock`, TCP control `:47100`, UDP media `:47101`, konfigurasi `~/.config/soundpipe/config.toml` & `peers.json` (`0600`).
- **Desktop GUI (`soundpipe`)**: Aplikasi Tauri v2 (autostart `--minimized` ke system tray, hotkey global Panic Mute `Ctrl+Alt+M`).
- **Windows 10/11 (`soundpiped.exe`)**: IPC Named Pipe `\\.\pipe\soundpipe-<user>`, konfigurasi `%APPDATA%\soundpipe\`.
- **Android Sender/Receiver (`id.web.megapass.soundpipe`)**: APK Zero-Gradle `v0.5.0` (`versionCode=14`, `arm64-v8a`), tanpa `BIND_ACCESSIBILITY_SERVICE`.

---

## Start, Restart, Deploy & Rollback Cepat

```bash
# Mulai / restart daemon Linux user
systemctl --user start soundpiped.service
systemctl --user restart soundpiped.service

# Build ulang & deploy desktop/daemon ke hizam dan michael (dijalankan dari hizam)
./packaging/scripts/deploy-nodes.sh

# Build APK Android + pasang ke HP via ADB (host ADB default: michael)
./packaging/scripts/deploy-nodes.sh --android

# Deploy desktop + Android sekaligus
./packaging/scripts/deploy-nodes.sh --all

# Build ulang & pasang APK Android Sender via ADB manual
./apps/android-sender/build-apk.sh
adb -s <PHONE_IP>:5555 install -r target/dist/soundpipe-sender-android-arm64.apk

# Rollback cepat ke rilis v0.5.0 jika build terbaru bermasalah
git checkout v0.5.0
CARGO_INCREMENTAL=0 cargo build --release -p soundpipe-daemon -p soundpipe-ctl
systemctl --user restart soundpiped.service
soundpipe-ctl status && soundpipe-ctl gain-guard && soundpipe-ctl test-tone
```

---

## Cek Sehat & Lokasi Log

```bash
# Status layanan systemd user Linux (harus: active)
systemctl --user is-active soundpiped.service

# Status audio live Linux/Windows (Receiver sehat: receiver_running=true ... alerts=0 ... clips=0)
soundpipe-ctl status

# Atur volume dinamis speaker output 2-arah (0-100%; menaikkan >0% otomatis melepas mute)
soundpipe-ctl volume 75

# Panic Mute 2-arah (on / off / toggle; menjaga nilai volume sebelumnya)
soundpipe-ctl mute-output toggle

# Audit Gain-Guard Linux (sehat: [+] Gain-Guard: clean (0 warnings))
soundpipe-ctl gain-guard

# Uji audio ujung-ke-ujung studio chime L -> R -> Stereo (-18.0 dBFS)
soundpipe-ctl test-tone

# Baca log daemon Linux
journalctl --user -u soundpiped.service -n 50 --no-pager

# Baca log error Android Sender via ADB & pastikan bebas izin Accessibility
adb -s <PHONE_IP>:5555 logcat -d -s SoundPipe.Service:W SoundPipe.Activity:W SoundPipe.AudioCap:W AndroidRuntime:E
adb -s <PHONE_IP>:5555 shell dumpsys package id.web.megapass.soundpipe | grep -i BIND_ACCESSIBILITY_SERVICE || echo "CLEAN"
```

---

## Gejala Umum & Penanganan

- **Kartu sender di Receiver tidak punya slider gain** -> Perilaku normal: gain input sender dikunci 100% (`trim_pct`), sedangkan volume sink OS pengirim tidak dikirim.
- **Volume di pengirim Linux kecil atau EasyEffects membajak output** -> Cek `soundpipe-ctl gain-guard` -> Jalankan `soundpipe-ctl gain-guard fix bypass_easyeffects` dan `soundpipe-ctl gain-guard fix unmute_sender`.
- **Output tetap bisu setelah Panic Mute** -> Tekan `Ctrl+Alt+M` di Desktop, klik Unmute di notifikasi Android, atau jalankan `soundpipe-ctl mute-output off` (atau `soundpipe-ctl volume <1-100>`).
- **Bluetooth turun ke profil HFP (`msbc`) setelah restart WirePlumber** -> Cek `pw-dump | grep -iE "api.bluez5.(profile|codec)"` -> Jalankan `bluetoothctl disconnect <BT_MAC> && sleep 2 && bluetoothctl connect <BT_MAC>`, lalu `soundpipe-ctl bt-sbc-xq <BLUEZ_CARD_NAME>`.
- **Receiver di-restart saat Sender hening** -> Sender otomatis mendeteksi putusnya TCP via `wait_closed()` dan tersambung ulang dalam `<= 3 detik`; bila tetap putus, cek firewall TCP `47100` dan `journalctl --user -u soundpiped.service -n 30`.
- **Audio Android Media berhenti saat layar mati** -> Buka Pengaturan di app Android -> ketuk **Disable Battery Limit**.
- **Dialog Android Media hanya menawarkan 1 aplikasi** -> Pastikan APK `v0.5.0` (`versionCode=14`) terpasang, lalu pilih **Bagikan seluruh layar**.
- **Kamera QR Android gagal membaca kode** -> Pastikan izin kamera diberikan dan layar QR cukup terang; fallback manual tetap tersedia dengan mengetik alamat `host:port` dan PIN 6 digit.

---

## Backup, Pemulihan & Cek Integritas Data

Setiap penyimpanan `config.toml` dan `peers.json` otomatis menulis salinan cadangan atomik `.bak` (izin `0644`/`0600` di Linux). Bila berkas utama korup atau terhapus, `load_config()` dan `load_peers()` otomatis memulihkan dari `.bak` saat daemon mulai.

```bash
# Backup manual ke /tmp atau media cadangan privat di luar repo git
mkdir -p /tmp/soundpipe-backup
cp -a ~/.config/soundpipe/config.toml ~/.config/soundpipe/peers.json /tmp/soundpipe-backup/
chmod 600 /tmp/soundpipe-backup/peers.json

# Restore manual (lalu restart daemon)
cp /tmp/soundpipe-backup/config.toml ~/.config/soundpipe/config.toml
install -m 600 /tmp/soundpipe-backup/peers.json ~/.config/soundpipe/peers.json
systemctl --user restart soundpiped.service
rm -rf /tmp/soundpipe-backup

# Cek integritas konfigurasi, peers.json, .bak, dan izin 0600 (exit 0 = valid, exit 1 = rusak)
python3 -c 'import json, stat, tomllib, pathlib; d = pathlib.Path.home() / ".config/soundpipe"; tomllib.loads((d / "config.toml").read_text()); p = d / "peers.json"; assert isinstance(json.loads(p.read_text()), list); assert (p.stat().st_mode & 0o777) == 0o600; cb = d / "config.toml.bak"; (tomllib.loads(cb.read_text()) if cb.exists() else None); pb = d / "peers.json.bak"; ok = (not pb.exists()) or (isinstance(json.loads(pb.read_text()), list) and (pb.stat().st_mode & 0o777) == 0o600); assert ok; print("OK")'
```

---

## Batas Sadar (Known Limits)

- **Volume Sink Pengirim Tidak Dikirim**: Gain input sender dikunci 100% (`trim_pct`) dan Receiver tidak membaca volume sink PipeWire/WASAPI milik pengirim.
- **Gelombang B Android Receiver Belum di `main`**: Branch `feat/wave-b-v0.5.0-android-receiver` sudah lulus tes Rust + build APK, tetapi masih menunggu uji instalasi ADB dan pengukuran latensi fisik di perangkat Android sebelum merge.
- **Aplikasi Android Ber-DRM**: Aplikasi dengan bendera `ALLOW_CAPTURE_BY_NONE` menghasilkan audio hening pada `AudioPlaybackCapture` sesuai aturan OS Android.
- **Kontrol Volume Android Tanpa Accessibility**: Saat berada di aplikasi media lain, tombol volume fisik dikuasai OS untuk aplikasi tersebut; gunakan tombol notifikasi `MediaStyle`/lockscreen atau slider app/PC.
- **Rate-Limiter Pairing In-Memory**: Batas 5 kegagalan PIN/60 detik per IP tersimpan di RAM dan reset bila `soundpiped` di-restart.
