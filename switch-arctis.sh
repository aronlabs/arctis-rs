#!/usr/bin/env bash
set -euo pipefail

MODE="${1:-status}"
PY_UNITS=(arctis-manager.service arctis-video-router.service arctis-stream-guard.service app-ArctisManager.service)
RS_UNIT="arctis-rs-daemon.service"
DESKTOP_FILE="$HOME/.local/share/applications/ArctisManager.desktop"
DESKTOP_BAK="$HOME/.local/share/applications/ArctisManager.desktop.bak-python"
AUTOSTART_FILE="$HOME/.config/autostart/arctis-manager.desktop"
AUTOSTART_DISABLED="$HOME/.config/autostart/arctis-manager.desktop.disabled-python"
UI_BIN="${HOME}/.local/bin/arctis-rs-ui"

case "$MODE" in
  rust)
    echo "Stopping Python Arctis Sound Manager units & tray..."
    systemctl --user disable --now "${PY_UNITS[@]}" 2>/dev/null || true
    systemctl --user stop 'app-arctis\x2dmanager@autostart.service' 2>/dev/null || true
    pkill -f '/usr/bin/asm-gui' 2>/dev/null || true

    if [[ -f "$AUTOSTART_FILE" ]]; then
      mv -f "$AUTOSTART_FILE" "$AUTOSTART_DISABLED"
    fi
    if [[ -f "$DESKTOP_FILE" && ! -f "$DESKTOP_BAK" ]]; then
      cp "$DESKTOP_FILE" "$DESKTOP_BAK"
    fi
    mkdir -p "$(dirname "$DESKTOP_FILE")"
    cat > "$DESKTOP_FILE" << EOF
[Desktop Entry]
Name=Arctis Sound Manager
Comment=Native Rust controller for SteelSeries Arctis headsets & Sonar PipeWire audio
Exec=${UI_BIN}
Icon=audio-headset
Type=Application
Terminal=false
Categories=AudioVideo;Audio;Utility;
StartupWMClass=arctis-rs-ui
EOF
    rm -f "$HOME/.local/share/applications/arctis-rs-ui.desktop"

    echo "Enabling & starting $RS_UNIT..."
    systemctl --user daemon-reload
    systemctl --user enable --now "$RS_UNIT"
    sleep 2
    systemctl --user status "$RS_UNIT" --no-pager -n 10
    ;;
  python)
    echo "Stopping $RS_UNIT..."
    systemctl --user disable --now "$RS_UNIT" 2>/dev/null || true
    pkill -x 'arctis-rs-ui' 2>/dev/null || true
    if [[ -f "$AUTOSTART_DISABLED" ]]; then
      mv -f "$AUTOSTART_DISABLED" "$AUTOSTART_FILE"
    fi
    if [[ -f "$DESKTOP_BAK" ]]; then
      cp "$DESKTOP_BAK" "$DESKTOP_FILE"
    fi
    echo "Re-enabling Python Arctis Sound Manager units..."
    systemctl --user enable --now "${PY_UNITS[@]}"
    sleep 2
    systemctl --user status arctis-manager.service --no-pager -n 10
    ;;
  status)
    echo "=== Rust Daemon ==="
    systemctl --user is-enabled "$RS_UNIT" 2>/dev/null || echo "not-enabled"
    systemctl --user is-active "$RS_UNIT" 2>/dev/null || echo "inactive"
    echo "=== Python ASM Units ==="
    for u in "${PY_UNITS[@]}"; do
      printf "  %-32s %s\n" "$u" "$(systemctl --user is-active "$u" 2>/dev/null || true)"
    done
    ;;
  *)
    echo "Usage: $0 [rust|python|status]" >&2
    exit 2
    ;;
esac
