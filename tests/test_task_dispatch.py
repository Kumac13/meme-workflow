"""Task checks and the instructions given to a worker, without starting one."""
import guard
import argparse
import io
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

from meme_workflow import handoffs, journal, providers, runner, sessions, store, workers
from test_workers import ready

# 親は報告だけで判断するので、担当の mode で出せる証拠を求める
REPORT = "\n- 親は差分もファイルも開かず、報告だけで判断する。報告には次を必ず書き、無いものは「なし」と書く: 結論と根拠(ファイルと行、該当箇所の抜粋)、"
CHANGES = "commit の SHA、変更したファイルの一覧、足した・直した箇所そのもの(要点の抜粋)、"
COMMANDS = "実行したコマンドと結果の要約行(テストは件数と OK / 失敗)、"
LEFT = "依頼のうちやらなかったこと・依頼から外れたこと、残っていること。\n"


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
        for name in ("tmux", "meme-workflow"):
            stub = self.home / name
            stub.write_text("#!/bin/sh\nexit 1\n")
            stub.chmod(0o700)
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

    def report(self, context=None, source="agent-42", speaker="task-child", supersedes=None, **fields):
        context = context or self.task
        body = dict(contextId=context, id=7, phase="start", before="open", after="next", confirmed=True)
        body.update(fields)
        with patch.object(sys, "stdin", Mock(buffer=io.BytesIO(json.dumps(body).encode()))):
            return journal.contexts(self.db, argparse.Namespace(
                action="append", id=context, kind="verification", speaker=speaker, source=source, version=None,
                supersedes=supersedes))["entry_id"]

    def test_task_gate_and_resumed_prompt(self):
        with self.assertRaisesRegex(store.Error, "match"):
            self.reserve("wrong", "--task-next", "7", context=self.topic(None))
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
            self.assertEqual(row["task"], 7)
            worker = row["worker_id"]
            self.db.execute("UPDATE workers SET provider_id='conversation' WHERE id=?", (worker,))
            self.db.execute("UPDATE dispatches SET state='succeeded' WHERE id=?", (row["id"],))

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
        # done の後は、next を書き直しても始められない
        ended = self.topic(7)
        entry = self.report(ended)
        self.report(ended, phase="finish", before="next", after="done")
        for reason, entry in (("latest", entry), ("ended", self.report(ended))):
            with self.assertRaisesRegex(store.Error, reason):
                self.reserve("done", "--task-next", "7", "--task-report", entry, context=ended)

    def test_instructions_by_mode(self):
        with self.assertRaisesRegex(store.Error, "does not support --mode inspect"):
            self.reserve("codex", mode="inspect", context=self.topic(None))
        for provider, mode in (("claude", "read-only"), ("claude", "inspect"), ("claude", "edit"),
                               ("codex", "read-only"), ("codex", "edit")):
            claude, edit, commands = provider == "claude", mode == "edit", mode != "read-only"
            for task in (None, 7):
                with self.subTest(provider=provider, mode=mode, task=task):
                    text = runner.preamble(dict(id="job", provider=provider, mode=mode, task=task), "topic")
                    self.assertTrue(text.endswith("\n\n# 依頼\n\n"))
                    for phrase, given in (
                            ("dispatch_id: job / 話題: topic", True),
                            ("meme-gtd Task #7", task), ("自分では操作・再委任しない", task),
                            ("next 再読報告", task and edit),
                            ("外部リンク確認前に作業版の準備やマージに進まない", task and edit),
                            ("ファイルは変更しない。PR はマージしない", not edit),
                            # マージは、本人の確認と承認の後に、版を固定した場合だけ
                            ("PR 作成・レビューの依頼ではマージしない", edit), ("本人の動作確認を代行しない", edit),
                            ("本人の動作確認結果、その後の本人の明示承認", edit),
                            ("`gh pr merge URL --match-head-commit 承認済みSHA`", edit),
                            ("失敗したら固定を外して再試行せず停止", edit),
                            ("不明・変更時はマージせず停止し、親に再確認", edit),
                            # その担当に無い道具や、使えないコマンドは案内しない
                            ("meme-workflow ask --file -", claude and commands),
                            ("meme-workflow report --file -", claude and commands),
                            ('{"question":"問い"}', not (claude and commands)),
                            ("ファイルを読むときは Read、探すときは Grep / Glob", claude),
                            ("変えるときは Edit / Write を使う", claude and edit),
                            ("Bash", claude and commands),
                            ("テスト全体は最後に1回だけ流す", commands),
                            (REPORT + (CHANGES if edit else "") + (COMMANDS if commands else "") + LEFT, True)):
                        self.assertEqual(phrase in text, bool(given), phrase)
        # 権限の確認を無効にする引数は使わない
        for mode, tools in (("inspect", "Read,Glob,Grep,Bash"), ("edit", "Read,Glob,Grep,Edit,Write,Bash")):
            argv = providers.claude.command(mode, None, None)
            self.assertEqual(argv[argv.index("--tools") + 1], tools)
            self.assertEqual(argv[argv.index("--permission-mode") + 1], "auto")
            self.assertFalse([a for a in argv if "skip-permissions" in a or "bypass" in a])

    def test_no_grandchildren(self):
        for env in (dict(CODEX_SESSION_ID="parent", CODEX_THREAD_ID="child"), dict(MEME_WORKFLOW_DISPATCH="worker")):
            with patch.dict(os.environ, env):
                with self.assertRaisesRegex(store.Error, "Nested"):
                    self.reserve("child", "--task-next", "7")
                with self.assertRaisesRegex(store.Error, "cannot open"):
                    sessions.handle(self.db, argparse.Namespace(command="parent"))
                with self.assertRaisesRegex(store.Error, "cannot hand"):
                    handoffs.handoff(self.db, argparse.Namespace())
