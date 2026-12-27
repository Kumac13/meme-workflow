"""server が終わるのを待っている間の、一覧の入れ替えと Project の変更
待つ処理は一覧の外で最後まで進み、最後は正しい状態になる。
"""
from flows._slow import Servers
from harness import alive


def run(w):
    s = Servers(w, "slow", "deaf")
    pane, state, starts, row, confirm = s.pane, s.state, s.starts, s.row, s.confirm

    old, ui = starts("slow")[-1], w.info(w.ui, "pane_pid")
    confirm("R", "slow")
    w.until("R: 待っている", lambda: "stopping" in row("slow"))
    w.run("reload")
    w.until("入れ替えた一覧でも stopping と出る", lambda: w.info(w.ui, "pane_pid") != ui and "stopping" in row("slow") and alive(old))
    w.until("入れ替えても、起動し直しまで進む", lambda: len(starts("slow")) == 2 and not alive(old) and "running" in row("slow"))
    w.until("動かしておくもののまま", lambda: state("slow")["keep_running"] and state("slow")["state"] == "running")

    old = starts("slow")[-1]
    confirm("x", "slow")
    w.until("x: 待っている", lambda: "stopping" in row("slow"))
    w.run("reload")
    w.until("CLI の stop は、一覧が始めた停止が終わるまで待って、結果を返す",
            lambda: w.cli("server", "stop", "alpha/slow")["state"] == "stopped" and not alive(old))
    w.expect("入れ替えた後も、最後は stopped", list="1 stopped", no_list="stopping")
    w.until("自分で止めたものになる", lambda: not state("slow")["keep_running"])

    w.keys("j")
    w.expect("deaf の行へ", borrowed=pane["deaf"])
    confirm("R", "deaf")
    w.until("deaf: 待っている", lambda: "stopping" in row("deaf"))
    w.run("reload")
    w.resize(180, 60)
    w.expect("10秒で終わらなければ、入れ替えた一覧に、45桁でも起動し直さなかったと分かり、running に戻る", no_list="stopping", width=45,
             screen='Not restarted: "alpha/deaf" did not end')
    if w.verbose:
        print(w.capture(w.ui))
    w.until("前のプロセスのまま", lambda: "running" in row("deaf") and alive(starts("deaf")[0]) and len(starts("deaf")) == 1)

    # 待っている間に Project の名前とフォルダを変えても、起動し直しまで進む
    w.keys("k", "r")
    w.until("slow: また動く", lambda: len(starts("slow")) == 3 and "running" in row("slow"))
    confirm("R", "slow")
    w.until("slow: 待っている", lambda: "stopping" in row("slow"))
    moved = w.home / "repo-c"
    moved.mkdir()
    w.python("import sys; from meme_workflow import data; data.update_project('alpha', sys.argv[1], 'gamma')", moved)
    s.project = "gamma"
    w.until("変えた後の名前で stopping と出る", lambda: "stopping" in row("slow"))
    w.until("新しいフォルダで起動し直す", lambda: len(starts("slow")) == 4 and "running" in row("slow")
            and w.info(pane["slow"], "pane_current_path") == str(moved))
