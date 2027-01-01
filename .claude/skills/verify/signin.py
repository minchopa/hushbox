#!/usr/bin/env python3
"""Runs the release build against a fake Google and a fake company sign-in.
Every run gets its own network without internet, folders, bus and screen, so
the real account and browser are never touched. Needs bwrap, openssl, Xvnc,
dbus-run-session, libXtst and libproxy for GLib.
Usage: signin.py [scenario ...]
HBX_RELEASE names another folder with the two programs, to compare builds."""
import ctypes
import http.server
import json
import os
import re
import shutil
import socket
import ssl
import struct
import subprocess
import sys
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from urllib.parse import parse_qs, quote, urlsplit

HERE = Path(__file__).resolve()
ROOT = HERE.parents[3]
RELEASE = Path(os.environ.get("HBX_RELEASE", ROOT / "target/release"))
CA_FILE = "/etc/ssl/certs/ca-certificates.crt"
HOSTS = ["mail.google.com", "accounts.google.com", "www.google.com",
         "workspace.google.com", "sso.company.test", "mfa.vendor.test", "evil.test", "plain.test"]

INBOX = "https://mail.google.com/mail/u/0/"
SIGNIN = "https://accounts.google.com/signin"
# Where Google sends a signed-out browser it has seen before, and from where.
ABOUT = "https://workspace.google.com/intl/ko/gmail/"
GATE = "https://accounts.google.com/ServiceLogin?service=mail&passive=1209600&continue=" + quote(INBOX, "")
EVIL = "https://evil.test/login?SAMLRequest=x&RelayState=y"
EVIL_OIDC = "https://evil.test/oidc?client_id=x&redirect_uri=" + quote("https://accounts.google.com/x", "")
USER = "user@company.test"
FEED = (f'<feed xmlns="http://www.w3.org/2005/Atom"><title>Gmail - Inbox for {USER}</title>'
        '<entry><id>tag:1</id><title>Fake</title></entry></feed>')
OWN_ADD = "GET accounts.google.com/AddSession"
# What a mail could link to. Each must end in the external browser.
MAIL_LINKS = [
    ("open", EVIL), ("go", EVIL), ("open", EVIL_OIDC),
    ("open", "http://plain.test/x?SAMLRequest=x"),
    ("open", "https://accounts.google.com/samlredirect?domain=evil.test"),
    ("go", "https://accounts.google.com/samlredirect?domain=evil.test"),
]
MAIL_LINKS_OUT = [EVIL, EVIL, EVIL_OIDC, "http://plain.test/x?SAMLRequest=x", EVIL, EVIL]
COOKIE = "SID=ok; Domain=google.com; Path=/; Secure; HttpOnly"
SAML_PATH = ["GET sso.company.test/start", "GET mfa.vendor.test/step", "POST sso.company.test/done",
             "POST www.google.com/a/company.test/acs", "GET accounts.google.com/finish",
             "GET mail.google.com/mail/u/0/"]

# signed_in: Google already has a session. sso: how the company signs in.
# inbox: what the first inbox page does. mfa: extra step on a company page.
# path: requests that must appear in this order. out: external opens, exactly.
# never: must not be requested. hidden: no window, Google skips its own page.
# log: what the daemon must have written.
# reopen: opens the account again from outside once Gmail is shown; that second
# inbox is slow. feed: Gmail's feed works. fake_feed: the company page stays and
# leaves a feed of its own where the app's script looks for one. ask: the script
# plays the daemon and asks for the feed after this request, or at once. (The
# real daemon would ask on such a page only after 15 minutes.) title: at the end.
# about: Google sends its sign-in on to the page about Gmail, as it does for a
# signed-out browser. "always": also the sign-in that the app opens itself.
# most: how often a request may be made.
# draft: started with a mailto link. "refused": Google never accepts the session
# for the draft. drafts: how often the draft may be requested.
SCENARIOS = {
    # A main window that was never shown still has the name of the program.
    "mailto link with a session": dict(
        title="hushbox-viewer",
        draft=True, signed_in=True, path=["GET mail.google.com/mail/u/0/?draft"], drafts=1, out=[], never="evil.test"),
    "mailto link before a company sign-in": dict(
        draft=True, sso="saml", path=[*SAML_PATH, "GET mail.google.com/mail/u/0/?draft"], drafts=2,
        out=[], never="evil.test"),
    "mailto link that Google keeps sending to the sign-in": dict(
        draft="refused", signed_in=True, sso="saml", drafts=2, out=[], never="company.test",
        path=["GET mail.google.com/mail/u/0/?draft", "GET mail.google.com/mail/u/0/", "GET mail.google.com/mail/u/0/?draft"]),
    "saml sign-in, then mail links": dict(
        sso="saml", inbox=MAIL_LINKS, path=SAML_PATH, out=MAIL_LINKS_OUT, never="evil.test"),
    "oidc sign-in": dict(
        sso="oidc", path=["GET sso.company.test/authorize", "GET accounts.google.com/code",
                          "GET mail.google.com/mail/u/0/"], out=[], never="evil.test"),
    "mail links without a sign-in": dict(
        signed_in=True, inbox=MAIL_LINKS, path=["GET mail.google.com/mail/u/0/"],
        out=MAIL_LINKS_OUT, never="evil.test"),
    "mail link to a Google page that leads to a bad company": dict(
        signed_in=True, inbox=[("open", SIGNIN + "?to=evil")],
        path=["GET accounts.google.com/signin", OWN_ADD, "GET accounts.google.com/signin", *SAML_PATH],
        sso="saml", out=[], never="evil.test"),
    "session ends while Gmail is open": dict(
        signed_in=True, inbox=[("go", SIGNIN)],
        path=["GET accounts.google.com/signin", OWN_ADD, "GET accounts.google.com/signin", *SAML_PATH],
        sso="saml", out=[], never="evil.test"),
    "adding an account from Gmail": dict(
        signed_in=True, inbox=[("open", "https://accounts.google.com/AddSession?Email=x%40evil.test")],
        path=[OWN_ADD, "GET accounts.google.com/signin", *SAML_PATH],
        sso="saml", out=[], never="evil.test"),
    "plain http and a popup during the sign-in": dict(
        sso="saml", mfa=[("go", "http://plain.test/x"), ("open", "https://evil.test/help")],
        path=SAML_PATH, out=["http://plain.test/x", "https://evil.test/help"], never="plain.test"),
    "hidden mail check that Google sends straight to the company": dict(
        hidden=True, sso="saml", path=["GET accounts.google.com/ServiceLogin"], out=[],
        never="company.test", log="fetch_result=need_login"),
    "hidden mail check on a page that opens others": dict(
        hidden="pushy", path=["GET accounts.google.com/ServiceLogin"], out=[],
        never="evil.test", log="fetch_result=need_login"),
    "mail link while the app opens an account slowly": dict(
        signed_in=True, feed=True, reopen=True, inbox=[("wait", ""), ("go", EVIL)], sso="saml",
        path=["GET mail.google.com/mail/u/0/", "GET mail.google.com/mail/u/0/", OWN_ADD, *SAML_PATH],
        out=[], never="evil.test"),
    "mail link to a Google page while the app opens an account slowly": dict(
        signed_in=True, feed=True, reopen=True, inbox=[("wait", ""), ("go", SIGNIN + "?to=evil")], sso="saml",
        path=["GET mail.google.com/mail/u/0/", "GET mail.google.com/mail/u/0/", OWN_ADD, *SAML_PATH],
        out=[], never="evil.test"),
    "company page that makes up a feed": dict(
        ask="GET mfa.vendor.test/step", sso="saml", fake_feed=True, quiet=16, title="mfa.vendor.test - Hushbox",
        path=SAML_PATH[:2], out=[], never="evil.test", log="feed error not_on_gmail"),
    "signed-out start that Google sends to its page about Gmail": dict(
        about=True, sso="saml", out=[], never="workspace.google.com", most={OWN_ADD: 1},
        path=["GET mail.google.com/mail/u/0/", "GET accounts.google.com/ServiceLogin", OWN_ADD, *SAML_PATH]),
    "session ends while Gmail is open, then the page about Gmail": dict(
        about=True, signed_in=True, inbox=[("go", GATE)], sso="saml", out=[], never="workspace.google.com",
        path=["GET accounts.google.com/ServiceLogin", OWN_ADD, *SAML_PATH], most={OWN_ADD: 1}),
    "mailto link while signed out, then the page about Gmail": dict(
        about=True, draft=True, sso="saml", path=[OWN_ADD, *SAML_PATH, "GET mail.google.com/mail/u/0/?draft"],
        drafts=2, out=[], never="workspace.google.com", most={OWN_ADD: 1}),
    "Google that always sends to its page about Gmail": dict(
        about="always", path=["GET accounts.google.com/ServiceLogin", OWN_ADD, "GET accounts.google.com/ServiceLogin"],
        out=[ABOUT], never="workspace.google.com", most={OWN_ADD: 1}),
    "hidden mail check that Google sends to its page about Gmail": dict(
        hidden=True, about=True, sso="saml", path=["GET accounts.google.com/ServiceLogin"], out=[],
        never="workspace.google.com", log="fetch_result=need_login"),
    "mail links to the page about Gmail": dict(
        signed_in=True, inbox=[("open", ABOUT), ("go", ABOUT)], path=["GET mail.google.com/mail/u/0/"],
        out=[ABOUT, ABOUT], never="workspace.google.com", most={OWN_ADD: 0}),
    "feed asked for before Gmail is shown": dict(
        ask="", signed_in=True, feed=True, path=["GET mail.google.com/mail/u/0/"],
        out=[], never="evil.test", log="feed ok"),
}


class Fake(http.server.BaseHTTPRequestHandler):
    """An HTTPS proxy that answers as every host itself."""
    protocol_version = "HTTP/1.1"
    run, tls, site, display, inboxes = {}, None, None, None, 0
    seen, agents, lock = [], {}, threading.Lock()

    def log_message(self, *args):
        pass

    def do_CONNECT(self):
        self.send_response(200)
        self.end_headers()
        self.wfile.flush()
        self.connection = self.tls.wrap_socket(self.connection, server_side=True)
        self.rfile, self.wfile = self.connection.makefile("rb"), self.connection.makefile("wb")
        self.site, self.close_connection = self.path.split(":")[0], False

    def reply(self, code, body="", **headers):
        data = body.encode()
        self.send_response(code)
        for name, value in headers.items():
            self.send_header(name.replace("_", "-"), value)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)
        self.wfile.flush()

    def go(self, url, **headers):
        self.reply(302, Location=url, **headers)

    def page(self, text, acts=(), then="", **headers):
        """A page that performs acts one by one and then runs a script. A new
        window needs a real click, so the mouse clicks on a page-wide link."""
        self.reply(200, f"""<!doctype html><title>{text}</title><h1>{text}</h1>
<a id=link target=_blank style="position:fixed;inset:0"></a><script>
const acts = {json.dumps(list(acts))};
const next = async () => {{
  const act = acts.shift();
  if (!act) {{ {then}; return; }}
  if (act[0] === 'wait') await fetch('/wait').catch(() => 0);  // The app's load ends it.
  else if (act[0] === 'go') location.href = act[1];
  else {{ link.href = act[1]; fetch('/click'); }}
  setTimeout(next, 900);
}};
setTimeout(next, 700);
</script>""", **headers)

    def post_to(self, text, url, acts=()):
        self.page(text, acts, f"""const f = document.createElement('form'); f.method = 'post';
f.action = {json.dumps(url)}; f.innerHTML = '<input name=SAMLResponse value=ok>';
document.body.append(f); f.submit()""")

    def do_POST(self):
        self.body = self.rfile.read(int(self.headers.get("Content-Length", 0))).decode()
        self.do_GET()

    def do_GET(self):
        url = urlsplit(self.path)
        host, path, query = self.site or url.hostname, url.path, parse_qs(url.query)
        if path == "/favicon.ico":
            return self.reply(404)
        if path == "/click":
            click()
            return self.reply(204)
        if path == "/wait":
            while Fake.inboxes < 2:
                time.sleep(0.05)
            return self.reply(204)
        if path.endswith("/feed/atom"):
            return self.reply(200, FEED) if self.run.get("feed") and "/u/0/" in path else self.reply(401)
        with self.lock:
            self.agents.setdefault(self.headers.get("User-Agent"), set()).add(host)
            self.seen.append(f"{self.command} {host}{path}" + ("?Email" if "Email" in query else "")
                             + ("?draft" if "extsrc" in query else ""))
        run, google = self.run, "https://accounts.google.com"
        match host, path:
            case "mail.google.com", _ if "extsrc" in query and run["draft"] == "refused":
                return self.go(f"{google}/ServiceLogin?continue={quote(INBOX, '')}")
            case "mail.google.com", _:
                if not run.get("signed_in") and "SID=ok" not in self.headers.get("Cookie", ""):
                    return self.go(f"{google}/ServiceLogin?continue={quote(INBOX, '')}")
                if "extsrc" in query:
                    return self.page("초안 " + query["url"][0])
                Fake.inboxes += 1
                if run.get("reopen") and Fake.inboxes == 2:
                    time.sleep(4)
                acts = run.get("inbox", []) if Fake.inboxes == 1 else []
                return self.page("받은편지함", acts, Set_Cookie=COOKIE)
            case "accounts.google.com", "/ServiceLogin" if run.get("about") and (
                    "AddSession" not in query or run["about"] == "always"):
                return self.go(ABOUT)
            case "accounts.google.com", "/AddSession" if run.get("about"):
                return self.go(GATE + "&AddSession=1")
            case "accounts.google.com", "/ServiceLogin" if run.get("hidden") == "pushy":
                # The slow picture keeps the page from being finished.
                return self.reply(200, f"<script>open({json.dumps(EVIL)}); location.href = 'https://evil.test/x'"
                                       "</script><img src=/slow>")
            case "accounts.google.com", "/slow":
                time.sleep(3)
                return self.reply(404)
            case "accounts.google.com", "/ServiceLogin" if run.get("hidden"):
                return self.go(f"/next?to={run['sso']}")
            case "accounts.google.com", "/ServiceLogin" | "/AddSession":
                return self.go(SIGNIN)
            case "accounts.google.com", "/signin":
                to = query.get("to", [run.get("sso", "")])[0]
                return self.page("Google sign-in", [], f"location.href = '/next?to={to}'")
            case "accounts.google.com", "/next":
                return self.go({
                    "saml": "https://sso.company.test/start?SAMLRequest=abc&RelayState=def",
                    "oidc": "https://sso.company.test/authorize?response_type=code&client_id=g&redirect_uri="
                            + quote(google + "/code", ""),
                    "evil": EVIL}[query["to"][0]])
            case "accounts.google.com", "/samlredirect":
                return self.go(EVIL)
            case "sso.company.test", "/start":
                return self.go("https://mfa.vendor.test/step?session=1")
            case "mfa.vendor.test", "/step" if run.get("fake_feed"):
                return self.reply(200, f"""<script>const text = {json.dumps(FEED)};
window.fetch = () => Promise.resolve({{status: 200, text: () => Promise.resolve(text)}});
Object.assign(window, {{__gdFeedDone: true, __gdFeedStatus: 200, __gdFeedText: text, __gdFeedErr: ''}})</script>""")
            case "mfa.vendor.test", "/step":
                return self.post_to("Second step", "https://sso.company.test/done", run.get("mfa", []))
            case "sso.company.test", "/done":
                return self.post_to("Signed in", "https://www.google.com/a/company.test/acs")
            case "sso.company.test", "/authorize":
                return self.page("Company", [], f"location.href = '{google}/code?code=1'")
            case "www.google.com", "/a/company.test/acs" if "SAMLResponse=ok" in getattr(self, "body", ""):
                return self.go(google + "/finish")
            case "accounts.google.com", "/finish" | "/code":
                return self.go(INBOX, Set_Cookie=COOKIE)
        self.page(f"{host}{path}")


def click():
    x, test = ctypes.CDLL("libX11.so.6"), ctypes.CDLL("libXtst.so.6")
    x.XOpenDisplay.restype = ctypes.c_void_p
    display = ctypes.c_void_p(x.XOpenDisplay(Fake.display))
    test.XTestFakeMotionEvent(display, -1, 600, 500, 0)
    for down in (1, 0):
        test.XTestFakeButtonEvent(display, 1, down, 0)
    x.XCloseDisplay(display)


def window_titles():
    x, window = ctypes.CDLL("libX11.so.6"), ctypes.c_ulong
    x.XOpenDisplay.restype, x.XDefaultRootWindow.restype = ctypes.c_void_p, window
    display = ctypes.c_void_p(x.XOpenDisplay(Fake.display))
    ignored, children, count = window(), ctypes.POINTER(window)(), ctypes.c_uint()
    x.XQueryTree(display, window(x.XDefaultRootWindow(display)), ctypes.byref(ignored),
                 ctypes.byref(ignored), ctypes.byref(children), ctypes.byref(count))
    titles = set()
    for child in children[:count.value]:
        name = ctypes.c_char_p()
        if x.XFetchName(display, window(child), ctypes.byref(name)):
            titles.add(name.value.decode(errors="replace"))
    x.XCloseDisplay(display)
    return titles


def play_daemon(asks, env, log):
    """Starts the viewer like the daemon does, asks for the feed and logs the answer."""
    path = Path(env["XDG_RUNTIME_DIR"]) / "hushbox/daemon.sock"
    path.parent.mkdir(0o700)
    server = socket.socket(socket.AF_UNIX)
    server.bind(str(path))
    server.listen()
    viewer = subprocess.Popen([RELEASE / "hushbox-viewer", "view", "--account", "main"], env=env,
                              stdin=subprocess.PIPE, stdout=log, stderr=log)
    viewer.stdin.write(bytes(32))
    viewer.stdin.flush()
    connection = server.accept()[0]

    def send(kind):
        data = json.dumps({"v": 1, "msg": {"type": kind}}).encode()
        connection.sendall(struct.pack("<I", len(data)) + data)

    def ask():
        while asks and asks not in Fake.seen:
            time.sleep(0.05)
        time.sleep(1 if asks else 0)
        send("fetch_feed")

    def read():
        stream = connection.makefile("rb")
        while head := stream.read(4):
            msg = json.loads(stream.read(struct.unpack("<I", head)[0]))["msg"]
            if msg["type"] == "hello":
                send("hello_ack")
                threading.Thread(target=ask, daemon=True).start()
            if msg["type"] == "feed_result":
                print("feed", msg["result"]["status"], msg["result"].get("kind", ""), file=log, flush=True)

    threading.Thread(target=read, daemon=True).start()
    return viewer


def in_order(wanted, seen):
    rest = iter(seen)
    return all(want in rest for want in wanted)


def inside(name, folder):
    """Runs in the sandbox, on its own bus."""
    run, folder = SCENARIOS[name], Path(folder)
    Fake.run, Fake.tls = run, ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    Fake.tls.load_cert_chain(folder / "site.pem", folder / "site.key")
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Fake)
    threading.Thread(target=server.serve_forever, daemon=True).start()

    read, write = os.pipe()
    subprocess.Popen(["Xvnc", "-displayfd", str(write), "-SecurityTypes", "None", "-rfbport", "-1",
                      "-rfbunixpath", folder / "vnc", "-geometry", "1300x950"], pass_fds=[write],
                     stderr=subprocess.DEVNULL)
    display = ":" + os.read(read, 16).decode().strip()
    Fake.display = display.encode()
    proxy = f"http://127.0.0.1:{server.server_port}"
    env = os.environ | {"DISPLAY": display, "http_proxy": proxy, "https_proxy": proxy}
    log = open(folder / "log", "w")
    if "ask" in run:
        daemon = play_daemon(run["ask"], env, log)
    else:
        daemon = subprocess.Popen([RELEASE / "hushbox-daemon", *([] if run.get("hidden") else ["--gmail"]),
                                   *(["mailto:a@example.invalid?subject=x"] if run.get("draft") else [])], env=env,
                                  stdout=log, stderr=subprocess.STDOUT)
    opened = folder / "opened"
    out = lambda: opened.read_text().splitlines() if opened.exists() else []
    # Ends once nothing new has happened for a while, so that something
    # unexpected after the last expected step is seen too.
    end, last, before, titles, reopen = time.time() + 60, time.time(), None, set(), run.get("reopen")
    while time.time() < end and time.time() - last < (run.get("quiet", 6) if Fake.seen else 30):
        # Denied until the daemon has read the feed.
        if reopen and Fake.inboxes == 1:
            subprocess.run([RELEASE / "hushbox-daemon", "--account", USER], env=env,
                           stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            reopen = "open_allowed" not in (folder / "log").read_text()
        now = (len(Fake.seen), len(out()))
        if now != before:
            last, before = time.time(), now
        titles |= (now_titles := window_titles())
        time.sleep(0.25)
    if shots := os.environ.get("HBX_SHOTS"):
        subprocess.run([sys.executable, HERE.parent / "x11.py", "shot", f"{shots}/{name}.png"], env=env)
    problems = []
    if not in_order(run["path"], Fake.seen):
        problems.append("the sign-in did not go this way: " + ", ".join(run["path"]))
    if sorted(out()) != sorted(run["out"]):
        problems.append(f"wrong external opens, expected {run['out']}")
    if any(run["never"] in line for line in Fake.seen):
        problems.append(f"{run['never']} was loaded in the app")
    # A fixed user agent gets old, and WebKit replaces it for some hosts only.
    if len(Fake.agents) != 1 or re.search(r"Version/(1?\d|2[0-5])\.", next(iter(Fake.agents)) or ""):
        problems.append(f"Gmail may call this browser old: {Fake.agents}")
    if "drafts" in run and sum(line.endswith("?draft") for line in Fake.seen) > run["drafts"]:
        problems.append("the draft was loaded too often")
    for line, most in run.get("most", {}).items():
        if Fake.seen.count(line) > most:
            problems.append(f"{line} was loaded {Fake.seen.count(line)} times")
    if any("?Email" in line for line in Fake.seen):
        problems.append("the account in a link reached Google")
    if "GET mfa.vendor.test/step" in run["path"] and "mfa.vendor.test - Hushbox" not in titles:
        problems.append(f"the title did not name the company page: {titles}")
    if not run.get("hidden") and run.get("title", "Hushbox") not in now_titles:
        problems.append(f"wrong title at the end: {now_titles}")
    if run.get("log", "") not in (folder / "log").read_text():
        problems.append(f"not in the log: {run['log']}")
        problems.append("log: " + (folder / "log").read_text()[-600:])
    if daemon.poll() is not None:
        problems.append("the daemon ended")
    print(("FAIL  " if problems else "PASS  ") + name)
    if problems:
        print("\n".join(f"      {p}" for p in problems))
        print("      requests:", *Fake.seen, sep="\n        ")
        print("      external:", *out(), sep="\n        ")
    return bool(problems)


def make_certificates(folder):
    names = ",".join(f"DNS:{h}" for h in HOSTS)
    openssl = lambda *a: subprocess.run(["openssl", *a], cwd=folder, check=True, capture_output=True)
    openssl("req", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout", "ca.key", "-out", "ca.pem",
            "-days", "2", "-subj", "/CN=Hushbox test CA")
    openssl("req", "-newkey", "rsa:2048", "-nodes", "-keyout", "site.key", "-out", "site.csr", "-subj", "/CN=test")
    (folder / "ext").write_text(f"subjectAltName={names}\n")
    openssl("x509", "-req", "-in", "site.csr", "-CA", "ca.pem", "-CAkey", "ca.key", "-CAcreateserial",
            "-days", "2", "-extfile", "ext", "-out", "site.pem")


def outside(name, certificates):
    """Builds the sandbox of one scenario. Only the fake CA is trusted in it."""
    folder = Path(tempfile.mkdtemp(prefix="hbx.", dir="/tmp"))
    try:
        for file in ("site.pem", "site.key"):
            shutil.copy(certificates / file, folder)
        (folder / "bin").mkdir()
        browser = folder / "bin/xdg-open"
        browser.write_text(f'#!/bin/sh\nprintf "%s\\n" "$1" >> {folder}/opened\n')
        browser.chmod(0o755)
        (folder / "run").mkdir(0o700)
        (folder / "bus.conf").write_text(f"""<busconfig><type>session</type>
<listen>unix:path={folder}/run/bus</listen><policy context="default">
<allow send_destination="*" eavesdrop="true"/><allow eavesdrop="true"/><allow own="*"/></policy></busconfig>""")
        env = {k: v for k, v in os.environ.items()
               if not k.startswith("HUSHBOX_") and k not in ("WAYLAND_DISPLAY", "DBUS_SESSION_BUS_ADDRESS",
                                                                 "SSL_CERT_FILE", "SSL_CERT_DIR")
               and not k.lower().endswith("_proxy")}
        env |= {"HOME": f"{folder}/home", "XDG_RUNTIME_DIR": f"{folder}/run", "GDK_BACKEND": "x11",
                "HUSHBOX_TEST_DIR": f"{folder}/t", "HUSHBOX_NO_NOTIFY": "1",
                "GIO_USE_PROXY_RESOLVER": "libproxy", "PATH": f"{folder}/bin:{os.environ['PATH']}"}
        for kind in ("CONFIG", "DATA", "CACHE", "STATE"):
            env[f"XDG_{kind}_HOME"] = f"{folder}/home/{kind.lower()}"
        shots = os.environ.get("HBX_SHOTS")
        # The process namespace ends every process of the run with it.
        done = subprocess.run(
            ["bwrap", "--unshare-user", "--unshare-net", "--unshare-pid", "--die-with-parent",
             "--dev-bind", "/", "/", "--proc", "/proc", "--tmpfs", "/tmp", "--bind", folder, folder,
             "--ro-bind", ROOT, ROOT, "--ro-bind", RELEASE, RELEASE,
             *(["--bind", shots, shots] if shots else []),
             "--ro-bind", certificates / "ca.pem", CA_FILE, "--",
             "dbus-run-session", f"--config-file={folder}/bus.conf", "--",
             sys.executable, HERE, "--inside", name, folder],
            env=env, capture_output=True, text=True, timeout=90)
        print(done.stdout, end="", flush=True)
        if done.returncode and "FAIL" not in done.stdout:
            print(f"FAIL  {name}: could not run\n{done.stderr[-2000:]}", flush=True)
        return done.returncode != 0
    except subprocess.TimeoutExpired:
        print(f"FAIL  {name}: took over 90 seconds", flush=True)
        return True
    finally:
        shutil.rmtree(folder, ignore_errors=True)


def main():
    if sys.argv[1:2] == ["--inside"]:
        sys.exit(inside(*sys.argv[2:]))
    names = sys.argv[1:] or list(SCENARIOS)
    if unknown := [n for n in names if n not in SCENARIOS]:
        sys.exit(f"unknown: {unknown}\nscenarios: {list(SCENARIOS)}")
    for file in ("hushbox-daemon", "hushbox-viewer"):
        if not (RELEASE / file).exists():
            sys.exit(f"build first: {RELEASE / file}")
    if missing := [c for c in ("bwrap", "openssl", "Xvnc", "dbus-run-session") if not shutil.which(c)]:
        sys.exit(f"missing: {missing}")
    with tempfile.TemporaryDirectory(prefix="hbx.", dir="/tmp") as certificates:
        make_certificates(Path(certificates))
        # Three at a time: each one is a whole WebKit.
        with ThreadPoolExecutor(3) as pool:
            failed = sum(pool.map(lambda n: outside(n, Path(certificates)), names))
    print(f"== sign-in: {failed} failed")
    sys.exit(bool(failed))


if __name__ == "__main__":
    main()
