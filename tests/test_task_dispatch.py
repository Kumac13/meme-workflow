"""Task checks and the instructions given to a worker, without starting one."""
import argparse
import io
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

from meme_workflow import journal, providers, store, workers
from test_workers import ready


class TaskDispatch(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name).resolve()
        for change in (patch.dict(os.environ, dict(HOME=str(self.home), PATH=str(self.home),
                                                   MEME_WORKFLOW_CLAUDE_HOME=str(self.home)), clear=True),
                       patch.object(providers, "probe", ready)):
            change.start()
            self.addCleanup(change.stop)
        (self.home / "projects.json").write_text(json.dumps({"projects": [{"root": str(self.home), "name": "demo"}]}))
        for name in ("tmux", "meme-workflow"):          # PATH にあることだけを見せる。実行はしない
            (self.home / name).touch(mode=0o700)
        self.db = store.connect()
        self.addCleanup(self.db.close)
        self.parser = argparse.ArgumentParser()
        workers.register(self.parser.add_subparsers(dest="command"))
        self.task = self.topic(7)

    def topic(self, number):
        args = argparse.Namespace(action="create", project="demo", title="work", task=number)
        return journal.contexts(self.db, args)["id"]

    def reserve(self, key, *options, worker=None, context=None, mode="edit", provider="codex", prompt="work"):
        args = ["send", worker] if worker else [
            "start", "--context", context or self.task, "--cwd", str(self.home), "--provider", provider, "--mode", mode]
        parsed = self.parser.parse_args(["worker", *args, "--prompt-file", "-", "--request-id", key, *options])
        return workers.reserve(self.db, parsed, prompt)[0]

    def report(self, context=None, source="agent-42", speaker="task-worker", supersedes=None, **fields):
        context = context or self.task
        body = dict(contextId=context, id=7, phase="start", before="open", after="next", confirmed=True)
        body.update(fields)
        with patch.object(sys, "stdin", Mock(buffer=io.BytesIO(json.dumps(body).encode()))):
            return journal.contexts(self.db, argparse.Namespace(
                action="append", text=None, id=context, kind="verification", speaker=speaker, source=source, version=None,
                supersedes=supersedes))["entry_id"]

    def test_task_gate_and_resumed_prompt(self):
        with self.assertRaisesRegex(store.Error, "match"):
            self.reserve("wrong", "--task-next", "7", context=self.topic(None))
        worker, entry = None, self.report()
        for key in ("start", "again"):          # 同じ記録を続きの依頼にも使う
            with self.assertRaisesRegex(store.Error, "verify next"):
                self.reserve(key, worker=worker)
            with self.assertRaisesRegex(store.Error, "match"):
                self.reserve(key, "--task-next", "8", worker=worker)
            with self.assertRaisesRegex(store.Error, "verify next"):
                self.reserve(key, "--task-next", "7", worker=worker)
            args = (key, "--task-next", "7", "--task-report", entry)
            row = self.reserve(*args, worker=worker)
            self.assertEqual(self.reserve(*args, worker=worker)["id"], row["id"])
            self.assertEqual(row["task"], 7)
            worker = row["worker_id"]
            self.db.execute("UPDATE workers SET provider_id='conversation' WHERE id=?", (worker,))
            self.db.execute("UPDATE dispatches SET state='succeeded' WHERE id=?", (row["id"],))

    def test_parent_records_its_own_readback(self):
        parsed = lambda key, entry: self.parser.parse_args([
            "worker", "start", "--context", self.task, "--cwd", str(self.home), "--provider", "codex", "--mode", "edit",
            "--prompt-file", "-", "--request-id", key, "--task-next", "7", "--task-report", entry])
        with patch.dict(os.environ, CLAUDE_CODE_SESSION_ID="abcdef12"):
            entry = self.report(speaker="parent", source=None)
        with self.assertRaisesRegex(store.Error, "source"):
            workers.reserve(self.db, parsed("other", entry), "work", "12345678")
        with patch.object(sys, "stdin", Mock(buffer=io.BytesIO("動いた".encode()))):         # 動作確認の記録は、照合を妨げない
            journal.contexts(self.db, argparse.Namespace(action="append", text=None, id=self.task, kind="verification", speaker="parent",
                                                         source=None, version=None, supersedes=None))
        self.assertEqual(workers.reserve(self.db, parsed("own", entry), "work", "abcdef12")[0]["task"], 7)

    def test_report_is_reused_until_the_task_ends(self):
        mine = lambda context=None, **fields: self.report(context, source="abcdef12", speaker="parent", **fields)

        def check(entry, context=None, session="abcdef12"):
            workers.check_task_report(self.db, context or self.task, 7, entry, session)

        other = self.topic(7)
        entry = mine()
        check(entry)
        check(entry, other)                     # 同じ Task の別の話題
        for wrong in (mine(self.topic(8), id=8), mine(self.topic(None))):
            with self.assertRaisesRegex(store.Error, "of this Task"):
                check(wrong)
        with self.assertRaisesRegex(store.Error, "verification of next"):
            check(mine(other, after="open", confirmed=False))
        with self.assertRaisesRegex(store.Error, "not next"):           # 後の記録で next でなくなった
            check(entry)
        entry = mine()
        # Task の担当の記録は、その担当を頼んだ親だけが使える
        unknown = self.report()
        asked = self.reserve("edit", "--task-next", "7", "--task-report", unknown)["id"]
        self.db.execute("UPDATE dispatches SET parent_session='abcdef12' WHERE id=?", (asked,))
        check(unknown)
        for where in (dict(session="12345678"), dict(context=other)):
            with self.assertRaisesRegex(store.Error, "Cannot tell"):
                check(unknown, **where)
        check(self.report(source=asked), other)
        with self.assertRaisesRegex(store.Error, "source"):
            check(self.report(source=asked), session="12345678")
        check(entry)
        mine(other, phase="finish", before="next", after="done")
        for context in (self.task, other):
            with self.assertRaisesRegex(store.Error, "already ended"):
                check(entry, context)

    def test_instructions_by_mode(self):
        # 権限の確認を無効にする引数は使わない
        for mode in ("inspect", "edit"):
            self.assertIn("Bash(gh pr merge *)", providers.claude.command(mode, None, None))        # merge は親だけが行う
        for mode, tools, permission in (("inspect", "Read,Glob,Grep,Bash", "auto"), ("edit", "Read,Glob,Grep,Edit,Write,Bash", "auto"),
                                        ("task", "Read,Glob,Grep,Bash", "dontAsk")):
            argv = providers.claude.command(mode, None, None)
            self.assertEqual(argv[argv.index("--tools") + 1], tools)
            self.assertEqual(argv[argv.index("--permission-mode") + 1], permission)
            self.assertFalse([a for a in argv if "skip-permissions" in a or "bypass" in a])
