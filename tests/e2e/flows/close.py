"""Claude Code が終わった窓を閉じる(/exit・x・R・異常終了)・起動に失敗した窓は残す
fish があれば fish で動かす。置き場が余らず、tmux セッションが消えた後も起動できること。
"""
import os
import shutil
import signal

from harness import ENTER, MANAGER, ctrl


def run(w):
    w.start(shutil.which("fish") or "/bin/bash")
    w.fixture()

    def gone(label, pane):
        w.until(label + ": 窓が残らない", lambda: pane not in w.homes())
        w.expect(label + ": 左右2つに戻り、置き場も余らない", panes=2, width=50, borrowed=w.pane_a, right="P-ONE", inside=False)
        w.until(label + ": 置き場は、借りたペインの元の場所に1つだけ",
                lambda: w.homes()[w.placeholder] == "aa" and "mw-alpha" not in w.sessions())

    def new(number):
        w.keys("n", "1", "1")
        pane = w.launched("%d 回目の起動" % number, number)["pane"]
        w.expect("起動して、右の中にいる", inside=True, borrowed=pane, list="started %d" % number,
                 right="CLAUDE-READY %d" % number)
        return pane

    w.open("開く", level="PROJECTS", right="P-ONE")
    w.keys("j")
    w.expect("alpha のセッション", level="SESSIONS  alpha")
    pane = new(1)
    w.keys(ctrl("d"))
    gone("中で終わる", pane)

    pane = new(2)
    w.keys(ctrl("q"))
    w.expect("tmux セッションが消えた後も起動できる。C-q で一覧へ", inside=False, borrowed=pane)
    w.keys("x")
    w.expect("x: 確認が出る", screen="Close Claude Code session")
    w.keys("y")
    gone("x", pane)

    pane = new(3)
    w.keys(ctrl("q"))
    w.expect("C-q: 一覧へ", inside=False, borrowed=pane)
    w.keys("R", ENTER)
    fresh = w.launched("R: 新しいセッションを起動する", 4)["pane"]
    w.until("R: 元の窓は残らない", lambda: pane not in w.homes())
    w.expect("R: 新しい窓の中にいる", inside=True, borrowed=fresh, panes=2, homes={w.placeholder: "mw-alpha"}, right="CLAUDE-READY 4")
    w.until("見届けた印が付く", lambda: w.info(fresh, "@mw_pane").startswith("started "))
    w.tmux("set-option", "-p", "-t", fresh, "@mw_pane", "started 1")      # 起動してから時間がたったことにする
    os.kill(w.launches()[-1]["pid"], signal.SIGKILL)
    gone("異常終了", fresh)

    (w.home / "fail").touch()
    w.keys("n", "1", "1")
    pane = w.launched("起動に失敗する", 5)["pane"]
    w.expect("エラーが右に出て、その中にいる", inside=True, borrowed=pane, right=("LAUNCH-ERROR", "This shell stays open"))
    w.stays("起動に失敗した窓は閉じない", lambda: w.option("@mw_borrowed") == pane, 1.5)
    w.keys(ctrl("q"))
    w.stays("一覧に戻っても、選んだまま読める", lambda: w.option("@mw_borrowed") == pane, 1.5)
    w.keys("x")
    w.expect("x: 確認が出る", screen="Close pane")
    w.keys("y")
    gone("失敗した窓", pane)
    (w.home / "fail").unlink()

    pane = new(6)
    w.keys(ctrl("q"))
    w.expect("C-q: 一覧へ", inside=False, borrowed=pane)
    w.keys("o")
    w.expect("o: その窓へ画面ごと移る", on="mw-alpha")
    w.keys(ctrl("d"))
    w.expect("最後の窓が閉じても、端末は tmux から切り離されず管理画面に移る", on=MANAGER, panes=2)
    gone("画面ごと移った窓", pane)
    w.until("端末は同じまま", lambda: w.client.poll() is None)
