#!/usr/bin/env bash
# Signs <dir>/SHA256SUMS with the unencrypted minisign secret key in
# $MINISIGN_SECRET_KEY (the whole key file). The key only touches a private
# temporary file and is never printed.
# Usage: MINISIGN_SECRET_KEY=... scripts/release_sign.sh <dir> <version>
set -euo pipefail
if [ -z "${MINISIGN_SECRET_KEY:-}" ]; then
  echo "MINISIGN_SECRET_KEY is not set" >&2
  exit 1
fi
umask 077
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
printf '%s\n' "$MINISIGN_SECRET_KEY" > "$work/key"
unset MINISIGN_SECRET_KEY
minisign -S -s "$work/key" -m "$1/SHA256SUMS" -x "$1/SHA256SUMS.minisig" \
  -t "hushbox $2" < /dev/null > /dev/null
chmod 644 "$1/SHA256SUMS.minisig"
