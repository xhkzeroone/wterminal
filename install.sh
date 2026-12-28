#!/bin/sh
# Install WTerminal for the current user only (nothing outside $HOME):
#   ~/.local/bin/wterminal, its .desktop file and icon.
# Usage: ./install.sh
set -eu
here=$(cd "$(dirname "$0")" && pwd)
cd "$here"
cargo build --release
bin="${XDG_BIN_HOME:-$HOME/.local/bin}"
data="${XDG_DATA_HOME:-$HOME/.local/share}"
mkdir -p "$bin" "$data/applications" "$data/icons/hicolor/scalable/apps" "$data/icons/hicolor/16x16/apps"
install -m 755 target/release/wterminal "$bin/wterminal"
# absolute Exec path: works even when ~/.local/bin is not in the PATH of Plasma
sed "s|^Exec=wterminal|Exec=$bin/wterminal|" "$here/assets/wterminal.desktop" > "$data/applications/wterminal.desktop"
chmod 644 "$data/applications/wterminal.desktop"
install -m 644 "$here/assets/wterminal.svg" "$data/icons/hicolor/scalable/apps/wterminal.svg"
# the 16 px drawing of the same icon (flat glyph, for the panel and small lists)
install -m 644 "$here/assets/wterminal-16.svg" "$data/icons/hicolor/16x16/apps/wterminal.svg"
command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q -t "$data/icons/hicolor" 2>/dev/null || true
command -v update-desktop-database >/dev/null && update-desktop-database "$data/applications" || true
# refresh KDE's app cache so the launcher sees it at once
command -v kbuildsycoca6 >/dev/null && kbuildsycoca6 >/dev/null 2>&1 || true
echo "Installed: $bin/wterminal"
