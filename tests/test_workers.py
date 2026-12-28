"""Black-box workers, no credentials, no contact with the user's server."""
import concurrent.futures
import contextlib
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
import unittest
import uuid

from meme_workflow import workers, providers

ROOT = Path(__file__).resolve().parents[1]
FAKE = r'''
import json, os, subprocess, sys, time
from pathlib import Path
if "--version" in sys.argv:
    print("test")
    exit()
if "--help" in sys.argv:
    if sys.argv[1] == "exec":
        print("  resume  Resume a previous session by id")
        print("--model --json --sandbox read-only workspace-write --config --ignore-user-config --ignore-rules")
    else:
        print("--print --output-format stream-json --verbose --permission-mode --model --tools --strict-mcp-config --disallowedTools --restricted dontAsk --allowedTools --resume (choices: \"acceptEdits\", \"auto\")")
    exit()
sent = sys.stdin.read()
prompt = sent.split("\n# 依頼\n\n", 1)[1]
home = Path.home()
did = os.environ["MEME_WORKFLOW_DISPATCH"]
(home / did).write_text(json.dumps([sys.argv, sent, os.getcwd(), os.environ["MEME_WORKFLOW_TOKEN"], os.getenv("WRAPPED")]))
def emit(**kw):
    print(json.dumps(kw), flush=True)
if prompt == "gated":
    for _ in range(100):
        if (home / "release").exists():
            break
        time.sleep(.05)
if prompt == "slow":
    time.sleep(15)
if prompt == "broken":
    print("{")
    exit()
if prompt in ("authentication", "quota"):
    print(prompt, file=sys.stderr)
    exit(1)
if prompt in ("report", "ask"):
    subprocess.run([sys.executable, "-m", "meme_workflow", prompt, "--file", "-"],
                   input=b"explicit", stdout=subprocess.DEVNULL, check=True)
text = {"empty":"", "question":'{"question":"which?"}',
        "artifact":'{"result":"done","artifacts":[{"ref":"file","version":"v1"}]}'}.get(prompt, "ok")
sid = "other" if prompt == "other" else "conversation"
if sys.argv[1] == "exec":
    if prompt != "no-id":
        emit(type="thread.started", thread_id=sid)
    emit(type="item.completed", item={"type":"agent_message","text":text})
    emit(type="turn.completed")
else:
    emit(type="result", result=text, is_error=False, **({} if prompt == "no-id" else {"session_id":sid}))
'''


TESTING = ("\n- テストを流すときは、作業の途中は変更に関係するテストだけを流し、テスト全体は最後に1回だけ流す。\n")
# 親は報告だけで判断するので、担当の mode で出せる証拠を求める
REPORT = "\n- 親は差分もファイルも開かず、報告だけで判断する。報告には次を必ず書き、無いものは「なし」と書く: 結論と根拠(ファイルと行、該当箇所の抜粋)、"
CHANGES = "commit の SHA、変更したファイルの一覧、足した・直した箇所そのもの(要点の抜粋)、"
COMMANDS = "実行したコマンドと結果の要約行(テストは件数と OK / 失敗)、"
LEFT = "依頼のうちやらなかったこと・依頼から外れたこと、残っていること。\n"


class Safety(unittest.TestCase):
    def test_links_and_unavailable(self):
        with tempfile.TemporaryDirectory() as home:
            root = Path(home) / "root"
            root.mkdir()
            (root / "escape").symlink_to(home)
            for d in (home, root / "escape"):
                with self.assertRaises(workers.Error):
                    workers.check_directory({"root": str(root), "subdirs": ["escape"]}, d)
        from unittest.mock import patch
        with patch.object(providers, "output", return_value="--model --resume"):
            self.assertFalse(providers.probe("claude")["modes"])
            self.assertFalse(providers.probe("codex")["modes"])
            self.assertFalse(providers.probe("codex")["resume"])


@unittest.skipUnless(shutil.which("tmux"), "requires tmux")
class WorkerCLI(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name).resolve()
        self.root = self.home / "test project"
        self.root.mkdir()
        self.git("init", "-q", "-b", "main")
        self.git("-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-q", "--allow-empty", "-m", "first")
        self.tree = self.root / ".claude/worktrees/fix"
        self.git("worktree", "add", "-q", "-b", "fix", str(self.tree))
        for folder in (self.root, self.tree):
            (folder / "nested").mkdir()
        name = "mw-test-" + uuid.uuid4().hex
        self.env = {"HOME": str(self.home), "PATH": str(self.home) + ":" + os.defpath,
                    "MEME_WORKFLOW_CLAUDE_HOME": str(self.home), "PYTHONPATH": str(ROOT),
                    "LANG": "en_US.UTF-8", "SHELL": "/bin/sh"}
        wrapper = self.home / "tmux"
        wrapper.write_text('#!/bin/sh\nexec "%s" -L %s -f /dev/null "$@"\n' % (shutil.which("tmux"), name))
        wrapper.chmod(0o700)
        for provider in ("claude", "codex"):
            path = self.home / provider
            path.write_text("#!" + sys.executable + "\n" + FAKE)
            path.chmod(0o700)
        self.addCleanup(subprocess.run, [str(wrapper), "kill-server"], capture_output=True, env=self.env)
        (self.home / "projects.json").write_text(json.dumps({"version": 1, "projects": [
            {"name": "sample", "root": str(self.root), "worker": {"provider":"claude","model":"opus"}}]}))
        self.cid = self.cli("context", "create", "--project", "sample", "--title", "CLI behavior")["context_id"]

    def configure(self, shared=None, own=None):
        """一番上の階層と Project の worker.max_parallel を書く。... は null。"""
        def worker(value):
            return {} if value is None else {"max_parallel": None if value is ... else value}
        (self.home / "other").mkdir(exist_ok=True)
        (self.home / "projects.json").write_text(json.dumps({"version": 1, "worker": worker(shared), "projects": [
            {"name": name, "root": str(root), "worker": worker(own)}
            for name, root in (("sample", self.root), ("other", self.home / "other"))]}))

    def parent(self):
        """担当を頼む親のセッション ID。知らせる処理は tmux の外で動くので、残さない。"""
        sid = str(uuid.uuid4())
        self.addCleanup(subprocess.run, ["pkill", "-f", "meme_workflow.wake " + sid], capture_output=True)
        return sid

    def git(self, *args):
        subprocess.run(["git", "-C", str(self.root), *args], check=True, capture_output=True,
                       env=dict(HOME=str(self.home), PATH=os.defpath, GIT_CONFIG_NOSYSTEM="1"))

    def cli(self, *args, prompt="", error=None, extra=None):
        p = subprocess.run([sys.executable, "-m", "meme_workflow", *args, "--json"],
                           env=dict(self.env, **(extra or {})), cwd=self.root, input=prompt,
                           capture_output=True, text=True, timeout=20)
        self.assertTrue(p.stdout, p.stderr)
        obj = json.loads(p.stdout)
        if error:
            self.assertNotEqual(p.returncode, 0)
            self.assertEqual(obj["error"]["code"], error, obj)
            return obj["error"]["message"]
        else:
            self.assertEqual(p.returncode, 0, (p.stdout,p.stderr))
            return obj["data"]

    def test_work_is_not_given_to_fable_or_astra(self):
        def start(key, model=None, error=None):
            extra = ["--model", model] if model else []
            return self.cli("worker", "start", "--context", self.cid, "--cwd", str(self.root),
                            "--provider", "claude", "--prompt-file", "-", "--request-id", key, *extra,
                            prompt="ok", error=error)
        for model in ("fable", "claude-fable-5-2", "Astra"):
            start("banned-" + model, model, error="invalid")
        # Project の設定に書いてあっても起動しない。指定が無ければ Claude の Worker は opus
        config = {"name": "sample", "root": str(self.root), "worker": {"provider": "claude", "model": "fable"}}
        (self.home / "projects.json").write_text(json.dumps({"version": 1, "projects": [config]}))
        start("banned-setting", error="invalid")
        del config["worker"]["model"]
        (self.home / "projects.json").write_text(json.dumps({"version": 1, "projects": [config]}))
        self.assertEqual(start("default")["model"], "opus")

    def start(self, key, prompt, provider="claude", mode="read-only", cwd=None, error=None, parent=None, context=None):
        return self.cli("worker", "start", "--context", context or self.cid, "--cwd", str(cwd or self.root),
                        "--provider", provider, "--mode", mode, "--prompt-file", "-", "--request-id", key,
                        prompt=prompt, error=error, extra={"CLAUDE_CODE_SESSION_ID": parent} if parent else None)

    def send(self, row, key, prompt, error=None, parent=None):
        return self.cli("worker", "send", row["worker_id"], "--prompt-file", "-", "--request-id", key,
                        prompt=prompt, error=error, extra={"CLAUDE_CODE_SESSION_ID": parent} if parent else None)

    def wait(self, row, state="succeeded"):
        did = row["dispatch_id"]
        status = self.cli("worker", "wait", did, "--timeout", "8")
        self.assertEqual(status["state"], state, status)
        return self.cli("worker", "result", did)

    def test_round_trip(self):
        self.cli("context", "append", self.cid, "--kind", "question", "--source", "chat:1",
                 "--stdin", prompt="Which CLI?")
        prompt = "日本語\n'\" # $(touch unexpected)\n"
        for p in ("claude", "codex"):
            row = self.start(p+"-01", prompt, p)
            result = self.wait(row)
            self.assertNotIn(prompt, str(result))
            argv, body, cwd, token, _ = json.loads((self.home / row["dispatch_id"]).read_text())
            self.assertTrue(body.endswith("\n\n# 依頼\n\n" + prompt), body)
            self.assertIn("dispatch_id: %s / 話題: CLI behavior" % row["dispatch_id"], body)
            self.assertIn('{"question":"問い"}', body)          # Bash の無い担当には、使えないコマンドを案内しない
            self.assertNotIn("meme-workflow report", body)
            self.assertEqual("- ファイルを読むときは Read、探すときは Grep / Glob を使う。\n" in body, p == "claude")
            for tool in ("Bash", "Edit"):                       # 無い道具は勧めない
                self.assertNotIn(tool, body)
            self.assertNotIn("テスト", body)                    # コマンドを実行できない担当には、流し方を案内しない
            self.assertIn(REPORT + LEFT, body)
            self.assertEqual(self.query("SELECT prompt FROM dispatches WHERE id=?", row["dispatch_id"]), prompt)
            self.assertEqual(cwd, str(self.root))
            self.assertNotIn(prompt, argv)
            self.assertFalse((self.root / "unexpected").exists())
            self.assertIn("read-only" if p == "codex" else "--restricted", argv)
            self.assertEqual("opus" in argv, p == "claude")
            self.cli("events", "--context", self.cid, "--after", "0")
            follow = self.send(row, p+"-02", "artifact")
            self.assertEqual(self.wait(follow)["artifacts"], [{"ref":"file","version":"v1"}])
            argv, body = json.loads((self.home / follow["dispatch_id"]).read_text())[:2]
            self.assertIn("conversation", argv)
            self.assertIn("dispatch_id: " + follow["dispatch_id"], body)
            self.assertEqual(self.wait(row)["result"], "ok")
            self.cli("report", "--file", "-", prompt="late", error="forbidden",
                     extra={"MEME_WORKFLOW_TOKEN":token,"MEME_WORKFLOW_DISPATCH":row["dispatch_id"]})
            self.assertEqual(self.wait(self.send(row,p+"-03","other"),"failed")["error"], "resume_failed")

    def query(self, sql, *args):
        with contextlib.closing(sqlite3.connect(self.home/"state"/"workflow.db")) as db:
            return db.execute(sql, args).fetchone()[0]

    def test_modes(self):
        # Bash のある担当には report / ask を案内する。権限の確認を無効にする引数は使わない
        cli = self.home / "meme-workflow"
        cli.write_text("#!/bin/sh\n")
        cli.chmod(0o700)
        for mode, tools in (("inspect", "Read,Glob,Grep,Bash"), ("edit", "Read,Glob,Grep,Edit,Write,Bash")):
            row = self.start(mode, "ok", mode=mode, cwd=self.tree)
            self.wait(row)
            argv, body = json.loads((self.home / row["dispatch_id"]).read_text())[:2]
            self.assertEqual(argv[argv.index("--tools") + 1], tools)
            self.assertEqual(argv[argv.index("--permission-mode") + 1], "auto")
            self.assertFalse([a for a in argv if "skip-permissions" in a or "bypass" in a])
            self.assertIn("meme-workflow ask --file -", body)
            self.assertIn("meme-workflow report --file -", body)
            self.assertEqual("ファイルは変更しない" in body, mode == "inspect")
            self.assertIn("ファイルを読むときは Read、探すときは Grep / Glob", body)
            self.assertIn("cat / sed / heredoc などでファイルを読み書きしない。\n", body)
            self.assertEqual("変えるときは Edit / Write を使う" in body, mode == "edit")
            self.assertEqual(body.count(TESTING), 1)
            self.assertIn(REPORT + (CHANGES if mode == "edit" else "") + COMMANDS + LEFT, body)
        self.start("codex", "ok", "codex", mode="inspect", error="unsupported")
        row = self.start("codex-edit", "ok", "codex", mode="edit", cwd=self.tree)
        self.wait(row)
        body = json.loads((self.home / row["dispatch_id"]).read_text())[1]
        self.assertEqual(body.count(TESTING), 1)
        self.assertIn(REPORT + CHANGES + COMMANDS + LEFT, body)

    def test_editor_needs_a_worktree(self):
        for cwd in (self.root, self.root / "nested"):
            message = self.start("main", "ok", mode="edit", cwd=cwd, error="invalid")
            self.assertIn("git -C '%s' worktree add -b NAME .claude/worktrees/NAME" % self.root, message)
            self.assertIn("--cwd", message)
        self.assertEqual(self.query("SELECT count(*) FROM dispatches"), 0)
        for mode in ("read-only", "inspect"):                    # 読むだけなら本体でも動く
            self.wait(self.start(mode, "ok", mode=mode))
        row = self.start("tree", "ok", mode="edit", cwd=self.tree / "nested")
        self.wait(row)
        self.wait(self.send(row, "more", "ok"))
        # 前の版が本体で動かした担当への send も、同じ検査を通る
        with contextlib.closing(sqlite3.connect(self.home / "state/workflow.db")) as db, db:
            db.execute("UPDATE workers SET cwd=? WHERE id=?", (str(self.root), row["worker_id"]))
        self.assertIn("worktree add", self.send(row, "old", "ok", error="invalid"))
        self.start("outside", "ok", mode="edit", cwd=self.root, error="invalid")
        shutil.rmtree(self.root / ".git")                        # git 管理外は、いままでどおり
        self.wait(self.start("plain", "ok", mode="edit"))

    def test_result_tells_conflicts_with_other_worktrees(self):
        commit = ("-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-qam", "work")
        other = self.root / ".claude/worktrees/other"
        self.git("worktree", "add", "-q", "-b", "other", str(other))
        for folder, text in ((self.tree, "fix\n"), (other, "other\n")):
            (folder / "f").write_text(text)
            subprocess.run(["git", "-C", str(folder), "add", "f"], check=True, env=dict(PATH=os.defpath))
            subprocess.run(["git", "-C", str(folder), *commit], check=True, env=dict(PATH=os.defpath, HOME=str(self.home)))
        row = self.start("tree", "ok", mode="edit", cwd=self.tree / "nested")
        result = self.wait(row)
        self.assertEqual([(Path(p["a"]).name, Path(p["b"]).name, p["status"], p["conflict_files"],
                           [w["dispatch_id"] for w in p["a_workers"]], p["b_workers"]) for p in result["conflicts"]],
                         [("fix", "other", "conflict", ["f"], [row["dispatch_id"]], [])])
        self.assertEqual(self.wait(self.start("read", "ok"))["conflicts"], [])      # 変えない担当には付けない
        shutil.rmtree(other)
        self.git("worktree", "prune")
        self.assertEqual(self.cli("worker", "result", row["dispatch_id"])["conflicts"], [])      # 片方が無くなれば、出なくなる

    def test_cleaning_and_starting_the_same_worktree(self):
        """別のプロセスの片付けが worktree のロックを持つ間、worker start は待ち、消えた場所では起動しない。"""
        from unittest.mock import patch
        from meme_workflow import worktrees
        run = lambda *args: subprocess.run(["git", "-C", str(self.tree), "-c", "user.name=t", "-c", "user.email=t@example.com",
                                            *args], check=True, capture_output=True, env=dict(PATH=os.defpath, HOME=str(self.home)))
        row = self.start("edit", "ok", mode="edit", cwd=self.tree)
        self.wait(row)
        (self.tree / "f").write_text("x\n")
        run("add", "f")
        run("commit", "-qm", "work")
        self.git("merge", "-q", "--ff-only", "fix")
        with patch.dict(os.environ, MEME_WORKFLOW_STATE_DIR=str(self.home / "state")):
            with worktrees.checkout_lock(str(self.tree)):                # 片付けが消している途中
                late = subprocess.Popen([sys.executable, "-m", "meme_workflow", "worker", "start", "--context", self.cid,
                                         "--cwd", str(self.tree), "--provider", "claude", "--mode", "edit", "--prompt-file", "-",
                                         "--request-id", "late", "--json"], env=self.env, cwd=self.root, stdin=subprocess.PIPE,
                                        stdout=subprocess.PIPE, text=True)
                late.stdin.write("ok")
                late.stdin.close()
                time.sleep(1.5)
                self.assertIsNone(late.poll())                           # ロックを待っている
                done = self.cli("worktree", "clean", str(self.tree), "--dry-run")["worktrees"][0]
                self.assertTrue(done["removable"], done)                 # 本物の担当の記録で、担当の worktree と分かる
                self.git("worktree", "remove", str(self.tree))
            late.wait(20)
            out = json.loads(late.stdout.read())
            late.stdout.close()
        self.assertEqual((late.returncode, out["error"]["code"]), (2, "invalid"))
        self.assertIn("missing", out["error"]["message"])
        self.assertEqual(self.query("SELECT count(*) FROM dispatches WHERE request_id='late'"), 0)

    def test_command_prefix(self):
        def configure(shared, own=None):
            entry = {"name": "sample", "root": str(self.root), "worker": {} if own is None else {"command_prefix": own}}
            (self.home / "projects.json").write_text(json.dumps(
                {"version": 1, "worker": {"command_prefix": shared}, "projects": [entry]}))
        wrapper = self.home / "wrapper"
        wrapper.write_text('#!/bin/sh\nshift\nexport WRAPPED=yes\nexec "$@"\n')
        wrapper.chmod(0o700)
        configure({"claude": ["wrapper", "--"]})
        for name, wrapped in (("claude", "yes"), ("codex", None)):
            row = self.start(name, "ok", name)
            self.wait(row)
            self.assertEqual(json.loads((self.home / row["dispatch_id"]).read_text())[4], wrapped)
        configure({"claude": ["wrapper", "--"]}, {})        # Project の設定が優先する
        row = self.start("own", "ok")
        self.wait(row)
        self.assertIsNone(json.loads((self.home / row["dispatch_id"]).read_text())[4])
        configure({"claude": ["missing-wrapper"]})
        self.start("missing", "ok", error="unavailable")
        configure({"claude": "wrapper --"})
        self.start("text", "ok", error="invalid")

    def test_titles_and_pane(self):
        prompt = "# 依頼\n\n目的: 再開を調べる\n範囲は全部\n"
        first = self.start("t1", prompt)
        self.assertEqual(first["title"], "再開を調べる")
        self.wait(first)
        again = self.cli("worker", "send", first["worker_id"], "--title", " 続きを\n調べる ", "--prompt-file", "-",
                         "--request-id", "t2", prompt="artifact")
        self.assertEqual(again["title"], "続きを 調べる")
        self.wait(again)
        self.assertEqual([w["title"] for w in self.cli("worker", "list", "--context", self.cid)["workers"]], ["続きを 調べる"])
        self.assertEqual(self.query("SELECT title FROM dispatches WHERE id=?", first["dispatch_id"]), "再開を調べる")
        failed = self.start("t3", "authentication")
        self.wait(failed, "failed")
        for row, words in ((again, ["続きを 調べる", "権限  調査(ファイルを読むだけ)", "── 完了  所要", "done"]),
                           (failed, ["── 失敗  所要", "次にすること  担当の CLI が認証できなかった"])):
            for _ in range(50):
                pane = subprocess.run([str(self.home / "tmux"), "capture-pane", "-p", "-J", "-S", "-", "-t",
                                       "mw-job-%s:" % row["dispatch_id"]], capture_output=True, text=True, env=self.env).stdout
                if all(w in pane for w in words):
                    break
                time.sleep(.1)
            for word in words:
                self.assertIn(word, pane)
            self.assertEqual(pane.count(row["dispatch_id"]), 1)
            self.assertNotIn('{"result"', pane)
            self.assertNotIn("assistant", pane)

    def test_failures_and_report(self):
        for value, reason in [("broken","invalid_output"),("authentication","authentication"),
                              ("quota","limit"),("empty","missing_result")]:
            self.assertEqual(self.wait(self.start(value,value),"failed")["error"], reason)
        self.assertIn("command_prefix", self.start("authentication", "authentication")["hint"])
        self.assertEqual(self.wait(self.start("r","report"))["result"], "explicit")
        self.assertEqual(self.wait(self.start("q","ask"),"waiting_input")["question"], "explicit")
        row = self.start("q2","question","codex")
        self.assertEqual(self.wait(row,"waiting_input")["question"], "which?")
        self.wait(self.send(row,"answer","confirmed"))

    def test_missing_provider_id(self):
        for name in ("claude", "codex"):
            row = self.start(name, "no-id", name)
            self.assertEqual(self.wait(row, "failed")["error"], "missing_provider_id")
            self.send(row, name + "-next", "follow up", error="resume_failed")

    def started(self, prompt):
        row = self.start(prompt, prompt)
        for _ in range(100):
            if (self.home / row["dispatch_id"]).exists():
                return row
            time.sleep(.05)
        self.fail("Fake provider did not start")

    def test_tmux_loss(self):
        row = self.started("slow")
        subprocess.run([str(self.home/"tmux"), "kill-server"], check=True, env=self.env)
        self.assertIn(self.wait(row, "interrupted")["error"], ("runner_lost", "interrupted"))

    def test_running_worker_is_listed_under_its_parent(self):
        """実際に動いている担当が、起動した会話の下の行になる(画面と同じ組み立てを使う list で確かめる)。"""
        sid = str(uuid.uuid4())
        (self.home / "sessions").mkdir()
        (self.home / "sessions/parent.json").write_text(json.dumps(dict(
            sessionId=sid, pid=os.getpid(), cwd=str(self.root), name="The parent", status="idle")))

        # 親に知らせる処理は tmux の外で動く。途中で失敗しても、この会話の分は残さない
        waker = "meme_workflow.wake " + sid
        self.addCleanup(subprocess.run, ["pkill", "-f", waker], capture_output=True)

        def listed():
            return subprocess.run([sys.executable, "-m", "meme_workflow", "list"], env=self.env, cwd=self.root,
                                  capture_output=True, text=True, timeout=20).stdout.splitlines()
        row = self.cli("worker", "start", "--context", self.cid, "--cwd", str(self.root), "--provider", "claude",
                       "--title", "Check the job", "--prompt-file", "-", "--request-id", "1", prompt="gated",
                       extra={"CLAUDE_CODE_SESSION_ID": sid})
        for _ in range(100):
            rows = listed()
            if any("running" in line for line in rows):
                break
            time.sleep(.05)
        self.assertEqual(rows, [" sample", "   The parent  waiting  [%s]" % sid, "   └ Check the job  running"])
        (self.home / "release").touch()
        self.wait(row)
        self.assertEqual(listed(), [" sample", "   The parent  idle  [%s]" % sid, "   └ Check the job  succeeded"])
        self.cli("worker", "result", row["dispatch_id"], extra={"CLAUDE_CODE_SESSION_ID": sid})     # 親が読んだので、知らせる処理も終わる
        for _ in range(100):
            if subprocess.run(["pgrep", "-f", waker], capture_output=True).returncode:
                return
            time.sleep(.05)
        self.fail("The waker is still running")

    def test_unknown_cannot_finish_successfully(self):
        row = self.started("gated")
        with sqlite3.connect(self.home/"state"/"workflow.db", isolation_level=None) as db:
            db.execute("UPDATE dispatches SET pane='%99999' WHERE id=?", (row["dispatch_id"],))
        self.assertEqual(self.cli("worker", "result", row["dispatch_id"])["state"], "unknown")
        (self.home / "release").touch()
        self.wait(row, "interrupted")

    def stop_all(self):
        with contextlib.closing(sqlite3.connect(self.home/"state"/"workflow.db")) as db:
            rows = db.execute("SELECT id FROM dispatches WHERE state IN ('starting','running')").fetchall()
        for (did,) in rows:
            self.cli("worker", "stop", did)
            self.wait({"dispatch_id": did}, "cancelled")

    def test_limit_per_parent(self):
        full = "Parent session parallel limit reached"
        me, another = self.parent(), self.parent()
        done = self.start("done", "ok", parent=me)
        self.wait(done)
        rows = [self.start(str(n), "slow", parent=me) for n in range(5)]
        self.assertEqual(self.start("over", "slow", parent=me, error="busy"), full)
        self.assertEqual(self.send(done, "over-send", "slow", parent=me, error="busy"), full)
        # 別の親は、同じ Project でも、同じ担当への続きでも動かせる。その回は頼んだ親で数える
        self.start("another", "slow", parent=another)
        self.assertEqual(self.send(done, "another-send", "slow", parent=another)["parent_session"], another)
        self.assertIsNone(self.start("no-parent", "slow")["parent_session"])
        self.cli("worker", "stop", rows[0]["dispatch_id"])
        self.wait(rows[0], "cancelled")
        self.start("next", "slow", parent=me)
        self.assertEqual(self.start("over-again", "slow", parent=me, error="busy"), full)
        self.stop_all()

    def test_limit_spans_projects(self):
        self.configure()
        me = self.parent()
        there = dict(parent=me, cwd=self.home / "other", context=self.cli(
            "context", "create", "--project", "other", "--title", "Elsewhere")["context_id"])
        for n in range(3):
            self.start(str(n), "slow", parent=me)
        for n in range(2):
            self.start(str(n), "slow", **there)
        self.start("over", "slow", parent=me, error="busy")
        self.start("over", "slow", error="busy", **there)
        self.stop_all()

    def test_limit_holds_when_started_together(self):
        me = self.parent()

        def start(key):
            p = subprocess.run([sys.executable, "-m", "meme_workflow", "worker", "start", "--context", self.cid,
                                "--cwd", str(self.root), "--prompt-file", "-", "--request-id", key, "--json"],
                               env=dict(self.env, CLAUDE_CODE_SESSION_ID=me), cwd=self.root, input="slow",
                               capture_output=True, text=True, timeout=20)
            error = json.loads(p.stdout).get("error")
            return (error["code"], error["retryable"]) if error else "started"
        with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
            results = list(pool.map(start, "12345678"))
        self.assertEqual((results.count("started"), results.count(("busy", True))), (5, 3), results)
        self.stop_all()

    def test_limit_setting(self):
        me, another = self.parent(), self.parent()
        self.configure(own=1)                   # Project に書いた値は使わず、既定の5つ
        for n in range(5):
            self.start(str(n), "slow", parent=me)
        self.start("over-5", "slow", parent=me, error="busy")
        self.configure(shared=6, own="3")       # 使わない値は検査もしない
        self.start("6", "slow", parent=me)
        self.start("over-6", "slow", parent=me, error="busy")
        self.configure(shared=2, own=9)
        for n in range(2):
            self.start("another-%d" % n, "slow", parent=another)
        self.start("another-over-2", "slow", parent=another, error="busy")
        for dropped in (..., 2.5, True):        # 文字列でも整数でもない値は捨てるので、既定の5つ
            self.configure(shared=dropped)
            self.start("me-%s" % dropped, "slow", parent=me, error="busy")
            self.start("another-%s" % dropped, "slow", parent=another)
        for wrong in (0, "3"):
            self.configure(shared=wrong)
            self.assertEqual(self.start("wrong", "ok", error="invalid"), "Invalid provider or max_parallel")
        self.configure()
        self.stop_all()

    def test_races(self):
        self.configure(shared=2)
        me = self.parent()
        with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
            a, b = pool.map(lambda k:self.start(k,"slow",mode="edit",cwd=self.tree,parent=me), ["same","same"])
        self.assertEqual(a["dispatch_id"], b["dispatch_id"])
        self.start("same","other",parent=me,error="conflict")
        self.start("edit","slow",mode="edit",cwd=self.tree/"nested",parent=me,error="conflict")
        self.send(a,"more","details",parent=me,error="busy")
        self.assertTrue(self.cli("worker","wait",a["dispatch_id"],"--timeout","0")["timed_out"])
        second = self.start("two","slow",parent=me)
        self.start("three","slow",parent=me,error="busy")
        with sqlite3.connect(self.home/"state"/"workflow.db", isolation_level=None) as db:
            db.execute("UPDATE dispatches SET pid=? WHERE id=?", (os.getpid(),a["dispatch_id"]))
            self.cli("worker","stop",a["dispatch_id"],error="unknown")
            db.execute("UPDATE dispatches SET pid=? WHERE id=?", (b["pid"] or
                       int(subprocess.check_output([str(self.home/"tmux"),"display-message","-p","-t",
                           "mw-job-"+a["dispatch_id"]+":","#{pane_pid}"],env=self.env)), a["dispatch_id"]))
        for row in (a,second):
            self.cli("worker","stop",row["dispatch_id"])
            self.wait(row,"cancelled")
