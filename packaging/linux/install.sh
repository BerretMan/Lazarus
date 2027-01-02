#!/usr/bin/env bash
# Installs Lazarus for the current user (no administrator rights needed):
#   ~/.local/bin/lazarus, icon and launcher in ~/.local/share.
# To uninstall: ./install.sh --uninstall (data and settings are kept).
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
BIN=${XDG_BIN_HOME:-$HOME/.local/bin}
DATA=${XDG_DATA_HOME:-$HOME/.local/share}
ICON=$DATA/icons/hicolor/scalable/apps/lazarus.svg
LAUNCHER=$DATA/applications/lazarus.desktop

if [ "${1:-}" = "--uninstall" ] || [ "${1:-}" = "--desinstaller" ]; then
  rm -f "$BIN/lazarus" "$ICON" "$LAUNCHER"
  echo "Lazarus uninstalled (data kept in ~/.local/share/lazarus)."
  exit 0
fi

install -Dm755 "$HERE/lazarus" "$BIN/lazarus"
install -Dm644 "$HERE/lazarus.svg" "$ICON"
mkdir -p "$(dirname "$LAUNCHER")"
# Absolute path: the launcher works even if ~/.local/bin isn't in the PATH of the graphical session.
sed "s|^Exec=.*|Exec=$BIN/lazarus|" "$HERE/lazarus.desktop" > "$LAUNCHER"
command -v update-desktop-database >/dev/null && update-desktop-database -q "$DATA/applications" || true
command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q -t "$DATA/icons/hicolor" || true

echo "Lazarus installed: $BIN/lazarus"
case ":$PATH:" in *":$BIN:"*) ;; *) echo "Tip: add $BIN to the PATH to start “lazarus” from a terminal." ;; esac
