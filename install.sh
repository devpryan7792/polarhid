#!/usr/bin/env bash
set -euo pipefail

BIN_DIR="${HOME}/.local/bin"
SYSTEMD_USER_DIR="${XDG_CONFIG_HOME:-${HOME}/.config}/systemd/user"

echo "==> Building polarhid workspace in release mode..."
cargo build --release --workspace

echo "==> Installing binaries to ${BIN_DIR}..."
install -Dm755 target/release/polarhidd "${BIN_DIR}/polarhidd"
install -Dm755 target/release/polarhid "${BIN_DIR}/polarhid"
install -Dm755 target/release/polarhid-cal "${BIN_DIR}/polarhid-cal"

echo "==> Installing systemd user unit to ${SYSTEMD_USER_DIR}/polarhidd.service..."
install -Dm644 packaging/systemd/polarhidd.service "${SYSTEMD_USER_DIR}/polarhidd.service"

if [[ "${1:-}" == "--udev" ]]; then
  echo "==> Installing udev rule (requires sudo)..."
  sudo install -Dm644 packaging/udev/99-polarhid.rules /etc/udev/rules.d/99-polarhid.rules
  sudo udevadm control --reload-rules
  sudo udevadm trigger /dev/uinput || true
fi

echo ""
echo "Done. Next steps:"
echo "  1. Run calibration (no daemon/root required): ${BIN_DIR}/polarhid-cal"
echo "  2. Check daemon permissions:                 ${BIN_DIR}/polarhid doctor"
echo "  3. Enable background filter (optional):      systemctl --user enable --now polarhidd"
