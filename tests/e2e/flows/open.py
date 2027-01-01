"""開く・行と Project を移る・右の中で打つ・離れる
右に出るのは本物のペインで、離れると元の場所へ戻る。
"""
from harness import ENTER, MANAGER, ctrl


def run(w):
    w.start()
    w.fixture()
    before = w.sessions()

    # 一覧は、入力が 0.3 秒途切れるまで手が空かない。画面が出たら、間を置かずに打つ
    w.keys("meme-workflow", ENTER)
    w.until("一覧の画面が出る", lambda: w.on() == MANAGER and "PROJECTS" in w.capture(w.option("@mw_ui")))
    w.keys("i")
    w.until("すぐに i: 右へ入る", lambda: w.info("=%s:" % MANAGER, "pane_index") == "1")
    w.keys(ctrl("q"))
    w.locate()
    w.expect("すぐに C-q: 一覧へ戻り、右には届かない。左右2つのペインが並び、借りたペインの元の場所に置き場が居る", inside=False,
             on=MANAGER, level="PROJECTS", panes=2, width=50, list=(" alpha", " beta", " (other)", "目的A"), note="# alpha",
             right="P-ONE", no_right=("P-TWO", "^Q"), borrowed=w.pane_a, homes={w.pane_a: MANAGER, w.placeholder: "aa"})
    # 一覧は 0.3 秒ごとに右のペインを見直す。見直しのたびに出し入れする不具合を拾う
    w.stays("右のペインは、見直しのたびに出入りしない", lambda: w.homes()[w.pane_a] == MANAGER, 0.7)
    w.until("ほかの tmux セッションは変わらない", lambda: w.sessions() == before | {MANAGER}, w.sessions())

    w.keys("j")
    w.expect("j: 最初のセッションの行。Note が出る", level="SESSIONS  alpha", note="NOTE-BODY-A", no_note="status:",
             rule=("NOTE  #1067  実装", " 1-"), right="P-ONE")
    w.keys(ctrl("j"))
    w.expect("C-j: 次の Project。前のペインは元の場所へ戻る", level="SESSIONS  beta", right="P-BB",
             homes={w.pane_a: "aa", w.pane_b: MANAGER, w.placeholder: "bb"})
    w.keys(ctrl("k"))
    w.expect("C-k: 前の Project", level="SESSIONS  alpha", right="P-ONE", homes={w.pane_b: "bb"})

    w.keys(ENTER)
    w.expect("Enter: 右の中へ", inside=True, level="INPUT  alpha  >  目的A")
    w.keys("hi", ctrl("n"), ctrl("p"))
    w.expect("打った文字と C-n / C-p は、本物のペインに届く", right="hi^N^P")
    w.keys(ctrl("j"))
    w.expect("中で C-j: 隣の Project へ。中に居たまま", inside=True, right="P-BB", borrowed=w.pane_b)
    w.keys(ctrl("k"))
    w.expect("中で C-k: 戻る。中に居たまま", inside=True, right="P-ONE", borrowed=w.pane_a)
    w.keys(ctrl("k"))
    w.expect("ペインの無いまとまりへは、一覧に戻って移る", inside=False, level="SESSIONS  (servers)", borrowed="",
             note="No servers. Press n to add one")
    w.keys(ctrl("k"))
    w.expect("一覧で C-k: 前の Project へ", inside=False, level="SESSIONS  (other)", borrowed="", note="NOTE-BODY-O")
    w.keys(ctrl("j"), ctrl("j"))
    w.expect("一覧で C-j: 次の Project へ。SESSIONS のまま", inside=False, level="SESSIONS  alpha", right="P-ONE")
    w.keys("a", "j")
    w.expect("j で切り替わる。Claude Code の無いペインも右に出る", right="P-TWO", no_right="P-ONE", note="No Claude Code session")
    w.keys("k")
    w.expect("k: 前の行へ戻る", right="P-ONE")

    w.keys("o")
    w.expect("o: そのペインへ画面ごと切り替える。借りたペインは元の場所", on="aa",
             homes={w.pane_a: "aa", w.placeholder: MANAGER})
    w.tmux("switch-client", "-t", "start")
    w.open("開き直すと、同じ階層と行に戻る", on=MANAGER, level="SESSIONS  alpha", right="P-ONE")
    w.keys("q")
    w.expect("q: PROJECTS へ", level="PROJECTS")
    w.keys("q")
    w.expect("q(PROJECTS): 直前の tmux セッションへ離れる。借りたペインは元の場所", on="start",
             homes={w.pane_a: "aa", w.placeholder: MANAGER})
