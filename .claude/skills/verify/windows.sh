#!/usr/bin/env bash
# Opens the debug build's windows on a virtual screen, with mock mail, and
# interrupts them. Needs Xvnc, dbus-run-session, python3-gi.
# Usage: windows.sh [folder for the screenshots]
set -u
cd "$(dirname "$0")/../../.." || exit 1
# Inherited settings could name another viewer, server or folder.
for v in $(compgen -e HUSHBOX_); do unset "$v"; done
here=$PWD/.claude/skills/verify bin=$PWD/target/debug/hushbox-daemon
for f in "$bin" "${bin%daemon}viewer"; do [ -x "$f" ] || { echo "build first: $f" >&2; exit 1; }; done
for c in Xvnc dbus-run-session; do command -v $c > /dev/null || { echo "missing: $c" >&2; exit 1; }; done

part() { # gmail|settings|draft: runs it with a bus and runtime folder of its own
  local T rc; T=$(mktemp -d /tmp/hbx.XXXXXX); mkdir -m 700 "$T/run"
  # This bus starts no services, so nothing reaches the real tray,
  # notifications, keyring or portals.
  cat > "$T/bus.conf" <<XML
<busconfig><type>session</type><listen>unix:path=$T/run/bus</listen>
<policy context="default"><allow send_destination="*" eavesdrop="true"/>
<allow eavesdrop="true"/><allow own="*"/></policy></busconfig>
XML
  HBX_PART=$1 HBX_T=$T HBX_SHOTS=$shots XDG_RUNTIME_DIR=$T/run \
    timeout 80 dbus-run-session --config-file="$T/bus.conf" -- "$here/windows.sh" 2>&1
  rc=$?; rm -rf "$T"; return $rc
}
if [ -z "${HBX_PART:-}" ]; then
  shots=${1:-$(mktemp -d)}; mkdir -p "$shots"; shots=$(realpath "$shots")
  part gmail & a=$!; part settings > "$shots/settings.log" & b=$!
  part draft > "$shots/draft.log" & d=$!
  wait $a; ra=$?; wait $b; rb=$?; wait $d; rd=$?
  cat "$shots/settings.log" "$shots/draft.log"; rm "$shots/settings.log" "$shots/draft.log"
  echo "== look at the screenshots in $shots"
  exit $((ra | rb | rd))
fi
T=$HBX_T

export HUSHBOX_TEST_DIR=$T/t HUSHBOX_NO_NOTIFY=1 GDK_BACKEND=x11
# HUSHBOX_TEST_DIR moves only Hushbox's own files; Tauri, GTK and WebKit follow these.
export XDG_CONFIG_HOME=$T/c XDG_DATA_HOME=$T/d XDG_CACHE_HOME=$T/cache XDG_STATE_HOME=$T/state
unset WAYLAND_DISPLAY
pid= xpid= fails=0
stop() { [ -n "$pid" ] && kill -9 "$pid" 2>/dev/null; wait "$pid" 2>/dev/null; pid=; }
trap 'stop; [ -n "$xpid" ] && kill "$xpid"; sleep 0.5' EXIT
Xvnc -displayfd 3 -SecurityTypes None -rfbunixpath "$T/vnc" -rfbport -1 -geometry 1300x950 \
  3> "$T/display" > "$T/x.log" 2>&1 & xpid=$!
for _ in $(seq 40); do [ -s "$T/display" ] && break; sleep 0.25; done
DISPLAY=:$(cat "$T/display"); export DISPLAY

check() {
  local name=$1; shift
  if "$@"; then echo "PASS  $name"; else echo "FAIL  $name"; fails=$((fails + 1)); fi
}
start() { : > "$T/log"; "$bin" --mock "$@" >> "$T/log" 2>&1 & pid=$!; }
seen() { # text [seconds]: waits for it in the log, then empties the log
  for _ in $(seq $((${2:-10} * 4))); do
    grep -q -- "$1" "$T/log" && { cat "$T/log" >> "$T/log.all"; : > "$T/log"; return 0; }; sleep 0.25
  done
  tail -5 "$T/log"; return 1
}
# Viewers and WebKit helpers of this run, found by their environment.
helpers() { grep -lsz "^HUSHBOX_TEST_DIR=$HUSHBOX_TEST_DIR\$" /proc/[0-9]*/environ |
  cut -d/ -f3 | while read -r p; do grep -sH . "/proc/$p/comm"; done | grep -E 'hushbox-viewer|WebKit'; }
gone() { for _ in $(seq 20); do helpers > /dev/null || return 0; sleep 0.25; done; helpers; return 1; }
running() { for _ in $(seq 40); do [[ $(helpers) == *WebKitWeb* ]] && return 0; sleep 0.25; done; helpers; return 1; }
close() { python3 "$here/x11.py" close "$1"; }
visible() { python3 "$here/x11.py" visible "$1" 2> /dev/null; }
hidden() { ! visible "$1"; }
shot() { python3 "$here/x11.py" shot "$HBX_SHOTS/$1.png"; }
alive() { kill -0 "$pid" 2>/dev/null; }

if [ "$HBX_PART" = gmail ]; then
echo "== close and free the memory"
start --gmail --grace-secs 3
check "Gmail window opens" seen 'spawning->visible'
[ "$fails" -eq 0 ] || exit 1
check "WebKit runs" running; sleep 2; check "screenshot gmail.png" shot gmail
check "asks the window to close" close Hushbox
check "closing starts the grace period" seen 'visible->grace'
"$bin" --mock --gmail > /dev/null 2>&1
check "opening again in the grace period keeps the viewer" seen 'grace->visible'
close Hushbox
check "the viewer ends after the grace period" seen 'stopping->idle'
check "no viewer or WebKit process is left" gone

echo "== interruption"
"$bin" --mock --gmail > /dev/null 2>&1; check "opens again" seen 'spawning->visible'
kill -9 "$(helpers | grep viewer | head -1 | cut -d/ -f3)"
check "a killed viewer returns to idle" seen '\->idle'
check "the daemon still runs" alive
"$bin" --mock --gmail > /dev/null 2>&1; check "opens after the crash" seen 'spawning->visible'
kill -9 "$pid"; wait "$pid" 2>/dev/null
check "a killed daemon leaves no viewer behind" gone
elif [ "$HBX_PART" = draft ]; then
draft='새 메일 - Hushbox'
echo "== a mailto link opens only a draft"
start --grace-secs 3 --show 'mailto:a@example.invalid?subject=1%2B1&attach=/etc/passwd'
check "the viewer starts" seen 'spawning->visible'
[ "$fails" -eq 0 ] || exit 1
sleep 3
check "the draft is on screen" visible "$draft"
check "the main window is not" hidden Hushbox
check "screenshot draft.png" shot draft
check "an open draft keeps the viewer" sh -c "! grep -q 'visible->grace' '$T/log'"
close "$draft"
check "closing the draft starts the grace period" seen 'visible->grace'
"$bin" --mock 'mailto:b@example.invalid' > /dev/null 2>&1
check "another link in the grace period keeps the viewer" seen 'grace->visible'
sleep 1; "$bin" --mock --gmail > /dev/null 2>&1; sleep 1
check "a plain start shows the main window too" visible Hushbox
close Hushbox; sleep 4
check "the draft stays when the main window closes" visible "$draft"
check "and keeps the viewer" sh -c "! grep -q 'grace' '$T/log'"
close "$draft"
check "the viewer ends after the last window" seen 'stopping->idle'
check "nothing is left" gone
echo "== many links at once while the viewer starts, then a plain start"
for i in 1 2 3; do "$bin" --mock "mailto:$i@example.invalid" > /dev/null 2>&1; done
"$bin" --mock --gmail > /dev/null 2>&1
check "opens" seen 'spawning->visible'; sleep 3
check "the main window is on screen" visible Hushbox
check "so is a draft" visible "$draft"
check "no address reaches the log" sh -c "! grep -q 'example.invalid' '$T/log.all'"
kill -9 "$pid"; wait "$pid" 2>/dev/null; check "a killed daemon leaves nothing behind" gone
else
echo "== huge grace period in the config file"
mkdir -p "$HUSHBOX_TEST_DIR/config"
echo 'grace_secs = 9223372036854775807' > "$HUSHBOX_TEST_DIR/config/config-mock.toml"
start --gmail
check "Gmail window opens" seen 'spawning->visible'
[ "$fails" -eq 0 ] || exit 1
sleep 1; close Hushbox
check "closing starts the grace period" seen 'visible->grace'
sleep 1; check "the daemon still runs" alive
stop; check "nothing is left" gone; rm "$HUSHBOX_TEST_DIR/config/config-mock.toml"

echo "== settings window"
start --settings
check "opens" seen 'settings_open pid='
[ "$fails" -eq 0 ] || exit 1
sleep 2; check "screenshot settings.png" shot settings
check "asks it to close" close 'Hushbox 설정'
check "its process ends" seen 'settings_closed'
check "nothing is left" gone
kill -TERM "$pid"; check "SIGTERM ends the daemon cleanly" wait "$pid"; pid=
fi

echo "== $HBX_PART: $fails failed"
[ "$fails" -eq 0 ]
