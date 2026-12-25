#!/bin/sh
# Installs Hushbox for the current user, without root:
#   ./install.sh               programs in ~/.local/bin, menu entry and icon
#   ./install.sh --uninstall   removes them again; mail sessions and settings stay
set -eu
here=$(cd "$(dirname "$0")" && pwd)
if [ "$(id -u)" -eq 0 ]; then
  echo "Run this as your own user, not as root." >&2
  exit 1
fi
bin=$HOME/.local/bin
data=${XDG_DATA_HOME:-$HOME/.local/share}
entry=$data/applications/hushbox.desktop
icons=$data/icons/hicolor
refresh() { ! command -v update-desktop-database > /dev/null || update-desktop-database -q "$data/applications" || true; }

case ${1:-} in
--uninstall)
  rm -f "$bin/hushbox-daemon" "$bin/hushbox-viewer" "$entry" \
    "$icons/256x256/apps/hushbox.png" "$icons/scalable/apps/hushbox.svg" \
    "${XDG_CONFIG_HOME:-$HOME/.config}/autostart/hushbox.desktop"
  refresh
  echo "Hushbox is removed. If it still runs, choose 종료 in its tray menu."
  echo "Your sign-in and settings are still in $data/hushbox and ${XDG_CONFIG_HOME:-$HOME/.config}/hushbox."
  exit 0 ;;
"") ;;
*) echo "usage: install.sh [--uninstall]" >&2; exit 2 ;;
esac

if ! "$here/hushbox-daemon" --version > /dev/null || ! "$here/hushbox-viewer" --version > /dev/null; then
  echo "Hushbox does not start on this system. It needs WebKitGTK 4.1, for example:" >&2
  echo "  sudo apt install libwebkit2gtk-4.1-0     (Debian, Ubuntu)" >&2
  echo "  sudo dnf install webkit2gtk4.1           (Fedora)" >&2
  exit 1
fi
mkdir -p "$bin" "$data/applications" "$icons/256x256/apps" "$icons/scalable/apps"
# `install` makes a new file, so a running Hushbox keeps its old one.
install -m 755 "$here/hushbox-daemon" "$here/hushbox-viewer" "$bin/"
install -m 644 "$here/hushbox.png" "$icons/256x256/apps/"
install -m 644 "$here/hushbox.svg" "$icons/scalable/apps/"
# The menu may not have ~/.local/bin on its PATH, so the entry names the full
# path, quoted the way desktop files want it.
path=$(printf '%s' "$bin/hushbox-daemon" | sed -e 's/\\/\\\\\\\\/g' -e 's/["`$]/\\\\&/g' -e 's/%/%%/g')
EXEC="Exec=\"$path\" --show %u" awk '/^Exec=/ { print ENVIRON["EXEC"]; next } { print }' \
  "$here/hushbox.desktop" > "$entry.part"
mv "$entry.part" "$entry"
refresh
echo "Hushbox is installed. Start it from the application menu."
echo "To open mail links with it: xdg-settings set default-url-scheme-handler mailto hushbox.desktop"
