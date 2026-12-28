"""隣に開くペインの場所と名前。本物の git と、一時フォルダのリポジトリで確かめる。"""
import guard
from contextlib import closing
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from meme_workflow import checkouts, data, store


class Checkouts(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name).resolve()
        env = patch.dict(os.environ, dict(HOME=str(self.home), PATH="/usr/bin:/bin", GIT_CONFIG_NOSYSTEM="1",
                                          MEME_WORKFLOW_CLAUDE_HOME=str(self.home)), clear=True)
        env.start()
        self.addCleanup(env.stop)
        self.repo = self.home / "repo"
        self.repo.mkdir()
        self.git(self.repo, "init", "-q", "-b", "main")
        self.commit(self.repo, "a")

    def git(self, folder, *args):
        return subprocess.run(["git", "-C", str(folder), "-c", "user.name=t", "-c", "user.email=t@example.com", *args],
                              check=True, capture_output=True, text=True).stdout.strip()

    def commit(self, folder, name):
        (folder / name).write_text(name)
        self.git(folder, "add", ".")
        self.git(folder, "commit", "-qm", name)

    def tree(self, name):
        path = self.repo / ".claude/worktrees" / name
        self.git(self.repo, "worktree", "add", "-q", "-b", name, str(path))
        return path

    def dispatch(self, cwd, sid="sid", state="succeeded"):
        with closing(store.connect()) as db, db:
            db.execute("INSERT OR IGNORE INTO projects(id,name,root) VALUES('p','p','/')")
            db.execute("INSERT OR IGNORE INTO contexts(id,project_id,title) VALUES('c','p','t')")
            n = str(db.execute("SELECT count(*) FROM workers").fetchone()[0])
            db.execute("INSERT INTO workers(id,context_id,project_id,cwd,provider,mode) VALUES(?,'c','p',?,'claude','edit')",
                       (n, str(cwd)))
            db.execute("INSERT INTO dispatches(id,worker_id,context_id,request_id,digest,prompt,history_seq,state,parent_session) "
                       "VALUES(?,?,'c',?,'d','p',0,?,?)", (n, n, n, state, sid))

    def again(self, cwd):
        """cwd の担当に、続きの依頼を出す。"""
        with closing(store.connect()) as db, db:
            worker = db.execute("SELECT id FROM workers WHERE cwd=?", (str(cwd),)).fetchone()[0]
            n = "again%d" % db.execute("SELECT count(*) FROM dispatches").fetchone()[0]
            db.execute("INSERT INTO dispatches(id,worker_id,context_id,request_id,digest,prompt,history_seq,state,parent_session) "
                       "VALUES(?,?,'c',?,'d','p',0,'succeeded','sid')", (n, worker, n))

    def test_titles(self):
        tree = self.tree("fix-agg")
        (self.repo / "sub").mkdir()
        for folder, title in ((self.repo, "tig   repo (main)"), (self.repo / "sub", "tig   repo (main)"),
                              (tree, "tig   repo / wt:fix-agg (fix-agg)"), (self.home, "tig   ~")):
            self.assertEqual(checkouts.title("tig", str(folder), checkouts.find(str(folder))), title)
        self.git(tree, "checkout", "-q", "--detach")
        head = self.git(tree, "rev-parse", "--short", "HEAD")
        self.assertEqual(checkouts.title("vim", str(tree), checkouts.find(str(tree))), "vim   repo / wt:fix-agg (%s)" % head)

    def test_latest_needs_a_reason(self):
        self.assertEqual(checkouts.latest("sid"), "")            # 記録がまだ無い
        self.assertFalse(store.state_dir().exists())             # 見るだけでは作らない
        tree = self.tree("fix")
        self.dispatch(tree)
        self.assertEqual(checkouts.latest("sid"), "")            # きれいで、本体と同じ commit
        (tree / "new").write_text("x")
        self.assertEqual(checkouts.latest("sid"), str(tree))     # 未追跡も、未コミットの変更
        self.commit(tree, "new")
        self.assertEqual(checkouts.latest("sid"), str(tree))     # 本体に入っていない commit
        self.git(self.repo, "merge", "-q", "--ff-only", "fix")
        self.assertEqual(checkouts.latest("sid"), "")
        self.dispatch(tree, state="running")
        self.assertEqual(checkouts.latest("sid"), str(tree))

    def test_latest_follows_the_last_dispatch(self):
        for name in ("one", "two", "gone", "other", "clean"):
            (self.tree(name) / "new").write_text("x")
        trees = self.repo / ".claude/worktrees"
        (trees / "clean/new").unlink()
        (trees / "two/sub").mkdir()
        self.dispatch(trees / "two/sub", state="running")        # 下のフォルダで動いた担当
        self.dispatch(trees / "one")
        self.assertEqual(checkouts.latest("sid"), str(trees / "one"))
        self.again(trees / "two/sub")                            # 担当を作った順ではなく、続きの依頼も含めた順
        self.assertEqual(checkouts.latest("sid"), str(trees / "two"))
        self.again(trees / "one")
        self.dispatch(trees / "gone")
        self.git(self.repo, "worktree", "remove", "--force", str(trees / "gone"))
        self.dispatch(trees / "other", sid="another")            # 別の会話
        self.dispatch(trees / "clean")                           # 取り込み前のものが無い
        (self.repo / "new").write_text("x")
        self.dispatch(self.repo)                                 # 本体は worktree ではない
        self.dispatch(self.home)                                 # git 管理外
        self.assertEqual(checkouts.latest("sid"), str(trees / "one"))
        (trees / "two/new").unlink()
        self.dispatch(trees / "two")                             # きれいでも、下のフォルダで担当が動いている
        self.assertEqual(checkouts.latest("sid"), str(trees / "two"))

    def test_changed_files(self):
        for name in ("edited", "deleted", "old"):
            self.commit(self.repo, name)
        self.assertEqual(checkouts.changed_files(str(self.repo)), [])
        (self.repo / "edited").write_text("x")
        (self.repo / "deleted").unlink()
        self.git(self.repo, "mv", "old", "renamed")
        (self.repo / "sub dir").mkdir()
        (self.repo / "sub dir/日本 'x'").write_text("x")
        for name in (".edited.swp", "sub dir/.x.py.swo"):        # vim の swap は出さない。似た名前は出す
            (self.repo / name).write_text("x")
        (self.repo / "a.swp").write_text("x")
        self.tree("nested")                                      # 中の worktree は、ファイルとして出さない
        self.assertEqual(sorted(checkouts.changed_files(str(self.repo))), ["a.swp", "edited", "renamed", "sub dir/日本 'x'"])
        self.assertIsNone(checkouts.changed_files(str(self.home)))


if __name__ == "__main__":
    unittest.main()
