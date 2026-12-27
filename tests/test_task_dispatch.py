"""Drive start and send up to the actual Codex stdin without tmux or MCP."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import unittest
from unittest.mock import Mock, patch

from meme_workflow import handoffs, journal, providers, runner, sessions, store, workers
from test_workers import FAKE


class TaskDispatch(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name).resolve()
        env = patch.dict(os.environ, dict(HOME=str(self.home), PATH=str(self.home),
                                          MEME_WORKFLOW_CLAUDE_HOME=str(self.home)), clear=True)
        env.start()
        self.addCleanup(env.stop)
        (self.home / "projects.json").write_text(json.dumps({"projects": [{"root": str(self.home), "name": "demo"}]}))
        for name in ("tmux", "codex"):
            stub = self.home / name
            stub.write_text("#!" + sys.executable + "\n" + FAKE)
            stub.chmod(0o700)
        self.db = store.connect()
        self.addCleanup(self.db.close)
        self.parser = argparse.ArgumentParser()
        workers.register(self.parser.add_subparsers(dest="command"))
        self.task = self.topic(7)

    def topic(self, number):
        args = argparse.Namespace(action="create", project="demo", title="work", task=number)
        return journal.contexts(self.db, args)["id"]

    def reserve(self, key, *options, worker=None, context=None, mode="edit"):
        args = ["send", worker] if worker else [
            "start", "--context", context or self.task, "--cwd", str(self.home), "--provider", "codex", "--mode", mode]
        parsed = self.parser.parse_args(["worker", *args, "--prompt-file", "-", "--request-id", key, *options])
        return workers.reserve(self.db, parsed, "work")[0]

    def capture(self, row):
        did = row["id"]
        self.db.execute("UPDATE dispatches SET state='running',pid=? WHERE id=?", (os.getpid(), did))
        response = providers.Response()
        code = runner.execute(self.db, row, "topic", response, "test", threading.Event(), Mock())
        self.assertEqual(code, 0)
        self.db.execute("UPDATE workers SET provider_id=? WHERE id=?", (response.conversation, row["worker_id"]))
        self.db.execute("UPDATE dispatches SET state='succeeded' WHERE id=?", (did,))
        return json.loads((self.home / did).read_text())[1]

    def report(self, context=None, source="agent-42", speaker="task-child", supersedes=None, **fields):
        context = context or self.task
        body = dict(contextId=context, id=7, phase="start", before="open", after="next", confirmed=True)
        body.update(fields)
        args = ["--supersedes", supersedes] if supersedes else []
        result = subprocess.run([sys.executable, "-m", "meme_workflow", "context", "append", context,
                                 "--kind", "verification", "--speaker", speaker, "--source", source,
                                 "--stdin", "--json", *args], input=json.dumps(body), text=True, check=True,
                                capture_output=True, timeout=10)
        return json.loads(result.stdout)["data"]["entry_id"]

    def test_task_gate_and_resumed_prompt(self):
        worker = previous = None
        for key in ("start", "again"):
            with self.assertRaisesRegex(store.Error, "verify next"):
                self.reserve(key, worker=worker)
            with self.assertRaisesRegex(store.Error, "match"):
                self.reserve(key, "--task-next", "8", worker=worker)
            if previous:
                with self.assertRaisesRegex(store.Error, "again"):
                    self.reserve(key, "--task-next", "7", "--task-report", previous, worker=worker)
            previous = self.report()
            with self.assertRaisesRegex(store.Error, "verify next"):
                self.reserve(key, "--task-next", "7", worker=worker)
            args = (key, "--task-next", "7", "--task-report", previous)
            row = self.reserve(*args, worker=worker)
            self.assertEqual(self.reserve(*args, worker=worker)["id"], row["id"])
            worker = row["worker_id"]
            text = self.capture(row)
            self.assertLess(text.index("meme-gtd Task #7"), text.index("# 依頼"))
            for phrase in ("next 再読", "外部リンク確認前", "MERGED", "自分では操作・再委任しない"):
                self.assertIn(phrase, text)

    def test_report_must_match_context_child_task_and_status(self):
        other = self.topic(7)
        for entry in ("missing", self.report(context=other), self.report(speaker="human")):
            with self.assertRaises(store.Error):
                self.reserve("bad", "--task-next", "7", "--task-report", entry)
        for fields in (dict(id=8), dict(contextId=other), dict(confirmed=False), dict(source=""),
                       dict(phase="link"), dict(before="done"), dict(after="open")):
            entry = self.report(**fields)
            with self.assertRaisesRegex(store.Error, "verification"):
                self.reserve("bad", "--task-next", "7", "--task-report", entry)
        entry = self.report()
        self.report(speaker="human", supersedes=entry)
        with self.assertRaises(store.Error):
            self.reserve("corrected", "--task-next", "7", "--task-report", entry)

    def test_done_invalidates_evidence_even_if_next_is_reposted(self):
        entry = self.report()
        self.report(phase="finish", before="next", after="done")
        with self.assertRaisesRegex(store.Error, "latest"):
            self.reserve("done", "--task-next", "7", "--task-report", entry)
        with self.assertRaisesRegex(store.Error, "ended"):
            self.reserve("done", "--task-next", "7", "--task-report", self.report())

    def test_unlinked_and_read_only(self):
        plain = self.topic(None)
        with self.assertRaisesRegex(store.Error, "match"):
            self.reserve("wrong", "--task-next", "7", context=plain)
        self.assertNotIn("meme-gtd", self.capture(self.reserve("plain", context=plain)))
        text = self.capture(self.reserve("inspect", mode="read-only"))
        self.assertIn("meme-gtd Task #7", text)
        self.assertNotIn("next 再読", text)

    def test_no_grandchildren(self):
        for env in (dict(CODEX_SESSION_ID="parent", CODEX_THREAD_ID="child"), dict(MEME_WORKFLOW_DISPATCH="worker")):
            with patch.dict(os.environ, env):
                with self.assertRaisesRegex(store.Error, "Nested"):
                    self.reserve("child", "--task-next", "7")
                with self.assertRaisesRegex(store.Error, "cannot open"):
                    sessions.handle(self.db, argparse.Namespace(command="parent"))
                with self.assertRaisesRegex(store.Error, "cannot hand"):
                    handoffs.handoff(self.db, argparse.Namespace())
