"""会話の隣にペインを開く(prefix の後に t / e / s / v)・開くフォルダ・会話を移る・終わる
隣のペインは会話と一緒に裏へ回り、プロセスを保ったまま戻る。一覧に行は増えず、会話が終われば残らない。
"""
import os
import signal

from harness import DOWN, ENTER, ESC, MANAGER, ctrl

BACK = "meme-workflow-side"
# 会話 sid が、cwd で担当を動かした記録
SEED = """
import sys
from contextlib import closing
from meme_workflow import store
sid, *folders = sys.argv[1:]
with closing(store.connect()) as db, db:
    project = store.project(db, "alpha")["id"]
    db.execute("INSERT INTO contexts(id,project_id,title) VALUES('c',?,'t')", (project,))
    for i, cwd in enumerate(folders):
        db.execute("INSERT INTO workers(id,context_id,project_id,cwd,provider,mode) VALUES(?,'c',?,?,'claude','edit')", (str(i), project, cwd))
        db.execute("INSERT INTO dispatches(id,worker_id,context_id,request_id,digest,prompt,history_seq,state,parent_session) "
                   "VALUES(?,?,'c',?,'d','p',0,'succeeded',?)", (str(i), str(i), str(i), sid))
"""


def run(w):
    w.start()
    w.tig()
    w.fixture()
    w.repository(w.a)
    w.open("開く", level="PROJECTS", right="P-ONE", panes=2)
    rows = ["alpha", "目的A", "[sub1] 終了した目的", "beta", "bb", "(other)", "場所不明の目的", "(servers)"]

    def frame(pane):
        """上の枠に出る文字。"""
        return w.tmux("display-message", "-p", "-t", pane, "#{T:pane-border-format}").strip()
    w.until("枠の名前", lambda: frame(w.ui) == "LIST / NOTE" and frame(w.pane_a).startswith("SESSION   C-j/C-k"), frame(w.ui))
    size = w.info(w.pane_a, "pane_width"), w.info(w.pane_a, "pane_height")

    def where(pane):
        return [int(w.info(pane, "pane_" + k)) for k in ("left", "top", "width", "height")]

    w.keys("i")
    w.expect("右の中へ。案内に、いまの prefix とキーが出る", inside=True, screen=(
        "C-b then t: tig, e: vim, s/v: shell", "C-b then q: close tig/vim/shell", "C-b then h/j/k/l: move, [: copy"))
    w.prefix("t")
    tig = w.until("t: 会話の隣に tig が開く", lambda: next(iter(w.sides()), ""))
    w.expect("その中にいる。一覧に行は増えない", inside=True, panes=3, width=50, borrowed=w.pane_a, level="INPUT  alpha  >  目的A")
    w.until("会話を始めたフォルダで、tig status を動かす", lambda: "TIG status in %s" % w.a in w.capture(tig, "-J"))
    w.until("枠に、開いたものと場所とブランチが出る", lambda: frame(tig) == "tig   repo-a (main)", frame(tig))
    w.until("会話が横長なので、横に並ぶ", lambda: where(tig)[1] == where(w.pane_a)[1] and where(tig)[0] > where(w.pane_a)[0])
    w.until("一覧の行はそのまま", lambda: [r.strip().split("  ")[0] for r in w.state()["list"].splitlines() if r.strip()] == rows,
            w.state()["list"])
    pid, placed = w.info(tig, "pane_pid"), where(tig)

    w.keys(ctrl("j"))
    w.expect("C-j: 別の会話へ移ると、tig も裏へ回る", inside=True, right="P-BB", panes=2, homes={tig: BACK, w.pane_a: "aa"})
    w.stays("裏のペインも、一覧の行にならない", lambda: BACK not in w.capture(w.ui) and "TIG" not in w.capture(w.ui), 0.7)
    w.keys(ctrl("k"))
    w.expect("C-k: 戻ると、並んで出る", inside=True, right="P-ONE", panes=3, homes={tig: MANAGER})
    w.until("同じプロセスのまま、同じ場所", lambda: w.info(tig, "pane_pid") == pid and where(tig) == placed, where(tig))
    w.until("裏の置き場は残らない", lambda: BACK not in w.sessions())

    w.prefix("s")
    w.expect("会話の中で s: シェルを開く", panes=4, inside=True)
    shell = next(p for p in w.sides() if p != tig)
    w.until("会話の下に並ぶ", lambda: where(shell)[0] == where(w.pane_a)[0] and where(shell)[1] > where(w.pane_a)[1])
    w.keys("cd sub1; echo IN-$((40+2))", ENTER)
    w.until("シェルの中にいる", lambda: "IN-42" in w.capture(shell))
    w.prefix("t")
    w.expect("シェルの中で t", panes=5)
    inner = next(p for p in w.sides() if p not in (tig, shell))
    w.until("そのシェルの、いまのフォルダで開く", lambda: "TIG status in %s/sub1" % w.a in w.capture(inner, "-J"))
    w.keys("q")
    w.expect("q: tig が終わるとペインごと消える", panes=4, homes={inner: None})
    w.keys(ctrl("q"))
    w.expect("C-q: 一覧へ", inside=False)
    before = {p: (w.info(p, "pane_pid"), where(p)) for p in (w.pane_a, tig, shell)}
    w.tmux("switch-client", "-t", "start")
    w.expect("管理画面を離れると、会話は元の場所、隣のペインは裏", on="start",
             homes={w.pane_a: "aa", tig: BACK, shell: BACK, w.placeholder: MANAGER})
    w.open("開き直す", on=MANAGER, panes=4, right="P-ONE", width=50)
    w.until("2つとも、同じプロセスで同じ場所に並ぶ",
            lambda: {p: (w.info(p, "pane_pid"), where(p)) for p in before} == before, before)
    old = w.info(w.ui, "pane_pid")
    w.run("reload")
    w.until("一覧を入れ替える", lambda: w.info(w.ui, "pane_pid") not in ("", old))
    w.expect("一覧を入れ替えても、並んだまま", panes=4, borrowed=w.pane_a, homes={tig: MANAGER, shell: MANAGER})
    w.keys(ctrl("j"), ctrl("k"))
    w.expect("入れ替えた後も、会話と一緒に動く", panes=4, homes={tig: MANAGER, shell: MANAGER, w.pane_b: "bb"})

    w.tmux("send-keys", "-t", tig, "q")
    w.tmux("send-keys", "-t", shell, "exit", "Enter")
    w.expect("全部終わると、左右2つに戻る", panes=2, width=50)
    w.until("会話は元の大きさに戻る", lambda: (w.info(w.pane_a, "pane_width"), w.info(w.pane_a, "pane_height")) == size)

    # 変更のある worktree。会話が動かした担当の記録から求める
    tree = w.a / ".claude/worktrees/fix-agg"
    w.git(w.a, "worktree", "add", "-q", "-b", tree.name, str(tree))
    w.python(SEED, w.sid_a, w.a, tree)
    (tree / "new.txt").write_text("NEW-FILE\n")

    def opened(label, text, title):
        w.expect(label, panes=3, inside=True)
        pane = next(iter(w.sides()))
        w.until(label + ": 場所と枠の名前", lambda: text in w.capture(pane, "-J") + "\n" and w.sides()[pane] == (MANAGER, title), w.sides())
        return pane

    def ended(*keys):
        w.keys(*keys)
        w.expect("終わると、左右2つに戻る", panes=2)
        w.until("会話の中に戻る", lambda: w.info("=%s:" % MANAGER, "pane_id") == w.pane_a)
    w.keys("i")
    w.expect("右の中へ", inside=True)
    w.prefix("t")
    opened("未コミットの変更がある worktree が1つなら、そこで tig", "in %s\n" % tree, "tig   repo-a / wt:fix-agg (fix-agg)")
    ended("q")
    w.prefix("e")
    opened("変更中のファイルが1つなら、そのまま vim で開く", "NEW-FILE", "vim   repo-a / wt:fix-agg (fix-agg)")
    ended(":q", ENTER)
    (tree / "a.txt").write_text("CHANGED-FILE\n")
    w.prefix("e")
    w.expect("変更中のファイルが2つ以上なら、左の画面で選ぶ", inside=False, panes=2,
             screen=("Open in vim   fix-agg   1/2", "[1] a.txt", "[2] new.txt"))
    w.keys(ESC)
    w.expect("Esc: やめて、会話の中へ戻る", inside=True, panes=2, no_screen="Open in vim")
    w.prefix("e")
    w.expect("もう一度選ぶ", inside=False, screen="1/2")
    w.keys(DOWN)
    w.expect("下へ", screen="2/2")
    w.keys(ENTER)
    opened("選んだファイルを開く", "NEW-FILE", "vim   repo-a / wt:fix-agg (fix-agg)")
    ended(":q", ENTER)
    w.prefix("t")
    tig = opened("また tig を開く", "in %s\n" % tree, "tig   repo-a / wt:fix-agg (fix-agg)")

    # prefix の直後に、ホイールの慣性やマウスの移動が挟まっても、次のキーは prefix の後のキーとして扱う
    w.keys(ctrl("b"), "\x1b[<65;100;20M", "\x1b[<35;100;20M", "s")
    w.expect("ホイールとマウスの移動の後の s", panes=4)
    w.prefix("q")
    w.expect("q で閉じる", panes=3)

    # 会話が終わったとき。右に出している会話と、裏の会話
    os.kill(w.pid_a, signal.SIGTERM)
    w.expect("出している会話が終わると、隣のペインも閉じる", panes=2, homes={w.pane_a: None, tig: None})
    w.keys("g", ctrl("j"))
    w.expect("beta へ", right="P-BB")
    w.keys("i")
    w.expect("右の中へ", inside=True)
    w.prefix("t")
    w.expect("git 管理外では開かずに知らせる", screen="Not a git repository", panes=2, inside=True)
    w.until("右にいるので、端末の一番下にも出す", lambda: "message: Not a git repository" in w.notices())
    w.prefix("v")
    w.expect("v: シェルを横に", panes=3, inside=True)
    side = next(iter(w.sides()))
    w.until("git 管理外なら、場所だけが枠に出る", lambda: w.sides()[side] == (MANAGER, "shell   ~/repo-b")
            and where(side)[1] == where(w.pane_b)[1])
    w.keys(ctrl("k"))
    w.expect("裏へ回す", homes={side: BACK})
    os.kill(w.pid_b, signal.SIGTERM)
    w.until("裏の会話が終わっても、残らない", lambda: side not in w.homes() and BACK not in w.sessions())
