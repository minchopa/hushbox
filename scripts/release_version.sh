#!/usr/bin/env bash
# Prints the version to release after checking that every place agrees:
# the workspace, src-tauri/tauri.conf.json and, if given, the tag.
# Usage: scripts/release_version.sh [tag]
set -euo pipefail
cd "$(dirname "$0")/.."
workspace=$(sed -n '/^\[workspace.package\]/,/^\[/s/^version = "\(.*\)"$/\1/p' Cargo.toml)
tauri=$(sed -n 's/^  "version": "\(.*\)",$/\1/p' src-tauri/tauri.conf.json)
if ! [[ "$workspace" =~ ^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$ ]]; then
  echo "workspace version '$workspace' is not X.Y.Z" >&2
  exit 1
fi
if [ "$tauri" != "$workspace" ]; then
  echo "tauri.conf.json has version '$tauri', the workspace '$workspace'" >&2
  exit 1
fi
if [ $# -gt 0 ] && [ "$1" != "v$workspace" ]; then
  echo "tag '$1' does not match version '$workspace'" >&2
  exit 1
fi
echo "$workspace"
