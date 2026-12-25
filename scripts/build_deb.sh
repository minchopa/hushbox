#!/usr/bin/env bash
# Builds the Debian/Ubuntu package from the two programs.
# Usage: scripts/build_deb.sh <folder with the programs> <version> <out.deb>
set -euo pipefail
programs=$(realpath "$1"); version=$2; out=$(realpath -m "$3")
cd "$(dirname "$0")/.."
root=$(mktemp -d)
trap 'rm -r "$root"' EXIT
chmod 755 "$root"
umask 022

install -D -m 755 -t "$root/usr/bin" "$programs/hushbox-daemon" "$programs/hushbox-viewer"
install -D -m 644 -t "$root/usr/share/applications" packaging/linux/hushbox.desktop
install -D -m 644 src-tauri/icons/icon.png "$root/usr/share/icons/hicolor/256x256/apps/hushbox.png"
install -D -m 644 src-tauri/icons/icon.svg "$root/usr/share/icons/hicolor/scalable/apps/hushbox.svg"
install -D -m 644 -t "$root/usr/share/doc/hushbox" THIRD_PARTY_NOTICES.md THIRD_PARTY_LICENSES.md
gzip -9n "$root/usr/share/doc/hushbox/THIRD_PARTY_LICENSES.md"
install -D -m 644 LICENSE "$root/usr/share/doc/hushbox/copyright"

# The oldest glibc that has every symbol the programs use.
glibc=$(objdump -T "$programs/hushbox-daemon" "$programs/hushbox-viewer" |
  grep -o 'GLIBC_[0-9.]*' | sort -uV | tail -1 | cut -d_ -f2)
[ -n "$glibc" ]
mkdir "$root/DEBIAN"
cat > "$root/DEBIAN/control" <<CONTROL
Package: hushbox
Version: $version
Architecture: amd64
Maintainer: Hushbox <minchopa@users.noreply.github.com>
Installed-Size: $(du -k -s "$root/usr" | cut -f1)
Depends: libc6 (>= $glibc), libgcc-s1, libwebkit2gtk-4.1-0, libgtk-3-0t64 | libgtk-3-0, libsoup-3.0-0
Suggests: gnome-shell-extension-appindicator
Provides: mail-reader
Section: mail
Priority: optional
Homepage: https://github.com/minchopa/hushbox
Description: light desktop app for Gmail
 A small background program watches for new mail and shows it in the tray.
 The window with Gmail runs only while it is open and gives its memory back
 after it is closed.
CONTROL
dpkg-deb --root-owner-group -Zxz --build "$root" "$out" > /dev/null
