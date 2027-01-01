"""Worker rules and CLI protocol with local substitutes. No real provider is called."""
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
import sys
import tempfile
import threading
import unittest
from unittest.mock import MagicMock, Mock, patch
import uuid

from meme_workflow import journal, providers, runner, store, wake, workers


def ready(name):
    """必要な引数がそろった CLI。本物の probe は、製品ごとに2回プロセスを起動する。"""
    return dict(path="/" + name, version="test", modes=list(providers.ADAPTERS[name].REQUIRED))


class Safety(unittest.TestCase):
    def test_preamble_forbids_servers_in_worktrees(self):
        for mode in ("read-only", "inspect", "edit"):
            row = dict(id="d", mode=mode, task=None, provider="claude")
            self.assertEqual("worktree でサーバーを起動しない" in runner.preamble(row, "題"), mode != "read-only", mode)


class WorkerRules(unittest.TestCase):
    """tmux を起動せず、worker コマンドの中身を同じプロセスで呼ぶ。"""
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
        """担当が終わった。"""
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

    def result(self, row, *flags):
        return workers.handle(self.parser.parse_args(["worker", "result", row["dispatch_id"], *flags]))

    def fake_output(self, name, conversation, **answer):
        value = json.dumps(answer)
        if name == "claude":
            events = [dict(type="result", result=value, session_id=conversation)]
        else:
            events = [dict(type="thread.started", thread_id=conversation),
                      dict(type="item.completed", item=dict(type="agent_message", text=value)),
                      dict(type="turn.completed")]
        return "\n".join(map(json.dumps, events)).encode()

    def fake_cli(self, name):
        path = self.home / name
        path.write_text("#!" + sys.executable + "\n" + '''
import json, os, sys
from pathlib import Path

record = Path(__file__).with_suffix(".capture")
record.write_text(json.dumps(dict(argv=sys.argv, cwd=os.getcwd(), prompt=sys.stdin.read(),
                                  dispatch=os.environ["MEME_WORKFLOW_DISPATCH"],
                                  token=os.environ["MEME_WORKFLOW_TOKEN"])))
output = record.with_suffix(".output").read_bytes()
if output:
    sys.stdout.buffer.write(output)
else:
    sys.stderr.write("quota\\n")
    sys.exit(1)
''')
        path.chmod(0o700)
        return path.with_suffix(".capture")

    def test_each_send_starts_a_fresh_conversation(self):
        goal = "目的: 日本語\n'\" # $(touch unexpected)\n"
        original = goal + "巨大な依頼本文" * 2100 + "\n守る条件: ファイルを変更しない"
        report = "現状: 調査完了\n" + "巨大な調査出力" * 3700 + "\n成果: file\n残件: 再確認"
        question = "どの版で再確認する？"
        review = "file を再確認して、版が不明なら聞いてください。"
        reply = "v2 を使ってください。"
        retry = "同じ条件で再試行してください。"
        parent = "abcdef12"
        for name, flag in (("claude", "--restricted"), ("codex", "read-only")):
            capture = self.fake_cli(name)
            start = row = self.start(name, original, name, parent=parent)
            done = []
            for step, (prompt, answer) in enumerate((
                    (original, dict(result=report, artifacts=[dict(ref="file", version="v1")])),
                    (review, dict(question=question)), (reply, None), (retry, dict(result="done")))):
                if step:
                    args = ("send", row["worker_id"], "--title", " 続きを\n調べる ", "--request-id", name + str(step))
                    row = self.call(*args, prompt=prompt, parent=parent)
                    self.assertEqual(self.call(*args, prompt=prompt, parent=parent)["dispatch_id"], row["dispatch_id"])
                    self.assertEqual(row["title"], "続きを 調べる")
                self.assertIsNone(row["provider_id"])
                for key in ("worker_id", "context_id", "provider", "mode", "cwd", "model", "parent_session"):
                    self.assertEqual(row[key], start[key], key)
                conversation = "%s-session-%d" % (name, step) if answer else None
                output = self.fake_output(name, conversation, **answer) if answer else b""
                capture.with_suffix(".output").write_bytes(output)
                response = providers.Response()
                code = runner.execute(self.db, self.running(row), "topic", response, "token", threading.Event(), Mock())
                self.assertEqual(code, 0 if answer else 1)
                called = json.loads(capture.read_text())
                argv, sent = called["argv"], called["prompt"]
                self.assertEqual(Path(argv[0]).name, name)
                self.assertIn(flag, argv)
                self.assertEqual(argv[argv.index("--model") + 1], workers.DEFAULT_MODELS[name])
                self.assertNotIn("--resume", argv)
                self.assertNotIn("resume", argv)
                self.assertFalse(any(arg.startswith(name + "-session-") for arg in argv))
                self.assertNotIn(prompt, argv)                  # 依頼は標準入力だけで渡す
                self.assertTrue(sent.endswith("\n\n# 依頼\n\n" + prompt))
                self.assertIn("dispatch_id: %s / 話題: topic" % row["dispatch_id"], sent)
                self.assertEqual((called["cwd"], called["dispatch"], called["token"]),
                                 (str(self.root), row["dispatch_id"], "token"))
                if step:
                    handoff = sent.split("# 引き継ぎ\n", 1)[1].split("\n\n# 依頼\n\n", 1)[0]
                    self.assertLess(len(handoff), 5000)
                    self.assertEqual(sent.count("# 引き継ぎ\n"), 1)
                    for value in (goal.strip(), "守る条件: ファイルを変更しない", "現状: 調査完了", "成果: file",
                                  "残件: 再確認", done[-1]["dispatch_id"], "試行 ID と必要な項目を添えて親に確認する"):
                        self.assertIn(value, handoff)
                    for value in (original, report, "--include-prompt"):
                        self.assertNotIn(value, handoff)
                    if step == 2:
                        self.assertIn(question, handoff)
                        self.assertIn(review, handoff)
                    if step == 3:
                        self.assertIn("failed / limit / exit 1", handoff)
                        self.assertIn(reply, handoff)
                else:
                    self.assertNotIn("# 引き継ぎ", sent)
                with patch.object(workers, "identity", return_value="running"):
                    self.finish(row, code, response)
                result = self.result(row)
                self.assertEqual(result["provider_id"], conversation)
                self.assertEqual(result["state"], ("succeeded", "waiting_input", "failed", "succeeded")[step])
                self.assertNotIn("prompt", result)
                self.assertEqual(self.result(row, "--include-prompt")["prompt"], prompt)
                done.append(result)
            old = self.result(start)
            self.assertEqual((old["provider_id"], old["result"], old["artifacts"]),
                             (name + "-session-0", report, [{"ref": "file", "version": "v1"}]))
            self.assertEqual(len({r["dispatch_id"] for r in done}), 4)
            self.assertTrue({name + "-session-" + str(n) for n in (0, 1, 3)} <= workers.conversation_ids(self.db))

    def test_another_parent_can_read_the_result_without_acknowledging_it(self):
        parent = "abcdef12"
        row = self.start("owned", prompt="元の依頼", parent=parent)
        self.running(row)
        with patch.object(workers, "identity", return_value="running"):
            self.finish(row, text='{"result":"報告"}')
        other = self.result(row, "--parent-session", "12345678", "--include-prompt")
        self.assertEqual((other["result"], other["prompt"]), ("報告", "元の依頼"))
        dispatch = row["dispatch_id"]
        self.assertIsNone(workers.attempt(self.db, dispatch)["notified"])
        self.result(row, "--parent-session", parent)
        self.assertEqual(workers.attempt(self.db, dispatch)["notified"], "read")

    def test_existing_worker_handoff_preserves_legacy_history(self):
        for name, legacy_id in (("claude", "old-claude"), ("codex", None)):
            old = self.start(name, "元の目的", name)
            self.db.execute("UPDATE workers SET provider_id=? WHERE id=?", (legacy_id, old["worker_id"]))
            self.db.execute("UPDATE dispatches SET conversation_id=NULL,state='failed',error='runner_lost' WHERE id=?",
                            (old["dispatch_id"],))
            row = self.send(old, name + "-next", "途中の差分を確認して続けて")
            conversation = "new-" + name
            call, sent, response = self.execute(row, self.fake_output(name, conversation, result="done"))
            self.assertNotIn(legacy_id, call[0][0])
            self.assertIn("元の目的", sent)
            self.assertIn("failed / runner_lost", sent)
            with patch.object(workers, "identity", return_value="running"):
                self.assertEqual(self.finish(row, response=response)["provider_id"], conversation)
            self.assertEqual(self.result(old)["provider_id"], legacy_id)
            self.assertEqual(self.send(old, name + "-next", "途中の差分を確認して続けて")["provider_id"], conversation)
        self.assertTrue({"old-claude", "new-claude", "new-codex"} <= workers.conversation_ids(self.db))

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
            follow = self.send(row, "follow")                    # 会話 ID が無くても、同じ担当で続けられる
            self.end(follow)

            row = self.start("question")
            self.running(row)
            asked = self.finish(row, text='{"question":"which?"}')
            self.assertEqual((asked["state"], asked["question"]), ("waiting_input", "which?"))
            row = self.send(row, "answer")
            self.running(row)
            failed = self.finish(row, conversation="conversation")    # 前の会話を返す CLI は失敗にする
            self.assertEqual((failed["state"], failed["error"]), ("failed", "session_reused"))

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
