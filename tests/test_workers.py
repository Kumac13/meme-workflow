"""Worker rules and CLI protocol with local substitutes. No real provider is called."""
import argparse
import concurrent.futures
import contextlib
from datetime import date
import hashlib
import io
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
from unittest.mock import MagicMock, Mock, patch
import uuid

from meme_workflow import data, journal, note, providers, runner, store, wake, worker_context, workers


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
            vars(response).update(dict(conversation=row["dispatch_id"], text="ok", complete=True), **fields)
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

    def rotation_fixture(self, row, scenario):
        dispatch = row["dispatch_id"]
        folder = self.home / dispatch
        folder.mkdir()
        path = self.home / row["provider"]
        fixture = Path(__file__).with_name("worker_context_cli.py").read_text()
        path.write_text("#!" + sys.executable + "\n" + fixture)
        path.chmod(0o700)
        ids = [str(uuid.uuid4()) for _ in range(7)]
        if scenario == "reused":
            ids[1] = ids[0]
        rollouts = [folder / ("rollout-%d.jsonl" % step) for step in range(len(ids))]
        if row["provider"] == "codex":
            codex = folder / "codex-home"
            codex.mkdir()
            if scenario == "long":
                sessions = codex / "sessions" / date.today().strftime("%Y/%m/%d")
                sessions.mkdir(parents=True)
                rollouts = [sessions / ("rollout-mock-" + sid + ".jsonl") for sid in ids]
            else:
                with contextlib.closing(sqlite3.connect(codex / "state_5.sqlite")) as db:
                    db.execute("CREATE TABLE threads(id TEXT, rollout_path TEXT)")
                    db.executemany("INSERT INTO threads VALUES(?,?)", [(sid, str(path)) for sid, path in zip(ids, rollouts)])
                    db.commit()
            env = patch.dict(os.environ, CODEX_HOME=str(codex))
        else:
            env = contextlib.nullcontext()
        path.with_suffix(".fixture").write_text(json.dumps(dict(ids=ids, folder=str(folder), rollouts=list(map(str, rollouts)),
            note=str(note.worker_path(dispatch)), scenario=scenario)))
        return folder, ids, env

    def run_rotation(self, row, scenario, during=None):
        folder, ids, env = self.rotation_fixture(row, scenario)
        with env, patch.object(workers, "identity", return_value="running"), concurrent.futures.ThreadPoolExecutor() as pool:
            pending = pool.submit(during, folder) if during else None
            response = providers.Response()
            code = runner.execute(self.db, self.running(row), "topic", response, "token", threading.Event(), Mock())
            if pending:
                pending.result()
            self.finish(row, code, response)
        prompts = [json.loads(path.read_text()) for path in sorted(folder.glob("prompt-*.json"))]
        return self.result(row), folder, ids, prompts

    def test_context_rotates_within_one_dispatch(self):
        before = "目的 version B\n" + "余分な依頼本文です。" * 3300 + "\n最後まで維持する指示"
        parent = data.ensure_note("abcdef12", str(self.root))
        parent.write_text("# 親の Note\n変更しない")
        other = self.start("unrelated")
        note.save_worker(other["dispatch_id"], str(self.root), "# 別の担当")
        other_path = note.worker_path(other["dispatch_id"])
        other_before = other_path.read_bytes()
        for provider, reason, observed in (("claude", "claude_usage", 65185), ("codex", "codex_rollout", 65812)):
            with self.subTest(provider=provider):
                row = self.start(provider, before, provider, mode="edit", parent="abcdef12")
                result, folder, ids, prompts = self.run_rotation(row, "normal")
                self.assertEqual((result["state"], result["rotation_count"], result["provider_id"]), ("succeeded", 1, ids[1]))
                self.assertEqual(result["rotations"], [dict(number=1, previous_id=ids[0], provider_id=ids[1],
                                                           reason=reason, observed=observed, threshold=64000)])
                self.assertEqual(result["artifacts"], [dict(ref="file.txt", version="v1")])
                self.assertEqual((folder / "operations").read_text(), "77\n")
                self.assertEqual((folder / "builds").read_text(), "v1\n")
                self.assertEqual((folder / "remaining").read_text(), "最後の照合 v1\n")
                self.assertEqual(len(prompts), 2)
                first, second = prompts
                self.assertEqual(first["argv"], second["argv"])
                self.assertNotEqual(first["token"], second["token"])
                for entry in prompts:
                    self.assertEqual((entry["cwd"], entry["dispatch"]), (str(self.root), row["dispatch_id"]))
                    self.assertIn(row["model"], entry["argv"])
                    self.assertNotIn("--resume", entry["argv"])
                    self.assertNotIn("resume", entry["argv"])
                self.assertTrue(first["prompt"].endswith(before))
                for value in ("訂正後の条件 version B", "外部操作を完了", "operation=77", "対象テスト 3 OK",
                              "最後の照合", "結果だけ照合する", "最後まで維持する指示"):
                    self.assertIn(value, second["prompt"])
                self.assertNotIn("x" * 100, second["prompt"])
                self.assertIn("最後の照合も完了", Path(result["note_path"]).read_text())
                self.assertEqual(self.result(row, "--include-prompt")["prompt"], before)
                events = self.db.execute("SELECT kind FROM events WHERE dispatch_id=?", (row["dispatch_id"],))
                self.assertEqual([event[0] for event in events].count("succeeded"), 1)
                self.assertTrue(set(ids[:2]) <= workers.conversation_ids(self.db))
                follow = self.send(row, provider + "-follow", "version C に訂正して確認する", parent="abcdef12")
                self.assertIsNone(follow["provider_id"])
                history = runner.handoff(self.db, workers.attempt(self.db, follow["dispatch_id"]))
                self.assertIn("最後の照合も完了", history)
                self.end(follow)
        self.assertEqual(parent.read_text(), "# 親の Note\n変更しない")
        self.assertEqual(other_path.read_bytes(), other_before)

    def correction_entry(self, text, *, old=None, kind="decision", speaker="parent", source="abcdef12", db=None):
        return journal.contexts(db or self.db, argparse.Namespace(
            action="append", id=self.cid, text=text, kind=kind, speaker=speaker, source=source,
            version=None, supersedes=old))["id"]

    def test_correction_during_write_keeps_work_and_other_conditions(self):
        for provider in ("claude", "codex"):
            with self.subTest(provider=provider):
                self.cid = self.topic("sample")
                old = self.correction_entry("端末Aに配布する")
                row = self.start(provider, "端末Aに配布する\n署名条件を維持する", provider, mode="edit", parent="abcdef12")

                def correct(folder):
                    until = time.monotonic() + 5
                    while not (folder / "writing").exists():
                        if time.monotonic() > until:
                            raise RuntimeError("The child did not start writing")
                        time.sleep(0.02)
                    self.assertEqual((folder / "operations").read_text(), "7")
                    self.assertFalse((folder / "prompt-1.json").exists())
                    with contextlib.closing(store.connect()) as db:
                        self.correction_entry("端末Bに配布する", old=old, db=db)
                    (folder / "corrected").touch()

                result, folder, _, prompts = self.run_rotation(row, "correction", during=correct)
                self.assertEqual((result["state"], result["rotation_count"]), ("succeeded", 1))
                self.assertIn("端末Aに配布する", prompts[0]["prompt"])
                self.assertIn("今回の依頼後", prompts[1]["prompt"])
                self.assertEqual((folder / "builds").read_text(), "v1\n")
                self.assertEqual((folder / "operations").read_text(), "77\n")
                self.assertEqual((folder / "deployments").read_text(), "B v1 署名あり\n")
                self.assertIn("B に配布して照合完了", Path(result["note_path"]).read_text())

    def test_send_inherits_facts_when_a_parent_corrects_one_condition(self):
        old = self.correction_entry("端末Aに配布する")
        row = self.start("first", "端末Aに配布する\n署名条件を維持する", parent="abcdef12")
        self.db.execute("UPDATE dispatches SET state='succeeded',result=? WHERE id=?",
                        ("ビルド済み v1、操作77を完了", row["dispatch_id"]))
        fields = dict(purpose="試用版を配布", instructions="端末Aに配布する\n署名条件を維持する",
                      done="ビルド済み v1", changes="operation=77", verification="対象テスト 3 OK",
                      remaining="端末Aに配布する\n配布結果を照合する", next="端末Aに配布する")
        note.save_worker(row["dispatch_id"], str(self.root), worker_context.markdown(fields))
        before = note.worker_path(row["dispatch_id"]).read_bytes()
        intermediate = self.correction_entry("端末Cに配布する", old=old, speaker="human", source=None)
        current = self.correction_entry("端末Bに配布する", old=intermediate)
        self.correction_entry("他の親の指示", old=current, source="1234abcd")
        verification = self.correction_entry("Task の内部状態", kind="verification")
        self.correction_entry("Task の記録の更新", old=verification)
        follow = self.send(row, "next", "残りを進める", parent="abcdef12")
        _, prompt, _ = self.execute(follow, self.fake_output("claude", str(uuid.uuid4()), result="done"))
        for value in ("ビルド済み v1、操作77を完了", "operation=77", "対象テスト 3 OK", "署名条件を維持する",
                      "配布結果を照合する", "端末Bに配布する", "（今回の依頼以前）"):
            self.assertIn(value, prompt)
        for value in ("端末Aに配布する", "端末Cに配布する", "他の親の指示", "Task の記録の更新"):
            self.assertNotIn(value, prompt)
        self.assertEqual(note.worker_path(row["dispatch_id"]).read_bytes(), before)

    def test_context_can_rotate_six_times_with_progress(self):
        for provider in ("claude", "codex"):
            with self.subTest(provider=provider):
                row = self.start(provider, provider=provider)
                result, folder, ids, prompts = self.run_rotation(row, "long")
                self.assertEqual((result["state"], result["rotation_count"], len(prompts)), ("succeeded", 6, 7))
                self.assertEqual([rotation["provider_id"] for rotation in result["rotations"]], ids[1:])
                self.assertEqual((folder / "stages").read_text(), "1\n2\n3\n4\n5\n6\n")
                self.assertEqual((folder / "operations").read_text(), "77\n")

    def test_checkpoint_gives_priority_to_terminal_states_and_limits_restarts(self):
        cases = (
            ("short", "succeeded", None, 1),
            ("complete", "succeeded", None, 1), ("question", "waiting_input", None, 1),
            ("failure", "failed", "nonzero_exit", 1), ("busy", "failed", "checkpoint_busy", 1),
            ("background", "failed", "checkpoint_busy", 1), ("no-yield", "failed", "missing_result", 1),
            ("invalid", "failed", "invalid_checkpoint", 1),
            ("repeat", "failed", "checkpoint_no_progress", 2), ("stall", "failed", "checkpoint_no_progress", 3),
            ("reused", "failed", "session_reused", 2),
        )
        for provider in ("claude", "codex"):
            for scenario, state, error, launches in cases:
                with self.subTest(provider=provider, scenario=scenario):
                    row = self.start(provider + "-" + scenario, provider=provider)
                    result, folder, _, prompts = self.run_rotation(row, scenario)
                    self.assertEqual((result["state"], result["error"], len(prompts)), (state, error, launches))
                    self.assertEqual(result["rotation_count"], 0 if scenario == "reused" else launches - 1)
                    if scenario != "short":
                        self.assertEqual((folder / "operations").read_text(), "77\n")
                    if scenario == "question":
                        self.assertEqual(result["question"], "どの版を使いますか")

    def test_rollout_does_not_confuse_cumulative_and_current_usage(self):
        row = self.start("rollout", provider="codex")
        status = self.home / "context-status"
        rollout = self.home / "rollout.jsonl"
        watch = worker_context.Watch(dict(row, id=row["dispatch_id"]), status, "small input")

        def sample(current):
            return json.dumps(dict(type="event_msg", payload=dict(type="token_count", info=dict(
                model_context_window=1000, total_token_usage=dict(input_tokens=640000),
                last_token_usage=dict(input_tokens=current, cached_input_tokens=200, output_tokens=20)))))

        with patch.object(worker_context.codex_threads, "transcript_path", return_value=str(rollout)):
            rollout.write_text(sample(350) + "\n" + sample(560)[:-1])
            watch.poll_rollout("codex-thread")
            self.assertIsNone(watch.trigger)
            self.assertEqual(watch.measured, 370)
            with rollout.open("a") as file:
                file.write("}\n")
            watch.poll_rollout("codex-thread")
            self.assertEqual(watch.trigger, ("codex_rollout", 580, 550))
            self.assertEqual(status.read_text().strip(), "checkpoint")

    def test_failed_replacement_launch_keeps_the_note_and_last_conversation(self):
        row = self.start("launch-failure")
        folder, ids, env = self.rotation_fixture(row, "normal")
        popen = subprocess.Popen

        def launch(*args, **kwargs):
            if (folder / "prompt-0.json").exists():
                raise OSError("simulated replacement launch error")
            return popen(*args, **kwargs)

        with env, patch.object(workers, "identity", return_value="running"), patch.object(runner.subprocess, "Popen", launch):
            response = providers.Response()
            code = runner.execute(self.db, self.running(row), "topic", response, "token", threading.Event(), Mock())
            self.finish(row, code, response)
        result = self.result(row)
        self.assertEqual((result["state"], result["error"], result["provider_id"], result["rotation_count"]),
                         ("failed", "launch_failed", ids[0], 0))
        self.assertIsNone(result["rotations"][0]["provider_id"])
        self.assertIn("operation=77", Path(result["note_path"]).read_text())

    def test_missing_usage_falls_back_to_tool_output_and_call_count(self):
        for provider in ("claude", "codex"):
            row = self.start(provider, provider=provider)
            status = self.home / "context-status"
            if provider == "claude":
                result = dict(type="user", message=dict(role="user", content=[dict(type="tool_result", tool_use_id="toolu_1")]))
            else:
                result = dict(type="item.completed", item=dict(type="command_execution", id="item_1", status="completed"))
            with patch.object(worker_context, "TOKEN_LIMIT", 1000), patch.object(worker_context, "FALLBACK_TOOLS", 2):
                watch = worker_context.Watch(dict(row, id=row["dispatch_id"]), status, "input")
                watch.event(result, b"z" * 1998)
                self.assertEqual(watch.trigger, ("estimated_context", 1002, 1000))
                watch = worker_context.Watch(dict(row, id=row["dispatch_id"]), status, "input")
                watch.event(result, b"small")
                self.assertIsNone(watch.trigger)
                watch.event(result, b"small")
                self.assertEqual(watch.trigger, ("tool_calls_without_usage", 2, 2))

    def test_stop_during_checkpoint_does_not_start_a_replacement(self):
        row = self.start("stop-during-checkpoint")
        folder, _, env = self.rotation_fixture(row, "stop")

        def request_stop():
            until = time.monotonic() + 5
            while not (folder / "can-stop").exists():
                if time.monotonic() > until:
                    raise RuntimeError("The child did not receive the checkpoint signal")
                time.sleep(0.02)
            with contextlib.closing(store.connect()) as db:
                return workers.stop(db, row["dispatch_id"])["state"]

        with env, patch.object(workers, "identity", return_value="running"), concurrent.futures.ThreadPoolExecutor() as pool:
            requested = pool.submit(request_stop)
            response = providers.Response()
            code = runner.execute(self.db, self.running(row), "topic", response, "token", threading.Event(), Mock())
            self.assertEqual(requested.result(timeout=6), "stopping")
            self.finish(row, code, response)
        result = self.result(row)
        self.assertEqual((result["state"], result["rotation_count"], len(list(folder.glob("prompt-*.json")))),
                         ("cancelled", 0, 1))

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
            failed = self.finish(row, conversation=asked["provider_id"])    # 前の会話を返す CLI は失敗にする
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
