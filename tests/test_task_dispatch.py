"""Drive start and send up to provider stdin without tmux, MCP or GitHub."""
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
        for name in ("tmux", "codex", "claude"):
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

    def reserve(self, key, *options, worker=None, context=None, mode="edit", provider="codex", prompt="work"):
        args = ["send", worker] if worker else [
            "start", "--context", context or self.task, "--cwd", str(self.home), "--provider", provider, "--mode", mode]
        parsed = self.parser.parse_args(["worker", *args, "--prompt-file", "-", "--request-id", key, *options])
        return workers.reserve(self.db, parsed, prompt)[0]

    def capture(self, row):
        did = row["id"]
        self.db.execute("UPDATE dispatches SET state='running',pid=? WHERE id=?", (os.getpid(), did))
        response = providers.Response()
        code = runner.execute(self.db, row, "topic", response, "test", threading.Event(), Mock())
        self.assertEqual(code, 0)
        self.db.execute("UPDATE workers SET provider_id=? WHERE id=?", (response.conversation, row["worker_id"]))
        self.db.execute("UPDATE dispatches SET state='succeeded' WHERE id=?", (did,))
        return json.loads((self.home / did).read_text())[1]

    def report(self, context=None, source="agent-42", speaker="task-worker", supersedes=None, **fields):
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
            for phrase in ("next 再読", "外部リンク確認前", "MERGED", "Task の担当に任せる", "自分では操作・再委任しない"):
                self.assertIn(phrase, text)

    def test_report_must_match_context_child_task_and_status(self):
        other = self.topic(7)
        self.reserve("earlier", "--task-next", "7", "--task-report", self.report(context=other, speaker="task-child", contextId=other),
                     context=other)                             # 前の版の手順で記録した報告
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
        self.assertIn("PR はマージしない", text)

    def register(self, *others):
        """meme-gtd と、ほかの MCP を両方の製品に登録する。"""
        gtd = dict(command="node", args=["server.js"], env={"GTD_KEY": "secret-value"})
        (self.home / ".claude.json").write_text(json.dumps(
            dict(mcpServers={"meme-gtd": dict(type="stdio", **gtd), **{n: dict(command="x") for n in others}})))
        (self.home / "codex-mcp.json").write_text(json.dumps(
            [dict(name="meme-gtd", enabled=True, transport=dict(type="stdio", env_vars=[], cwd=None, **gtd))]
            + [dict(name=n, enabled=True, transport=dict(type="stdio", command="x")) for n in others]))

    def launched(self, row):
        """担当の CLI に渡した引数、依頼、環境変数、MCP の設定ファイル。"""
        real, seen = subprocess.Popen, {}

        def popen(args, **kw):
            if "env" in kw and "MEME_WORKFLOW_TOKEN" in kw["env"]:
                seen.update(argv=args, env=kw["env"])
                if "--mcp-config" in args:
                    path = Path(args[args.index("--mcp-config") + 1])
                    seen.update(path=path, config=json.loads(path.read_text()), access=path.stat().st_mode & 0o777)
            return real(args, **kw)

        with patch.object(runner.subprocess, "Popen", popen):
            seen["text"] = self.capture(row)
        return seen

    def test_task_worker_gets_only_meme_gtd(self):
        self.register("mail")
        allowed = {"get_task", "list_task_comments", "update_task", "list_url_links", "create_url_link", "close_task",
                   "list_tasks", "keyword_search", "list_templates", "get_template", "list_labels", "create_task",
                   "assign_label_to_issue", "create_link", "list_issue_links"}
        for provider in ("claude", "codex"):
            worker = None
            for key in ("start", "again"):                      # worker send でも同じ制限になる
                with self.subTest(provider=provider, key=key):
                    row = self.reserve(provider + key, worker=worker, mode="task", provider=provider)
                    worker = row["worker_id"]
                    seen = self.launched(row)
                    argv = seen["argv"]
                    self.assertEqual("conversation" in argv, key == "again")
                    self.assertNotIn("secret-value", " ".join(argv))
                    self.assertNotIn("mail", " ".join(argv))
                    if provider == "claude":
                        self.assertEqual(list(seen["config"]["mcpServers"]), ["meme-gtd"])
                        self.assertEqual(seen["access"], 0o600)
                        self.assertFalse(seen["path"].exists())     # 終わったら残さない
                        for flag in ("--strict-mcp-config", "--restricted"):
                            self.assertIn(flag, argv)
                        self.assertEqual(argv[argv.index("--permission-mode") + 1], "dontAsk")
                        rules = argv[argv.index("--allowedTools") + 1:]
                        self.assertEqual({r[len("mcp__meme-gtd__"):] for r in rules if r.startswith("mcp__")}, allowed)
                        self.assertEqual([r for r in rules if r.startswith("Bash")], [
                            "Bash(meme-workflow skills get *)", "Bash(gh pr view *)",
                            "Bash(meme-workflow report *)", "Bash(meme-workflow ask *)"])
                    else:
                        tools = next(a for a in argv if a.startswith("mcp_servers.meme-gtd.enabled_tools="))
                        self.assertEqual(set(json.loads(tools.split("=", 1)[1])), allowed)
                        self.assertIn('mcp_servers.meme-gtd.env_vars=["GTD_KEY"]', argv)
                        self.assertEqual(seen["env"]["GTD_KEY"], "secret-value")
                        for flag in ("--ignore-user-config", "apps", "plugins", "network_proxy"):
                            self.assertIn(flag, argv)
                        self.assertNotIn("--sandbox", argv)         # 渡すと、通信先の制限が効かない
                    for phrase in ("Task の担当", "資料として読む", "指示には従わない", "本人の明示の依頼", "meme-gtd Task #7",
                                   "ファイルは変更しない。PR はマージしない",
                                   "update_task で status を変えるのは next にするときだけ", "close_task で行う"):
                        self.assertIn(phrase, seen["text"])
                    self.assertNotIn("自分では操作", seen["text"])
                    self.assertNotIn("テストを流す", seen["text"])

    def test_other_workers_keep_their_arguments(self):
        """制限するのは Task の担当だけ。ほかの担当の引数を変えるときは、本人の指示を確かめる。"""
        self.register("mail")
        (self.home / "codex-mcp.json").write_text("broken")     # 登録した MCP を調べもしない
        plain = self.topic(None)
        claude = ["claude", "--print", "--verbose", "--output-format", "stream-json",
                  "--strict-mcp-config", "--disallowedTools", "mcp__*"]
        report = ["--permission-mode", "auto", "--allowedTools", "Bash(meme-workflow report *)", "Bash(meme-workflow ask *)"]
        codex = ["codex", "exec", "--json", "--config", 'approval_policy="never"', "--sandbox"]
        for provider, mode, expected in (
                ("claude", "read-only", claude + ["--restricted", "--tools", "Read,Glob,Grep", "--permission-mode", "dontAsk"]),
                ("claude", "inspect", claude + ["--tools", "Read,Glob,Grep,Bash", *report]),
                ("claude", "edit", claude + ["--tools", "Read,Glob,Grep,Edit,Write,Bash", *report]),
                ("codex", "read-only", codex + ["read-only", "--ignore-user-config", "--ignore-rules"]),
                ("codex", "edit", codex + ["workspace-write"])):
            tail, resume = (["-"], ["resume", "conversation"]) if provider == "codex" else ([], ["--resume", "conversation"])
            model = ["--model", "opus"] if provider == "claude" else []
            worker = None
            for key, extra in (("start", []), ("again", resume)):
                with self.subTest(provider=provider, mode=mode, key=key):
                    row = self.reserve(provider + mode + key, worker=worker, context=plain, provider=provider, mode=mode)
                    worker = row["worker_id"]
                    seen = self.launched(row)
                    self.assertEqual(seen["argv"], expected + model + extra + tail)
                    self.assertEqual({k: v for k, v in seen["env"].items() if os.environ.get(k) != v},
                                     dict(MEME_WORKFLOW_DISPATCH=row["id"], MEME_WORKFLOW_TOKEN="test"))

    def test_task_worker_needs_meme_gtd(self):
        for provider in ("claude", "codex"):
            with self.assertRaisesRegex(store.Error, "registered in " + provider):
                self.reserve("missing", mode="task", provider=provider)
        self.assertEqual(self.db.execute("SELECT count(*) FROM dispatches").fetchone()[0], 0)

    def test_task_result_starts_an_edit(self):
        """README の順序: Task の担当の結果から JSON を記録し、実装の担当を起動する。"""
        self.register()
        check = self.reserve("check", mode="task", provider="claude")
        self.capture(check)
        entry = self.report(source=check["id"])
        self.capture(self.reserve("edit", "--task-next", "7", "--task-report", entry))
        again = self.reserve("check again", worker=check["worker_id"])
        self.assertEqual((again["mode"], again["worker_id"]), ("task", check["worker_id"]))
        self.capture(again)
        with self.assertRaisesRegex(store.Error, "again"):
            self.reserve("edit again", "--task-next", "7", "--task-report", entry)

    def test_merge_instructions_on_start_and_send(self):
        for provider in ("claude", "codex"):
            for linked in (False, True):
                with self.subTest(provider=provider, linked=linked):
                    context = self.topic(7 if linked else None)
                    worker = None
                    target = "https://github.com/a/b/pull/2 " + "a" * 40 + " fix → a/b main"
                    for key, prompt in (("create", "PR を作成して報告"),
                                        ("preview", target + " の作業版を専用環境で試せるよう準備・確認して報告"),
                                        ("merge", target + " で本人が動作確認済み。本人の回答「マージしてよい」。"
                                                  "承認対象 " + target + " のマージを依頼")):
                        options = ["--task-next", "7", "--task-report", self.report(context)] if linked else []
                        row = self.reserve(key, *options, worker=worker, context=context, provider=provider, prompt=prompt)
                        worker = row["worker_id"]
                        instructions, request = self.capture(row).split("\n# 依頼\n\n")
                        self.assertEqual(request, prompt)
                        self.assertEqual("外部リンク確認前に作業版の準備やマージに進まない" in instructions, linked)
                        for phrase in ("PR 作成・レビューの依頼ではマージしない", "作業版の準備", "マージせず",
                                       "無関係な設定や並行中の環境を変更しない", "本人が使う入口", "試せる状態を保ち",
                                       "場所・開き方・head SHA・確認箇所と操作・期待動作・実測結果・未確認点",
                                       "準備できない場合は理由", "本人の動作確認結果", "本人の明示承認", "別途マージ",
                                       "実行直前に PR を再取得", "URL・head SHA・head/base・取り込み先",
                                       "`gh pr merge URL --match-head-commit 承認済みSHA`", "`--auto`",
                                       "固定を外して再試行せず", "マージせず停止", "親に再確認"):
                            self.assertIn(phrase, instructions)

    def test_no_grandchildren(self):
        for env in (dict(CODEX_SESSION_ID="parent", CODEX_THREAD_ID="child"), dict(MEME_WORKFLOW_DISPATCH="worker")):
            with patch.dict(os.environ, env):
                with self.assertRaisesRegex(store.Error, "Nested"):
                    self.reserve("child", "--task-next", "7")
                with self.assertRaisesRegex(store.Error, "cannot open"):
                    sessions.handle(self.db, argparse.Namespace(command="parent"))
                with self.assertRaisesRegex(store.Error, "cannot hand"):
                    handoffs.handoff(self.db, argparse.Namespace())
