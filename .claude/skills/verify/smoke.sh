#!/usr/bin/env bash
# Runs a release-style daemon on mock data, apart from an installed Hushbox,
# and tries to break it. Usage: smoke.sh [path to hushbox-daemon]
set -u
cd "$(dirname "$0")/../../.." || exit 1
bin=$(realpath "${1:-target/release/hushbox-daemon}")
[ -x "$bin" ] || { echo "build first: $bin" >&2; exit 1; }

# Inherited settings could name another viewer, server or folder.
for v in $(compgen -e HUSHBOX_); do unset "$v"; done
# A short path: a Unix socket path must stay below 108 bytes.
T=$(mktemp -d /tmp/hbx.XXXXXX)
export XDG_CONFIG_HOME=$T/c XDG_DATA_HOME=$T/d XDG_CACHE_HOME=$T/cache XDG_RUNTIME_DIR=$T/r HUSHBOX_NO_NOTIFY=1
# No session bus and no display: nothing reaches the real tray or screen.
unset DBUS_SESSION_BUS_ADDRESS DISPLAY WAYLAND_DISPLAY
mkdir -m 700 "$T/r"
conf=$T/c/hushbox/config-mock.toml sock=$T/r/hushbox/daemon.sock
pid= fails=0
stop() { [ -n "$pid" ] && kill -9 "$pid" 2>/dev/null; wait "$pid" 2>/dev/null; pid=; }
trap 'stop; rm -rf "$T"' EXIT

check() { # name, command...
  local name=$1; shift
  if "$@"; then echo "PASS  $name"; else echo "FAIL  $name"; fails=$((fails + 1)); fi
}
seen() { # text: waits up to 10 s for it in the log
  for _ in $(seq 40); do grep -q -- "$1" "$T/log" && return 0; sleep 0.25; done
  tail -5 "$T/log"; return 1
}
start() { # daemon arguments
  "$bin" --mock "$@" > "$T/log" 2>&1 & pid=$!
  seen 'ready pid='
}
alive() { kill -0 "$pid" 2>/dev/null; }
send() { # python expression for the raw bytes to write to the socket
  python3 - "$sock" "$1" <<'PY'
import json, socket, struct, sys
def frame(v, msg):
    body = json.dumps({"v": v, "msg": msg}).encode()
    return struct.pack("<I", len(body)) + body
s = socket.socket(socket.AF_UNIX); s.settimeout(3); s.connect(sys.argv[1])
s.sendall(eval(sys.argv[2])); s.shutdown(socket.SHUT_WR)
try: s.recv(64)
except OSError: pass
PY
}
# Must exit with an error instead of running. Each case has folders of its own,
# so the cases run side by side (three at a time).
refuses() { # name, setup command (sees $dir, $conf and $sock), daemon arguments...
  while [ "$(jobs -rp | wc -l)" -ge 3 ]; do wait -n; done
  n=$((n + 1)); refuse_case "$T/$n" "$@" > "$T/$n.result" 2>&1 &
}
refuse_case() {
  local dir=$1 name=$2 setup=$3 p rc before; shift 3
  trap - EXIT
  export XDG_CONFIG_HOME=$dir/c XDG_DATA_HOME=$dir/d XDG_RUNTIME_DIR=$dir/r
  conf=$dir/c/hushbox/config-mock.toml sock=$dir/r/hushbox/daemon.sock
  mkdir -p "$dir/c/hushbox" "$dir/r/hushbox" "$dir/other"; chmod -R 700 "$dir"
  eval "$setup"
  before=$(cat "$conf" "$sock" 2>/dev/null)
  "$bin" --mock "$@" > "$dir/log" 2>&1 & p=$!
  for _ in $(seq 100); do
    kill -0 "$p" 2>/dev/null || break
    if grep -q 'ready pid=' "$dir/log"; then
      kill -9 "$p"; echo "FAIL  $name (it started)"; return
    fi
    sleep 0.1
  done
  kill -9 "$p" 2>/dev/null && { echo "FAIL  $name (it hangs)"; return; }
  wait "$p"; rc=$?
  if [ ! -s "$dir/log" ]; then echo "FAIL  $name (no reason given)"
  elif [ "$rc" -eq 0 ] || grep -q panicked "$dir/log"; then echo "FAIL  $name (exit $rc)"
  elif [ "$before" != "$(cat "$conf" "$sock" 2>/dev/null)" ]; then echo "FAIL  $name (file changed)"
  else echo "PASS  $name"; fi
}

echo "== normal run"
check "starts" start
check "finds both mock accounts" seen 'accounts=2'
check "socket is private" test "$(stat -c %a "$sock" "$T/r/hushbox" | xargs)" = "600 700"
sleep 4
rss=$(awk '/VmRSS/{print $2}' "/proc/$pid/status")
check "idle memory at most 25 MiB (RSS ${rss} kB)" test "$rss" -le 25600

echo "== strange input"
for bytes in 'b"garbage"' 'b"\xff\xff\xff\xff"' 'struct.pack("<I", 100) + b"{"' \
  'struct.pack("<I", 0)' 'frame(99, {"type": "show"})' 'frame(1, {"type": "nope"})' \
  'frame(1, {"type": "quit_request"})' \
  'frame(1, {"type": "settings_change", "change": {"key": "grace_secs", "value": 10}})'; do
  send "$bytes"
  check "survives $bytes" alive
done
send 'frame(1, {"type": "hello", "proto": 1, "token": [0]*32, "account_id": "main", "mode": "view"})'
check "rejects a wrong token" seen ipc_auth_rejected
check "settings unchanged" test ! -e "$conf"

echo "== interruption"
check "second start hands over and exits" sh -c "'$bin' --mock | grep -q existing_instance_show_sent"
sleep 0.5
check "first daemon still runs" alive
kill -9 "$pid"; wait "$pid" 2>/dev/null
check "restarts over the socket a killed daemon left" start
check "--quit ends the running daemon" sh -c "'$bin' --quit | grep -q was_running=true"
check "the daemon ends with success" wait "$pid"
pid=
check "--quit without a daemon is no error" sh -c "'$bin' --quit | grep -q was_running=false"
check "starts again after --quit" start
kill -TERM "$pid"
check "SIGTERM ends it cleanly" wait "$pid"
pid=
check "socket is removed" test ! -e "$sock"

echo "== boundaries (must refuse to start and leave the file alone)"
n=0
for text in 'grace_secs = 0' 'poll_secs = 0' 'grace_secs = -1' 'grace_secs = ' \
  'grace_secs = 18446744073709551616'; do
  refuses "config: $text" "echo '$text' > \"\$conf\""
done
refuses "--after-update junk" : --after-update junk
refuses "symlinked socket folder" 'rmdir "$dir/r/hushbox"; ln -s "$dir/other" "$dir/r/hushbox"'
refuses "normal file at the socket path" 'echo x > "$sock"'
for args in '--grace-secs 0' '--grace-secs abc' '--grace-secs 86401' \
  '--grace-secs 99999999999999999999' '--grace-secs' '--no-such-option' \
  '--account' '--account --show'; do
  # shellcheck disable=SC2086
  refuses "$args" : $args
done
wait
cat "$T"/*.result
fails=$((fails + $(cat "$T"/*.result | grep -c '^FAIL')))

echo "== $fails failed"
[ "$fails" -eq 0 ]
