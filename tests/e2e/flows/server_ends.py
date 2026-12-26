"""落ちた server・Project のフォルダを変えたときの server
1行だけ出して落ちても右で読め、x で「自分で止めたもの」になる。フォルダを変えても、動いているものを見失わない。
"""
import shutil

from harness import alive


def run(w):
    w.start(shutil.which("fish") or "/bin/bash")
    w.fixture()

    def add(name, *command):
        w.cli("server", "add", name, "--project", "alpha", tail=command)

    def state(title):
        return next(s for s in w.cli("server", "list")["servers"] if s["server"] == title)

    brief = ["one", "two", "three"]
    for name in brief:
        add(name, "sh", "-c", "echo ERR-LINE $$; exit 1")
    add("typo", "nosuchcommand")
    add("hold", "sleep", "1000")
    w.open("開く", list=("(servers)", "5 stopped"))
    w.reach("最初の server の行へ", "j", level="SESSIONS  (servers)")

    def last(title):
        """最後に出した行(エラーの行)。起動し直した直後で、まだ何も出ていなければ空。"""
        lines = w.cli("server", "logs", title).splitlines()
        return next((line for line in reversed(lines) if "ERR-LINE" in line or "nosuch" in line), "")

    def readable(title, code):
        w.until(title + ": 落ちる", lambda: state(title)["exit_code"] == code)
        pane = state(title)["pane"]
        w.expect(title + ": 右に、落ちる前に出した行が出る", borrowed=pane, right=last(title))
        w.stays(title + ": 出たまま", lambda: last(title) in w.capture(pane), 0.7)

    for name in brief:
        w.keys("r")
        readable("alpha/" + name, 1)
        before = last("alpha/" + name)
        w.keys("r")
        w.until(name + ": もう一度起動する", lambda: last("alpha/" + name) not in ("", before))
        readable("alpha/" + name, 1)
        w.keys("j")
    w.keys("r")
    readable("alpha/typo", 127)
    w.resize(200, 40)
    w.until("端末を縮めても読める", lambda: int(w.info(state("alpha/typo")["pane"], "pane_height")) < 45
            and last("alpha/typo") in w.capture(state("alpha/typo")["pane"]))
    w.resize(200, 60)

    # 落ちたものを x で「自分で止めたもの」にする
    w.until("落ちたものは、動かしておくもののまま", lambda: state("alpha/typo")["keep_running"])
    w.keys("x")
    w.expect("落ちた server で x: 確認が出る", screen='Stop server "alpha/typo"? (y/n)')
    w.keys("y")
    w.until("自分で止めたものになる", lambda: not state("alpha/typo")["keep_running"])
    w.expect("落ちたときの表示は残る", list="stopped (exit 127)")
    w.until("start --all では起動しない", lambda: [s["server"] for s in w.cli("server", "start", "--all")["servers"]]
            == ["alpha/" + name for name in brief])

    # フォルダを変えても、動いているものを見失わない
    w.cli("server", "start", "alpha/hold")
    old = state("alpha/hold")
    moved = w.home / "repo-c"
    moved.mkdir()
    w.python("import sys; from meme_workflow import data; data.update_project('alpha', sys.argv[1], 'gamma')", moved)
    now = state("gamma/hold")
    w.until("フォルダと名前を変えても、動いているまま", lambda: (now["state"], now["pid"], now["pane"], now["keep_running"])
            == ("running", old["pid"], old["pane"], True), now)
    w.keys("a")
    w.expect("a で、別の行に出ない", list=("cat  ", "gamma/hold"), no_list="fish  ")
    w.cli("server", "restart", "gamma/hold")
    w.until("起動し直すと、前のものは終わっていて、新しいフォルダで動く", lambda: not alive(old["pid"])
            and w.info(old["pane"], "pane_current_path") == str(moved))
    last_pid = state("gamma/hold")["pid"]
    w.cli("server", "stop", "gamma/hold")
    w.until("止めると、プロセスが終わる", lambda: not alive(last_pid))
