"""右の置き場のペインが消えた後の作り直し
もう一度の実行と reload のどちらでも、一覧と会話のペインを消さずに左右2つへ戻る。
"""
from harness import ENTER, MANAGER, ctrl


def run(w):
    w.start()
    w.fixture()
    w.open("開く", level="PROJECTS", right="P-ONE", panes=2, width=50)
    ui = w.ui

    def kept(label):
        w.until(label + ": 一覧のペインと、会話のプロセスは同じ", lambda: w.ui == ui
                and w.info(w.pane_a, "pane_pid") == str(w.pid_a) and w.info(w.pane_b, "pane_pid") == str(w.pid_b))

    # 会話を借りていない: 置き場のペインで Ctrl-C を打たれた
    for args in ((), ("reload",)):
        name = " ".join(("meme-workflow",) + args)
        w.keys("j", ENTER, "j")
        w.expect(name + ": 終了済みの行。右には何も借りていない", note="NOTE-BODY-E", borrowed="", homes={w.placeholder: MANAGER})
        old = w.placeholder
        w.tmux("send-keys", "-t", old, "C-c")
        w.expect(name + ": 置き場が消えて、一覧だけになる", panes=1, homes={old: None})
        w.run(*args)
        w.expect(name + ": 左右2つに戻る", on=MANAGER, panes=2, width=50, borrowed="", note="NOTE-BODY-E",
                 homes={w.placeholder: MANAGER})
        w.keys("k")
        w.expect(name + ": 選んだ会話が、右にまた出る", right="P-ONE", panes=2, width=50, homes={w.placeholder: "aa"})
        kept(name)
        w.keys("q", "g")
        w.expect(name + ": PROJECTS へ戻る", level="PROJECTS")

    # 会話を借りている: 置き場は会話の元の場所に居て、その tmux セッションごと閉じられた
    for args, key, pane, mark in (((), "j", w.pane_a, "P-ONE"), (("reload",), ctrl("j"), w.pane_b, "P-BB")):
        name = " ".join(("meme-workflow",) + args) + "(会話を借りている)"
        w.keys(key, "i")
        w.expect(name + ": 会話の中にいる", inside=True, borrowed=pane)
        old = w.placeholder
        w.tmux("kill-session", "-t", "=" + w.homes()[old])
        w.expect(name + ": 置き場だけが消える", panes=2, homes={old: None, pane: MANAGER})
        w.run(*args)
        w.until(name + ": 置き場を作り直す", lambda: w.placeholder != old and w.placeholder in w.homes())
        w.expect(name + ": 会話は右に出たまま、その中にいる", on=MANAGER, inside=True, borrowed=pane, right=mark, panes=2, width=50)
        kept(name)
        home = w.homes()[w.placeholder]
        w.keys(ctrl("q"), ctrl("j"))
        w.expect(name + ": 別の会話に替えると、置き場の居た所へ戻る", homes={pane: home}, panes=2)
        w.keys(ctrl("k"))
        w.expect(name + ": 選び直すと、右にまた出る", borrowed=pane, right=mark, panes=2)
        w.keys("q", "g")
        w.expect(name + ": PROJECTS へ戻る", level="PROJECTS")

    # 一覧も置き場も無い: 管理用のセッションごと作り直すが、右に残った会話は消さない
    w.keys("j", "i")
    w.expect("作り直し: 会話の中にいる", inside=True, borrowed=w.pane_a)
    w.tmux("kill-session", "-t", "=" + w.homes()[w.placeholder])
    w.tmux("kill-pane", "-t", w.ui)
    w.expect("作り直し: 会話だけが管理画面に残る", panes=1, homes={w.pane_a: MANAGER})
    w.run()
    w.until("作り直し: 別の一覧になる", lambda: w.ui not in ("", ui))
    ui = w.ui
    w.expect("作り直し: 左右2つに戻り、会話も出せる", on=MANAGER, panes=2, width=50, right="P-ONE")
    kept("作り直し")
