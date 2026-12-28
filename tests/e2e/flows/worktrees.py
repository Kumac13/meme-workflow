"""一覧の worktrees の行(衝突・重なり・同じ変更だけ・片付けの保留理由・確かめている server)
一覧だけで気付けて、選ぶと NOTE で辿れる。r で調べ直し、q で戻る。狭い画面でも読める。何も消さない。
"""
import os
from pathlib import Path
import re
import sys
import time

import unicodedata

from harness import Failure


def cells(line):
    """端末で使う桁数。全角は2桁。"""
    return sum(2 if unicodedata.east_asian_width(c) in "WF" else 1 for c in line)

# alpha の worktree で担当が動いた記録(題は "job fix")
SEED = """
import sys
from contextlib import closing
from meme_workflow import store
sid, cwd = sys.argv[1:]
with closing(store.connect()) as db, db:
    project = store.project(db, "alpha")["id"]
    db.execute("INSERT INTO contexts(id,project_id,title) VALUES('c',?,'t')", (project,))
    db.execute("INSERT INTO workers(id,context_id,project_id,cwd,provider,mode) VALUES('w',?,?,?,'claude','edit')", ('c', project, cwd))
    db.execute("INSERT INTO dispatches(id,worker_id,context_id,request_id,digest,prompt,history_seq,state,title,parent_session) "
               "VALUES('d','w','c','r','d','p',0,'succeeded','job fix',?)", (sid,))
"""
LINES = "".join("line %d\n" % n for n in range(1, 13))


def run(w):
    w.start()
    w.fixture()
    w.repository(w.a)
    (w.a / "f.txt").write_text(LINES)
    w.git(w.a, "add", ".")
    w.git(w.a, "commit", "-qm", "lines")
    (w.a / ".git/info/exclude").write_text(".claude/\n")
    base = w.a / ".claude/worktrees"
    tree = {name: base / name for name in ("fix", "other", "draft", "verify")}

    def edit(folder, line, text, commit=True):
        lines = (folder / "f.txt").read_text().splitlines(True)
        lines[line - 1] = text + "\n"
        (folder / "f.txt").write_text("".join(lines))
        if commit:
            w.git(folder, "commit", "-qam", text)

    for name, branch, start in (("fix", "fix", "main"), ("other", "other", "main"), ("draft", "draft", "main")):
        w.git(w.a, "worktree", "add", "-q", "-b", branch, str(tree[name]), start)
    edit(tree["fix"], 2, "fix")                                  # fix と other は同じ行を変えている(衝突)
    edit(tree["other"], 2, "other")
    edit(tree["draft"], 10, "draft", commit=False)               # draft はまだコミットしていない(重なり)
    (tree["fix"] / "notes.txt").write_text("keep\n")             # 片付けの保留理由(untracked)
    # 確かめるために fix と同じ版を出したもの
    w.git(w.a, "worktree", "add", "-q", "-b", "verify/fix", str(tree["verify"]), "fix")
    w.python(SEED, w.sid_a, tree["fix"])
    w.cli("server", "add", "web", "--project", "alpha", "--cwd", str(tree["fix"]),
          tail=(sys.executable, "-c", "import time; time.sleep(600)"))
    w.cli("server", "start", "alpha/web")
    w.cli("server", "check", "begin", "alpha/web", "--holder", "worker A")
    def kept():
        """worktree のフォルダとブランチの名前(HEAD は、この流れの中で動かす)。"""
        listed = w.git(w.a, "worktree", "list", "--porcelain").splitlines()
        return ([line for line in listed if line.startswith(("worktree ", "branch "))],
                w.git(w.a, "for-each-ref", "--format=%(refname)", "refs/heads"))
    before = kept()
    shots = Path(os.environ["E2E_SHOTS"]) if os.environ.get("E2E_SHOTS") else None

    def shot(name):
        if shots:
            shots.mkdir(parents=True, exist_ok=True)
            (shots / (name + ".txt")).write_text(w.capture(w.ui))

    def slow(label, check, seconds=60):
        """裏の詳しい判定(git と lsof)を待つ。ほかの流れと同時に動かすと、12 秒を越えることがある。一覧はその間も動く。"""
        end = time.monotonic() + seconds
        while not check() and time.monotonic() < end:
            time.sleep(0.2)
        w.until(label, check)

    def alpha():
        return next((line for line in w.state(())["list"].splitlines() if line.startswith(" alpha")), "")

    def in_note(label, *texts):
        """NOTE を上から半分ずつ(Ctrl-d)送って、texts が全部出てくるのを確かめる。"""
        w.keys(*["\x15"] * 12)                                    # Ctrl-u で先頭へ
        w.until(label + "(先頭へ)", lambda: "conflicts checked" in w.state(())["note"])
        seen = ""
        for _ in range(40):
            now = w.state(())
            seen += now["note"]
            at = re.search(r"(\d+)-(\d+)/(\d+)", now["rule"])
            if all(text in seen for text in texts) or not at or at.group(2) == at.group(3):
                break                                            # 全部見えたか、末尾に着いた
            w.keys("\x04")
            w.until(label + "(送る)", lambda: w.state(())["rule"] != now["rule"])
        missing = [text for text in texts if text not in seen]
        if missing:
            raise Failure("%s: NOTE に無い %r\n%s" % (label, missing, seen))
        w.passed += 1

    w.open("開く", level="PROJECTS")
    w.until("閉じた Project の行の右端で、衝突に気付ける", lambda: "2 conflict" in alpha(), alpha)
    w.expect("worktrees の行と、PROJECT の NOTE", list="worktrees (4)",
             note="worktrees: 4 (2 conflict, 3 overlap, 1 same)")
    w.until("git 管理外の beta には行が無い", lambda: w.state(())["list"].count("worktrees") == 1)
    shot("1-projects")
    w.reach("worktrees の行へ", "j", note="─ WORKTREES")
    w.expect("選んだ行と案内", level="SESSIONS  alpha", screen=("r: check again", "q: back to projects"), borrowed="")
    w.keys("j")
    w.expect("調べている間も、一覧は動く", level="PROJECTS")
    w.keys("k")
    w.expect("戻る", note="─ WORKTREES", level="SESSIONS  alpha")
    slow("詳しく調べ終わる(片付けの事前判定)", lambda: "clean checked" in w.state(())["note"])
    shot("2-worktrees")
    in_note("衝突・重なり・同じ変更だけを見分け、どちらのブランチ・担当・ファイルか分かる",
            "! conflict: wt:fix (fix) <-> wt:other (other)", "conflicts in: f.txt",
            '"job fix" succeeded', "~ overlap: wt:draft (draft) <-> wt:fix (fix)", "not committed yet: f.txt",
            "= same: wt:fix (fix) <-> wt:verify (verify/fix)", "Nothing to adjust")
    in_note("worktree ごとの片付けの事前判定と保留理由、確かめている server",
            "untracked: There are untracked files", "notes.txt", "not_merged", "not_worker_worktree",
            "server alpha/web: running;", "checking: worker")      # 一覧の幅で折り返す

    # 調べ直す: other を取り込む前に戻した(衝突が無くなる)
    w.git(tree["other"], "reset", "-q", "--hard", "main")
    w.stays("r を押すまでは、前の結果のまま(描くたびには調べない)", lambda: "2 conflict" in w.state(())["list"], seconds=1)
    w.keys("r")
    w.expect("r: 調べ直す", screen="Checking worktrees of alpha")
    slow("衝突が消える", lambda: "conflict" not in w.state(())["list"] and "2 overlap" in w.state(())["list"])
    w.expect("選んでいる行と階層はそのまま", level="SESSIONS  alpha", note="─ WORKTREES")
    shot("3-after-r")
    w.keys("x")
    w.expect("消す操作はしない", screen="Not available on worktrees")
    w.keys("q")
    w.expect("q: Project の一覧へ戻る", level="PROJECTS", note=("─ PROJECT", "worktrees: 4 (2 overlap, 1 same)"))

    # 狭い画面
    w.resize(80, 30)
    w.until("狭くなる", lambda: 20 < int(w.info(w.ui, "pane_width") or 0) < 60)
    w.stays("一覧の幅が落ち着く", lambda: 20 < int(w.info(w.ui, "pane_width") or 0) < 60)
    width = int(w.info(w.ui, "pane_width"))
    w.reach("狭い画面でも worktrees の行へ", "j", note="─ WORKTREES")
    w.expect("狭くても行と数が読める", list="worktrees (4)", screen="r: check again")
    in_note("長いパスは末尾を残して読める", "/.claude/worktrees/fix", "untracked:", "notes.txt")
    w.until("どの行も幅に収まり、切れた文字が無い", lambda: all(
        cells(line) <= width for line in w.capture(w.ui).splitlines()) and w.info(w.ui, "pane_width") == str(width))
    shot("4-narrow-%d" % width)
    w.keys("q")
    w.expect("狭い画面でも戻れる", level="PROJECTS")
    w.until("何も消していない", lambda: kept() == before and len(before[0]) == 10 and (tree["fix"] / "notes.txt").exists()
            and (tree["draft"] / "f.txt").read_text() != LINES, (kept(), before))
