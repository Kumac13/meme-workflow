"""server の登録・起動・停止・再起動・落ちたとき・終わるのを待っている間(一覧の (servers) と、meme-workflow server)
止まっても行と出力が残り、右で打ったキーは届かない。操作は、右の置き場と会話に当たらない。
"""
import json
import shutil
import sys

from harness import MANAGER, alive, ctrl

# slow は、SIGTERM を受けた後、slow.end ができてから終わる。<名前>.die を置くと、自分から 3 で終わる
SERVE = r'''
import os, signal, sys, time
from pathlib import Path
name = sys.argv[1]
def end(*_):
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    while name == "slow" and not Path("slow.end").exists():
        time.sleep(.05)
    print("CLEANUP", name, flush=True)
    sys.exit(0)
signal.signal(signal.SIGTERM, end)
print("SERVING", name, os.getpid(), os.getcwd(), os.getenv("GREETING"), flush=True)
for i in range(80):
    print("LINE-%02d" % i, flush=True)
while not Path(name + ".die").exists():
    time.sleep(.05)
Path(name + ".die").unlink()
print("BROKEN", name, flush=True)
sys.exit(3)
'''


def run(w):
    w.start(shutil.which("fish") or "/bin/bash")
    w.fixture()
    (w.home / "serve.py").write_text(SERVE)

    def add(name):
        w.cli("server", "add", name, "--project", "alpha", tail=(
            "env", "GREETING=it's a \\ test", sys.executable, str(w.home / "serve.py"), name))

    def state(title):
        return next(s for s in w.cli("server", "list")["servers"] if s["server"] == title)

    def running(title, old=None):
        """old とは別のプロセスが動き、終了シグナルを受けられる状態になるまで待つ。"""
        def ready():
            now = state(title)
            return now["pid"] not in (None, old) and "LINE-79" in w.capture(now["pane"], "-S", "-") and now
        return w.until(title + ": 動いて、出力が出る", ready)

    def row(title):
        return next((line for line in w.state()["list"].splitlines() if title + " " in line), "")

    before = json.loads(w.projects.read_text())
    add("api")
    w.until("登録は projects.json に残り、ほかの項目は変わらない", lambda: [
        {k: v for k, v in p.items() if k != "servers"} for p in json.loads(w.projects.read_text())["projects"]] == before["projects"])
    w.open("開く: (servers) に stopped で出る", list=("(servers)", "1 stopped", "alpha/api"), right="P-ONE")
    w.keys("G")
    w.expect("server の行へ。まだ出力が無いので、右には何も出ない", level="SESSIONS  (servers)", borrowed="",
             screen=("x: stop", "r: start", "R: restart"))
    w.keys("r")
    w.expect("r: 起動して running", list="running", screen='Started "alpha/api"')
    first = running("alpha/api")
    w.expect("右に出力が出る", borrowed=first["pane"], right="LINE-79", inside=False)
    w.until("メインフォルダで、引数がそのまま届いて動く", lambda: "%s it's a \\ test" % w.a in w.capture(first["pane"], "-J", "-S", "-"))

    w.keys("i")
    w.expect("右の中へ", inside=True, screen="keys do not reach the server")
    w.keys(ctrl("c"), "z", ctrl("d"))
    w.stays("右で打った Ctrl-c は届かない", lambda: alive(first["pid"]) and "z" not in w.capture(first["pane"]), 0.7)
    w.prefix("[")
    w.until("さかのぼれる", lambda: w.info(first["pane"], "pane_in_mode") == "1")
    w.keys(*["\x1b[5~"] * 4)
    w.until("履歴の先頭まで読める", lambda: w.info(first["pane"], "scroll_position") == w.info(first["pane"], "history_size") != "0")
    w.keys("q", ctrl("q"))
    w.expect("一覧へ戻る", inside=False, borrowed=first["pane"])

    w.keys("x")
    w.expect("x: 確認が出る", screen='Stop server "alpha/api"? (y/n)')
    w.keys("y")
    w.expect("y: 止まり、後始末までの出力が右に残る", list="1 stopped", no_list=("running", "exit"),
             borrowed=first["pane"], right="CLEANUP api")
    w.until("プロセスは終わっていて、logs でも読める", lambda: not alive(first["pid"])
            and all(t in w.cli("server", "logs", "alpha/api") for t in ("LINE-00", "CLEANUP api")))

    w.keys("r")
    second = running("alpha/api", first["pid"])
    (w.a / "api.die").touch()
    w.expect("自分から落ちると、終了コードが出て、出力が残る", list="stopped (exit 3)", right="BROKEN api")
    w.keys("R")
    w.expect("R: 確認が出る", screen='Restart server "alpha/api"? (y/n)')
    w.keys("y")
    w.expect("起動し直す", list="running", no_list="exit 3")
    third = running("alpha/api", second["pid"])
    w.until("同じペインで動く", lambda: third["pane"] == second["pane"])

    # server を右に借りている間は、server の元の場所に置き場が居る。起動し直しても、置き場にも会話にも当たらない
    slot = w.info(w.placeholder, "pane_pid")

    def untouched():
        return w.info(w.placeholder, "pane_pid") == slot and w.info(w.placeholder, "pane_dead") == "0"
    w.until("置き場は server の元の場所に居る", lambda: w.homes()[w.placeholder] == "meme-workflow-server")
    w.cli("server", "restart", "alpha/api")
    fourth = running("alpha/api", third["pid"])
    w.until("借りている server を起動し直しても、置き場は同じ", untouched)
    w.keys("g", "j")
    w.expect("会話を右に出す", borrowed=w.pane_a, homes={w.placeholder: "aa", third["pane"]: "meme-workflow-server"})
    w.cli("server", "restart", "alpha/api")
    running("alpha/api", fourth["pid"])
    w.until("会話を出している間に起動し直しても、置き場にも会話にも当たらない", lambda: untouched()
            and w.info(w.pane_a, "pane_pid") == str(w.pid_a) and w.option("@mw_borrowed") == w.pane_a)

    # すぐ落ちるもの。落ちる前に出した行が読め、x で「自分で止めたもの」になる
    w.cli("server", "add", "brief", "--project", "alpha", tail=("sh", "-c", "echo ERR-LINE $$; exit 1"))
    w.cli("server", "add", "slow", "--project", "alpha", tail=(sys.executable, str(w.home / "serve.py"), "slow"))
    w.expect("登録すると行が増える", list=("alpha/brief", "alpha/slow", "2 stopped"))
    w.keys("G", "k", "r")
    w.expect("すぐ落ちても、落ちる前に出した行が右に出る", list="stopped (exit 1)", right="ERR-LINE")
    w.stays("出たまま", lambda: "ERR-LINE" in w.capture(state("alpha/brief")["pane"]), 0.7)
    w.until("落ちたものは、動かしておくもののまま", lambda: state("alpha/brief")["keep_running"])
    w.keys("x")
    w.expect("落ちた server で x: 確認が出る", screen='Stop server "alpha/brief"? (y/n)')
    w.keys("y")
    w.until("自分で止めたものになる", lambda: not state("alpha/brief")["keep_running"])

    # 終わるのを待っている間。待つ処理は一覧の外で最後まで進む
    w.keys("j", "r")
    old = running("alpha/slow")
    ui = w.info(w.ui, "pane_pid")
    w.keys("R")
    w.expect("slow で R: 確認が出る", screen='Restart server "alpha/slow"? (y/n)')
    w.keys("y", "k")
    w.until("待っている間も行を移れて、stopping と出る", lambda: w.option("@mw_borrowed") == state("alpha/brief")["pane"]
            and "stopping" in row("alpha/slow") and alive(old["pid"]))
    w.run("reload")
    w.until("入れ替えた一覧でも stopping と出る", lambda: w.info(w.ui, "pane_pid") != ui and "stopping" in row("alpha/slow"))
    (w.a / "slow.end").touch()
    running("alpha/slow", old["pid"])
    w.until("入れ替えても、起動し直しまで進む", lambda: not alive(old["pid"]) and "running" in row("alpha/slow"))

    # フォルダと名前を変えても、動いているものを見失わない
    old = state("alpha/api")
    moved = w.home / "repo-c"
    moved.mkdir()
    w.python("import sys; from meme_workflow import data; data.update_project('alpha', sys.argv[1], 'gamma')", moved)
    now = state("gamma/api")
    w.until("フォルダと名前を変えても、動いているまま", lambda: (now["state"], now["pid"], now["pane"])
            == ("running", old["pid"], old["pane"]), now)
    w.cli("server", "restart", "gamma/api")
    running("gamma/api", old["pid"])
    w.until("起動し直すと、前のものは終わっていて、新しいフォルダで動く", lambda: not alive(old["pid"])
            and w.info(old["pane"], "pane_current_path") == str(moved))
    w.cli("server", "remove", "gamma/brief")
    w.expect("登録を消すと、行が消える。管理画面はそのまま", list="gamma/api", no_list="gamma/brief", on=MANAGER, panes=2)
