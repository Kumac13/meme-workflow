"""Worker rules, called in this process. No worker CLI, real or fake, is ever started."""
import argparse
import concurrent.futures
import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading
import unittest
from unittest.mock import MagicMock, Mock, patch
import uuid

from meme_workflow import journal, providers, runner, store, wake, workers


def ready(name):
    """必要な引数がそろった CLI。本物の probe は、製品ごとに2回プロセスを起動する。"""
    return dict(path="/" + name, version="test", modes=list(providers.ADAPTERS[name].REQUIRED), resume=True)


class Safety(unittest.TestCase):
    def test_preamble_forbids_servers_in_worktrees(self):
        for mode in ("read-only", "inspect", "edit"):
            row = dict(id="d", mode=mode, task=None, provider="claude")
            self.assertEqual("worktree でサーバーを起動しない" in runner.preamble(row, "題"), mode != "read-only", mode)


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
                       patch.object(providers, "output", return_value=""),
                       patch.object(workers, "launch", lambda db, row: workers.public(row)),
                       patch.object(wake, "ensure")):
            change.start()
            self.addCleanup(change.stop)
        self.installed("tmux")
        self.configure()
        self.db = store.connect()
        self.addCleanup(self.db.close)
        self.parser = argparse.ArgumentParser()
        workers.register(self.parser.add_subparsers(dest="command"))
        self.cid = self.topic("sample")

    def installed(self, name):
        """PATH にあることだけを見せる、空のファイル。実行はしない。"""
        (self.home / name).touch(mode=0o700)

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

    def execute(self, row, output, code=0, errors=b""):
        """起動する関数を差し替えて、渡すものと、返ってきた出力の扱いだけを見る。"""
        process = Mock(pid=1, returncode=code, stdin=MagicMock(), stdout=io.BytesIO(output), stderr=io.BytesIO(errors))
        process.poll.return_value = code
        response = providers.Response()
        with patch.object(runner.subprocess, "Popen", return_value=process) as popen:
            self.assertEqual(runner.execute(self.db, self.running(row), "topic", response, "token",
                                            threading.Event(), Mock()), code)
        popen.assert_called_once()
        return popen.call_args, process.stdin.write.call_args[0][0].decode(), response

    def finish(self, row, code=0, response=None, **fields):
        if response is None:
            response = providers.Response()
            vars(response).update(dict(conversation="conversation", text="ok", complete=True), **fields)
        runner.finish(self.db, row["dispatch_id"], response, code, Mock())
        return workers.attempt(self.db, row["dispatch_id"])

    def test_command_and_result(self):
        prompt, answer = "日本語\n'\" # $(touch unexpected)\n", '{"result":"done","artifacts":[{"ref":"file","version":"v1"}]}'
        for name, flag, events in (
                ("claude", "--restricted", [dict(type="result", result=answer, session_id="conversation")]),
                ("codex", "read-only", [dict(type="thread.started", thread_id="conversation"),
                                        dict(type="item.completed", item=dict(type="agent_message", text=answer)),
                                        dict(type="turn.completed")])):
            output = "\n".join(map(json.dumps, events)).encode()
            row = self.start(name, prompt, name)
            follow = None
            for resumed in (False, True):
                if resumed:
                    row = follow = self.call("send", row["worker_id"], "--title", " 続きを\n調べる ",
                                             "--request-id", name + "-2", prompt=prompt)
                call, sent, response = self.execute(row, output)
                argv = call[0][0]
                self.assertEqual(argv[0], name)
                self.assertIn(flag, argv)
                self.assertEqual("opus" in argv, name == "claude")
                self.assertEqual("conversation" in argv, resumed)
                self.assertNotIn(prompt, argv)                  # 依頼は標準入力だけで渡す
                self.assertTrue(sent.endswith("\n\n# 依頼\n\n" + prompt), sent)
                self.assertIn("dispatch_id: %s / 話題: topic" % row["dispatch_id"], sent)
                self.assertEqual(call[1]["cwd"], str(self.root))
                self.assertEqual((call[1]["env"]["MEME_WORKFLOW_DISPATCH"], call[1]["env"]["MEME_WORKFLOW_TOKEN"]),
                                 (row["dispatch_id"], "token"))
                with patch.object(workers, "identity", return_value="running"):
                    self.finish(row, 0, response)
                result = workers.handle(self.parser.parse_args(["worker", "result", row["dispatch_id"]]))
                self.assertEqual((result["state"], result["result"]), ("succeeded", "done"))
                self.assertEqual(result["artifacts"], [{"ref": "file", "version": "v1"}])
            self.assertEqual(follow["title"], "続きを 調べる")

    def test_screen_checks_need_the_users_words(self):
        parent, said = str(uuid.uuid4()), "実機でも見て"
        folder = self.home / "projects" / "p"
        folder.mkdir(parents=True)
        (folder / (parent + ".jsonl")).write_text(json.dumps(dict(type="user", origin=dict(kind="human"), message=dict(content=said + "ください"))))
        for quote, session in (("画面を見てほしい", parent), (said, None), ("見て", parent)):
            with self.refused("invalid", "user-said"):
                self.call("start", "--context", self.cid, "--cwd", str(self.root), "--provider", "claude", "--mode", "inspect",
                          "--request-id", "bad", "--user-said", quote, parent=session)
        row = self.call("start", "--context", self.cid, "--cwd", str(self.root), "--provider", "claude", "--mode", "inspect",
                        "--request-id", "good", "--user-said", said, parent=parent)
        self.assertEqual(workers.attempt(self.db, row["dispatch_id"])["user_said"], said)
        self.end(row)
        again = self.send(row, "next", parent=parent)
        self.assertIsNone(workers.attempt(self.db, again["dispatch_id"])["user_said"])         # 次の依頼には使い回さない

    def test_limits_reach_the_worker(self):
        self.configure(own=dict(command_minutes=9))
        output = json.dumps(dict(type="result", result="ok", session_id="conversation")).encode()
        for mode in ("read-only", "inspect"):
            with patch.object(runner.limits, "Limits") as watched:
                (args,), given = self.execute(self.start(mode, mode=mode), output)[0]
            path = given["env"]["MEME_WORKFLOW_LIMITS"]
            self.assertEqual(watched.call_args[0], (path, "claude", mode, None, 9, 1, str(self.root)))
            self.assertEqual(sum(a.startswith("--settings") for a in args), mode == "inspect")      # 2つ付くと、後のものだけが効く
            self.assertFalse(Path(path).exists())
        self.configure(own=dict(command_minutes=0))
        with self.refused("invalid", "command_minutes"):
            self.start("wrong")

    def test_codex_names_its_model(self):
        """指定が無い Codex の担当を、利用者の Codex の既定(astra)で動かさない。"""
        def model(row):
            argv = self.execute(row, b"")[0][0][0]
            self.assertEqual(argv.count("--model"), 1, argv)
            self.end(row)
            return argv[argv.index("--model") + 1]
        default = workers.DEFAULT_MODELS["codex"]
        self.assertFalse([word for word in workers.PARENT_ONLY_MODELS if word in default])
        row = self.start("default", provider="codex")
        self.assertEqual((row["model"], model(row)), (default, default))
        # モデルを決めずに始めた前の版の担当の続き。Project の設定があれば、そちらを使う
        for key, own, expected in (("old", {}, default), ("old-set", dict(provider="codex", model="gpt-set"), "gpt-set")):
            self.configure(own=own)
            self.db.execute("UPDATE workers SET model=NULL WHERE id=?", (row["worker_id"],))
            follow = self.send(row, key)
            self.assertEqual(model(follow), expected)
            self.assertEqual(self.send(row, key)["dispatch_id"], follow["dispatch_id"])     # 出し直しは同じ試行
        own = self.start("own", provider="codex", model="gpt-own")
        self.assertEqual(model(own), "gpt-own")
        self.assertEqual(model(self.send(own, "own-next")), "gpt-own")      # 担当のモデルを保つ
        self.configure(own=dict(provider="codex", model="gpt-6.3-astra"))
        with self.refused("invalid", "astra"):
            self.start("banned", provider="codex")

    def test_stopped_or_lost_runner(self):
        row = self.start("stopped")
        self.running(row)
        with patch.object(workers, "identity", return_value="running"):
            self.assertEqual(workers.stop(self.db, row["dispatch_id"])["state"], "stopping")
        self.assertEqual(self.finish(row)["state"], "cancelled")
        row = self.start("lost")
        self.running(row)
        with patch.object(workers.os, "kill", side_effect=ProcessLookupError):      # runner のプロセスがもう無い
            lost = workers.handle(self.parser.parse_args(["worker", "wait", row["dispatch_id"], "--timeout", "1"]))
        self.assertEqual((lost["state"], lost["error"]), ("interrupted", "runner_lost"))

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
        self.installed("wrapper")
        self.configure(shared)
        self.assertEqual((prefix(), prefix("codex")), (["wrapper", "--"], []))
        call = self.execute(self.start("wrapped"), b"")[0]
        self.assertEqual(call[0][0][:4], ["wrapper", "--", "claude", "--print"])
        self.configure(shared, {"command_prefix": {}})           # Project の設定が優先する
        self.assertEqual(prefix(), [])
        self.configure({"command_prefix": {"claude": ["missing-wrapper"]}})
        with self.refused("unavailable", "missing-wrapper"):
            self.start("missing")
        self.configure({"command_prefix": {"claude": "wrapper --"}})
        with self.refused("invalid", "command_prefix"):
            self.start("text")

    def test_failures_and_report(self):
        with patch.object(workers, "identity", return_value="running"):
            for reason, output, code, errors in (("invalid_output", b"{\n", 0, b""),
                                                 ("authentication", b"", 1, b"authentication\n")):
                row = self.start(reason)
                response = self.execute(row, output, code, errors)[2]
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
        shown = "%d meme_workflow.runner %s" % (os.getpid(), did)
        providers.output.return_value = "%1 " + shown
        self.assertEqual(workers.identity(workers.attempt(self.db, did)), "running")
        providers.output.return_value = "%2 " + shown            # 別のペイン
        self.assertEqual(workers.handle(self.parser.parse_args(["worker", "result", did]))["state"], "unknown")
        self.assertEqual(self.finish(row)["state"], "interrupted")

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
        other = self.start("other", cwd=self.root / "nested")["dispatch_id"]
        self.db.execute("UPDATE dispatches SET state='succeeded' WHERE id=?", (other,))
        waited = workers.handle(self.parser.parse_args(["worker", "wait", a, other, "--timeout", "5"]))        # どれかが終わると返る
        self.assertEqual((waited["dispatch_id"], waited["timed_out"], waited["waiting"]), (other, False, [a]))
        self.running(row)                       # この PID は、担当の runner ではない
        with self.refused("unknown"):
            workers.stop(self.db, a)
        self.assertEqual(workers.attempt(self.db, a)["state"], "running")
