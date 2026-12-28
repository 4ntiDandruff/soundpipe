#!/usr/bin/env bash
set -euo pipefail

# Deploy SoundPipe berdasarkan jenis perubahan kode:
#   ./packaging/scripts/deploy-nodes.sh            -> desktop/daemon (hizam + michael)
#   ./packaging/scripts/deploy-nodes.sh --android  -> build APK + pasang ke HP via ADB
#   ./packaging/scripts/deploy-nodes.sh --all      -> desktop + Android
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
REMOTE="${SOUNDPIPE_REMOTE:-michael}"
ANDROID_ADB_HOST="${ANDROID_ADB_HOST:-$REMOTE}"
MODE="${1:-desktop}"
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"

usage() {
  cat <<'EOF'
Usage: deploy-nodes.sh [desktop|android|all]
  desktop (default) : build DEB lalu deploy ke hizam dan michael
  android           : build APK lalu install ke HP yang terhubung ADB
  all               : desktop + android

Env opsional:
  SOUNDPIPE_REMOTE=michael      SSH alias untuk node michael
  ANDROID_ADB_HOST=michael      host ADB (default: node michael; isi "local" untuk adb di hizam)
EOF
}

case "$MODE" in
  desktop|--desktop) DO_DESKTOP=1; DO_ANDROID=0 ;;
  android|--android) DO_DESKTOP=0; DO_ANDROID=1 ;;
  all|--all) DO_DESKTOP=1; DO_ANDROID=1 ;;
  -h|--help) usage; exit 0 ;;
  *) usage >&2; exit 2 ;;
esac

REMOTE_DEB=""
REMOTE_APK=""
cleanup() {
  if [[ -n "$REMOTE_DEB" ]]; then
    ssh -o BatchMode=yes "$REMOTE" "rm -f '$REMOTE_DEB'" >/dev/null 2>&1 || true
  fi
  if [[ -n "$REMOTE_APK" ]]; then
    ssh -o BatchMode=yes "$ANDROID_ADB_HOST" "rm -f '$REMOTE_APK'" >/dev/null 2>&1 || true
  fi
}
trap cleanup EXIT

node_restart_script() {
  cat <<'NODE'
set -euo pipefail
export XDG_RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"
export DBUS_SESSION_BUS_ADDRESS="${DBUS_SESSION_BUS_ADDRESS:-unix:path=$XDG_RUNTIME_DIR/bus}"

pids=($(pgrep -u "$(id -u)" -x soundpipe || true))
had_gui=0
if ((${#pids[@]})); then
  had_gui=1
  env_keys="$(tr '\0' '\n' < "/proc/${pids[0]}/environ" | grep -E '^(DISPLAY|WAYLAND_DISPLAY|XAUTHORITY)=' || true)"
  while IFS='=' read -r k v; do
    [[ -n "$k" ]] && export "$k=$v"
  done <<< "$env_keys"

  kill "${pids[@]}" 2>/dev/null || true
  for _ in $(seq 1 30); do
    alive=0
    for p in "${pids[@]}"; do
      kill -0 "$p" 2>/dev/null && alive=1
    done
    (( alive == 0 )) && break
    sleep 0.1
  done
  kill -9 "${pids[@]}" 2>/dev/null || true
fi

systemctl --user daemon-reload
systemctl --user restart soundpiped.service
systemctl --user is-active --quiet soundpiped.service

gui_pid="-"
if ((had_gui)); then
  if [[ -n "${DISPLAY:-}" || -n "${WAYLAND_DISPLAY:-}" ]]; then
    setsid -f /usr/bin/soundpipe --minimized >/dev/null 2>&1 </dev/null
    for _ in $(seq 1 25); do
      pgrep -u "$(id -u)" -x soundpipe >/dev/null && break
      sleep 0.2
    done
    gui_pid="$(pgrep -u "$(id -u)" -x soundpipe | head -1 || true)"
    [[ -n "$gui_pid" ]] || { echo "ERROR: proses GUI soundpipe tidak hidup" >&2; exit 1; }
  else
    echo "WARN: env display tidak tersedia, GUI tidak dijalankan ulang" >&2
  fi
fi
echo "  daemon=$(systemctl --user is-active soundpiped.service) gui_pid=$gui_pid"
NODE
}

install_android_script() {
  cat <<'ANDROID'
set -euo pipefail
apk="$1"
devices="$(adb devices </dev/null | awk 'NR>1 && $2=="device" {print $1}')"
if [[ -z "$devices" ]]; then
  echo "ERROR: tidak ada HP ADB berstatus device di host ini" >&2
  exit 1
fi

mapfile -t dev_list <<< "$devices"
seen=""
installed=0
for dev in "${dev_list[@]}"; do
  [[ -n "$dev" ]] || continue
  serial="$(adb -s "$dev" shell getprop ro.serialno </dev/null 2>/dev/null | tr -d '\r' || true)"
  [[ -n "$serial" ]] || serial="$dev"
  case " $seen " in
    *" $serial "*) echo "  skip duplikat $dev ($serial)"; continue ;;
  esac
  seen="$seen $serial"
  echo "  install $dev ($serial)"
  out="$(adb -s "$dev" install -r "$apk" </dev/null 2>&1 || true)"
  echo "$out" | tail -n 2
  [[ "$out" == *Success* ]] || { echo "ERROR: install gagal di $dev" >&2; exit 1; }
  vcode="$(adb -s "$dev" shell dumpsys package id.web.megapass.soundpipe </dev/null 2>/dev/null | sed -n 's/.*versionCode=\([0-9][0-9]*\).*/\1/p' | head -n 1 || true)"
  echo "  versionCode=${vcode:-?}"
  installed=$((installed + 1))
done
((installed > 0)) || { echo "ERROR: tidak ada HP yang berhasil dipasang" >&2; exit 1; }
echo "  terpasang di $installed HP fisik"
ANDROID
}

deploy_desktop() {
  echo "[desktop] Build desktop DEB"
  (cd "$ROOT_DIR/apps/desktop" && cargo tauri build --bundles deb --ci)

  local deb
  deb="$(ls -t "$ROOT_DIR"/target/release/bundle/deb/SoundPipe_*_amd64.deb 2>/dev/null | head -n1 || true)"
  if [[ -z "$deb" || ! -f "$deb" ]]; then
    echo "ERROR: DEB artifact tidak ditemukan di target/release/bundle/deb" >&2
    exit 1
  fi
  echo "  artifact: $deb"

  echo "[desktop] Pasang di hizam (lokal)"
  sudo -n env DEBIAN_FRONTEND=noninteractive dpkg -i "$deb"

  REMOTE_DEB="/tmp/soundpipe-deploy-$$.deb"
  echo "[desktop] Pasang di $REMOTE"
  scp -q -o BatchMode=yes "$deb" "$REMOTE:$REMOTE_DEB"
  ssh -o BatchMode=yes "$REMOTE" "sudo -n env DEBIAN_FRONTEND=noninteractive dpkg -i '$REMOTE_DEB' && rm -f '$REMOTE_DEB'"
  REMOTE_DEB=""

  echo "[desktop] Restart daemon + GUI di hizam dan $REMOTE"
  node_restart_script | bash -s
  node_restart_script | ssh -o BatchMode=yes "$REMOTE" bash -s

  echo "[desktop] Verifikasi koneksi"
  local H=""
  local M=""
  for _ in $(seq 1 20); do
    H="$(soundpipe-ctl status 2>/dev/null | head -n1 || true)"
    M="$(ssh -o BatchMode=yes "$REMOTE" 'soundpipe-ctl status' 2>/dev/null | head -n1 || true)"
    if [[ "$H" == *"connected=true"* && "$M" == *"connected=true"* ]]; then
      break
    fi
    sleep 0.5
  done
  echo "  hizam  : ${H:-TIDAK ADA RESPONS}"
  echo "  $REMOTE: ${M:-TIDAK ADA RESPONS}"
  [[ "$H" == *"connected=true"* && "$M" == *"connected=true"* ]] || { echo "ERROR: koneksi SoundPipe belum tersambung" >&2; exit 1; }
}

deploy_android() {
  echo "[android] Build APK"
  "$ROOT_DIR/apps/android-sender/build-apk.sh"
  local apk="$ROOT_DIR/target/dist/soundpipe-sender-android-arm64.apk"
  [[ -f "$apk" ]] || { echo "ERROR: APK tidak ditemukan: $apk" >&2; exit 1; }
  echo "  artifact: $apk"

  echo "[android] Pasang ke HP via ADB host: $ANDROID_ADB_HOST"
  if [[ "$ANDROID_ADB_HOST" == "local" || "$ANDROID_ADB_HOST" == "hizam" ]]; then
    install_android_script | bash -s -- "$apk"
  else
    REMOTE_APK="/tmp/soundpipe-deploy-$$.apk"
    scp -q -o BatchMode=yes "$apk" "$ANDROID_ADB_HOST:$REMOTE_APK"
    install_android_script | ssh -o BatchMode=yes "$ANDROID_ADB_HOST" bash -s -- "$REMOTE_APK"
    ssh -o BatchMode=yes "$ANDROID_ADB_HOST" "rm -f '$REMOTE_APK'"
    REMOTE_APK=""
  fi
}

if ((DO_DESKTOP)); then
  deploy_desktop
fi
if ((DO_ANDROID)); then
  deploy_android
fi
echo "[+] Deploy selesai ($MODE)."
