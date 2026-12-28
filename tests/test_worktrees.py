"""取り込み済みの worktree の片付け(worktree clean)。本物の git と、一時フォルダのリポジトリで確かめる。"""
import contextlib
from contextlib import closing
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading
import time
import unittest
from argparse import Namespace
from unittest.mock import patch

from meme_workflow import cli, servers, store, workers, worktrees


class Base(unittest.TestCase):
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
        (self.repo / ".gitignore").write_text("*.log\n.env\nnode_modules/\n__pycache__/\n.venv/\n.pytest_cache/\n*.egg-info/\n")
        (self.repo / "f").write_text("1\n")
        self.commit(self.repo)
        (self.home / "projects.json").write_text(json.dumps(dict(version=1, projects=[dict(name="p", root=str(self.repo))])))
        with closing(store.connect()) as db:
            self.project = store.project(db, "p")["id"]
            db.execute("INSERT INTO contexts(id,project_id,title) VALUES('c',?,'t')", (self.project,))
        self.count = 0

    def git(self, folder, *args):
        return subprocess.run(["git", "-C", str(folder), "-c", "user.name=t", "-c", "user.email=t@example.com", *args],
                              check=True, capture_output=True, text=True).stdout.strip()

    def commit(self, folder, text=None):
        if text:
            (folder / "f").write_text(text)
        self.git(folder, "add", ".")
        self.git(folder, "commit", "-qm", "work")

    def worker(self, cwd, state="succeeded", mode="edit", parent=None, tree=None):
        """担当の記録を足す。worktree の印は、いまの tree(省けば cwd)のもの。"""
        self.count += 1
        n = self.count
        mark = worktrees.identity(str(tree or cwd)) if Path(tree or cwd).is_dir() else None
        with closing(store.connect()) as db:
            db.execute("INSERT INTO workers(id,context_id,project_id,cwd,provider,mode) VALUES(?,?,?,?,?,?)",
                       ("w%d" % n, "c", self.project, str(cwd), "claude", mode))
            db.execute("""INSERT INTO dispatches(id,worker_id,context_id,request_id,digest,prompt,history_seq,state,title,
                          parent_session,worktree) VALUES(?,?,?,?,'x','x',0,?,?,?,?)""",
                       ("d%d" % n, "w%d" % n, "c", "r%d" % n, state, "job %d" % n, parent, mark))
        return "d%d" % n

    def done(self, name, merge=True):
        """担当が commit し、親が本体に取り込んだ worktree。"""
        path = self.repo / ".claude/worktrees" / name
        self.git(self.repo, "worktree", "add", "-q", "-b", name, str(path), "main")
        self.worker(path)
        self.commit(path, name + "\n")
        if merge:
            self.git(self.repo, "merge", "-q", "--ff-only", name) if self.git(self.repo, "rev-parse", "main") == \
                self.git(self.repo, "merge-base", "main", name) else self.git(self.repo, "merge", "-q", "--no-edit", name)
        return path

    def clean(self, *paths, dry=False, status=0, **env):
        out = io.StringIO()
        with contextlib.redirect_stdout(out), patch.dict(os.environ, env):
            self.assertEqual(cli.main(["worktree", "clean", *map(str, paths), *(["--dry-run"] if dry else []), "--json"]),
                             status, out.getvalue())
        return json.loads(out.getvalue())["data" if not status else "error"]

    def reasons(self, path, **env):
        found, = self.clean(path, dry=True, **env)["worktrees"]
        return [r["code"] for r in found["reasons"]]

    def branches(self):
        return self.git(self.repo, "for-each-ref", "--format=%(refname:short)", "refs/heads").split()


class Clean(Base):
    def test_removes_only_after_showing_it(self):
        path = self.done("fix")
        plan, = self.clean(path, dry=True)["worktrees"]
        self.assertEqual((plan["removable"], plan["reasons"], plan["branch"], plan["removed"]), (True, [], "fix", False))
        self.assertTrue(path.is_dir())                                   # --dry-run は見せるだけ
        (path / "__pycache__").mkdir()
        (path / "__pycache__/x.pyc").write_text("x")                     # 作り直せる ignored は消してよい
        done, = self.clean(path)["worktrees"]
        self.assertEqual((done["removed"], done["branch_removed"]), (True, True))
        self.assertFalse(path.exists())
        self.assertEqual(self.branches(), ["main"])
        self.assertEqual(self.git(self.repo, "worktree", "list", "--porcelain").count("worktree "), 1)

    def test_keeps_what_is_not_merged_or_not_saved(self):
        path = self.done("fix", merge=False)
        self.assertEqual(self.reasons(path), ["not_merged"])
        self.git(self.repo, "merge", "-q", "--ff-only", "fix")
        for make, code in ((lambda: (path / "f").write_text("edited\n"), "uncommitted"),
                           (lambda: ((path / "f").write_text("staged\n"), self.git(path, "add", "f")), "uncommitted"),
                           (lambda: (path / "note.txt").write_text("x"), "untracked"),
                           (lambda: (path / ".env").write_text("SECRET=1"), "ignored_files"),
                           (lambda: (path / "debug.log").write_text("x"), "ignored_files")):
            with self.subTest(code):
                self.git(path, "reset", "-q", "--hard")
                self.git(path, "clean", "-qfdx")
                make()
                self.assertEqual(self.reasons(path), [code])
                done, = self.clean(path)["worktrees"]
                self.assertEqual((done["removed"], [r["code"] for r in done["reasons"]]), (False, [code]))
                self.assertTrue(path.is_dir())
        found, = self.clean(path, dry=True)["worktrees"]
        self.assertEqual(found["reasons"][0]["items"], ["debug.log"])   # どのファイルで残したかを出す
        (path / "debug.log").unlink()
        (path / "__pycache__").mkdir()
        (path / "__pycache__/f.cpython-39.pyc").write_text("x")
        self.assertEqual(self.clean(path)["worktrees"][0]["removed"], True)
        self.assertEqual(self.branches(), ["main"])

    def test_protects_main_other_repos_and_hand_made_worktrees(self):
        other = self.home / "other"
        other.mkdir()
        self.git(other, "init", "-q", "-b", "main")
        self.commit(other, "x\n")
        self.git(other, "worktree", "add", "-q", "-b", "o", str(self.home / "o"))
        self.git(self.home / "o", "commit", "-q", "--allow-empty", "-m", "o")
        mine = self.home / "mine"                                        # 利用者が自分で作った worktree
        self.git(self.repo, "worktree", "add", "-q", "-b", "mine", str(mine))
        self.commit(mine, "mine\n")
        self.git(self.repo, "merge", "-q", "--ff-only", "mine")
        (self.repo / "sub").mkdir()
        plain = self.home / "plain"
        plain.mkdir()
        cases = {self.repo: "main_checkout", self.home / "o": "outside_projects", mine: "not_worker_worktree",
                 self.repo / "sub": "not_top", plain: "not_git", self.home / "none": "missing"}
        result = self.clean(*cases)["worktrees"]
        self.assertEqual([r["reasons"][0]["code"] for r in result], list(cases.values()))
        self.assertTrue(all(not r["removed"] for r in result))
        self.assertTrue(mine.is_dir() and (self.home / "o").is_dir())
        self.assertEqual(self.branches(), ["main", "mine"])

    def test_keeps_new_work_and_locked_or_busy_worktrees(self):
        fresh = self.repo / ".claude/worktrees/fresh"                    # 作ったばかりで、まだ commit していない
        self.git(self.repo, "worktree", "add", "-q", "-b", "fresh", str(fresh))
        self.worker(fresh)
        self.assertEqual(self.reasons(fresh), ["no_commits_yet"])
        path = self.done("fix")
        self.git(self.repo, "worktree", "lock", "--reason", "mine", str(path))
        self.assertEqual(self.reasons(path), ["locked"])
        self.git(self.repo, "worktree", "unlock", str(path))
        gitdir = Path(self.git(path, "rev-parse", "--absolute-git-dir"))
        (gitdir / "MERGE_HEAD").write_text(self.git(path, "rev-parse", "HEAD"))
        self.assertEqual(self.reasons(path), ["git_operation"])
        (gitdir / "MERGE_HEAD").unlink()
        self.git(path, "checkout", "-q", "--detach")
        self.assertEqual(self.reasons(path), ["history_mismatch", "detached"])     # 担当が動いたブランチからも外れている
        self.git(path, "checkout", "-q", "fix")
        self.git(self.repo, "checkout", "-q", "-b", "side")              # 本体が別のブランチでも、既定のブランチは消さない
        self.git(path, "checkout", "-q", "main")
        self.assertEqual(self.reasons(path), ["history_mismatch", "protected_branch"])
        self.git(path, "checkout", "-q", "fix")
        self.git(self.repo, "checkout", "-q", "main")
        self.assertEqual(self.reasons(path), [])

    def test_keeps_worktrees_of_running_workers_and_other_parents(self):
        path = self.done("fix")
        mine, theirs = "11111111-1111-1111-1111-111111111111", "22222222-2222-2222-2222-222222222222"
        self.worker(path / "sub", "waiting_input", tree=path)            # 下のフォルダで動いた担当も数える
        self.assertEqual(self.reasons(path), ["worker_active"])
        with closing(store.connect()) as db:
            db.execute("UPDATE dispatches SET state='succeeded'")
        self.worker(path, parent=theirs)
        self.assertEqual(self.reasons(path, CLAUDE_CODE_SESSION_ID=mine), ["other_parent"])
        self.assertEqual(self.reasons(path, CLAUDE_CODE_SESSION_ID=theirs), [])
        self.assertEqual(self.reasons(path), [])                         # 親の分からない端末からは、利用者の判断で消せる
        # 異常終了した担当(runner が居ない)は、終わったものとして扱う。確かめられない担当は動いているものとして残す
        gone = subprocess.Popen(["/usr/bin/true"])
        gone.wait()
        did = self.worker(path, "running")
        with closing(store.connect()) as db:
            db.execute("UPDATE dispatches SET pid=?, pane='%99' WHERE id=?", (os.getpid(), did))
        self.assertEqual(self.reasons(path), ["worker_active"])
        with closing(store.connect()) as db:
            db.execute("UPDATE dispatches SET pid=? WHERE id=?", (gone.pid, did))
        self.assertEqual(self.reasons(path), [])

    def test_keeps_folders_that_servers_or_processes_use(self):
        path = self.done("fix")
        shell = subprocess.Popen(["/bin/sleep", "30"], cwd=path)         # 人の端末やエディタ
        self.addCleanup(shell.wait)
        self.addCleanup(shell.kill)
        found, = self.clean(path)["worktrees"]
        self.assertEqual([r["code"] for r in found["reasons"]], ["in_use"])
        self.assertIn("%d sleep" % shell.pid, found["reasons"][0]["items"][0])
        shell.kill()
        shell.wait()
        raw = json.loads((self.home / "projects.json").read_text())
        raw["projects"][0]["servers"] = [dict(id="s", name="web", command=["x"], cwd=str(path))]
        (self.home / "projects.json").write_text(json.dumps(raw))
        with patch.object(servers, "server_panes", return_value={}):
            found, = self.clean(path, dry=True)["worktrees"]
        self.assertEqual((found["reasons"][0]["code"], found["reasons"][0]["items"]), ("server", ["p/web (stopped)"]))
        with patch.object(servers, "server_panes", side_effect=store.Error("unavailable", "NO-TMUX")):
            self.assertEqual(self.reasons(path), ["unknown"])
        raw["projects"][0]["servers"] = []
        (self.home / "projects.json").write_text(json.dumps(raw))
        real = subprocess.run
        with patch.object(worktrees.subprocess, "run", side_effect=lambda args, **kw: (
                subprocess.CompletedProcess(args, 1, "", "") if os.path.basename(args[0]) == "lsof" else real(args, **kw))):
            self.assertEqual(self.reasons(path), ["unknown"])           # 確かめられなければ残す
        self.assertTrue(path.is_dir())

    @unittest.skipUnless(shutil.which("tmux"), "requires tmux")
    def test_keeps_a_terminal_that_is_in_the_folder(self):
        """人が tmux の端末でその worktree に居る間は消さない。tmux はこの試験だけのサーバーで動かす。"""
        path = self.done("fix")
        tmux = [shutil.which("tmux"), "-L", "clean-test", "-f", "/dev/null"]
        env = dict(os.environ, TMUX_TMPDIR=str(self.home), SHELL="/bin/sh")
        env.pop("TMUX", None)
        subprocess.run(tmux + ["new-session", "-d", "-c", str(path), "/bin/sh"], check=True, env=env)
        self.addCleanup(subprocess.run, tmux + ["kill-server"], env=env, capture_output=True)
        for _ in range(100):
            if self.reasons(path) == ["in_use"]:
                break
            time.sleep(0.05)
        self.assertEqual(self.reasons(path), ["in_use"])
        self.assertFalse(self.clean(path)["worktrees"][0]["removed"])
        subprocess.run(tmux + ["send-keys", "cd /", "Enter"], check=True, env=env)       # 端末が外へ出れば消せる
        for _ in range(100):
            if self.reasons(path) == []:
                break
            time.sleep(0.05)
        self.assertEqual(self.clean(path)["worktrees"][0]["removed"], True)

    def test_checks_again_right_before_removing(self):
        path = self.done("fix")
        judge = worktrees.judge
        calls = []

        def later(target, *args):
            calls.append(target)
            if len(calls) == 2:                                          # 調べた後、消す前に、だれかが書き始めた
                (path / "new.txt").write_text("x")
            return judge(target, *args)
        with patch.object(worktrees, "judge", side_effect=later):
            done, = self.clean(path)["worktrees"]
        self.assertEqual((done["removed"], [r["code"] for r in done["reasons"]]), (False, ["untracked"]))
        (path / "new.txt").unlink()
        calls.clear()

        def moved(target, *args):
            calls.append(target)
            if len(calls) == 2:                                          # 新しい commit を足して、取り込んだ
                self.commit(path, "more\n")
                self.git(self.repo, "merge", "-q", "--ff-only", "fix")
            return judge(target, *args)
        with patch.object(worktrees, "judge", side_effect=moved):
            done, = self.clean(path)["worktrees"]
        self.assertEqual((done["removed"], done["reasons"][0]["code"]), (False, "changed"))
        self.assertEqual(self.clean(path)["worktrees"][0]["removed"], True)       # 確かめ直せば消せる

    def test_branch_is_kept_when_git_refuses(self):
        path = self.done("fix")
        real = worktrees.run

        def refuse(folder, *args):
            if args[:2] == ("branch", "-d"):
                return subprocess.CompletedProcess(args, 1, "", "error: refused")
            return real(folder, *args)
        with patch.object(worktrees, "run", side_effect=refuse):
            done, = self.clean(path)["worktrees"]
        self.assertEqual((done["removed"], done["branch_removed"], done["reasons"][0]["code"]), (True, False, "branch_kept"))
        self.assertEqual(self.branches(), ["fix", "main"])
        self.assertNotIn("--force", json.dumps(done))

    def test_ignored_files_are_judged_by_their_contents(self):
        """名前だけで消してよいとは決めない。中身まで見て、作り直せると分かるものだけを消してよいものにする。"""
        path = self.done("fix")
        (path / "package.json").write_text("{}")
        self.commit(path)
        self.git(self.repo, "merge", "-q", "--ff-only", "fix")

        def files(**made):
            for name, text in made.items():
                target = path / name.replace("__SLASH__", "/")
                target.parent.mkdir(parents=True, exist_ok=True)
                if text is None:
                    target.mkdir(exist_ok=True)
                else:
                    target.write_text(text)
        cases = [
            ("__pycache__ の .pyc だけ", {"__pycache__/a.cpython-39.pyc": "x"}, []),
            ("__pycache__ にメモ", {"__pycache__/a.pyc": "x", "__pycache__/notes.txt": "大事"}, ["ignored_files"]),
            ("__pycache__ の下のフォルダ", {"__pycache__/sub/a.pyc": "x"}, ["ignored_files"]),
            ("venv", {".venv/pyvenv.cfg": "home = /usr", ".venv/bin/python": "x", ".venv/lib/x.py": "x"}, []),
            ("venv にメモ", {".venv/pyvenv.cfg": "home = /usr", ".venv/notes.md": "大事"}, ["ignored_files"]),
            ("pyvenv.cfg の無い .venv", {".venv/bin/data": "大事"}, ["ignored_files"]),
            ("入れ直せる node_modules", {"node_modules/left-pad/index.js": "x", "node_modules/.bin/x": "x"}, []),
            ("node_modules に .env", {"node_modules/left-pad/index.js": "x", "node_modules/.env": "SECRET=1"},
             ["ignored_files"]),
            ("package.json の無い場所の node_modules", {"sub/node_modules/a/index.js": "x"}, ["ignored_files"]),
            ("CACHEDIR.TAG のある .pytest_cache", {".pytest_cache/CACHEDIR.TAG": "x", ".pytest_cache/v/x": "x"}, []),
            ("CACHEDIR.TAG の無い .pytest_cache", {".pytest_cache/notes": "大事"}, ["ignored_files"]),
            ("egg-info", {"p.egg-info/PKG-INFO": "x", "p.egg-info/SOURCES.txt": "x"}, []),
            ("egg-info にメモ", {"p.egg-info/PKG-INFO": "x", "p.egg-info/secret.txt": "大事"}, ["ignored_files"]),
        ]
        for label, made, expected in cases:
            with self.subTest(label):
                self.git(path, "clean", "-qfdx")
                files(**made)
                self.assertEqual(self.reasons(path), expected)
        self.git(path, "clean", "-qfdx")
        (path / "__pycache__").symlink_to(self.home)                      # 同じ名前のリンクは、ignored にもならず残す
        self.assertEqual(self.reasons(path), ["untracked"])
        self.assertFalse(worktrees.disposable(str(path), "__pycache__/"))   # 中身を見る判定でも、リンクは消してよいものにしない
        (path / "__pycache__").unlink()
        self.assertEqual(self.clean(path)["worktrees"][0]["removed"], True)

    def test_history_of_another_worktree_at_the_same_path_does_not_count(self):
        """担当の履歴はパスだけで数えない。作り直した worktree と、切り替えたブランチは、手で作ったものとして残す。"""
        path = self.done("fix")
        self.assertEqual(self.clean(path)["worktrees"][0]["removed"], True)
        for branch in ("other", "fix"):                                  # 新しい別のブランチ / 消したものと同じ名前のブランチ
            with self.subTest(branch):
                self.git(self.repo, "worktree", "add", "-q", "-b", branch, str(path), "main")
                self.commit(path, branch + " by hand\n")
                self.git(self.repo, "merge", "-q", "--ff-only", branch)
                self.assertEqual(self.reasons(path), ["history_mismatch"])
                done, = self.clean(path)["worktrees"]
                self.assertEqual((done["removed"], [r["code"] for r in done["reasons"]]), (False, ["history_mismatch"]))
                self.git(self.repo, "worktree", "remove", str(path))     # 試験の後始末。利用者なら手で消す
                self.git(self.repo, "branch", "-d", branch)
        path = self.done("again")
        self.git(path, "checkout", "-q", "-b", "switched")               # 同じ worktree で別のブランチへ
        self.commit(path, "switched\n")
        self.git(self.repo, "merge", "-q", "--ff-only", "switched")
        self.assertEqual(self.reasons(path), ["history_mismatch"])
        self.git(path, "checkout", "-q", "again")
        self.assertEqual(self.reasons(path), [])                          # 元のブランチに戻せば、担当の worktree
        with closing(store.connect()) as db:                              # 印の無い前の版の記録だけなら、残す
            db.execute("UPDATE dispatches SET worktree=NULL")
        self.assertEqual(self.reasons(path), ["history_mismatch"])

    def test_several_targets_are_judged_one_by_one(self):
        a, b = self.done("a"), self.done("b", merge=False)
        result = self.clean(a, b, a)["worktrees"]
        self.assertEqual([(Path(r["path"]).name, r["removed"]) for r in result], [("a", True), ("b", False)])
        self.assertEqual(self.branches(), ["b", "main"])


class Race(Base):
    """片付けと、担当の起動の予約(worker start / send)が、同じ worktree で重なったとき。

    担当の起動は、CLI の確認(providers.probe)だけを差し替え、予約は本物の workers.reserve で行う。片付けは本物の git で行う。
    """

    def setUp(self):
        super().setUp()
        which = shutil.which                                             # lsof などは本物を探す
        for target, name, value in ((workers.providers, "probe", lambda name: dict(path="/bin/" + name, resume=True,
                                                                                  modes=["read-only", "inspect", "edit"])),
                                    (workers.shutil, "which", lambda name, *a, **k: "/bin/" + name
                                     if name in ("tmux", "claude", "codex") else which(name, *a, **k))):
            p = patch.object(target, name, side_effect=value)
            p.start()
            self.addCleanup(p.stop)

    def reserve(self, cwd, key="k", worker=None):
        """担当の起動を予約する(start、worker を渡せば send)。(row, 新しいか) を返す。"""
        args = Namespace(request_id=key, title=None, context="c", cwd=str(cwd), model=None, provider="claude", mode="edit",
                         task_next=None, task_report=None)
        if worker:
            args = Namespace(request_id=key, title=None, worker_id=worker, task_next=None, task_report=None)
        with closing(store.connect()) as db:
            return workers.reserve(db, args, "work " + key)

    def dispatches(self):
        with closing(store.connect()) as db:
            return [tuple(r) for r in db.execute("SELECT id, state FROM dispatches ORDER BY rowid")]

    def in_thread(self, work):
        """work を別のスレッドで始める。(スレッド, 結果の入れ物)。結果は value か error(code, 文)。"""
        out = {}

        def body():
            try:
                out["value"] = work()
            except store.Error as e:
                out["error"] = (e.code, str(e))
        thread = threading.Thread(target=body)
        thread.start()
        self.addCleanup(thread.join, 30)
        return thread, out

    def test_cleaning_first_keeps_the_worker_out_of_the_removed_place(self):
        path = self.done("fix")
        before = self.dispatches()
        real, seen = worktrees.run, {}

        def removing(folder, *args):
            if args[:2] == ("worktree", "remove"):                      # 片付けが worktree のロックを持って消している途中
                seen["thread"], seen["out"] = self.in_thread(lambda: self.reserve(path))
                time.sleep(0.5)
                seen["waited"] = seen["thread"].is_alive()               # 担当は、場所を確かめた後、ロックを待っている
            return real(folder, *args)
        with patch.object(worktrees, "run", side_effect=removing):
            done, = self.clean(path)["worktrees"]
            seen["thread"].join(20)
        self.assertEqual((done["removed"], done["branch_removed"], seen["waited"]), (True, True, True))
        self.assertEqual(seen["out"].get("error", ("", ""))[0], "invalid")          # 消えた場所では起動しない
        self.assertIn("missing", seen["out"]["error"][1])
        self.assertEqual(self.dispatches(), before)                       # 予約も残らない

    def test_worker_first_keeps_the_worktree(self):
        path = self.done("fix")
        real, seen = worktrees.identity, {}
        main = threading.current_thread()

        def reserving(top):
            if threading.current_thread() is main and "thread" not in seen:     # 担当がロックを持って予約している途中
                args = Namespace(paths=[str(path)], dry_run=False)
                seen["thread"], seen["out"] = self.in_thread(lambda: worktrees.handle(args))
                time.sleep(1.5)
                seen["waited"] = seen["thread"].is_alive()               # 片付けは、確かめ直す前にロックを待っている
            return real(top)
        with patch.object(worktrees, "identity", side_effect=reserving):
            row, new = self.reserve(path)
            seen["thread"].join(20)
        self.assertTrue(new and seen["waited"])
        done, = seen["out"]["value"]["worktrees"]
        self.assertEqual((done["removed"], [r["code"] for r in done["reasons"]]), (False, ["worker_active"]))
        self.assertTrue(path.is_dir())
        self.assertEqual(self.dispatches()[-1], (row["id"], "starting"))  # 予約から起動までの間も守られる

    def test_a_follow_up_also_waits_for_cleaning(self):
        path = self.done("fix")
        first = self.dispatches()[-1][0]
        with closing(store.connect()) as db:
            worker = db.execute("SELECT worker_id FROM dispatches WHERE id=?", (first,)).fetchone()[0]
            db.execute("UPDATE workers SET provider_id='conversation' WHERE id=?", (worker,))
        real, seen = worktrees.run, {}

        def removing(folder, *args):
            if args[:2] == ("worktree", "remove"):
                seen["thread"], seen["out"] = self.in_thread(lambda: self.reserve(path, "more", worker=worker))
                time.sleep(0.5)
            return real(folder, *args)
        with patch.object(worktrees, "run", side_effect=removing):
            self.assertTrue(self.clean(path)["worktrees"][0]["removed"])
            seen["thread"].join(20)
        self.assertEqual(seen["out"]["error"][0], "invalid")             # 続きの依頼(send)も、消えた場所では動かない

    def test_other_worktrees_go_on_in_parallel(self):
        a, b = self.done("a"), self.done("b")
        real, seen = worktrees.run, {}

        def removing(folder, *args):
            if args[:2] == ("worktree", "remove"):                      # a を消している間に、b で担当を起動する
                thread, out = self.in_thread(lambda: self.reserve(b))
                thread.join(10)
                seen["finished"], seen["out"] = not thread.is_alive(), out
            return real(folder, *args)
        with patch.object(worktrees, "run", side_effect=removing):
            self.assertTrue(self.clean(a)["worktrees"][0]["removed"])
        self.assertTrue(seen["finished"])                                # a のロックを待たない
        row, new = seen["out"]["value"]
        self.assertTrue(new)
        self.assertEqual(row["worktree"], worktrees.identity(str(b)))     # 動いた worktree の印を記録する
        self.assertEqual(self.reasons(b), ["worker_active"])

    def test_waiting_has_a_limit(self):
        path = self.done("fix")
        with worktrees.checkout_lock(str(path)), patch.object(worktrees, "LOCK_WAIT", 0.3):
            with self.assertRaises(store.Error) as e:
                self.reserve(path)
            self.assertEqual((e.exception.code, e.exception.retryable), ("busy", True))
            done, = self.clean(path)["worktrees"]
        self.assertEqual((done["removed"], done["reasons"][0]["code"]), (False, "busy"))
        self.assertTrue(path.is_dir())
        self.assertTrue(self.reserve(path)[1])                            # ロックが外れれば起動できる


if __name__ == "__main__":
    unittest.main()
