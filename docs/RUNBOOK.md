# SoundPipe - Runbook Operasional & Insiden

> [!CAUTION]
> **Pagar Merah Insiden (Baca Dulu Sebelum Eksekusi)**
> 1. **DILARANG menghapus `peers.json` sekaligus `peers.json.bak`** (`~/.config/soundpipe/` di Linux atau `%LOCALAPPDATA%\SoundPipe\` di Windows) pada node aktif tanpa cadangan luar-mesin (memutus seluruh perangkat terdaftar dan memaksa pairing PIN ulang).
> 2. **DILARANG mematikan Wi-Fi atau mengaktifkan Mode Pesawat** pada ponsel Android selama sesi ADB wireless (`:5555`) karena koneksi remote akan terputus permanen hingga disentuh fisik.
> 3. **DILARANG mengarahkan output Receiver ke `soundpipe_out`** (self-loop) atau menjalankan penghapusan massal proses layanan sistem.

---

## Proses Aktif, Port & Berkas Konfigurasi

- **Daemon Linux**: `soundpiped.service` (`systemd --user`, unit `/usr/lib/systemd/user/soundpiped.service`, biner `/usr/bin/soundpiped`).
- **Daemon Windows 10/11**: `soundpiped.exe` (di-spawn otomatis oleh `soundpipe.exe` dengan `CREATE_NO_WINDOW`, atau dijalankan headless manual).
- **IPC Lokal**:
  - Linux: `$XDG_RUNTIME_DIR/soundpipe.sock` (izin `0600`).
  - Windows: `\\.\pipe\soundpipe-<USERNAME>` (Named Pipe lokal, nol popup Firewall).
- **Port Jaringan Receiver**: TCP `47100` (control/pairing/keepalive/volume sync), UDP `47101` (media terenkripsi + DSCP EF), mDNS `_soundpipe._tcp.` (UDP `5353`).
- **Konfigurasi & State**:
  - Linux: `~/.config/soundpipe/config.toml` (`0644`) + `.bak`, dan `~/.config/soundpipe/peers.json` (`0600`) + `.bak`.
  - Windows: `%LOCALAPPDATA%\SoundPipe\config.toml` + `.bak`, dan `%LOCALAPPDATA%\SoundPipe\peers.json` + `.bak`.
  - Anti-suspend Linux: `/etc/wireplumber/wireplumber.conf.d/51-soundpipe-no-suspend.conf`.
  - Autostart tray: `/etc/xdg/autostart/soundpipe.desktop` (Linux) atau `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\SoundPipe` (Windows).

---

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
sudo dpkg -i target/release/bundle/deb/SoundPipe_0.3.0_amd64.deb
systemctl --user daemon-reload && systemctl --user restart soundpiped.service
```

### Install & Jalankan Windows 10/11 (NSIS `.exe` / Headless `.zip`)
- **Installer standar**: unduh `SoundPipe_0.3.0_x64-setup.exe` dan `SHA256SUMS.txt` dari GitHub Release `v0.3.0`, verifikasi hash lewat `Get-FileHash`, lalu jalankan installer (otomatis memasang `soundpipe.exe`, `soundpiped.exe`, `soundpipe-ctl.exe`, aturan Windows Firewall `47100/47101/5353`, dan autostart tray `--minimized`).
- **Build CI Windows**: dipicu otomatis pada push `main`/tag `v*` lewat `.github/workflows/windows-build.yml` (`windows-latest` MSVC + static `opus.lib`).

### Build & Deploy Android Sender (Zero-Gradle APK, Ramah M-Banking)
Jalankan dari root repositori pada mesin dengan Android SDK `34.0.0` & NDK `r27c`:
```bash
./apps/android-sender/build-apk.sh
adb -s <PHONE_IP>:5555 install -r -g target/dist/soundpipe-sender-android-arm64.apk
# Pastikan anti-kill aktif tanpa menyalakan Accessibility Service
adb -s <PHONE_IP>:5555 shell dumpsys deviceidle whitelist +id.web.megapass.soundpipe
adb -s <PHONE_IP>:5555 shell am set-standby-bucket id.web.megapass.soundpipe active
adb -s <PHONE_IP>:5555 shell cmd appops set id.web.megapass.soundpipe PROJECT_MEDIA allow
adb -s <PHONE_IP>:5555 shell cmd appops set id.web.megapass.soundpipe RUN_ANY_IN_BACKGROUND allow
```

### Rollback Cepat

**Jalur Instan (dari GitHub Releases tanpa kompilasi ulang):**
```bash
mkdir -p /tmp/soundpipe-rollback && cd /tmp/soundpipe-rollback
gh release download v0.3.0 -R 4ntiDandruff/soundpipe -p SoundPipe_0.3.0_amd64.deb -p SHA256SUMS.txt
grep SoundPipe_0.3.0_amd64.deb SHA256SUMS.txt | sha256sum -c -
sudo dpkg -i SoundPipe_0.3.0_amd64.deb
systemctl --user daemon-reload && systemctl --user restart soundpiped.service
rm -rf /tmp/soundpipe-rollback
soundpipe-ctl status && soundpipe-ctl gain-guard && soundpipe-ctl test-tone
```

**Jalur Source (revert commit bermasalah lalu bangun ulang):**
```bash
git log --oneline -n 5
git revert --no-edit <BAD_COMMIT_HASH>
(cd apps/desktop/src-tauri && CARGO_INCREMENTAL=0 cargo tauri build --bundles deb)
sudo dpkg -i target/release/bundle/deb/SoundPipe_0.3.0_amd64.deb
systemctl --user daemon-reload && systemctl --user restart soundpiped.service
# Untuk Android bila APK terdampak:
./apps/android-sender/build-apk.sh
adb -s <PHONE_IP>:5555 install -r -g target/dist/soundpipe-sender-android-arm64.apk
# Verifikasi pasca-rollback:
soundpipe-ctl status && soundpipe-ctl gain-guard && soundpipe-ctl test-tone
```

---

## Cek Sehat & Lokasi Log

```bash
# Status layanan systemd user Linux (harus: active)
systemctl --user is-active soundpiped.service

# Status audio live Linux/Windows (Receiver sehat: receiver_running=true ... alerts=0 ... clips=0)
soundpipe-ctl status

# Atur volume dinamis speaker output 2-arah (0-100%, bekerja dari Receiver maupun Linux/Windows Sender)
soundpipe-ctl volume 75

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

- **Volume di pengirim Linux kecil atau EasyEffects membajak output** -> Cek `soundpipe-ctl gain-guard` -> Jalankan `soundpipe-ctl gain-guard fix bypass_easyeffects` dan `soundpipe-ctl gain-guard fix unmute_sender`.
- **Bluetooth turun ke profil HFP (`msbc`) setelah restart WirePlumber** -> Cek codec lewat `pw-dump | grep -iE "api.bluez5.(profile|codec)"` -> Jalankan `bluetoothctl disconnect <BT_MAC> && sleep 2 && bluetoothctl connect <BT_MAC>`, lalu `soundpipe-ctl bt-sbc-xq <BLUEZ_CARD_NAME>`.
- **Receiver di-restart saat Sender hening** -> Sender Linux, Windows, & Android otomatis mendeteksi putusnya TCP via `wait_closed()` dan tersambung ulang dalam `<= 3 detik`; bila tetap terputus, cek jaringan/firewall TCP `47100` dan `journalctl --user -u soundpiped.service -n 30`.
- **Audio Android Media berhenti saat layar mati** -> Buka ikon Pengaturan di aplikasi Android -> ketuk **Disable Battery Limit** (atau jalankan `dumpsys deviceidle whitelist` + `standby_bucket active` via ADB di atas).
- **Dialog Android Media hanya menawarkan 1 aplikasi** -> Pastikan APK `v0.3.0` (`versionCode=6`) terpasang, lalu pilih **Bagikan seluruh layar**.
- **Tombol volume fisik Android mengubah volume lokal saat membuka YouTube/TikTok** -> Perilaku normal tanpa Accessibility (demi keamanan m-banking); gunakan tombol `-5%`/`+5%` pada notifikasi `MediaStyle`/lockscreen atau slider di app/PC.

---

## Backup, Pemulihan & Cek Integritas Data

Setiap penyimpanan `config.toml` dan `peers.json` otomatis menulis salinan cadangan atomik `.bak` (izin `0644`/`0600` di Linux). Bila berkas utama korup atau terhapus, `load_config()` dan `load_peers()` otomatis memulihkan dari `.bak` saat daemon mulai.

Untuk cadangan luar-mesin Linux (opsional sebelum migrasi OS):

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

- **Uji Fisik Audio Windows**: Seluruh kompilasi MSVC, `41/41` tes otomatis, Clippy, dan build NSIS `SoundPipe_0.3.0_x64-setup.exe` sudah terverifikasi hijau di runner CI `windows-latest`, tetapi uji dengar audio WASAPI & perilaku auto-mute speaker lokal masih menunggu pengujian fisik pada PC Windows 10/11.
- **Aplikasi Android Ber-DRM**: Aplikasi dengan bendera `ALLOW_CAPTURE_BY_NONE` tidak mengizinkan `AudioPlaybackCapture` dan menghasilkan audio hening sesuai aturan sistem Android.
- **Kontrol Volume Android Saat di Aplikasi Media Lain**: Tanpa izin `BIND_ACCESSIBILITY_SERVICE`, tombol volume fisik di dalam aplikasi pemutar video pihak ketiga diarahkan OS ke aplikasi tersebut; gunakan tombol `-5%`/`+5%` pada notifikasi `MediaStyle` atau lockscreen.
- **Rate-Limiter Pairing In-Memory**: Batas 5 kegagalan PIN/60 detik per IP tersimpan di RAM dan reset bila `soundpiped` di-restart.
