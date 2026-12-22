#!/usr/bin/env bash
# Builds the release directory from the two build artifacts: raw binaries for
# the updater, archives for people, and SHA256SUMS over these six files.
# Usage: scripts/release_assemble.sh <linux dir> <windows dir> <out dir> <version>
set -euo pipefail
linux=$(realpath "$1"); windows=$(realpath "$2"); version=$4
mkdir "$3"
out=$(realpath "$3")
cd "$(dirname "$0")/.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT

linux_target=x86_64-unknown-linux-gnu
windows_target=x86_64-pc-windows-msvc
docs=(LICENSE THIRD_PARTY_NOTICES.md THIRD_PARTY_LICENSES.md)
linux_dir=hushbox-$version-$linux_target
windows_dir=hushbox-$version-$windows_target
mkdir "$work/$linux_dir" "$work/$windows_dir"
cp "${docs[@]}" packaging/linux/hushbox.desktop "$work/$linux_dir/"
cp "${docs[@]}" "$work/$windows_dir/"
# Uploading an artifact drops the executable bit, so set the modes here.
chmod 644 "$work/$linux_dir"/* "$work/$windows_dir"/*
for program in hushbox-daemon hushbox-viewer; do
  install -m 755 "$linux/$program" "$work/$linux_dir/$program"
  install -m 755 "$linux/$program" "$out/$program-$version-$linux_target"
  install -m 755 "$windows/$program.exe" "$work/$windows_dir/$program.exe"
  install -m 755 "$windows/$program.exe" "$out/$program-$version-$windows_target.exe"
done
tar -C "$work" --sort=name --owner=0 --group=0 --numeric-owner \
  -czf "$out/$linux_dir.tar.gz" "$linux_dir"
(cd "$work" && zip -qrX "$out/$windows_dir.zip" "$windows_dir")

cd "$out"
sha256sum hushbox-* > SHA256SUMS
[ "$(wc -l < SHA256SUMS)" -eq 6 ]
sha256sum --check --strict --quiet SHA256SUMS
