#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
ARCH="$(uname -m)"
DIST_DIR="$ROOT_DIR/target/dist"
STAGE_DIR="$DIST_DIR/soundpipe-headless-linux-${ARCH}"
ARCHIVE="$DIST_DIR/soundpipe-headless-linux-${ARCH}.tar.gz"

cd "$ROOT_DIR"
cargo build --release -p soundpipe-daemon -p soundpipe-ctl

rm -rf "$STAGE_DIR"
mkdir -p "$STAGE_DIR/bin" "$STAGE_DIR/systemd"

cp "$ROOT_DIR/target/release/soundpiped" "$STAGE_DIR/bin/soundpiped"
cp "$ROOT_DIR/target/release/soundpipe-ctl" "$STAGE_DIR/bin/soundpipe-ctl"
cp "$ROOT_DIR/packaging/systemd/soundpiped.service" "$STAGE_DIR/systemd/soundpiped.service"
cp "$ROOT_DIR/LICENSE" "$STAGE_DIR/LICENSE"
cp "$ROOT_DIR/README.md" "$STAGE_DIR/README.md"

cat > "$STAGE_DIR/install.sh" <<'INSTALL_EOF'
#!/usr/bin/env bash
set -euo pipefail
SRC_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
mkdir -p "$HOME/.local/bin" "$HOME/.config/systemd/user"
install -m 0755 "$SRC_DIR/bin/soundpiped" "$HOME/.local/bin/soundpiped"
install -m 0755 "$SRC_DIR/bin/soundpipe-ctl" "$HOME/.local/bin/soundpipe-ctl"
sed "s|/usr/bin/soundpiped|$HOME/.local/bin/soundpiped|g" \
  "$SRC_DIR/systemd/soundpiped.service" > "$HOME/.config/systemd/user/soundpiped.service"
systemctl --user daemon-reload
systemctl --user enable --now soundpiped.service
echo "[+] Installed soundpiped and soundpipe-ctl to $HOME/.local/bin and enabled soundpiped.service"
INSTALL_EOF
chmod +x "$STAGE_DIR/install.sh"

tar -C "$DIST_DIR" -czf "$ARCHIVE" "soundpipe-headless-linux-${ARCH}"
rm -rf "$STAGE_DIR"
ls -lh "$ARCHIVE"
