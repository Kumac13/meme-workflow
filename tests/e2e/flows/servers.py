"""server の登録・起動・停止・再起動(一覧の (servers) と、meme-workflow server)
止まっても行と出力が残り、右で打ったキーは届かない。操作は、右の置き場と会話に当たらない。
"""
import json
import shutil
import sys

from harness import MANAGER, Failure, alive, ctrl

SERVE = r'''
import os, signal, sys, time
from pathlib import Path
name = sys.argv[1]
def end(*_):
    print("CLEANUP", name, flush=True)
    sys.exit(0)
signal.signal(signal.SIGTERM, signal.SIG_IGN if name == "deaf" else end)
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

    def add(name, project="alpha", *options):
        return w.cli("server", "add", name, "--project", project, *options, tail=(
            "env", "GREETING=it's a \\ test", sys.executable, str(w.home / "serve.py"), name))

    def state(title):
        return next(s for s in w.cli("server", "list")["servers"] if s["server"] == title)

    def running(title):
        """server のプロセスが動き、終了シグナルを受けられる状態になるまで待つ。"""
        w.until(title + ": 出力が出る", lambda: "LINE-79" in w.capture(state(title)["pane"], "-S", "-"))
        return state(title)

    before = json.loads(w.projects.read_text())
    add("api")
    add("web", "beta")
    w.until("登録は projects.json に残り、ほかの項目は変わらない", lambda: [
        {k: v for k, v in p.items() if k != "servers"} for p in json.loads(w.projects.read_text())["projects"]] == before["projects"])
    w.until("登録しただけでは起動しない", lambda: state("alpha/api")["pane"] is None and "meme-workflow-server" not in w.sessions())
    w.open("開く: (servers) に stopped で出る", list=("(servers)", "2 stopped", "alpha/api", "beta/web"), right="P-ONE")

    w.reach("alpha/api の行へ", "j", level="SESSIONS  (servers)")
    w.expect("まだ出力が無いので、右には何も出ない", borrowed="", screen=("x: stop", "r: start", "R: restart"))
    w.keys("r")
    w.expect("r: 起動して running", list=("running", "1 stopped"), screen='Started "alpha/api"')
    first = running("alpha/api")
    w.expect("右に出力が出る", borrowed=first["pane"], right="LINE-79", inside=False)
    w.until("メインフォルダで、引数がそのまま届いて動く", lambda: "%s it's a \\ test" % w.a in w.capture(first["pane"], "-J", "-S", "-"))

    w.keys("i")
    w.expect("右の中へ", inside=True, screen="keys do not reach the server")
    w.keys(ctrl("c"), "z", ctrl("d"))
    w.stays("右で打った Ctrl-c は届かない", lambda: state("alpha/api")["pid"] == first["pid"] and "z" not in w.capture(first["pane"]))
    w.prefix("[")
    w.until("さかのぼれる", lambda: w.info(first["pane"], "pane_in_mode") == "1")
    w.keys(*["\x1b[5~"] * 4)
    w.until("履歴の先頭まで読める", lambda: w.info(first["pane"], "scroll_position") == w.info(first["pane"], "history_size") != "0")
    w.keys("q", ctrl("q"))
    w.expect("一覧へ戻る", inside=False, borrowed=first["pane"])

    w.keys("a")
    w.expect("a で出すほかのペインに、server のペインは出ない", list="cat  ")
    w.until("server の行は1つだけ", lambda: w.capture(w.ui).count("alpha/api") == 1 and "python" not in w.state(())["list"].lower())
    w.keys("a")

    w.keys("x")
    w.expect("x: 確認が出る", screen='Stop server "alpha/api"? (y/n)')
    w.keys("n")
    w.expect("n: 取り消す", screen="Cancelled", list="running")
    w.keys("x", "y")
    w.expect("y: 止まり、後始末までの出力が右に残る", list="2 stopped", no_list=("running", "exit"),
             borrowed=first["pane"], right="CLEANUP api")
    w.keys("a")
    w.expect("止まっているときの a", list=("cat  ", "2 stopped"))
    w.keys("a")
    w.expect("a をもう一度", list="2 stopped", no_list="cat  ")
    w.until("プロセスは終わっている", lambda: not alive(first["pid"]))
    w.until("logs でも読める", lambda: all(t in w.cli("server", "logs", "alpha/api") for t in ("LINE-00", "CLEANUP api")))

    w.keys("r")
    w.expect("また起動する", list="running")
    second = running("alpha/api")
    (w.a / "api.die").touch()
    w.expect("自分から落ちると、終了コードが出て、出力が残る", list="stopped (exit 3)", right="BROKEN api")
    picture = w.capture(w.ui)
    w.keys("R")
    w.expect("R: 確認が出る", screen='Restart server "alpha/api"? (y/n)')
    w.keys("y")
    w.expect("起動し直す", list="running", no_list="exit 3")
    third = running("alpha/api")
    w.until("同じペインの、別のプロセス", lambda: third["pane"] == second["pane"] and third["pid"] != second["pid"])
    w.keys("R", "y")
    w.until("動いているものも起動し直す", lambda: state("alpha/api")["pid"] not in (None, third["pid"]))
    running("alpha/api")

    # server を右に借りている間は、server の元の場所に置き場が居る。止めても起動し直しても、置き場には当たらない
    slot = w.info(w.placeholder, "pane_pid")
    w.until("置き場は server の元の場所に居る", lambda: w.homes()[w.placeholder] == "meme-workflow-server")
    old = state("alpha/api")["pid"]
    w.cli("server", "restart", "alpha/api")
    w.until("借りている server を起動し直しても、置き場は同じ", lambda: state("alpha/api")["pid"] != old
            and w.info(w.placeholder, "pane_pid") == slot and w.info(w.placeholder, "pane_dead") == "0")
    running("alpha/api")
    w.keys("g", "j")
    w.expect("会話を右に出す", borrowed=w.pane_a, homes={w.placeholder: "aa", third["pane"]: "meme-workflow-server"})
    old = state("alpha/api")["pid"]
    w.cli("server", "restart", "alpha/api")
    w.until("会話を出している間に起動し直しても、置き場にも会話にも当たらない", lambda: state("alpha/api")["pid"] != old
            and w.info(w.placeholder, "pane_pid") == slot and w.info(w.placeholder, "pane_dead") == "0"
            and w.info(w.pane_a, "pane_pid") == str(w.pid_a) and w.option("@mw_borrowed") == w.pane_a)
    running("alpha/api")

    # 動かしておくもの(api)、自分で止めたもの(web)、起動していないもの(new)。tmux から消えても覚えている
    add("new")
    w.cli("server", "start", "beta/web")
    running("beta/web")
    w.cli("server", "stop", "beta/web")
    w.tmux("kill-session", "-t", "=meme-workflow-server")
    w.expect("tmux から消えても、行は残る", list=("alpha/api", "beta/web", "3 stopped"), no_list="exit")
    w.until("start --all: 動かしておくものだけを起動する",
            lambda: [s["server"] for s in w.cli("server", "start", "--all")["servers"]] == ["alpha/api"])
    w.until("自分で止めたものと、起動していないものは止まったまま", lambda: [
        (s["server"], s["state"]) for s in w.cli("server", "list")["servers"]]
        == [("alpha/api", "running"), ("alpha/new", "stopped"), ("beta/web", "stopped")])
    running("alpha/api")

    # 終了シグナルで終わらないものは、起動し直さずに理由を出す
    add("deaf")
    w.cli("server", "start", "alpha/deaf")
    deaf = running("alpha/deaf")
    try:
        said = str(w.cli("server", "restart", "alpha/deaf"))
    except Failure as error:
        said = str(error)
    w.until("終わらなければ、起動し直さずに理由を出す", lambda: 'Not restarted: "alpha/deaf" did not end within 10 seconds' in said.replace("\\", ""), said)
    w.until("前のプロセスのまま、二つは動かない", lambda: state("alpha/deaf")["pid"] == deaf["pid"] and alive(deaf["pid"]))

    (w.a / "deaf.die").touch()
    w.until("止めるのに失敗した後で自分から落ちたら、終了コードが出る",
            lambda: (state("alpha/deaf")["state"], state("alpha/deaf")["exit_code"]) == ("stopped", 3))
    w.cli("server", "remove", "alpha/deaf")

    w.cli("server", "remove", "alpha/new")
    w.expect("登録を消すと、行が消える", list="1 stopped", no_list="alpha/new")
    w.expect("管理画面はそのまま", on=MANAGER, panes=2, borrowed=w.pane_a)
    if w.verbose:
        print("--- (servers) の画面\n" + picture)
