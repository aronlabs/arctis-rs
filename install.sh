#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN_DIR="$HOME/.local/bin"
SYSTEMD_DIR="$HOME/.config/systemd/user"
APP_DIR="$HOME/.local/share/applications"

echo "Building arctis-rs release binaries..."
cargo build --release --manifest-path "$ROOT_DIR/Cargo.toml"

mkdir -p "$BIN_DIR" "$SYSTEMD_DIR" "$APP_DIR"
for bin in arctis-rs-daemon arctis-rs-cli arctis-rs-ui; do
  cp "$ROOT_DIR/target/release/$bin" "$BIN_DIR/$bin.new"
  mv -f "$BIN_DIR/$bin.new" "$BIN_DIR/$bin"
  chmod +x "$BIN_DIR/$bin"
done

cat > "$SYSTEMD_DIR/arctis-rs-daemon.service" << EOF
[Unit]
Description=Arctis Sound Manager (Rust Daemon — HID + PipeWire + Router + Stream Guard + Tray)
After=pipewire.service pipewire-pulse.service filter-chain.service
Wants=pipewire.service filter-chain.service
Conflicts=arctis-manager.service arctis-video-router.service arctis-stream-guard.service

[Service]
Type=simple
ExecStart=${BIN_DIR}/arctis-rs-daemon
Restart=on-failure
RestartSec=3

[Install]
WantedBy=graphical-session.target
EOF

cat > "$APP_DIR/arctis-rs-ui.desktop" << EOF
[Desktop Entry]
Name=Arctis Sound Manager
Comment=Native Rust controller for SteelSeries Arctis headsets & Sonar PipeWire audio
Exec=${BIN_DIR}/arctis-rs-ui
Icon=audio-headset
Type=Application
Terminal=false
Categories=AudioVideo;Audio;Mixer;Settings;
StartupWMClass=arctis-rs-ui
EOF

systemctl --user daemon-reload
systemctl --user enable --now arctis-rs-daemon.service

echo ""
echo "Installed to $BIN_DIR:"
echo "  - arctis-rs-daemon (running via systemd user unit + SNI tray icon)"
echo "  - arctis-rs-cli"
echo "  - arctis-rs-ui"
