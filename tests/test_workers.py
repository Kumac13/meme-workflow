"""Workers with a fake CLI: two runs on an isolated tmux server, the rest in this process."""
import guard
import argparse
import concurrent.futures
import contextlib
import hashlib
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from unittest.mock import Mock, patch
import uuid

from meme_workflow import journal, providers, runner, store, wake, workers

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



class Quick(threading.Event):
    """runner.execute が担当の終了を見に行く間隔を短くする。"""
    def wait(self, timeout=None):
        return super().wait(.01)


def ready(name):
    """必要な引数がそろった CLI。本物の probe は、製品ごとに2回プロセスを起動する。"""
    return dict(path="/" + name, version="test", modes=list(providers.ADAPTERS[name].REQUIRED), resume=True)


class Safety(unittest.TestCase):
    def test_links_and_unavailable(self):
        with tempfile.TemporaryDirectory() as home:
            root = Path(home) / "root"
            root.mkdir()
            (root / "escape").symlink_to(home)
            for d in (home, root / "escape"):
                with self.assertRaises(workers.Error):
                    workers.check_directory({"root": str(root), "subdirs": ["escape"]}, d)
        with patch.object(providers, "output", return_value="--model --resume"):
            self.assertFalse(providers.probe("claude")["modes"])
            self.assertFalse(providers.probe("codex")["modes"])
            self.assertFalse(providers.probe("codex")["resume"])


class WorkerRules(unittest.TestCase):
    """tmux も担当も起動せず、worker コマンドの中身を同じプロセスで呼ぶ。"""
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name).resolve()
        self.root = self.home / "test project"
        for folder in (self.root / "nested", self.home / "other"):
            folder.mkdir(parents=True)
        for change in (patch.dict(os.environ, dict(HOME=str(self.home), PATH=str(self.home),
                                                   MEME_WORKFLOW_CLAUDE_HOME=str(self.home)), clear=True),
                       patch.object(providers, "probe", ready),
                       patch.object(workers, "launch", lambda db, row: workers.public(row)),
                       patch.object(wake, "ensure")):
            change.start()
            self.addCleanup(change.stop)
        self.script("tmux", "exit 1")
        self.configure()
        self.db = store.connect()
        self.addCleanup(self.db.close)
        self.parser = argparse.ArgumentParser()
        workers.register(self.parser.add_subparsers(dest="command"))
        self.cid = self.topic("sample")

    def script(self, name, body):
        path = self.home / name
        path.write_text("#!/bin/sh\n" + body + "\n")
        path.chmod(0o700)

    def configure(self, shared=None, own=None):
        """一番上の階層と Project の worker の設定を書く。"""
        (self.home / "projects.json").write_text(json.dumps({"version": 1, "worker": shared or {}, "projects": [
            {"name": name, "root": str(root), "worker": own or {}}
            for name, root in (("sample", self.root), ("other", self.home / "other"))]}))

    def topic(self, project):
        return journal.contexts(self.db, argparse.Namespace(
            action="create", project=project, title="topic", task=None))["id"]

    def call(self, *args, prompt="ok", parent=None):
        path = self.home / uuid.uuid4().hex
        path.write_text(prompt)
        return workers.handle(self.parser.parse_args([
            "worker", *args, "--prompt-file", str(path), *(["--parent-session", parent] if parent else [])]))

    def start(self, key, prompt="ok", provider="claude", mode="read-only", cwd=None, parent=None, context=None, model=None):
        return self.call("start", "--context", context or self.cid, "--cwd", str(cwd or self.root), "--mode", mode,
                         "--provider", provider, "--request-id", key, *(["--model", model] if model else []),
                         prompt=prompt, parent=parent)

    def send(self, row, key, prompt="ok", parent=None):
        return self.call("send", row["worker_id"], "--request-id", key, prompt=prompt, parent=parent)

    @contextlib.contextmanager
    def refused(self, code, message=""):
        with self.assertRaisesRegex(store.Error, message) as caught:
            yield
        self.assertEqual(caught.exception.code, code)

    def end(self, row):
        """担当が会話を残して終わった。"""
        self.db.execute("UPDATE workers SET provider_id='conversation' WHERE id=?", (row["worker_id"],))
        self.db.execute("UPDATE dispatches SET state='succeeded' WHERE id=?", (row["dispatch_id"],))

    def running(self, row, token="token"):
        self.db.execute("UPDATE dispatches SET state='running',pid=?,pane='%1',token_hash=? WHERE id=?",
                        (os.getpid(), hashlib.sha256(token.encode()).hexdigest(), row["dispatch_id"]))
        return workers.attempt(self.db, row["dispatch_id"])

    def execute(self, row):
        """偽の担当を、tmux を通さずに起動する。"""
        response = providers.Response()
        code = runner.execute(self.db, self.running(row), "topic", response, "token", Quick(), Mock())
        return code, response

    def finish(self, row, code=0, response=None, **fields):
        if response is None:
            response = providers.Response()
            vars(response).update(dict(conversation="conversation", text="ok", complete=True), **fields)
        runner.finish(self.db, row["dispatch_id"], response, code, Mock())
        return workers.attempt(self.db, row["dispatch_id"])

    def fake(self, name):
        path = self.home / name
        path.write_text("#!" + sys.executable + "\n" + FAKE)
        path.chmod(0o700)

    def test_work_is_not_given_to_fable_or_astra(self):
        for model in ("fable", "claude-fable-5-2", "Astra"):
            with self.refused("invalid", "fable or astra"):
                self.start("banned-" + model, model=model)
        # Project の設定に書いてあっても起動しない。指定が無ければ Claude の Worker は opus
        self.configure(own={"provider": "claude", "model": "fable"})
        with self.refused("invalid", "fable or astra"):
            self.start("banned-setting")
        self.configure(own={"provider": "claude"})
        self.assertEqual(self.start("default")["model"], "opus")

    def test_editor_needs_a_worktree(self):
        def git(*args):
            subprocess.run(["git", "-C", str(self.root), *args], check=True, capture_output=True,
                           env=dict(HOME=str(self.home), PATH=os.defpath, GIT_CONFIG_NOSYSTEM="1"))
        tree = self.root / ".claude/worktrees/fix"
        git("init", "-q", "-b", "main")
        git("-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-q", "--allow-empty", "-m", "first")
        git("worktree", "add", "-q", "-b", "fix", str(tree))
        (tree / "nested").mkdir()
        for cwd in (self.root, self.root / "nested"):
            with self.refused("invalid", "--cwd: git -C '%s' worktree add -b NAME .claude/worktrees/NAME" % self.root):
                self.start("main", mode="edit", cwd=cwd)
        self.assertEqual(self.db.execute("SELECT count(*) FROM dispatches").fetchone()[0], 0)
        for mode in ("read-only", "inspect"):                    # 読むだけなら本体でも動く
            self.start(mode, mode=mode)
        row = self.start("tree", mode="edit", cwd=tree / "nested")
        self.end(row)
        self.end(self.send(row, "more"))
        # 前の版が本体で動かした担当への send も、同じ検査を通る
        self.db.execute("UPDATE workers SET cwd=? WHERE id=?", (str(self.root), row["worker_id"]))
        with self.refused("invalid", "worktree add"):
            self.send(row, "old")
        shutil.rmtree(self.root / ".git")                        # git 管理外は、いままでどおり
        self.start("plain", mode="edit")

    def test_command_prefix(self):
        def prefix(name="claude"):
            return workers.command_prefix(store.project(self.db, "sample"), name)
        shared = {"command_prefix": {"claude": ["wrapper", "--"]}}
        self.script("wrapper", 'shift\nexport WRAPPED=yes\nexec "$@"')
        self.configure(shared)
        self.assertEqual((prefix(), prefix("codex")), (["wrapper", "--"], []))
        self.fake("claude")
        row = self.start("wrapped")
        self.assertEqual(self.execute(row)[0], 0)
        self.assertEqual(json.loads((self.home / row["dispatch_id"]).read_text())[4], "yes")
        self.configure(shared, {"command_prefix": {}})           # Project の設定が優先する
        self.assertEqual(prefix(), [])
        self.configure({"command_prefix": {"claude": ["missing-wrapper"]}})
        with self.refused("unavailable", "missing-wrapper"):
            self.start("missing")
        self.configure({"command_prefix": {"claude": "wrapper --"}})
        with self.refused("invalid", "command_prefix"):
            self.start("text")

    def test_failures_and_report(self):
        self.fake("claude")
        with patch.object(workers, "identity", return_value="running"):
            for prompt, reason in (("broken", "invalid_output"), ("authentication", "authentication")):
                row = self.start(prompt, prompt)
                code, response = self.execute(row)
                failed = self.finish(row, code, response)
                self.assertEqual((failed["state"], failed["error"]), ("failed", reason))
            self.assertIn("command_prefix", workers.public(failed)["hint"])
            self.assertEqual(providers.failure("quota"), "limit")
            for reason, fields in (("limit", dict(error="limit")), ("missing_result", dict(text="")),
                                   ("missing_provider_id", dict(conversation=None))):
                row = self.start(reason)
                self.running(row)
                failed = self.finish(row, **fields)
                self.assertEqual((failed["state"], failed["error"]), ("failed", reason))
            with self.refused("resume_failed"):                  # 会話 ID が無いので、続けられない
                self.send(row, "follow")

            row = self.start("question")
            self.running(row)
            asked = self.finish(row, text='{"question":"which?"}')
            self.assertEqual((asked["state"], asked["question"]), ("waiting_input", "which?"))
            row = self.send(row, "answer")
            self.running(row)
            failed = self.finish(row, conversation="other")      # 別の会話につながった
            self.assertEqual((failed["state"], failed["error"]), ("failed", "resume_failed"))

            said = self.home / "said"
            said.write_text("explicit")
            for command, field, state in (("report", "result", "succeeded"), ("ask", "question", "waiting_input")):
                def tell(token):
                    with patch.dict(os.environ, MEME_WORKFLOW_DISPATCH=row["dispatch_id"], MEME_WORKFLOW_TOKEN=token):
                        workers.handle(argparse.Namespace(command=command, file=str(said)))
                row = self.start(command)
                self.running(row)
                with self.refused("forbidden"):
                    tell("wrong")
                tell("token")
                done = self.finish(row)
                self.assertEqual((done["state"], done[field]), (state, "explicit"))
                with self.refused("forbidden"):                  # 終わった担当は、もう書けない
                    tell("token")

    def test_unknown_cannot_finish_successfully(self):
        row = self.start("lost")
        did = row["dispatch_id"]
        self.running(row)
        self.script("tmux", 'echo "%%1 %d meme_workflow.runner %s"' % (os.getpid(), did))
        self.assertEqual(workers.identity(workers.attempt(self.db, did)), "running")
        self.script("tmux", 'echo "%%2 %d meme_workflow.runner %s"' % (os.getpid(), did))       # 別のペイン
        self.assertEqual(workers.handle(self.parser.parse_args(["worker", "result", did]))["state"], "unknown")
        self.assertEqual(self.finish(row)["state"], "interrupted")

    def test_limit_per_parent(self):
        full = "Parent session parallel limit reached"
        me, another = str(uuid.uuid4()), str(uuid.uuid4())
        there = dict(cwd=self.home / "other", context=self.topic("other"))
        done = self.start("done", parent=me)
        self.end(done)
        rows = [self.start(str(n), parent=me) for n in range(3)]
        rows += [self.start(str(n), parent=me, **there) for n in range(2)]      # 別の Project の分も数える
        for where in ({}, there):
            with self.refused("busy", full):
                self.start("over", parent=me, **where)
        with self.refused("busy", full):
            self.send(done, "over-send", parent=me)
        # 別の親は、同じ Project でも、同じ担当への続きでも動かせる。その回は頼んだ親で数える
        self.start("another", parent=another)
        self.assertEqual(self.send(done, "another-send", parent=another)["parent_session"], another)
        self.assertIsNone(self.start("no-parent")["parent_session"])
        self.end(rows[0])
        self.start("next", parent=me)
        with self.refused("busy", full):
            self.start("over-again", parent=me)

    def test_limit_holds_when_started_together(self):
        me, together = str(uuid.uuid4()), threading.Barrier(8)

        def start(key):                         # handle は、呼ばれるたびに DB へつなぐ
            together.wait(10)
            try:
                self.start(key, parent=me)
            except store.Error as error:
                return error.code, error.retryable
            return "started"
        with concurrent.futures.ThreadPoolExecutor(max_workers=8) as pool:
            results = list(pool.map(start, "12345678"))
        self.assertEqual((results.count("started"), results.count(("busy", True))), (5, 3), results)

    def test_limit_setting(self):
        for shared, own, limit in ((None, 1, 5),                # Project に書いた値は使わない
                                   (6, "3", 6),                 # 使わない値は検査もしない
                                   (2, 9, 2),
                                   ([], None, 5), (2.5, None, 5), (True, None, 5)):     # 文字列でも整数でもない値は捨てる
            with self.subTest(shared=shared, own=own):
                me = str(uuid.uuid4())
                self.configure({} if shared is None else {"max_parallel": None if shared == [] else shared},
                               {} if own is None else {"max_parallel": own})
                for n in range(limit):
                    self.start("%s-%d" % (me, n), parent=me)
                with self.refused("busy"):
                    self.start(me, parent=me)
        for wrong in (0, "3"):
            self.configure({"max_parallel": wrong})
            with self.refused("invalid", "Invalid provider or max_parallel"):
                self.start("wrong")

    def test_races(self):
        together = threading.Barrier(2)

        def start(_):
            together.wait(10)
            return self.start("same", mode="edit")["dispatch_id"]
        with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
            a, b = pool.map(start, range(2))
        self.assertEqual(a, b)
        self.assertEqual(self.db.execute("SELECT count(*) FROM dispatches").fetchone()[0], 1)
        row = workers.public(workers.attempt(self.db, a))
        with self.refused("conflict", "different input"):
            self.start("same", "other", mode="edit")
        with self.refused("conflict", "already has an editor"):
            self.start("edit", mode="edit", cwd=self.root / "nested")
        with self.refused("busy", "Worker is running"):
            self.send(row, "more")
        waited = workers.handle(self.parser.parse_args(["worker", "wait", a, "--timeout", "0"]))
        self.assertTrue(waited["timed_out"])
        self.running(row)                       # この PID は、担当の runner ではない
        with self.refused("unknown"):
            workers.stop(self.db, a)
        self.assertEqual(workers.attempt(self.db, a)["state"], "running")


@unittest.skipUnless(shutil.which("tmux"), "requires tmux")
class WorkerCLI(unittest.TestCase):
    """CLI から、隔離した tmux の中の偽の担当までを通す。"""
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name).resolve()
        self.root = self.home / "test project"
        self.root.mkdir()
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
        self.assertEqual(p.returncode, 0, (p.stdout, p.stderr))
        return obj["data"]

    def tmux(self, *args):
        return subprocess.run([str(self.home / "tmux"), *args], capture_output=True, text=True, env=self.env).stdout

    def start(self, key, prompt, provider="claude", parent=None):
        return self.cli("worker", "start", "--context", self.cid, "--cwd", str(self.root),
                        "--provider", provider, "--prompt-file", "-", "--request-id", key,
                        prompt=prompt, extra={"CLAUDE_CODE_SESSION_ID": parent} if parent else None)

    def wait(self, row, state="succeeded"):
        did = row["dispatch_id"]
        status = self.cli("worker", "wait", did, "--timeout", "8")
        self.assertEqual(status["state"], state, status)
        return self.cli("worker", "result", did)

    def test_round_trip(self):
        parent = str(uuid.uuid4())
        waker = "meme_workflow.wake " + parent                  # 知らせる処理は tmux の外で動くので、残さない
        self.addCleanup(subprocess.run, ["pkill", "-f", waker], capture_output=True)
        prompt = "日本語\n'\" # $(touch unexpected)\n"
        for p, more, expected in (("claude", "report", "explicit"), ("codex", "artifact", "done")):
            row = self.start(p + "-01", prompt, p, parent)
            self.assertEqual(row["parent_session"], parent)
            result = self.wait(row)
            self.assertEqual(result["result"], "ok")
            self.assertNotIn(prompt, str(result))
            self.assertEqual(self.tmux("show-options", "-p", "-v", "-t", result["pane"], "@mw_dispatch").strip(),
                             row["dispatch_id"])
            argv, body, cwd, token, _ = json.loads((self.home / row["dispatch_id"]).read_text())
            self.assertTrue(body.endswith("\n\n# 依頼\n\n" + prompt), body)
            self.assertIn("dispatch_id: %s / 話題: CLI behavior" % row["dispatch_id"], body)
            self.assertEqual(cwd, str(self.root))
            self.assertNotIn(prompt, argv)
            self.assertFalse((self.root / "unexpected").exists())
            self.assertIn("read-only" if p == "codex" else "--restricted", argv)
            self.assertEqual("opus" in argv, p == "claude")
            follow = self.cli("worker", "send", row["worker_id"], "--title", " 続きを\n調べる ", "--prompt-file", "-",
                              "--request-id", p + "-02", prompt=more, extra={"CLAUDE_CODE_SESSION_ID": parent})
            result = self.wait(follow)
            self.assertEqual(result["result"], expected)
            self.assertEqual(result["artifacts"], [{"ref": "file", "version": "v1"}] if more == "artifact" else [])
            self.assertIn("conversation", json.loads((self.home / follow["dispatch_id"]).read_text())[0])
            for _ in range(50):
                pane = self.tmux("capture-pane", "-p", "-J", "-S", "-", "-t", result["pane"])
                if "── 完了  所要" in pane and expected in pane:
                    break
                time.sleep(.05)
            for word in ("続きを 調べる", "── 完了  所要", expected):
                self.assertIn(word, pane)
            self.cli("report", "--file", "-", prompt="late", error="forbidden",
                     extra={"MEME_WORKFLOW_TOKEN": token, "MEME_WORKFLOW_DISPATCH": row["dispatch_id"]})
            for read in (row, follow):
                self.cli("worker", "result", read["dispatch_id"], extra={"CLAUDE_CODE_SESSION_ID": parent})
        for _ in range(100):                                    # 親が全部読んだので、知らせる処理も終わる
            if subprocess.run(["pgrep", "-f", waker], capture_output=True).returncode:
                return
            time.sleep(.05)
        self.fail("The waker is still running")

    def started(self, key):
        row = self.start(key, "slow")
        for _ in range(100):
            if (self.home / row["dispatch_id"]).exists():
                return row
            time.sleep(.05)
        self.fail("Fake provider did not start")

    def test_tmux_loss(self):
        row = self.started("stopped")
        self.cli("worker", "stop", row["dispatch_id"])
        self.wait(row, "cancelled")
        row = self.started("lost")
        subprocess.run([str(self.home / "tmux"), "kill-server"], check=True, env=self.env)
        self.assertIn(self.wait(row, "interrupted")["error"], ("runner_lost", "interrupted"))
