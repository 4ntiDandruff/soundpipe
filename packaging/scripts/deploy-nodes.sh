#!/usr/bin/env bash
set -euo pipefail

# Build DEB lalu deploy ke hizam (lokal) dan michael (SSH alias).
# Jalankan dari node hizam: ./packaging/scripts/deploy-nodes.sh
ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
REMOTE="${SOUNDPIPE_REMOTE:-michael}"
export PATH="$HOME/.cargo/bin:$PATH"

cd "$ROOT_DIR"

echo "[1/5] Build desktop DEB"
(cd apps/desktop && cargo tauri build --bundles deb --ci)

DEB="$(ls -t "$ROOT_DIR"/target/release/bundle/deb/SoundPipe_*_amd64.deb 2>/dev/null | head -n1 || true)"
if [[ -z "$DEB" || ! -f "$DEB" ]]; then
  echo "ERROR: DEB artifact tidak ditemukan di target/release/bundle/deb" >&2
  exit 1
fi
echo "  artifact: $DEB"

echo "[2/5] Pasang di hizam (lokal)"
sudo -n env DEBIAN_FRONTEND=noninteractive dpkg -i "$DEB"

REMOTE_DEB="/tmp/soundpipe-deploy-$$.deb"
cleanup() {
  ssh -o BatchMode=yes "$REMOTE" "rm -f '$REMOTE_DEB'" >/dev/null 2>&1 || true
}
trap cleanup EXIT

echo "[3/5] Pasang di $REMOTE"
scp -q -o BatchMode=yes "$DEB" "$REMOTE:$REMOTE_DEB"
ssh -o BatchMode=yes "$REMOTE" "sudo -n env DEBIAN_FRONTEND=noninteractive dpkg -i '$REMOTE_DEB' && rm -f '$REMOTE_DEB'"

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

echo "[4/5] Restart daemon + GUI di hizam dan $REMOTE"
node_restart_script | bash -s
node_restart_script | ssh -o BatchMode=yes "$REMOTE" bash -s

echo "[5/5] Verifikasi koneksi"
H=""
M=""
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

echo "[+] Deploy selesai."
