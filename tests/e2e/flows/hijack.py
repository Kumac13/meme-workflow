"""右の置き場のペインの中身が、別のプロセスに替わった後の作り直し
もう一度の実行と reload のどちらでも、替わったプロセスを止めずに裏へ移し、右に置き場を出し直す。
"""
from harness import ENTER, MANAGER

OTHER = "echo OTHER-SERVER listening; exec sleep 999"
EMPTY = "The pane that belongs here is shown"      # 置き場の文面


def run(w):
    w.start()
    w.fixture()
    w.tmux("kill-pane", "-t", w.plain)        # aa は、会話のペイン1つだけの tmux セッションにする
    w.open("開く", level="PROJECTS", right="P-ONE", panes=2, width=50, homes={w.pane_a: MANAGER})
    ui = w.ui
    w.keys("a")
    w.expect("普通のペインも一覧に出す", screen="a: hide other panes")
    kept = {}

    def alive(label):
        w.until(label + ": 一覧のペインと、会話と、替わったプロセスは同じ", lambda: w.ui == ui
                and w.info(w.pane_a, "pane_pid") == str(w.pid_a) and w.info(w.pane_b, "pane_pid") == str(w.pid_b)
                and all(w.info(pane, "pane_pid") == pid for pane, pid in kept.items()))

    def replace(label, target):
        """置き場のペインの中身を、外から別のプロセスに替える。"""
        old = w.placeholder
        w.tmux("respawn-pane", "-k", "-t", target, OTHER)
        w.until(label + ": 置き場の中身が替わる", lambda: "OTHER-SERVER" in w.capture(old))
        kept[old] = w.info(old, "pane_pid")
        return old

    def shown(label, old):
        """終了済みの行を選んでいるときの右は置き場で、替わったペインは一覧の行になっている。"""
        def right():
            return "".join(w.capture(pane) for pane in w.panes() if pane != w.ui)
        w.expect(label + ": 終了済みの行を選んでいる", on=MANAGER, panes=2, width=50, borrowed="", note="NOTE-BODY-E",
                 homes={w.pane_a: "aa"})
        w.until(label + ": 右に置き場の文面が出る", lambda: EMPTY in right() and "OTHER-SERVER" not in right(), right())
        w.until(label + ": 替わったペインは裏に居る", lambda: w.homes()[old] not in (MANAGER, "aa", "bb"))
        w.keys("k", "q", "g")
        w.expect(label + ": PROJECTS へ戻る", level="PROJECTS", right="P-ONE")
        w.keys("G")
        w.expect(label + ": (other) の最後の行", level="SESSIONS  (other)", list="sleep", note="NOTE-BODY-O", borrowed="")
        for _ in kept:                        # これまでに替わったペインも並んでいる。1行ずつ、右が追いつくのを待って上へ
            before = w.option("@mw_borrowed")
            if before != old:
                w.keys("k")
                w.until(label + ": 上の行へ", lambda: w.option("@mw_borrowed") not in ("", before))
        w.expect(label + ": 替わったペインが一覧に行として出て、選ぶと右に出る", borrowed=old, right="OTHER-SERVER")
        w.keys("q", "g")
        w.expect(label + ": PROJECTS へ戻る", level="PROJECTS", right="P-ONE")
        alive(label)

    for args in ((), ("reload",)):
        name = " ".join(("meme-workflow",) + args)

        # 会話を右に出している間: 置き場は aa に居て、名前 =aa: で当たる
        label = name + "(会話を右に出している)"
        w.expect(label + ": 置き場は会話の元の場所に居る", borrowed=w.pane_a, homes={w.placeholder: "aa"})
        old = replace(label, "=aa:")
        w.run(*args)
        w.expect(label + ": 会話は右に出たまま", on=MANAGER, borrowed=w.pane_a, right="P-ONE", panes=2, width=50,
                 homes={w.placeholder: "aa"})
        w.keys("j", ENTER, "j")
        shown(label, old)

        # 会話を右に出している間に替わり、終了済みの行を選んでから実行した
        label = name + "(替わった後に終了済みの行を選ぶ)"
        old = replace(label, "=aa:")
        w.keys("j", ENTER, "j")
        w.expect(label + ": 終了済みの行", note="NOTE-BODY-E", borrowed="", homes={old: MANAGER})
        w.run(*args)
        shown(label, old)

        # 会話を右に出していない間: 置き場は管理画面の右に居る
        label = name + "(何も出していない)"
        w.keys("j", ENTER, "j")
        w.expect(label + ": 終了済みの行", note="NOTE-BODY-E", borrowed="", homes={w.placeholder: MANAGER})
        old = replace(label, w.placeholder)
        w.run(*args)
        shown(label, old)

    # 一覧のペインも無い: 管理用のセッションごと作り直すが、替わったプロセスは消さない
    w.expect("作り直し: 会話を右に出している", borrowed=w.pane_a, homes={w.placeholder: "aa"})
    old = replace("作り直し", "=aa:")
    w.tmux("kill-pane", "-t", ui)
    w.run()
    w.until("作り直し: 別の一覧になる", lambda: w.ui not in ("", ui))
    ui = w.ui
    w.expect("作り直し: 左右2つに戻り、会話も出せる", on=MANAGER, panes=2, width=50, right="P-ONE",
             homes={w.placeholder: "aa"})
    w.until("作り直し: 替わったペインは裏に居る", lambda: w.homes()[old] not in (MANAGER, "aa"))
    alive("作り直し")
