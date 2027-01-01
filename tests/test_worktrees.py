"""使い終わった worktree の片付けと復元。本物の git と、一時フォルダのリポジトリで確かめる。担当も会話も起動しない。"""
import json
import os
from argparse import Namespace
from contextlib import closing
from pathlib import Path
import sqlite3
import subprocess
import tempfile
import threading
import time
import unittest
from unittest.mock import Mock, patch

from meme_workflow import conflicts, data, handoffs, store, tui, watch, workers, worktrees

A, B = "11111111-1111-4111-8111-111111111111", "22222222-2222-4222-8222-222222222222"
CODEX = "01999999-1111-7111-8111-111111111111"


class Case(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name).resolve()
        keep = {k: v for k, v in os.environ.items() if k in ("PATH", "TMPDIR")}
        self.patch(patch.dict(os.environ, dict(keep, HOME=str(self.home), GIT_CONFIG_NOSYSTEM="1",
                                               MEME_WORKFLOW_CLAUDE_HOME=str(self.home)), clear=True))
        self.opened = self.patch(patch.object(worktrees, "opened", return_value=[]))
        (self.home / "sessions").mkdir()
        (self.home / "session-notes").mkdir()
        for sid in (A, B):
            (self.home / "session-notes" / (sid + ".md")).write_text("x")
        self.repo = self.home / "repo"
        self.sub = self.repo / "sub"                    # Project の root は、リポジトリの下のフォルダ
        self.sub.mkdir(parents=True)
        self.git(self.repo, "init", "-q", "-b", "main")
        (self.repo / ".gitignore").write_text(".env\n__pycache__/\nsession-notes/\n")
        for name in ("f", "assumed", "skipped", "sparse", "staged", "gone"):
            (self.repo / name).write_text("1\n")
        self.commit(self.repo)
        self.top = self.sub / ".claude/worktrees/直す"
        self.git(self.repo, "worktree", "add", "-q", "-b", "fix", str(self.top))
        (self.home / "projects.json").write_text(json.dumps(dict(projects=[dict(name="p", root=str(self.sub))])))
        self.db = store.connect()
        self.addCleanup(self.db.close)
        self.project = store.project(self.db, "p")["id"]
        self.db.execute("INSERT INTO contexts(id,project_id,title) VALUES('c',?,'t')", (self.project,))

    def patch(self, patcher):
        self.addCleanup(patcher.stop)
        return patcher.start()

    def git(self, folder, *args):
        return subprocess.run(["git", "-C", str(folder), "-c", "user.name=t", "-c", "user.email=t@example.com", *args],
                              check=True, capture_output=True, text=True).stdout.strip()

    def commit(self, folder):
        self.git(folder, "add", ".")
        self.git(folder, "commit", "-qm", "work")

    def worker(self, session, top=None, mode="edit", marked=True):
        n, top = self.db.execute("SELECT count(*) FROM workers").fetchone()[0], str(top or self.top)
        self.db.execute("INSERT INTO workers(id,context_id,project_id,cwd,provider,mode,provider_id) VALUES(?,'c',?,?,'claude',?,'x')",
                        ("w%d" % n, self.project, top, mode))
        self.db.execute("""INSERT INTO dispatches(id,worker_id,context_id,request_id,digest,prompt,history_seq,state,checkout,
                           parent_session,worktree) VALUES(?,?,'c',?,'x','x',0,'succeeded',?,?,?)""",
                        ("d%d" % n, "w%d" % n, "r%d" % n, top, session, worktrees.identity(top) if marked else None))

    def open(self, *sids, cwd=None):
        """稼働中の一覧にあるセッションを、sids だけにする。"""
        for path in (self.home / "sessions").iterdir():
            path.unlink()
        for sid in sids:
            (self.home / "sessions" / (sid[:4] + ".json")).write_text(json.dumps(
                dict(sessionId=sid, pid=os.getpid(), cwd=str(cwd or self.home))))

    def passes(self, count=2, keeper=None):
        keeper = keeper or watch.Keeper()
        for _ in range(count):
            keeper.clean(self.db, keeper.look())
        return keeper

    def log(self):
        path = store.state_dir() / "watch.log"
        return path.read_text() if path.exists() else ""


class Cleaning(Case):
    def test_nothing_is_lost_by_removing_and_restoring(self):
        self.worker(A)
        self.git(self.top, "update-index", "--assume-unchanged", "assumed")
        self.git(self.top, "update-index", "--skip-worktree", "skipped", "sparse")
        (self.top / "sparse").unlink()                  # sparse checkout で、実体が無いもの
        for name in ("f", "assumed", "skipped"):
            (self.top / name).write_text("2\n")
        (self.top / "staged").write_text("index\n")
        self.git(self.top, "add", "staged")
        (self.top / "staged").write_text("later\n")
        (self.top / "gone").unlink()
        (self.top / "新しい").mkdir()
        (self.top / "新しい/メモ.txt").write_text("未追跡")
        (self.top / ".env").write_text("SECRET=1")
        (self.top / "session-notes").symlink_to(self.home / "session-notes")     # 末尾が / の .gitignore は、リンクに効かない
        (self.top / "__pycache__").mkdir()
        (self.top / "__pycache__/x.pyc").write_text("x")
        (self.top / "data/空").mkdir(parents=True)      # git は、空のフォルダを知らせない

        def shape():
            names = [n for n in worktrees.under(str(self.top), "") if n != ".git" and "__pycache__" not in n] + ["data/空"]
            return (worktrees.stamps(str(self.top), names), self.git(self.top, "status", "--porcelain"),
                    self.git(self.top, "ls-files", "-v", "--stage"), self.git(self.top, "symbolic-ref", "HEAD"))
        before = shape()
        self.passes()
        self.assertFalse(self.top.exists(), self.log())
        self.assertEqual(os.listdir(self.top.parent), [])
        self.assertTrue((self.home / "session-notes" / (A + ".md")).exists())    # リンクの先は消さない
        self.assertIn("fix", self.git(self.repo, "branch", "--list"))
        self.assertEqual(self.git(self.repo, "worktree", "list").count("\n"), 0)
        self.git(self.repo, "gc", "-q", "--prune=now")  # index にしか無い内容も残っている
        self.open(A)
        self.passes(1)
        self.assertEqual(shape(), before, self.log())
        self.assertFalse((self.top / "__pycache__").exists())
        self.assertEqual((worktrees.saves(self.db), self.git(self.repo, "for-each-ref", "refs/meme-workflow")), ([], ""))
        self.open()
        self.passes()                                   # 戻した worktree も、担当の worktree と分かる
        self.assertFalse(self.top.exists(), self.log())

    def test_interrupted_merge_keeps_both_sides(self):
        self.worker(A)
        (self.top / "f").write_text("ours\n")
        self.commit(self.top)
        (self.repo / "f").write_text("theirs\n")
        self.commit(self.repo)
        with self.assertRaises(subprocess.CalledProcessError):
            self.git(self.top, "merge", "main")
        before = self.git(self.top, "ls-files", "-u"), (self.top / "f").read_text()
        self.passes()
        self.assertFalse(self.top.exists(), self.log())
        self.open(A)
        self.passes(1)
        self.assertEqual((self.git(self.top, "ls-files", "-u"), (self.top / "f").read_text()), before, self.log())
        self.assertEqual(self.git(self.top, "rev-parse", "MERGE_HEAD"), self.git(self.repo, "rev-parse", "main"))

    def test_waits_for_every_session_and_removes_only_worker_worktrees(self):
        self.worker(A, marked=False)                    # 印を記録する前の版の行
        self.worker(B, mode="read-only")
        mine, old = self.home / "mine", self.home / "old"
        for path in (mine, old):
            self.git(self.repo, "worktree", "add", "-q", "--detach", str(path))
        self.worker(A, mine, mode="inspect")
        self.worker(A, old)                             # 担当が使った後に、人が同じパスに作り直したもの
        self.git(self.repo, "worktree", "remove", str(old))
        self.git(self.repo, "worktree", "add", "-q", "--detach", str(old))
        self.open(B)
        keeper = self.passes(3)
        self.assertTrue(self.top.exists() and keeper.busy)
        self.open()
        self.passes(1, keeper)
        self.assertTrue(self.top.exists())              # 1回居ないだけでは決めない
        self.opened.return_value = ["1 vim: x"]
        self.passes(1, keeper)
        self.assertTrue(self.top.exists() and keeper.busy)
        self.assertIn("Processes are using it: 1 vim: x", self.log())
        self.opened.return_value = []
        with patch.object(watch.time, "monotonic", return_value=float("inf")):
            self.passes(1, keeper)
        self.assertFalse(self.top.exists(), self.log())
        self.assertTrue(mine.exists() and old.exists())

    def test_change_while_saving_keeps_the_worktree(self):
        self.worker(A)
        (self.top / "f").write_text("2\n")
        rename = os.rename

        def write_and_rename(source, target):
            if Path(source) == self.top:
                (self.top / "f").write_text("3\n")
            rename(source, target)
        with patch.object(worktrees.os, "rename", write_and_rename):
            self.passes()
        self.assertEqual((self.top / "f").read_text(), "3\n")
        self.assertIn("changed while it was being saved", self.log())
        self.assertEqual(worktrees.saves(self.db), [])

    def test_keeps_merged_branches(self):
        self.worker(A)
        for text in ("a\n", "b\n"):
            (self.top / "f").write_text(text)
            self.commit(self.top)
        head = self.git(self.top, "rev-parse", "HEAD")
        self.git(self.repo, "merge", "-q", "--squash", "fix")
        self.commit(self.repo)
        self.passes()
        self.assertEqual(self.git(self.repo, "branch", "--format=%(refname:short)"), "fix\nmain", self.log())
        self.assertFalse(self.top.exists(), self.log())
        self.open(A)
        self.passes(1)
        self.assertEqual((self.git(self.top, "rev-parse", "HEAD"), self.git(self.top, "branch", "--show-current")), (head, "fix"))

    def stays(self, reason, keeper=None):
        self.passes(2, keeper)
        self.assertTrue(self.top.exists(), self.log())
        self.assertIn(reason, self.log())
        self.assertEqual(worktrees.saves(self.db), [])
        folder = store.state_dir() / "worktrees"
        self.assertEqual(list(folder.iterdir()) if folder.exists() else [], [])

    def test_process_started_while_saving_keeps_the_worktree(self):
        self.worker(A)
        (self.top / "f").write_text("2\n")
        self.opened.side_effect = lambda top: [] if top == str(self.top) else ["1 sh: x"]
        self.stays("Processes are using it: 1 sh: x")
        self.assertEqual((self.top / "f").read_text(), "2\n")

    def test_what_cannot_be_saved_keeps_the_worktree(self):
        self.worker(A)
        (self.top / "f").write_text("2\n")
        with patch.object(worktrees.shutil, "disk_usage", return_value=Namespace(free=1)):
            self.stays("Not enough free space")
        with patch.object(worktrees, "pin", side_effect=OSError("No space left")):
            self.stays("No space left")                 # 途中まで写したものを残さない
        os.mkfifo(self.top / "pipe")
        self.stays("Cannot save this kind of file")

    def test_registered_project_folder_stays(self):
        self.worker(A)
        (self.top / "sub").mkdir()
        (self.home / "projects.json").write_text(json.dumps(dict(projects=[dict(name="tree", root=str(self.top / "sub"))])))
        self.stays('It is a folder of project "tree"')

    def test_conversations_without_a_worker_count_as_users(self):
        self.worker(A)
        self.open(B, cwd=self.top / "sub")              # 担当を動かしていない会話が、中で開いている
        self.stays("A session that uses it is open")
        handoffs.follow(self.db, A, B, str(self.home), "%1", False)     # R で入れ替えた会話が、パスで触っている
        self.open(B)
        keeper = self.passes(3)
        self.assertTrue(self.top.exists() and keeper.busy)
        self.open()
        handoffs.follow(self.db, B, "x", str(self.home), "%27", True)    # その先の Codex。会話の ID がまだ分からない
        with patch.object(worktrees.codex_threads, "in_pane", return_value=""), \
                patch.object(watch.codex_threads, "lock_owners", return_value=({}, set(), set(), set(), {})):
            keeper = self.passes(3)
        self.assertTrue(self.top.exists() and keeper.busy)
        (self.home / "codex").mkdir()
        with closing(sqlite3.connect(self.home / "codex/state_5.sqlite")) as db, db:
            db.execute("CREATE TABLE threads(id TEXT, cwd TEXT, rollout_path TEXT)")
            db.execute("INSERT INTO threads VALUES(?,?,'')", (CODEX, str(self.home)))
        with patch.object(worktrees.codex_threads, "in_pane", return_value=CODEX), \
                patch.object(watch.codex_threads, "lock_owners", return_value=({}, set(), set(), set(), {})):
            self.passes()
        self.assertFalse(self.top.exists(), self.log())

    def test_worktree_an_open_conversation_touched_last(self):
        """前の版の f / R で始めた会話。引き継ぎ元の記録が無く、作業フォルダも外にある。"""
        call = "cat ~/%s/f" % self.top.relative_to(self.home)
        self.open(B)
        folder = self.home / "projects/p"
        folder.mkdir(parents=True)
        self.assertTrue(watch.finished([A], str(self.top)))             # 触った worktree が無い会話は、妨げない
        (folder / (B + ".jsonl")).write_text(json.dumps(dict(type="assistant", message=dict(content=[
            dict(type="tool_use", input=dict(command=call))]))) + "\n")
        self.assertFalse(watch.finished([A], str(self.top)))
        self.assertTrue(watch.finished([A], str(self.repo / "other")))
        self.open()
        (self.home / "codex/thread-writer-locks").mkdir(parents=True)
        (self.home / "codex/thread-writer-locks" / (CODEX + ".lock")).touch()
        rollout = self.home / "rollout.jsonl"
        rollout.write_text(json.dumps(dict(payload=dict(type="function_call", arguments=call))) + "\n")
        with closing(sqlite3.connect(self.home / "codex/state_5.sqlite")) as db, db:
            db.execute("CREATE TABLE threads(id TEXT, cwd TEXT, rollout_path TEXT)")
            db.execute("INSERT INTO threads VALUES(?,?,?)", (CODEX, str(self.home), str(rollout)))
        with patch.object(watch.codex_threads, "lock_owners", return_value=({}, set(), set(), {CODEX}, {})):
            self.assertFalse(watch.finished([A], str(self.top)))

    def test_open_codex_conversation_in_it(self):
        self.worker(A)
        locks = self.home / "codex/thread-writer-locks"
        locks.mkdir(parents=True)
        (locks / (CODEX + ".lock")).touch()
        with closing(sqlite3.connect(self.home / "codex/state_5.sqlite")) as db, db:
            db.execute("CREATE TABLE threads(id TEXT, cwd TEXT, rollout_path TEXT)")
        with patch.object(watch.codex_threads, "lock_owners", return_value=({}, set(), set(), {CODEX}, {})):
            self.stays("could not be checked")          # 最初の発言の前で、場所が分からない
            for cwd, vacant in ((self.top, False), (self.home, True)):
                with closing(sqlite3.connect(self.home / "codex/state_5.sqlite")) as db, db:
                    db.execute("DELETE FROM threads")
                    db.execute("INSERT INTO threads VALUES(?,?,'')", (CODEX, str(cwd)))
                self.assertIs(watch.finished([A], str(self.top)), vacant)

    def test_restores_after_the_branch_is_deleted(self):
        self.worker(A)
        (self.top / "f").write_text("a\n")
        self.commit(self.top)
        (self.top / "f").write_text("b\n")
        head = self.git(self.top, "rev-parse", "HEAD")
        self.passes()
        self.assertFalse(self.top.exists(), self.log())
        self.git(self.repo, "branch", "-D", "fix")
        self.git(self.repo, "reflog", "expire", "--expire=now", "--all")
        self.git(self.repo, "gc", "-q", "--prune=now")
        said, then = [], Mock()                         # 中で動いていた会話を r で開き直す前
        screen = Namespace(tell=said.append, perform=lambda row, action, done, entering: done(action()))
        tui.Screen.bring_back(screen, A, str(self.top), then)
        self.assertEqual(said, [])
        then.assert_called_once_with()
        self.assertEqual((self.git(self.top, "rev-parse", "HEAD"), self.git(self.top, "branch", "--show-current"),
                          (self.top / "f").read_text()), (head, "fix", "b\n"))

    def test_starting_a_worker_restores_the_worktree(self):
        """予約だけを確かめる。担当は起動しない。"""
        self.worker(A)
        (self.top / "f").write_text("2\n")
        self.passes()
        self.assertFalse(self.top.exists(), self.log())
        info = dict(path="x", resume=True, modes=list(workers.providers.ADAPTERS["claude"].REQUIRED))
        args = Namespace(request_id="next", worker_id="w0", task_next=None, task_report=None, title="t")
        with patch.object(workers.providers, "probe", return_value=info), patch.object(workers.shutil, "which", return_value="x"):
            row, new = workers.reserve(self.db, args, "続き", B)
        self.assertEqual((new, row["worktree"], (self.top / "f").read_text()), (True, worktrees.identity(str(self.top)), "2\n"))


    def test_a_changed_source_gives_up_the_lock_for_good(self):
        version, rounds = "old", []

        def waited(check):
            until = time.monotonic() + 5
            while not check() and time.monotonic() < until:
                time.sleep(.01)
            self.assertTrue(check())
        with patch.object(data, "source_version", lambda: version), patch.object(watch, "EVERY", .01), \
                patch.object(watch.Keeper, "once", lambda keeper: rounds.append(keeper)):
            keeper = watch.Keeper()
            threads = [threading.Thread(target=target, daemon=True) for target in (keeper.run, lambda: watch.linger(keeper))]
            threads[0].start()
            waited(lambda: len(rounds) > 5)
            threads[1].start()
            self.assertIsNone(watch.acquire())                          # 変わらなければ持ち続ける
            self.assertTrue(keeper.mine and threads[1].is_alive())
            version = "new"
            for thread in threads:                                      # busy のままでも linger は終わる
                thread.join(5)
                self.assertFalse(thread.is_alive())
            version = "old"
            count = len(rounds)
            keeper.run()                                                # 元に戻っても、もう取らない
            self.assertEqual((len(rounds), keeper.mine, keeper.busy), (count, False, True))
            version = "new"
            threading.Thread(target=watch.Keeper().run, daemon=True).start()        # 新しいコードのものが受け持つ
            waited(lambda: len(rounds) > count)
            version = "end"
            waited(lambda: self.free())

    def free(self):
        lock = watch.acquire()
        if lock:
            lock.close()
        return bool(lock)

    def test_one_round_sweeps_before_removing(self):
        self.worker(A)
        keeper, calls = watch.Keeper(), []

        def sweep(db, now):
            calls.append((self.top.exists(), now.ended(A)))
            conflicts.observe(db)
            raise ValueError("sweep broke")
        with patch.object(conflicts, "sweep", sweep):
            keeper.once()
            keeper.once()
            self.assertEqual(calls, [(True, None), (True, True)])       # 2回続けて居なければ終わり。消す前に必ず呼ぶ
            self.assertFalse(self.top.exists(), self.log())             # sweep が失敗しても片付ける
            self.assertEqual(self.db.execute("SELECT branch FROM work_branches").fetchone()[0], "fix")
            with patch.object(keeper, "clean", side_effect=ValueError("clean broke")):
                keeper.once()
                keeper.once()
        self.assertEqual(len(calls), 4)                                 # 片付けが失敗しても sweep は続く
        for reason in ("conflicts: ValueError: sweep broke", "clean: ValueError: clean broke"):
            self.assertIn(reason, self.log())

    def test_editors_run_only_in_linked_worktrees(self):
        self.assertEqual((data.main_checkout(self.top), data.main_checkout(self.repo)), (str(self.repo), ""))
        workers.check_editable(self.top)
        workers.check_editable(self.home)                               # git 管理外
        module = self.home / "module"                                   # submodule の .git もファイルだが、リンク worktree ではない
        module.mkdir()
        (module / ".git").write_text("gitdir: ../repo/.git\n")
        for folder in (self.repo, module):
            with self.assertRaisesRegex(store.Error, "main checkout"):
                workers.check_editable(folder)


class Judging(Case):
    def test_unreadable_lists_are_not_an_end(self):
        self.assertTrue(watch.finished([A]))
        self.assertFalse(watch.finished([A, "33333333-3333-4333-8333-333333333333"]))   # 記録の無いセッション
        broken = self.home / "sessions/broken.json"
        broken.write_text("{")
        self.assertFalse(watch.finished([A]))
        broken.unlink()
        codex = self.home / "codex"
        codex.mkdir()
        (codex / "state_5.sqlite").write_text("not a database" * 100)
        self.assertFalse(watch.finished([A]))
        (codex / "state_5.sqlite").unlink()
        with patch.object(watch.codex_threads, "lock_owners", return_value=None):
            self.assertFalse(watch.finished([CODEX]))
        (codex / "thread-writer-locks").mkdir()
        (codex / "thread-writer-locks" / (CODEX + ".lock")).touch()
        for unowned, ended in ((set(), False), ({CODEX}, True)):
            with patch.object(watch.codex_threads, "lock_owners", return_value=({}, set(), unowned, set(), {})):
                self.assertIs(watch.finished([CODEX]), ended)

    def test_lsof_escapes_are_decoded(self):
        escaped = "".join("\\x%02x" % b for b in "直す".encode())
        out = "p12\ncvim\nn/repo/%s/f\np13\ncsh\nn/repo/other\np14\nczsh\nn/repo/直す\n" % escaped
        self.assertEqual([u.split(":")[0] for u in worktrees.users_of(out, "/repo/直す")], ["12 vim", "14 zsh"])


if __name__ == "__main__":
    unittest.main()
