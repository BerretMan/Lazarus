#!/usr/bin/env bash
# Installe Lazarus pour l'utilisateur courant (aucun droit administrateur requis) :
#   ~/.local/bin/lazarus, icône et lanceur dans ~/.local/share.
# Désinstallation : ./install.sh --desinstaller (les données et la config sont conservées).
set -euo pipefail
ICI=$(cd "$(dirname "$0")" && pwd)
BIN=${XDG_BIN_HOME:-$HOME/.local/bin}
DATA=${XDG_DATA_HOME:-$HOME/.local/share}
ICONE=$DATA/icons/hicolor/scalable/apps/lazarus.svg
LANCEUR=$DATA/applications/lazarus.desktop

if [ "${1:-}" = "--desinstaller" ]; then
  rm -f "$BIN/lazarus" "$ICONE" "$LANCEUR"
  echo "Lazarus désinstallé (données conservées dans ~/.local/share/lazarus)."
  exit 0
fi

install -Dm755 "$ICI/lazarus" "$BIN/lazarus"
install -Dm644 "$ICI/lazarus.svg" "$ICONE"
mkdir -p "$(dirname "$LANCEUR")"
# Chemin absolu : le lanceur marche même si ~/.local/bin n'est pas dans le PATH de la session graphique.
sed "s|^Exec=.*|Exec=$BIN/lazarus|" "$ICI/lazarus.desktop" > "$LANCEUR"
command -v update-desktop-database >/dev/null && update-desktop-database -q "$DATA/applications" || true
command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q -t "$DATA/icons/hicolor" || true

echo "Lazarus installé : $BIN/lazarus"
case ":$PATH:" in *":$BIN:"*) ;; *) echo "Astuce : ajoutez $BIN au PATH pour lancer « lazarus » depuis un terminal." ;; esac
