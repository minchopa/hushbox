#!/usr/bin/env python3
"""Pictures of every window of the debug build with invented Korean mail, on a
virtual screen: list, wide list, a mail coming in, empty list, settings; dark
and light. Checks only that the steps happen; look at the pictures yourself.
Needs Xvnc, dbus-run-session, python3-gi. Usage: look.py FOLDER"""
import datetime
import os
import pathlib
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from xml.sax.saxutils import escape

here = pathlib.Path(__file__).resolve()
target = here.parents[3] / "target/debug"
MAILS = [
    [("김하늘", "주간 회의 자료 공유드립니다", "내일 회의에서 볼 자료를 첨부했습니다. 3쪽 일정표를 먼저 확인해 주세요.", 24),
     ("한빛디자인", "[견적] 홈페이지 개편 2차 견적서", "요청하신 항목을 반영해 다시 보내드립니다. 유효 기간은 1월 15일까지입니다.", 190),
     ("GitHub", "[sample/app] Release v1.4.0 is available", "What's new: faster start, smaller download and a fix for the settings window.", 1700)],
    [("박서준", "점심 같이 하실래요?", "12시 반에 1층에서 봬요. 새로 생긴 국숫집이 괜찮다고 합니다.", 65),
     ("도서관", "대출하신 책의 반납일이 다가옵니다", "반납일은 1월 3일입니다. 연장은 홈페이지에서 한 번 할 수 있습니다.", 3100)],
]
ARRIVES = ("이지은", "계약서 최종본 확인 부탁드립니다", "수정한 계약서를 보내드립니다. 오늘 안에 답을 주시면 바로 진행하겠습니다.", 0)
BUS = """<busconfig><type>session</type><listen>unix:path=%s/run/bus</listen>
<policy context="default"><allow send_destination="*" eavesdrop="true"/>
<allow eavesdrop="true"/><allow own="*"/></policy></busconfig>"""


def feed(folder, accounts):
    """Writes the mails of each account; `minutes` ago."""
    folder.mkdir(exist_ok=True)
    now = datetime.datetime.now(datetime.timezone.utc)
    for index, mails in enumerate(accounts):
        text = "".join(
            f"<entry><id>tag:{index}-{escape(subject)}</id><title>{escape(subject)}</title>"
            f'<link rel="alternate" href="https://mail.google.com/mail/u/0?message_id={index + 1}{minutes:x}&amp;view=conv"/>'
            f"<modified>{now - datetime.timedelta(minutes=minutes):%Y-%m-%dT%H:%M:%SZ}</modified>"
            f"<author><name>{escape(sender)}</name></author><summary>{escape(body)}</summary></entry>"
            for sender, subject, body, minutes in mails)
        (folder / "new").write_text(text)
        (folder / "new").rename(folder / f"{index}.xml")


if "HBX_T" not in os.environ:
    len(sys.argv) == 2 or sys.exit(__doc__)
    shots = pathlib.Path(sys.argv[1]).resolve()
    shots.mkdir(parents=True, exist_ok=True)

    def run(theme):
        T = tempfile.mkdtemp(prefix="hbk.", dir="/tmp")
        os.mkdir(T + "/run", 0o700)
        pathlib.Path(T, "bus.conf").write_text(BUS % T)
        env = {k: v for k, v in os.environ.items()
               if not k.startswith("HUSHBOX_") and k not in ("WAYLAND_DISPLAY", "DISPLAY", "GTK_THEME")}
        env.update(HBX_T=T, HBX_THEME=theme, HBX_SHOTS=str(shots), HUSHBOX_TEST_DIR=T + "/t", HUSHBOX_NO_NOTIFY="1",
                   HUSHBOX_MOCK_FEED=T + "/feed", GDK_BACKEND="x11", XDG_RUNTIME_DIR=T + "/run",
                   XDG_CONFIG_HOME=T + "/c", XDG_DATA_HOME=T + "/d", XDG_CACHE_HOME=T + "/k",
                   XDG_STATE_HOME=T + "/s")
        os.makedirs(T + "/c/gtk-3.0")
        pathlib.Path(T, "c/gtk-3.0/settings.ini").write_text(
            f"[Settings]\ngtk-application-prefer-dark-theme={int(theme == 'dark')}\n")
        try:
            return subprocess.run(["timeout", "-k", "3", "70", "dbus-run-session", f"--config-file={T}/bus.conf", "--",
                                   sys.executable, str(here)], env=env, text=True, stdout=subprocess.PIPE)
        finally:
            shutil.rmtree(T, ignore_errors=True)

    with ThreadPoolExecutor() as pool:
        results = list(pool.map(run, ("dark", "light")))
    print("".join(r.stdout for r in results), end="")
    print(f"== look at the pictures in {shots}")
    sys.exit(any(r.returncode for r in results))

T, theme = pathlib.Path(os.environ["HBX_T"]), os.environ["HBX_THEME"]
fails = 0


def shot(name):
    global fails
    path = f"{os.environ['HBX_SHOTS']}/{theme}-{name}.png"
    ok = subprocess.run([sys.executable, here.with_name("x11.py"), "shot", path], stderr=subprocess.DEVNULL).returncode == 0
    fails += not ok
    print(f"{'PASS' if ok else 'FAIL'}  {theme}-{name}.png", flush=True)


def start(*args):
    with open(T / "log", "w") as log:
        return subprocess.Popen([target / "hushbox-daemon", "--mock", *args], stdout=log, stderr=log)


def stop(process):
    process.send_signal(signal.SIGTERM)
    process.wait(10)


def screen(size):
    out = open(T / "display", "w+")
    process = subprocess.Popen(["Xvnc", "-displayfd", "1", "-SecurityTypes", "None", "-rfbunixpath", f"{T}/vnc",
                                "-rfbport", "-1", "-geometry", size], stdout=out, stderr=subprocess.DEVNULL)
    while not (T / "display").read_text().strip():
        time.sleep(0.05)
    os.environ["DISPLAY"] = ":" + (T / "display").read_text().strip()
    return process


x = screen("1300x860")
try:
    feed(T / "feed", MAILS)
    daemon = start("--show")
    time.sleep(5)
    shot("list")
    feed(T / "feed", [[ARRIVES] + MAILS[0], MAILS[1]])
    time.sleep(3.5)
    shot("arrival")
    for name, width in (("narrow", "400"), ("wide", "1300")):
        subprocess.run([sys.executable, here.with_name("x11.py"), f"size:{width}x860", "Hushbox"])
        time.sleep(1)
        shot(name)
    feed(T / "feed", [[], []])
    time.sleep(3.5)
    shot("empty")
    stop(daemon)
    daemon = start("--settings")
    time.sleep(4)
    shot("settings")
    stop(daemon)
finally:
    x.terminate()
sys.exit(fails > 0)
