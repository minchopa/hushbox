#!/usr/bin/env python3
"""New-mail notifications of the debug build, end to end, on a virtual screen:
mock mail, a bus of its own and a pretend notification server.
Needs Xvnc, dbus-run-session, python3-gi. Usage: notify.py [folder for the screenshots]"""
import ctypes
import os
import pathlib
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor

here = pathlib.Path(__file__).resolve()
target = here.parents[3] / "target/debug"
daemon = target / "hushbox-daemon"
BUS = """<busconfig><type>session</type><listen>unix:path=%s/run/bus</listen>
<policy context="default"><allow send_destination="*" eavesdrop="true"/>
<allow eavesdrop="true"/><allow own="*"/></policy></busconfig>"""

if "HBX_T" not in os.environ:
    for path in (daemon, target / "hushbox-viewer"):
        path.exists() or sys.exit(f"build first: {path}")
    for tool in ("Xvnc", "dbus-run-session"):
        shutil.which(tool) or sys.exit(f"missing: {tool}")
    shots = pathlib.Path(sys.argv[1] if len(sys.argv) > 1 else tempfile.mkdtemp()).resolve()
    shots.mkdir(parents=True, exist_ok=True)

    def run(part):
        """Runs one part with a screen, bus and folders of its own."""
        T = tempfile.mkdtemp(prefix="hbx.", dir="/tmp")
        os.mkdir(T + "/run", 0o700)
        pathlib.Path(T, "bus.conf").write_text(BUS % T)
        # Inherited settings could name another viewer, server or folder.
        env = {k: v for k, v in os.environ.items()
               if not k.startswith("HUSHBOX_") and k not in ("WAYLAND_DISPLAY", "DISPLAY")}
        env.update(HBX_PART=part, HBX_T=T, HBX_SHOTS=str(shots), HUSHBOX_TEST_DIR=T + "/t",
                   GDK_BACKEND="x11", XDG_RUNTIME_DIR=T + "/run", XDG_CONFIG_HOME=T + "/c",
                   XDG_DATA_HOME=T + "/d", XDG_CACHE_HOME=T + "/cache", XDG_STATE_HOME=T + "/state")
        try:
            return subprocess.run(["timeout", "80", "dbus-run-session", f"--config-file={T}/bus.conf",
                                   "--", sys.executable, str(here)], env=env, text=True,
                                  stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        finally:
            shutil.rmtree(T, ignore_errors=True)

    with ThreadPoolExecutor() as pool:
        results = list(pool.map(run, ("modes", "inbox", "settings")))
    for result in results:
        print(result.stdout, end="")
    print(f"== look at the screenshots in {shots}")
    sys.exit(any(result.returncode for result in results))

import warnings  # noqa: E402

from gi.repository import Gio, GLib  # noqa: E402

warnings.simplefilter("ignore", DeprecationWarning)

T, SHOTS = pathlib.Path(os.environ["HBX_T"]), os.environ["HBX_SHOTS"]
loop = GLib.MainContext.default()
shown, markup, fails, processes = [], True, 0, []
XML = """<node><interface name="org.freedesktop.Notifications">
<method name="GetCapabilities"><arg type="as" direction="out"/></method>
<method name="GetServerInformation"><arg type="s" direction="out"/><arg type="s" direction="out"/>
<arg type="s" direction="out"/><arg type="s" direction="out"/></method>
<method name="Notify"><arg type="s" direction="in"/><arg type="u" direction="in"/><arg type="s" direction="in"/>
<arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="as" direction="in"/>
<arg type="a{sv}" direction="in"/><arg type="i" direction="in"/><arg type="u" direction="out"/></method>
<method name="CloseNotification"><arg type="u" direction="in"/></method>
<signal name="ActionInvoked"><arg type="u"/><arg type="s"/></signal></interface></node>"""


def serve(_bus, _sender, _path, _iface, method, args, call):
    if method == "GetCapabilities":
        caps = ["body", "actions"] + (["body-markup"] if markup else [])
        call.return_value(GLib.Variant("(as)", (caps,)))
    elif method == "GetServerInformation":
        call.return_value(GLib.Variant("(ssss)", ("pretend", "x", "1", "1.2")))
    elif method == "Notify":
        _app, replaces, _icon, title, body, actions = args.unpack()[:6]
        shown.append(dict(id=len(shown) + 1, replaces=replaces, title=title, body=body,
                          actions=actions, at=time.monotonic()))
        call.return_value(GLib.Variant("(u)", (len(shown),)))
    else:
        call.return_value(None)


bus = Gio.bus_get_sync(Gio.BusType.SESSION)
bus.register_object("/org/freedesktop/Notifications",
                    Gio.DBusNodeInfo.new_for_xml(XML).interfaces[0], serve, None, None)
Gio.bus_own_name_on_connection(bus, "org.freedesktop.Notifications", 0, None, None)


def wait(test, seconds=12):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        while loop.pending():
            loop.iteration(False)
        if test():
            return True
        time.sleep(0.02)
    return False


def check(name, ok, detail=""):
    global fails
    fails += not ok
    print(f"{'PASS' if ok else 'FAIL'}  {name}" + (f": {detail}" if detail else ""), flush=True)
    return ok


def start(config, *args):
    """Starts the daemon with empty data folders and this config file."""
    shutil.rmtree(T / "t", ignore_errors=True)
    (T / "t/config").mkdir(parents=True)
    (T / "t/config/config-mock.toml").write_text(config)
    shown.clear()
    with open(T / "log", "w") as log:
        process = subprocess.Popen([daemon, "--mock", *args], stdout=log, stderr=log)
    processes.append(process)
    return process


def stop(process):
    process.send_signal(signal.SIGTERM)
    return process.wait(10)


def log():
    return (T / "log").read_text()


def helpers():
    """Viewers and WebKit helpers of this run, found by their environment."""
    found = {}
    mine = f"HUSHBOX_TEST_DIR={T}/t".encode()
    for path in pathlib.Path("/proc").glob("[0-9]*"):
        try:
            name = (path / "comm").read_text().strip()
            if name.startswith(("hushbox-viewer", "WebKit")) \
                    and mine in (path / "environ").read_bytes().split(b"\0"):
                found[int(path.name)] = name
        except OSError:
            pass
    return found


def pss(pids):
    total = 0
    for pid in pids:
        try:
            text = pathlib.Path(f"/proc/{pid}/smaps_rollup").read_text()
            total += int(text.split("\nPss:")[1].split()[0])
        except (OSError, IndexError):
            pass
    return total / 1024


def x11(action, arg):
    return subprocess.run([sys.executable, here.with_name("x11.py"), action, arg],
                          stderr=subprocess.DEVNULL).returncode == 0


def show(note):
    return repr((note["title"], note["body"]))


def click(note):
    bus.emit_signal(None, "/org/freedesktop/Notifications", "org.freedesktop.Notifications",
                    "ActionInvoked", GLib.Variant("(us)", (note["id"], "default")))


def modes():
    global markup
    for mode, markup_on in (("full", True), ("full", False), ("subject", True), ("hidden", True)):
        markup = markup_on
        process = start(f'poll_secs = 2\nnotification_preview = "{mode}"\n')
        name = mode + ("" if markup_on else ", server without markup")
        if not check(f"{name}: both accounts notify", wait(lambda: len(shown) >= 2), log()[-300:] if len(shown) < 2 else ""):
            stop(process)
            continue
        print("      " + show(shown[0]))
        # A title is never read as HTML, so a tag in a name stays as it was typed.
        title, body = shown[0]["title"], shown[0]["body"]
        text = title + body
        check(f"{name}: hostile mail is plain text",
              "<" not in body and not any(bad in text for bad in ("script", "\u202e", "\n\n")))
        has = [word in text for word in ("sender", "Mock message 2", "text &")]
        want = dict(full=[True] * 3, subject=[True, True, False], hidden=[False] * 3)[mode]
        check(f"{name}: shows what it should", has == want, "" if has == want else str(has))
        check(f"{name}: '&' is escaped only for markup", ("&amp;" in text) == (markup_on and mode == "full"))
        if mode == "hidden":
            check("hidden: no account either", "@" not in text and "u/" not in text)
        time.sleep(2.5)
        wait(lambda: False, 0.1)
        check(f"{name}: each mail notifies once", len(shown) == 2, str(len(shown)))
        check(f"{name}: no mail text in the log", "Mock message" not in log() and "sender" not in log())
        rss = int(pathlib.Path(f"/proc/{process.pid}/status").read_text().split("VmRSS:")[1].split()[0])
        print(f"      daemon memory (debug build): {rss} kB")
        check(f"{name}: daemon ends cleanly", stop(process) == 0)
    process = start("poll_secs = 2\nnotifications = false\n")
    wait(lambda: False, 6)
    check("notifications off: nothing is shown", "new_mail=" in log() and not shown)
    stop(process)


def pointer():
    """Returns a function that clicks at a place of the screen."""
    x, xtst = ctypes.CDLL("libX11.so.6"), ctypes.CDLL("libXtst.so.6")
    x.XOpenDisplay.restype = ctypes.c_void_p
    display = ctypes.c_void_p(x.XOpenDisplay(None))

    def press(px, py):
        xtst.XTestFakeMotionEvent(display, -1, px, py, 0)
        for down in (1, 0):
            x.XSync(display, 0)
            time.sleep(0.1)
            xtst.XTestFakeButtonEvent(display, 1, down, 0)
        x.XSync(display, 0)
    return x, xtst, display, press


def inbox():
    """A notification of one mail opens that mail; in the list a mail opens Gmail."""
    process = start("poll_secs = 2\ngrace_secs = 3\n")
    if not check("new mail notifies", wait(lambda: shown)):
        return stop(process)
    check("no window process runs before", not helpers())
    click(shown[0])
    check("a click on the notification of one mail opens that mail",
          wait(lambda: "command=OpenMail" in log() and "mail=true" in log() and "spawning->visible" in log()),
          "" if "command=OpenMail" in log() else log()[-300:])
    check("and no list with it", "inbox_open" not in log())
    check("the daemon ends cleanly", stop(process) == 0)
    check("nothing is left", wait(lambda: not helpers(), 5))

    process = start("poll_secs = 2\ngrace_secs = 3\n", "--show")
    begin = time.monotonic()
    check("--show shows the list", wait(lambda: x11("visible", "Hushbox")),
          f"{time.monotonic() - begin:.1f} s from nothing")
    wait(lambda: shown)
    time.sleep(2)
    check("screenshot inbox.png", x11("shot", SHOTS + "/inbox.png"))
    only_list = helpers()
    check("the list runs no WebView", set(only_list.values()) == {"hushbox-viewer"},
          f"{pss(only_list):.0f} MB")
    press = pointer()[3]
    # Without a window manager the window is at 0,0. Look at inbox.png if the
    # layout changed and this misses the button of the first mail.
    press(712, 75)
    check("a click on a mail opens it in Gmail",
          wait(lambda: "mail=true" in log() and "spawning->visible" in log()))
    time.sleep(2)
    check("screenshot inbox-gmail.png", x11("shot", SHOTS + "/inbox-gmail.png"))
    print(f"      with Gmail: {pss(helpers()):.0f} MB")
    check("no mail or account in the log", not any(t in log() for t in ("Mock", "example.invalid")))
    check("the daemon ends cleanly", stop(process) == 0)
    check("nothing is left", wait(lambda: not helpers(), 5))


def settings():
    x, xtst, display, press = pointer()
    process = start("poll_secs = 600\n", "--settings")
    if not check("the settings window opens", wait(lambda: "settings_open pid=" in log())):
        return stop(process)
    time.sleep(2)
    check("screenshot settings.png", x11("shot", SHOTS + "/settings.png"))
    # The mock mail notifies by itself; only the invented one counts here.
    # Without a window manager the window is at 0,0. Look at settings.png if
    # the layout changed and this misses the button.
    samples = lambda: [n for n in shown if "회의" in n["title"] + n["body"]]
    press(440, 601)
    check("the button shows one sample", wait(lambda: len(samples()) == 1, 4),
          show(samples()[0]) if samples() else "")
    press(440, 601)
    check("a second press replaces it",
          wait(lambda: len(samples()) == 2, 4) and samples()[1]["replaces"] == samples()[0]["id"])
    config = T / "t/config/config-mock.toml"
    x.XSetInputFocus(display, ctypes.c_ulong(1), 1, ctypes.c_ulong(0))  # PointerRoot
    for mode in ("subject", "hidden"):
        press(440, 533)
        time.sleep(0.6)
        for key in (b"Down", b"Return"):
            code = x.XKeysymToKeycode(display, ctypes.c_ulong(x.XStringToKeysym(key)))
            for down in (1, 0):
                xtst.XTestFakeKeyEvent(display, code, down, 0)
            x.XSync(display, 0)
            time.sleep(0.2)
        check(f"choosing '{mode}' is saved",
              wait(lambda: f'notification_preview = "{mode}"' in config.read_text(), 4))
        before = len(shown)
        press(440, 601)
        check(f"the button follows '{mode}'", wait(lambda: len(shown) > before, 4)
              and "목요일" not in shown[-1]["body"]
              and ("회의" in shown[-1]["body"]) == (mode == "subject"),
              show(shown[-1]))
    time.sleep(0.5)
    check("screenshot settings-after.png", x11("shot", SHOTS + "/settings-after.png"))
    stop(process)


with open(T / "display", "w") as out, open(T / "x.log", "w") as err:
    screen = subprocess.Popen(["Xvnc", "-displayfd", "1", "-SecurityTypes", "None", "-rfbunixpath",
                               f"{T}/vnc", "-rfbport", "-1", "-geometry", "1300x950"],
                              stdout=out, stderr=err)
try:
    wait(lambda: (T / "display").read_text().strip())
    os.environ["DISPLAY"] = ":" + (T / "display").read_text().strip()
    print(f"== {os.environ['HBX_PART']}")
    globals()[os.environ["HBX_PART"]]()
finally:
    for process in processes:
        process.poll() is None and process.kill()
    screen.terminate()
print(f"== {os.environ['HBX_PART']}: {fails} failed")
sys.exit(1 if fails else 0)
