#!/bin/sh
# Installs QSO Studio for this user: the program, its menu entry, and its icon in every size.
# Run from the unpacked folder: ./install.sh   (./install.sh --remove takes it out again)
set -e
cd "$(dirname "$0")"
BIN="$HOME/.local/bin"
APPS="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
ICONS="${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor"
if [ "$1" = "--remove" ]; then
    rm -f "$BIN/qso-studio" "$APPS/qso-studio.desktop"
    for s in 32 48 64 128 256 512; do rm -f "$ICONS/${s}x${s}/apps/qso-studio.png"; done
    command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q -t "$ICONS" || true
    echo "QSO Studio removed (your log and settings in ~/.local/share/qso-studio are kept)."
    exit 0
fi
mkdir -p "$BIN"
install -m 755 qso-studio "$BIN/qso-studio"
mkdir -p "$APPS"
# The full path: the menu works even where ~/.local/bin isn't on the desktop's PATH.
sed "s|^Exec=.*|Exec=$BIN/qso-studio|" qso-studio.desktop > "$APPS/qso-studio.desktop"
chmod 644 "$APPS/qso-studio.desktop"
for s in 32 48 64 128 256 512; do
    mkdir -p "$ICONS/${s}x${s}/apps"
    install -m 644 "icons/$s.png" "$ICONS/${s}x${s}/apps/qso-studio.png"
done
# Menus and docks pick the new icon up without logging out (where these tools exist).
command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q -t "$ICONS" || true
command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database -q "$APPS" || true
echo "QSO Studio installed: it's in your applications menu, or run qso-studio."
case ":$PATH:" in *":$BIN:"*) ;; *) echo "(Add $BIN to your PATH to run it from a terminal.)" ;; esac
