"""表示したままの入れ替え・一覧が落ちたとき・作り直し
写しのソースを書き換えて試す。端末、右のペイン、その中のプロセスは動かない。
"""
import os
import shutil
import signal

from harness import ENTER, MANAGER, ROOT, alive, ctrl


def run(w):
    shutil.copytree(ROOT / "meme_workflow", w.home / "src/meme_workflow", ignore=shutil.ignore_patterns("__pycache__"))
    w.source = w.home / "src"
    code = w.source / "meme_workflow/tui.py"
    good = code.read_text()
    w.start()
    w.fixture()

    def pid():
        return w.info(w.ui, "pane_pid")

    def replaced(label, old):
        w.until(label, lambda: pid() not in ("", old), old)
        return pid()

    w.open("開く", level="PROJECTS", right="P-ONE")
    w.keys("j", ENTER)
    w.expect("alpha のセッションの中にいる", inside=True, borrowed=w.pane_a, level="INPUT  alpha  >  目的A")
    ui, old = w.ui, pid()
    w.run()
    w.until("ソースが同じなら、一覧を入れ替えない", lambda: pid() == old)
    code.write_text(good + "\n# changed\n")
    w.run()
    old = replaced("ソースが変わっていれば、一覧を入れ替える", old)
    w.expect("端末・借りたペイン・右の中の居場所はそのまま", on=MANAGER, inside=True, borrowed=w.pane_a, panes=2,
             homes={w.pane_a: MANAGER, w.placeholder: "aa"}, level="INPUT  alpha  >  目的A")
    w.until("左のペインも、借りたペインのプロセスも同じ",
            lambda: w.ui == ui and w.info(w.pane_a, "pane_pid") == str(w.pid_a) and alive(w.pid_a))
    w.keys("Z")
    w.expect("打った文字は、借りたペインに届く", right="Z")
    w.keys(ctrl("q"))
    w.expect("C-q: 入れ替える前と同じ行へ戻る", inside=False, level="SESSIONS  alpha", note="NOTE-BODY-A")

    w.keys("j")
    w.expect("終了済みの行を選ぶ", note="NOTE-BODY-E", borrowed="")
    w.run("reload")
    old = replaced("reload: ソースが同じでも入れ替える", old)
    w.expect("選んでいた行のまま。右には何も借りない", on=MANAGER, inside=False, level="SESSIONS  alpha", note="NOTE-BODY-E",
             borrowed="")

    w.keys("q", ctrl("j"), "i")
    w.expect("beta のセッションの中にいる", inside=True, borrowed=w.pane_b, level="INPUT  beta  >  bb")
    # 選んでいる行もソースも記録していない前の版。消した後に書き足されないよう、一覧を止めておく
    os.kill(int(old), signal.SIGSTOP)
    for name in ("@mw_source", "@mw_view"):
        w.tmux("set-option", "-u", "-t", "=%s:" % MANAGER, name)
    w.run()
    old = replaced("記録の無い前の版も入れ替える", old)
    w.expect("右に出しているペインと、その中の居場所を保つ", on=MANAGER, inside=True, borrowed=w.pane_b)
    w.keys(ctrl("q"))
    w.expect("C-q: 右に出していたペインの行へ戻る", level="SESSIONS  beta", inside=False)

    code.write_text(good + '\ndef main():\n    raise RuntimeError("BROKEN-UI")\n')
    w.run()
    w.expect("新しいコードが起動できなければ、エラーを左のペインに残す", screen="BROKEN-UI", panes=2, on=MANAGER)
    code.write_text(good)
    w.run()
    w.expect("直して実行すると、同じ行から続ける", level="SESSIONS  beta", right="P-BB", panes=2)

    clients = w.tmux("list-clients", "-F", "#{client_pid}")
    w.tmux("kill-pane", "-t", w.pane_b)
    w.expect("借りているペインが消えても、一覧は動き、左右2つのまま", panes=2, width=50, borrowed="", inside=False)
    w.keys("g")
    w.expect("別の行を選べば、右にまた出る", right="P-ONE", level="PROJECTS")
    w.tmux("kill-pane", "-t", w.ui)
    w.until("一覧が落ちたら、置き場は管理画面に戻り、端末は管理画面を映したまま",
            lambda: w.homes().get(w.placeholder) == MANAGER and w.homes()[w.pane_a] == "aa" and w.on() == MANAGER)
    w.run()
    w.expect("開き直すと、作り直される", on=MANAGER, panes=2, width=50, right="P-ONE")
    w.until("別の一覧になる", lambda: w.ui != ui)
    w.keys(ctrl("j"), ctrl("k"))
    w.expect("作り直した後も、Project を移れる", right="P-ONE")
    ui = w.ui
    w.tmux("set-option", "-t", "=%s:" % MANAGER, "@mw_layout", "1")
    w.run()
    w.until("前の版の並べ方で作られていたら、作り直す", lambda: w.ui != ui and w.ui in w.panes())
    w.expect("作り直した後も左右2つ", on=MANAGER, panes=2, right="P-ONE")
    w.until("端末は、一度も tmux から切り離されない",
            lambda: w.tmux("list-clients", "-F", "#{client_pid}") == clients and w.client.poll() is None)
