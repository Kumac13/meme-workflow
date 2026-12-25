"""隣のペインを開くフォルダ(最後に担当を動かした worktree)・変更中のファイルを vim で開く
worktree は、会話が動かした担当の記録から求める。
"""
from harness import DOWN, ENTER, ESC, MANAGER, ctrl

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

# worktree cwd の担当に、続きの依頼を出した記録
AGAIN = """
import sys
from contextlib import closing
from meme_workflow import store
sid, cwd = sys.argv[1:]
with closing(store.connect()) as db, db:
    worker = db.execute("SELECT id FROM workers WHERE cwd=?", (cwd,)).fetchone()[0]
    db.execute("INSERT INTO dispatches(id,worker_id,context_id,request_id,digest,prompt,history_seq,state,parent_session) "
               "VALUES('again',?,'c','again','d','p',0,'succeeded',?)", (worker, sid))
"""


def run(w):
    w.start()
    w.tig()
    w.fixture()
    w.repository(w.a)
    trees = [w.a / ".claude/worktrees" / name for name in ("fix-agg", "add-export", "merged")]
    for tree in trees:
        w.git(w.a, "worktree", "add", "-q", "-b", tree.name, str(tree))
    w.python(SEED, w.sid_a, w.a, *trees)
    w.open("開く", level="PROJECTS", right="P-ONE")
    w.keys("i")
    w.expect("会話の中へ", inside=True)

    def opened(label, text, title):
        w.expect(label, panes=3, inside=True)
        pane = next(iter(w.sides()))
        w.until(label + ": 場所", lambda: text in w.capture(pane, "-J") + "\n")
        w.until(label + ": 枠の名前", lambda: w.sides()[pane] == (MANAGER, title), w.sides())
        return pane

    def ended(*keys):
        w.keys(*keys)
        w.expect("終わると、左右2つに戻る", panes=2)
        w.until("会話の中に戻る", lambda: w.info("=%s:" % MANAGER, "pane_id") == w.pane_a)

    w.prefix("t")
    opened("取り込み前の worktree が無ければ、会話を始めたフォルダ", "in %s\n" % w.a, "tig   repo-a (main)")
    ended("q")
    (trees[0] / "new.txt").write_text("NEW-FILE\n")
    w.prefix("t")
    opened("未コミットの変更がある worktree が1つなら、そこ", "in %s\n" % trees[0], "tig   repo-a / wt:fix-agg (fix-agg)")
    ended("q")
    w.prefix("e")
    opened("変更中のファイルが1つなら、そのまま vim で開く", "NEW-FILE", "vim   repo-a / wt:fix-agg (fix-agg)")
    ended(":q", ENTER)

    (trees[1] / "b.txt").write_text("b\n")
    w.git(trees[1], "add", ".")
    w.git(trees[1], "commit", "-qm", "second")
    w.prefix("t")
    opened("2つあっても聞かずに、最後に担当を動かしたほう。取り込み済みの worktree は飛ばす",
           "in %s\n" % trees[1], "tig   repo-a / wt:add-export (add-export)")
    ended("q")
    w.prefix("e")
    w.expect("変更の無い worktree では、開かずに知らせる", screen="No changed files in add-export", panes=2, inside=True)
    w.until("右にいるので、端末の一番下にも出す", lambda: "message: No changed files in add-export" in w.notices())
    w.python(AGAIN, w.sid_a, trees[0])
    w.prefix("t")
    opened("続きの依頼を出したら、そちら", "in %s\n" % trees[0], "tig   repo-a / wt:fix-agg (fix-agg)")
    ended("q")

    (trees[0] / "a.txt").write_text("CHANGED-FILE\n")
    w.prefix("e")
    w.expect("変更中のファイルが2つ以上なら、左の画面で選ぶ", inside=False, panes=2,
             screen=("Open in vim   fix-agg   1/2", "[1] a.txt", "[2] new.txt"))
    w.until("左の画面の一番上から出る", lambda: "[2] new.txt" in "\n".join(w.capture(w.ui).split("\n")[:4]))
    w.prefix("l")
    w.expect("選ぶ途中で右へ", inside=True, screen="1/2")
    w.keys(ctrl("q"))
    w.expect("C-q で戻っても、選ぶ画面のまま", inside=False, screen="1/2")
    w.keys("j")
    w.expect("j が効く", screen="2/2")
    w.tmux("set-option", "-g", "mouse", "on")
    w.keys("\x1b[<0;100;20M", "\x1b[<0;100;20m")
    w.expect("マウスで右へ", inside=True, screen="2/2")
    w.keys("\x1b[<0;10;20M", "\x1b[<0;10;20m")
    w.expect("マウスで戻る", inside=False, screen="2/2")
    w.keys("k")
    w.expect("k が効く", screen="1/2")
    w.keys(ctrl("j"))
    w.expect("C-j: やめて、隣の Project の会話の中へ", inside=True, right="P-BB", no_screen="Open in vim")
    w.keys(ctrl("k"))
    w.expect("C-k: 元の会話へ", inside=True, right="P-ONE")
    w.prefix("e")
    w.expect("もう一度選ぶ", inside=False, screen="1/2")
    w.prefix("t")
    opened("選ぶ画面のまま t: 選ぶのをやめて、tig を開く", "in %s\n" % trees[0], "tig   repo-a / wt:fix-agg (fix-agg)")
    w.expect("選ぶ画面は消える", no_screen="Open in vim")
    ended("q")
    w.prefix("e")
    w.expect("もう一度選ぶ", inside=False, screen="1/2")
    w.keys(ESC)
    w.expect("Esc: やめて、会話の中へ戻る", inside=True, panes=2, no_screen="Open in vim")
    w.prefix("e")
    w.expect("もう一度選ぶ", inside=False, screen="1/2")
    w.keys(DOWN)
    w.expect("下へ", screen="2/2")
    w.keys(ENTER)
    opened("選んだファイルを開く", "NEW-FILE", "vim   repo-a / wt:fix-agg (fix-agg)")
    w.tmux("select-pane", "-t", w.pane_a)
    w.prefix("e")
    w.expect("vim で開いている間にもう一度。vim の swap は並ばない", screen=("Open in vim   fix-agg   1/2", "new.txt"), no_screen=".sw")
    w.keys(ESC)
    w.expect("やめる", inside=True, no_screen="Open in vim")
    w.tmux("select-pane", "-t", next(iter(w.sides())))
    ended(":q", ENTER)

    # 知らせの文字は、# や % があってもそのまま出す
    odd = w.home / "o#{pane_id}%H"
    odd.mkdir()
    w.repository(odd)
    w.prefix("s")
    opened("シェル", "$", "shell   repo-a / wt:fix-agg (fix-agg)")
    w.keys("cd '%s'" % odd, ENTER)
    w.until("フォルダを移る", lambda: w.info(next(iter(w.sides())), "pane_current_path") == str(odd))
    w.prefix("e")
    w.until("# や % の入った名前も、そのまま出る", lambda: "message: No changed files in " + odd.name in w.notices())
    w.prefix("q")
    w.expect("シェルを閉じる", panes=2)

    w.keys(ctrl("j"))
    w.expect("git 管理外の beta へ", right="P-BB")
    for key in "te":
        w.keys(ctrl("k"), ctrl("j"))          # 前の知らせを消す
        w.expect("知らせが消える", no_screen="Not a git repository")
        w.prefix(key)
        w.expect(key + ": git 管理外では開かない", screen="Not a git repository", panes=2, inside=True)
    w.until("右にいるので、端末の一番下にも出す", lambda: w.notices().count("message: Not a git repository") == 2)
