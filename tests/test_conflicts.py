"""worktree どうしの重なりと衝突。本物の git と、一時フォルダのリポジトリで確かめる。"""
import contextlib
import io
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from meme_workflow import cli, conflicts

LINES = ["%d\n" % n for n in range(1, 13)]


class Conflicts(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name).resolve()
        env = patch.dict(os.environ, dict(HOME=str(self.home), PATH=os.environ["PATH"], GIT_CONFIG_NOSYSTEM="1",
                                          MEME_WORKFLOW_CLAUDE_HOME=str(self.home)), clear=True)
        env.start()
        self.addCleanup(env.stop)
        self.repo = self.home / "repo"
        self.repo.mkdir()
        self.git(self.repo, "init", "-q", "-b", "main")
        for name in ("f", "g"):
            (self.repo / name).write_text("".join(LINES))
        self.commit(self.repo)
        self.register(self.repo)
        self.a, self.b = self.tree("a"), self.tree("b")

    def register(self, *folders):
        (self.home / "projects.json").write_text(json.dumps(
            dict(version=1, projects=[dict(name="p%d" % i, root=str(f)) for i, f in enumerate(folders)])))

    def git(self, folder, *args):
        return subprocess.run(["git", "-C", str(folder), "-c", "user.name=t", "-c", "user.email=t@example.com", *args],
                              check=True, capture_output=True, text=True).stdout.strip()

    def commit(self, folder):
        self.git(folder, "add", ".")
        self.git(folder, "commit", "-qm", "work")

    def tree(self, name, start="main"):
        path = self.home / name
        self.git(self.repo, "worktree", "add", "-q", "-b", name, str(path), start)
        return path

    def edit(self, folder, line, text, name="f"):
        lines = (folder / name).read_text().splitlines(True)
        lines[line - 1] = text + "\n"
        (folder / name).write_text("".join(lines))

    def run_cli(self, status=0):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertEqual(cli.main(["conflicts", "--json"]), status)
        return json.loads(out.getvalue())

    def found(self):
        return [(Path(p["a"]).name, Path(p["b"]).name, p["status"], p["files"], p["conflict_files"])
                for p in self.run_cli()["data"]["conflicts"]]

    def test_different_files(self):
        self.assertEqual(self.found(), [])                       # どちらも変えていない
        self.edit(self.a, 2, "a")
        self.edit(self.b, 2, "b", "g")
        self.commit(self.a)
        self.commit(self.b)
        self.assertEqual(self.found(), [])

    def test_same_file_that_merges(self):
        self.edit(self.a, 2, "a")
        self.edit(self.b, 11, "b")
        self.commit(self.a)
        self.commit(self.b)
        self.assertEqual(self.found(), [("a", "b", "overlap", ["f"], [])])

    def test_committed_conflict(self):
        self.edit(self.a, 2, "a")
        self.edit(self.b, 2, "b")
        self.commit(self.a)
        self.commit(self.b)
        self.assertEqual(self.run_cli()["data"], dict(conflicts=[dict(
            repo=str(self.repo), a=str(self.a), b=str(self.b), status="conflict", files=["f"], conflict_files=["f"],
            uncommitted_files=[], a_branch="a", b_branch="b", a_workers=[], b_workers=[])]))
        self.git(self.b, "reset", "-q", "--hard", "main")        # 片方が無くなれば、出なくなる
        self.assertEqual(self.found(), [])

    def test_uncommitted(self):
        self.edit(self.a, 2, "a")
        self.edit(self.b, 2, "b")
        self.commit(self.a)
        self.assertEqual(self.found(), [("a", "b", "overlap", ["f"], [])])
        self.git(self.b, "add", ".")                             # index にあるものも同じ
        self.assertEqual(self.found(), [("a", "b", "overlap", ["f"], [])])

    def test_untracked(self):
        for folder in (self.a, self.b):
            (folder / "日本 new").write_text("x")
        self.assertEqual(self.found(), [("a", "b", "overlap", ["日本 new"], [])])
        self.edit(self.repo, 2, "x", "g")                        # 本体の変更も比べる
        self.edit(self.a, 2, "x", "g")
        self.assertEqual(self.found(), [("repo", "a", "overlap", ["g"], []), ("a", "b", "overlap", ["日本 new"], [])])

    def test_renamed_and_deleted(self):
        self.git(self.a, "mv", "f", "moved")
        (self.a / "g").unlink()
        self.commit(self.a)
        self.edit(self.b, 2, "b")
        self.commit(self.b)
        self.assertEqual(self.found(), [("a", "b", "overlap", ["f"], [])])      # 改名は、マージが追える
        self.edit(self.b, 2, "b", "g")
        self.commit(self.b)
        self.assertEqual(self.found(), [("a", "b", "conflict", ["f", "g"], ["g"])])

    def test_merged_work_is_not_a_change(self):
        self.git(self.repo, "update-ref", "refs/remotes/origin/main", "main")
        self.edit(self.a, 2, "a")
        self.commit(self.a)
        self.git(self.repo, "merge", "-q", "--ff-only", "a")     # push はしていない
        self.edit(self.tree("c"), 3, "c")
        self.assertEqual(self.found(), [])
        self.edit(self.b, 2, "b")
        self.assertEqual(self.found(), [("b", "c", "overlap", ["f"], [])])

    def test_failures_are_not_hidden(self):
        self.edit(self.a, 2, "a")
        self.edit(self.b, 2, "b")
        self.commit(self.a)
        self.commit(self.b)
        merge = conflicts.merge
        with patch.object(conflicts, "merge", lambda repo, a, b: merge(repo, a, "0" * 39 + "1")):   # 無い commit
            self.assertEqual(self.found(), [("a", "b", "unknown", ["f"], [])])
        with patch.object(conflicts.subprocess, "run", side_effect=subprocess.TimeoutExpired("git", 30)):
            self.assertIsNone(merge(str(self.repo), "a", "b"))
        (self.b / ".git").write_text("gitdir: /nowhere\n")       # 読めない worktree。変更の無い本体とは重ならない
        self.assertEqual(self.found(), [("a", "b", "unknown", [], [])])
        (self.repo / ".git/HEAD").unlink()                       # 読めないリポジトリ
        self.assertEqual(self.run_cli(1)["error"]["code"], "unavailable")
        (self.home / "projects.json").write_text("{")
        self.assertEqual(self.run_cli(1)["error"]["code"], "unavailable")

    def test_only_reads(self):
        self.edit(self.a, 2, "a")
        self.edit(self.b, 2, "b")
        self.commit(self.a)
        self.commit(self.b)
        self.edit(self.b, 5, "more")

        def state():
            return [(self.git(f, "status", "--porcelain"), self.git(f, "rev-parse", "HEAD"), (f / "f").read_text(),
                     Path(self.git(f, "rev-parse", "--absolute-git-dir"), "index").read_bytes()) for f in (self.a, self.b)] + [
                self.git(self.repo, "for-each-ref")]
        before = state()
        self.assertEqual(self.found(), [("a", "b", "conflict", ["f"], ["f"])])
        self.assertEqual(state(), before)

    def pairs(self, *args):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertEqual(cli.main(["conflicts", *args, "--json"]), 0)
        return json.loads(out.getvalue())["data"]["conflicts"]

    def test_uncommitted_files_are_told_apart(self):
        self.edit(self.a, 2, "a")
        self.edit(self.b, 11, "b")
        self.commit(self.a)
        self.commit(self.b)                                      # 同じファイルの別の場所。マージできる
        self.assertEqual([(p["status"], p["uncommitted_files"]) for p in self.pairs()], [("overlap", [])])
        self.edit(self.b, 2, "b")                                # 未コミットで同じ行。まだマージを試せない
        self.assertEqual([(p["status"], p["uncommitted_files"]) for p in self.pairs()], [("overlap", ["f"])])
        self.commit(self.b)                                      # コミットすると、確かめ直して衝突になる
        self.assertEqual([(p["status"], p["conflict_files"], p["uncommitted_files"]) for p in self.pairs()],
                         [("conflict", ["f"], [])])
        (self.a / "new").write_text("a")
        (self.b / "new").write_text("b")
        self.assertEqual([(p["status"], p["files"], p["uncommitted_files"]) for p in self.pairs()],
                         [("conflict", ["f", "new"], ["new"])])

    def test_only_one_worktree(self):
        c = self.tree("c")
        for folder in (self.a, self.b, c):
            self.edit(folder, 2, folder.name)
            self.commit(folder)
        self.assertEqual(len(self.pairs()), 3)
        (self.b / "sub").mkdir()
        mine = [(Path(p["a"]).name, Path(p["b"]).name) for p in self.pairs("--cwd", str(self.b / "sub"))]
        self.assertEqual(mine, [("a", "b"), ("b", "c")])         # 下のフォルダからでも、その worktree を含む組だけ
        plain = self.home / "plain"
        plain.mkdir()
        self.assertEqual(self.pairs("--cwd", str(plain)), [])     # git 管理外
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertEqual(cli.main(["conflicts", "--cwd", str(self.home / "none"), "--json"]), 2)

    def test_workers_of_each_side(self):
        from meme_workflow import store
        from contextlib import closing
        self.edit(self.a, 2, "a")
        self.edit(self.b, 2, "b")
        self.commit(self.a)
        self.commit(self.b)
        (self.a / "deep").mkdir()
        with closing(store.connect()) as db:
            db.execute("INSERT INTO projects VALUES('p','p0',?)", (str(self.repo),))
            db.execute("INSERT INTO contexts(id,project_id,title) VALUES('c','p','t')")
            for n, (cwd, mode, state) in enumerate([(self.a / "deep", "edit", "succeeded"), (self.b, "edit", "running"),
                                                     (self.repo, "read-only", "succeeded"), (self.repo, "inspect", "running")]):
                db.execute("INSERT INTO workers(id,context_id,project_id,cwd,provider,mode) VALUES(?,?,?,?,?,?)",
                           ("w%d" % n, "c", "p", str(cwd), "claude", mode))
                db.execute("""INSERT INTO dispatches(id,worker_id,context_id,request_id,digest,prompt,history_seq,state,title,parent_session)
                              VALUES(?,?,?,?,'x','x',0,?,?,'parent')""", ("d%d" % n, "w%d" % n, "c", "r%d" % n, state, "job %d" % n))
        self.edit(self.repo, 2, "main")                          # 本体の未コミットの変更も比べる
        found = {(Path(p["a"]).name, Path(p["b"]).name): p for p in self.pairs()}
        worker = lambda n, state: dict(worker_id="w%d" % n, dispatch_id="d%d" % n, title="job %d" % n, state=state,
                                       parent_session="parent")
        self.assertEqual((found["a", "b"]["a_workers"], found["a", "b"]["b_workers"]),
                         ([worker(0, "succeeded")], [worker(1, "running")]))
        # 本体では、いま動いている担当だけ。worktree の下で動いた担当は、本体に数えない
        self.assertEqual(found["repo", "a"]["a_workers"], [worker(3, "running")])

    def test_only_the_same_changes(self):
        """確かめるために本体などで同じブランチの版を出している組は、衝突とも重なりとも数えない。"""
        self.edit(self.a, 2, "a")
        self.commit(self.a)
        c = self.tree("c", "a")                                  # a と同じ commit
        self.assertEqual(self.found(), [("a", "c", "same", ["f"], [])])
        self.edit(c, 11, "c")
        self.commit(c)                                           # a は c に含まれている
        [pair] = self.run_cli()["data"]["conflicts"]
        self.assertEqual((pair["status"], pair["included_in"], pair["conflict_files"]), ("included", str(c), []))
        self.edit(self.a, 5, "more")                             # 未コミットの変更が重なると、同じとは言えない
        self.assertEqual(self.found(), [("a", "c", "overlap", ["f"], [])])
        self.git(self.a, "checkout", "-q", "--", "f")
        (c / "g").write_text("other")                            # 重ならないファイルの未コミットは、同じ変更のまま
        self.assertEqual(self.found(), [("a", "c", "included", ["f"], [])])
        self.edit(self.a, 11, "a2")
        self.commit(self.a)                                      # 分かれた後は、いつもどおりマージを試す
        self.assertEqual(self.found(), [("a", "c", "conflict", ["f"], ["f"])])

    def test_scan_lists_the_worktrees(self):
        self.edit(self.a, 2, "a")
        self.commit(self.a)
        self.git(self.repo, "worktree", "lock", str(self.b))
        found = conflicts.scan(str(self.repo))
        self.assertEqual([(Path(t["top"]).name, t["branch"], t["linked"], t["locked"], t["workers"]) for t in found["trees"]],
                         [("repo", "main", False, False, []), ("a", "a", True, False, []), ("b", "b", True, True, [])])
        self.assertEqual(found["pairs"], [])
        self.assertIsNone(conflicts.scan(str(self.home)))         # git 管理外

    def test_folders(self):
        self.edit(self.a, 2, "a")
        self.edit(self.b, 2, "b")
        plain = self.home / "plain"
        plain.mkdir()
        self.register(plain, self.repo, self.a)                  # git 管理外は飛ばし、同じリポジトリは1回だけ
        self.assertEqual(self.found(), [("a", "b", "overlap", ["f"], [])])
        subprocess.run(["rm", "-r", str(self.b)], check=True)    # フォルダの無い worktree
        self.assertEqual(self.found(), [])


if __name__ == "__main__":
    unittest.main()
