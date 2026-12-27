"""server が待ち受けているポートを、一覧の行と server list に出す
調べるのが終わらなくても、キー操作と、一覧の入れ替えは待たない。
"""
import re
import sys
import time

# 番号は空いているものを使い、起動するたびに変わる。NAME.port に書き残す
SERVE = r'''
import socket, sys, time
from pathlib import Path
first = socket.create_server(("127.0.0.1", 0))
second = socket.create_server(("::1", first.getsockname()[1]), family=socket.AF_INET6)
Path(sys.argv[1] + ".port").write_text(str(first.getsockname()[1]))
time.sleep(600)
'''


def run(w):
    w.start()
    w.fixture()
    (w.home / "serve.py").write_text(SERVE)
    add = ("server", "add")
    w.cli(*add, "web", "--project", "alpha", tail=("/bin/sh", "-c", '"$0" "$1" web; true', sys.executable, str(w.home / "serve.py")))
    w.cli(*add, "job", "--project", "alpha", tail=("sleep", "600"))
    saved = w.a / "web.port"

    def row(name):
        return next((line for line in w.capture(w.ui).splitlines() if "alpha/" + name in line), "")

    def ports():
        return {s["name"]: s["ports"] for s in w.cli("server", "list")["servers"]}

    def begun(action):
        """web を起動して、使っている番号を返す。"""
        if saved.exists():
            saved.unlink()
        w.cli("server", action, "alpha/web")
        w.until(action + ": 待ち受ける", lambda: saved.exists() and saved.read_text())
        return int(saved.read_text())

    w.cli("server", "start", "alpha/job")
    port = begun("start")
    w.until("server list に、子のプロセスの番号が1つだけ出る", lambda: ports() == dict(web=[port], job=[]))
    w.open("開く", list=("alpha/web", "alpha/job"))
    w.until("一覧の状態の左に出る", lambda: re.search(r" :%d  running +\d+[sm]$" % port, row("web")))
    w.until("待ち受けていないものには出ない", lambda: re.search(r"alpha/job +running +\d+[sm]$", row("job")))
    if w.verbose:
        print(row("web") + "\n" + row("job"))

    new = begun("restart")
    w.until("起動し直すと、新しい番号になる", lambda: ":%d " % new in row("web"))
    w.cli("server", "stop", "alpha/web")
    w.until("止めると消える", lambda: re.search(r"alpha/web +stopped", row("web")))
    w.until("server list からも消える", lambda: ports() == dict(web=[], job=[]))

    # 終わらない lsof。画面が動いている間に、先に見つかる場所へ置く
    fake = w.home / "bin/lsof"
    fake.write_text('#!/bin/sh\necho x >> "$HOME/looked"\nexec sleep 30\n')
    fake.chmod(0o755)
    w.until("終わらない lsof を呼んでいる", lambda: (w.home / "looked").exists())
    w.keys("g")
    slowest = 0
    for key in "jkjkjkjkjk":
        before, at = w.capture(w.ui), time.monotonic()
        w.keys(key)
        w.until("%s: 待たずに動く" % key, lambda: w.capture(w.ui) != before)
        slowest = max(slowest, time.monotonic() - at)
    if w.verbose:
        print("キーを押してから画面が変わるまで、最大 %.2f 秒" % slowest)
    w.until("どのキーも1秒かからない", lambda: slowest < 1, slowest)
    ui = w.info(w.ui, "pane_pid")
    at = time.monotonic()
    w.run("reload")
    w.until("調べている途中でも、一覧を入れ替えられる", lambda: w.info(w.ui, "pane_pid") != ui and row("job"))
    w.until("終わるのを待たない", lambda: time.monotonic() - at < 4)
