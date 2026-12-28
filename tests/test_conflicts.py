"""既定のブランチに入った変更と、残りの作業のブランチとの衝突の知らせ。本物の git と、一時フォルダのリポジトリで確かめる。"""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from meme_workflow import codex_threads, conflicts, data, notice, store, wake, workers

ONE, TWO = "11111111-1111-4111-8111-111111111111", "22222222-2222-4222-8222-222222222222"
CODEX = "33333333-3333-7333-8333-333333333333"


class Conflicts(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name).resolve()
        self.patch(patch.dict(os.environ, dict(HOME=str(self.home), PATH=os.environ["PATH"], GIT_CONFIG_NOSYSTEM="1",
                                               MEME_WORKFLOW_CLAUDE_HOME=str(self.home)), clear=True))
        self.live = {ONE, TWO}
        self.patch(patch.object(data, "load_live_sessions", lambda: {sid: {} for sid in self.live}))
        self.patch(patch.object(data, "known_closed", lambda sid: True))
        self.patch(patch.object(codex_threads, "closed", lambda ids: ids - self.live))
        self.ensure = self.patch(patch.object(wake, "ensure"))
        self.patch(patch.object(conflicts, "FETCH_EVERY", 0))
        self.repo = self.home / "repo"
        self.repo.mkdir()
        self.git(self.home, "init", "-q", "--bare", "-b", "main", "origin")
        self.git(self.repo, "init", "-q", "-b", "main")
        self.git(self.repo, "remote", "add", "origin", str(self.home / "origin"))
        self.commit(self.repo, "f", "0\n")
        self.git(self.repo, "push", "-q", "origin", "main")
        self.db = store.connect()
        self.addCleanup(self.db.close)
        self.db.execute("INSERT INTO projects(id,name,root) VALUES('p','p','/')")
        self.db.execute("INSERT INTO contexts(id,project_id,title) VALUES('c','p','話題')")

    def patch(self, patcher):
        self.addCleanup(patcher.stop)
        return patcher.start()

    def git(self, folder, *args):
        return subprocess.run(["git", "-C", str(folder), "-c", "user.name=t", "-c", "user.email=t@example.com", *args],
                              check=True, capture_output=True, text=True).stdout.strip()

    def commit(self, folder, name, text):
        (folder / name).write_text(text)
        self.git(folder, "add", ".")
        self.git(folder, "commit", "-qm", "change " + name)
        return self.git(folder, "rev-parse", "HEAD")

    def work(self, name, sid, text=None):
        """セッション sid の担当が、worktree で f を変えた作業。"""
        path = self.home / name
        self.git(self.repo, "worktree", "add", "-q", "-b", name, str(path), "main")
        self.db.execute("INSERT INTO workers(id,context_id,project_id,cwd,provider,mode) VALUES(?,'c','p',?,'claude','edit')",
                        (name, str(path)))
        self.db.execute("""INSERT INTO dispatches(id,worker_id,context_id,request_id,digest,prompt,history_seq,state,checkout,
                           parent_session,title,notified) VALUES(?,?,'c',?,'d',?,0,'succeeded',?,?,?,'read')""",
                        ("dispatch-" + name, name, name, "目的: %s を速くする" % name, str(path), sid, "作業" + name))
        if text:
            self.commit(path, "f", text)
        return path

    def land(self, name, *options):
        """GitHub でのマージと同じく、origin の main だけを進める。手元には何も伝わっていない。"""
        before = self.git(self.repo, "rev-parse", "origin/main")
        temp = self.home / ("land-" + name)
        self.git(self.repo, "worktree", "add", "-q", "--detach", str(temp), "origin/main")
        self.git(temp, "merge", "-q", *(options or ("--no-ff", "-m", "Merge " + name)), name)
        if "--squash" in options:
            self.git(temp, "commit", "-qm", "Squash " + name)
        self.git(temp, "push", "-q", "origin", "HEAD:main")
        head = self.git(temp, "rev-parse", "HEAD")
        self.git(self.repo, "worktree", "remove", "--force", str(temp))
        self.git(self.repo, "update-ref", "refs/remotes/origin/main", before)
        return head

    def notices(self):
        return self.db.execute("SELECT * FROM conflict_notices ORDER BY rowid").fetchall()

    def told(self, sid):
        """次の発言のときに hook が渡す文。"""
        return notice.take(self.db, sid, "x")

    def test_remaining_session_is_told_once(self):
        self.work("a", ONE, "a\n")
        b = self.work("b", TWO, "b\n")
        self.assertEqual(conflicts.sweep(self.db), [])                  # まだ取り込まれていない
        main, head = self.land("a"), self.git(b, "rev-parse", "HEAD")
        (b / "f").write_text("書きかけ\n")

        def local():
            return (b / "f").read_text(), self.git(self.repo, "for-each-ref", "refs/heads"), [
                self.git(folder, "status", "--porcelain") for folder in (self.repo, b)]

        before = local()
        self.assertEqual(conflicts.sweep(self.db), [TWO])
        self.ensure.assert_called_with(TWO)
        self.assertEqual(local(), before)                               # 作業ツリーもブランチも変えない
        self.assertEqual(self.git(self.repo, "rev-parse", "origin/main"), main)
        text = self.told(TWO)
        for part in ("ぶつかったファイル: f\n", "ブランチ b、head " + head, "ブランチ origin/main、head " + main, "作業「作業a」(依頼: a を速くする)",
                     "worker result --json dispatch-a", "worker result --json dispatch-b", "git fetch origin", "git merge origin/main"):
            self.assertIn(part, text)
        self.assertEqual((conflicts.sweep(self.db), self.told(TWO), self.told(ONE)), ([], "", ""))

        # 直したつもりでまだぶつかっていれば、もう1回だけ。別の変更とぶつかれば、新しく数える
        for count, sessions in ((2, [TWO]), (2, [])):
            self.commit(b, "f", "b%d%s\n" % (count, sessions))
            self.assertEqual(conflicts.sweep(self.db), sessions)
            self.assertEqual([r["tries"] for r in self.notices()], [1, 2])
            self.told(TWO)
        self.git(b, "merge", "-q", "-s", "ours", "-m", "fix", "origin/main")
        self.assertEqual(conflicts.sweep(self.db), [])
        self.assertEqual(self.notices()[-1]["state"], "resolved")
        self.work("c", ONE)
        self.git(self.home / "c", "reset", "-q", "--hard", "origin/main")
        self.commit(self.home / "c", "f", "c\n")
        self.land("c")
        self.assertEqual((conflicts.sweep(self.db), self.notices()[-1]["tries"]), ([TWO], 1))

    def test_merged_side_fixes_when_the_other_is_closed(self):
        self.work("a", ONE, "a\n")
        self.work("b", TWO, "b\n")
        self.live = {ONE}
        conflicts.sweep(self.db)
        self.git(self.repo, "worktree", "remove", str(self.home / "b"))     # 終わったセッションの worktree は消える
        self.land("a")
        self.live = set()
        self.assertEqual((conflicts.sweep(self.db), self.notices()), ([], []))      # 直せるセッションが無い
        self.live = {ONE}
        self.assertEqual(conflicts.sweep(self.db), [ONE])
        self.assertIn("先に取り込んだ側のこのセッションが直します", self.told(ONE))

    def test_unread_notice_moves_or_disappears(self):
        self.work("a", ONE, "a\n")
        b = self.work("b", TWO, "b\n")
        self.land("a")
        self.assertEqual(conflicts.sweep(self.db), [TWO])                   # 導入したときに、すでにあった衝突
        self.live = {ONE}
        self.assertEqual(conflicts.sweep(self.db), [ONE])
        self.assertEqual([r["session"] for r in self.notices()], [ONE])
        self.git(b, "merge", "-q", "-s", "ours", "-m", "fix", "origin/main")
        self.assertEqual((conflicts.sweep(self.db), self.told(ONE)), ([], ""))

    def test_squashed_branch_is_finished(self):
        self.work("a", ONE, "a\n")
        self.land("a", "--squash")
        self.git(self.repo, "fetch", "-q", "origin")
        c = self.work("c", ONE)
        self.git(c, "reset", "-q", "--hard", "origin/main")
        self.commit(c, "f", "c\n")
        self.land("c")
        self.work("b", TWO, "b\n")
        self.assertEqual(conflicts.sweep(self.db), [TWO])
        self.assertEqual([r["branch"] for r in self.notices()], ["b"])
        for name in ("a", "c"):
            self.assertIn("worker result --json dispatch-" + name, self.notices()[0]["body"])

    def test_delivery(self):
        self.work("a", ONE, "a\n")
        self.work("b", CODEX, "b\n")
        self.land("a")
        self.live = {ONE, CODEX}
        self.db.execute("UPDATE dispatches SET notified=NULL WHERE id='dispatch-b'")
        conflicts.sweep(self.db)
        self.assertEqual(wake.remaining(self.db, CODEX), ["p"])
        # 衝突の文に出てくる担当の ID を、その担当の知らせが届いたものと取り違えない
        row = self.notices()[0]
        text = notice.take(self.db, CODEX, notice.envelope([row["body"]]))
        self.assertEqual(text, notice.message("作業b", "succeeded", "dispatch-b"))
        self.assertEqual(self.notices()[0]["notified"], "sent")
        self.db.execute("UPDATE conflict_notices SET notified=NULL")
        self.assertEqual(workers.conflicts_for(self.db, CODEX), {"conflicts": [row["body"]]})      # worker wait / result
        self.assertEqual((workers.conflicts_for(self.db, CODEX), wake.remaining(self.db, CODEX)), ({}, []))


if __name__ == "__main__":
    unittest.main()
