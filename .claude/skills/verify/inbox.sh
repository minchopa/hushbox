#!/usr/bin/env bash
# The light inbox window on a GNOME Wayland desktop of its own: time, memory,
# dock, and what happens when a process is killed or the daemon hangs.
# Needs gnome-shell. Usage: inbox.sh
set -u
root=$(cd "$(dirname "$0")/../../.." && pwd)
if [ -z "${HBX_T:-}" ]; then
  for f in debug release; do [ -x "$root/target/$f/hushbox-viewer" ] || { echo "build first: $f" >&2; exit 1; }; done
  for c in gnome-shell dbus-run-session gdbus; do command -v $c > /dev/null || { echo "missing: $c" >&2; exit 1; }; done
  for v in $(compgen -e HUSHBOX_); do unset "$v"; done
  unset DISPLAY WAYLAND_DISPLAY DBUS_SESSION_BUS_ADDRESS XAUTHORITY
  part() { # release|debug: a desktop with folders of its own
    local T rc; T=$(mktemp -d /tmp/hbg.XXXXXX); mkdir -m 700 "$T/run"; mkdir -p "$T/home" "$T/d/applications"
    sed 's|^Exec=.*|Exec=/bin/true|' "$root/packaging/linux/hushbox.desktop" > "$T/d/applications/hushbox.desktop"
    HBX_T=$T HBX_PART=$1 HOME=$T/home XDG_RUNTIME_DIR=$T/run XDG_CONFIG_HOME=$T/c XDG_DATA_HOME=$T/d \
      XDG_CACHE_HOME=$T/k XDG_STATE_HOME=$T/s GSETTINGS_BACKEND=memory HUSHBOX_NO_NOTIFY=1 \
      timeout -k 3 80 dbus-run-session -- "$root/.claude/skills/verify/inbox.sh" 2>&1 | grep -aE '^(PASS|FAIL|==|  )'
    rc=${PIPESTATUS[0]}; fusermount3 -u "$T/run/doc" 2> /dev/null; rm -rf "$T"; return "$rc"
  }
  part release & a=$!; part debug > >(cat) & b=$!
  wait $a; ra=$?; wait $b; rb=$?; exit $((ra | rb))
fi
T=$HBX_T
gnome-shell --headless --unsafe-mode --wayland --no-x11 --wayland-display hbg-0 --virtual-monitor 1300x950 > "$T/shell.log" 2>&1 &
shell=$! pid= fails=0
trap '[ -n "$pid" ] && kill -9 "$pid" 2>/dev/null; kill $shell; wait 2>/dev/null' EXIT
export WAYLAND_DISPLAY=hbg-0 GDK_BACKEND=wayland XDG_SESSION_TYPE=wayland
js() { gdbus call --session -d org.gnome.Shell -o /org/gnome/Shell -m org.gnome.Shell.Eval "$1" 2> /dev/null; }
for _ in $(seq 80); do [[ $(js 1) == "(true"* ]] && break; sleep 0.25; done; sleep 2

W='global.get_window_actors().map(a=>a.meta_window)'
LIST="$W.filter(w=>w.get_wm_class()=='hushbox')" GMAIL="$W.filter(w=>w.get_wm_class()=='hushbox-viewer')"
check() { local name=$1; shift; if "$@"; then echo "PASS  $name"; else echo "FAIL  $name"; fails=$((fails + 1)); fi; }
true_in() { # milliseconds, expression: waits for it and prints the time taken
  local start; start=$(date +%s%N)
  until [[ $(js "$2") == *true\'* ]]; do [ $((($(date +%s%N) - start) / 1000000)) -gt "$1" ] && return 1; done
  echo "  took $((($(date +%s%N) - start) / 1000000)) ms (limit $1)"
}
active="$LIST.some(w=>w.has_focus()&&!w.minimized)"
seen() { # waits for the text in the log, then empties the log
  for _ in $(seq 60); do
    grep -aq -- "$1" "$T/log" && { cat "$T/log" >> "$T/log.all"; : > "$T/log"; return 0; }; sleep 0.25
  done; return 1
}
of_run() { for f in /proc/[0-9]*; do grep -qsz "^HBX_T=$T\$" "$f/environ" && grep -qsE 'hushbox-viewer|WebKit' "$f/comm" && echo "${f#/proc/}"; done; }
memory() { # MB of the daemon (RSS: it hides its PSS) and of all window processes (PSS)
  local kb p; kb=$(awk '/VmRSS/{print $2}' "/proc/$pid/status")
  for p in $(of_run); do kb=$((kb + $(awk '/^Pss:/{print $2}' "/proc/$p/smaps_rollup" 2> /dev/null || echo 0))); done
  echo $((kb / 1024))
}
below() { local m; m=$(memory); echo "  $m MB (limit $1)"; [ "$m" -le "$1" ]; }
start() { : > "$T/log"; "$bin" --mock "$@" >> "$T/log" 2>&1 & pid=$!; }
again() { "$bin" --mock "$@" > /dev/null 2>&1; }
close_gmail() { # clicks the button; its place is counted from the lower left corner
  js "$GMAIL.forEach(w=>w.minimize())" > /dev/null; sleep 0.5 # they cover the list
  js "$LIST[0].activate(global.display.get_current_time_roundtrip())" > /dev/null; sleep 1
  local at='imports.gi.GLib.get_monotonic_time()' step
  js "global.hbx??=imports.gi.Clutter.get_default_backend().get_default_seat().create_virtual_device(0);1" > /dev/null
  for step in "notify_absolute_motion($at,r.x+70,r.y+r.height-109)" "notify_button($at,1,1)" "notify_button($at,1,0)"; do
    js "(()=>{const r=$LIST[0].get_frame_rect();global.hbx.$step})()" > /dev/null; sleep 0.3
  done
  check "the button \"Gmail 닫기\" answers" seen inbox_close_gmail
}
bin=$root/target/$HBX_PART/hushbox-daemon

echo "== $HBX_PART"
if [ "$HBX_PART" = debug ]; then start --show --grace-secs 4; else start --show; fi
check "the list opens" true_in 3000 "$active"
check "new mail comes in" seen new_mail=1; sleep 3
if [ "$HBX_PART" = release ]; then
  check "daemon and list stay below 50 MB" below 50
  check "the dock knows it as Hushbox" true_in 500 \
    "$LIST.every(w=>imports.gi.Shell.WindowTracker.get_default().get_window_app(w).get_id()=='hushbox.desktop')"
  js "$LIST[0].delete(global.get_current_time())" > /dev/null
  check "closing it minimizes it" true_in 1000 "$LIST.length==1&&$LIST[0].minimized"
  kill -STOP "$pid"
  js "$LIST[0].activate(global.get_current_time())" > /dev/null
  check "a click in the dock brings it back while the daemon hangs" true_in 500 "$active"
  js "$LIST[0].minimize()" > /dev/null; kill -CONT "$pid"; sleep 1
  again; check "so does a second start" true_in 1000 "$active"
  kill -9 "$(of_run | head -1)"; check "the daemon notices a killed list" seen inbox_closed
  again; check "and opens a new one" true_in 3000 "$active"
  check "no mail or account in the log" sh -c "! grep -aqE 'Mock|example.invalid' '$T/log' '$T/log.all'"
  kill -9 "$pid"; wait "$pid" 2> /dev/null; pid=; sleep 1
  check "a killed daemon leaves no window" test -z "$(of_run)"
else
  again --gmail; check "Gmail opens beside it" seen 'spawning->visible'; sleep 4
  echo "  with Gmail: $(memory) MB"
  again 'mailto:b@example.invalid'; check "a draft opens too" true_in 5000 "$GMAIL.length==2"
  js "$GMAIL.forEach(w=>w.minimize())" > /dev/null; sleep 7
  check "minimized windows stay" true_in 500 "$GMAIL.length==2&&$GMAIL.every(w=>w.minimized)"
  again --gmail; check "asking for Gmail brings it back" true_in 2000 "$GMAIL.length==2&&$GMAIL.some(w=>!w.minimized)"
  close_gmail
  check "\"Gmail 닫기\" hides Gmail and brings the draft up" true_in 2000 "$GMAIL.length==1&&!$GMAIL[0].minimized"
  sleep 7; check "the draft is not closed" true_in 500 "$GMAIL.length==1"
  check "and no wait has started" sh -c "! grep -aq 'visible->grace' '$T/log'"
  js "$GMAIL[0].delete(global.get_current_time())" > /dev/null
  check "Gmail ends after the draft is closed" seen 'stopping->idle'
  again --gmail; check "Gmail opens again" seen 'spawning->visible'; sleep 2
  close_gmail; check "\"Gmail 닫기\" alone ends it after the wait" seen 'stopping->idle'
  check "the list is still there" true_in 500 "$LIST.length==1"
  check "the memory is free again (debug build)" below 75
  again --settings; check "the settings open" seen settings_open; sleep 2
  js "$GMAIL[0].minimize()" > /dev/null; sleep 1; again --settings
  check "asking again brings them back" true_in 2000 "$GMAIL.length==1&&!$GMAIL[0].minimized"
  kill -TERM "$pid"; check "the daemon ends cleanly" wait "$pid"; pid=
  check "nothing is left" test -z "$(of_run)"
fi
echo "== $HBX_PART: $fails failed"
[ "$fails" -eq 0 ]
