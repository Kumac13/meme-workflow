"""CLI and legacy Note regressions. No user tmux, accounts, settings or network."""
import contextlib
import importlib.util
import io
import json
import os
from pathlib import Path
import shlex
import sys
import tempfile
import unittest
from unittest.mock import patch

from meme_workflow import cli, data, sessions, store, tui

ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("note_sync", ROOT / "hooks/note-sync.py")
note_sync = importlib.util.module_from_spec(spec)
spec.loader.exec_module(note_sync)


def run(main, *args, body=""):
    """別のプロセスを起動せずに main を呼ぶ。(終了コード, 標準出力, 標準エラー)"""
    out, err = io.StringIO(), io.StringIO()
    with patch.object(sys, "stdin", io.TextIOWrapper(io.BytesIO(body.encode()), encoding="utf-8")), \
            patch.object(sys, "path", list(sys.path)), \
            contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        code = main(*args)
    return code, out.getvalue(), err.getvalue()


def hook(**payload):
    """hook が会話に渡す文。"""
    return run(note_sync.main, body=json.dumps(payload))[1]


class Workflow(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name).resolve()
        self.root = self.home / "fixture"
        self.child = self.root / "nested"
        self.child.mkdir(parents=True)
        env = patch.dict(os.environ, {
            "HOME": str(self.home), "MEME_WORKFLOW_CLAUDE_HOME": str(self.home),
            "PYTHONPATH": str(ROOT), "PATH": str(self.home),
        }, clear=True)
        env.start()
        self.addCleanup(env.stop)
        self.settings = {"projects": [
            dict(name="demo", root=str(self.root), custom=1,
                 orchestrator=dict(provider="claude", model="demo", secret="DO_NOT_EXPORT")),
            dict(name="nested", root=str(self.child))]}
        data.projects_path().write_text(json.dumps(self.settings))

    def cli(self, *args, status=0, body="", legacy=False):
        with patch.object(os, "getcwd", return_value=str(self.child)):
            code, out, err = run(cli.main, list(args) if legacy else [*args, "--json"], body=body)
        self.assertEqual(code, status, err + out)
        if legacy:
            return out
        output = json.loads(out)
        self.assertEqual(output["ok"], status == 0)
        self.assertEqual(output["v"], 1)
        return output["error" if status else "data"]

    def topic(self, name="demo"):
        return self.cli("context", "create", "--project", name, "--title", "セッション履歴", "--task", "5")["id"]

    def test_isolation_and_cursor(self):
        a, b, c = self.topic(), self.topic(), self.topic("nested")
        db = store.connect()
        self.addCleanup(db.close)
        self.assertEqual(store.state_dir().parent, self.home)
        with db:
            db.execute("BEGIN IMMEDIATE")
            for cid in (a, b, a, c):
                store.emit(db, cid, None, "fixture", "ready")
        self.assertEqual(len(self.cli("context", "list", "--project", "demo")["contexts"]), 2)
        self.assertEqual(len(self.cli("context", "list", "--project", "nested")["contexts"]), 1)
        inbox = self.cli("events", "--context", a)
        self.assertEqual(inbox, self.cli("events", "--context", a))
        self.assertEqual([e["id"] for e in inbox["events"]], [1, 3])
        for through in ("2", "0"):
            self.assertEqual(self.cli("events", "ack", "--context", a, "--through", through)["ack"], 1)
        self.assertEqual(self.cli("events", "--context", b)["ack"], 0)
        self.assertEqual(self.cli("events", "--context", c)["ack"], 0)
        self.assertEqual(len(self.cli("events", "--context", a, "--after", "0")["events"]), 2)
        data.update_project("demo", str(self.root), "renamed")
        self.assertEqual(self.cli("context", "list", "--project", "renamed")["contexts"][0]["project_id"],
                         self.cli("project", "show", "renamed")["id"])
        self.assertEqual(len(self.cli("events", "--context", a)["events"]), 1)
        config = json.loads(data.projects_path().read_text())["projects"][0]
        self.assertEqual(config["custom"], 1)
        self.assertEqual(config["orchestrator"]["secret"], "DO_NOT_EXPORT")
        self.assertNotIn("DO_NOT_EXPORT", str(self.cli("project", "list")))
        self.assertEqual(self.cli("project", "current")["name"], "nested")

    def test_history_and_corrections(self):
        a, b = self.topic(), self.topic()
        def append(cid, kind, body, *args, status=0):
            return self.cli("context", "append", cid, "--kind", kind, "--stdin", *args, body=body, status=status)
        old = append(a, "question", "元の問い", "--source", "note:1", "--speaker", "human")
        append(b, "decision", "別件", "--supersedes", old["id"], status=2)
        summary = append(a, "summary", "要点")
        new = append(a, "feedback", "変更点", "--supersedes", old["id"], "--version", "r2")
        for _ in range(10):
            append(a, "observation", "文" * 501)
        recent = self.cli("context", "show", a)
        self.assertLessEqual(sum(len(e["body"]) for e in recent["entries"]), 4000)
        self.assertTrue(recent["omitted_range"])
        self.assertEqual(recent["summary_seq"], summary["seq"])
        self.assertIn(new["id"], recent["after_summary"])
        self.assertNotIn(old["id"], [e["id"] for e in recent["entries"]])
        log = self.cli("context", "history", a, "--limit", "1")["entries"]
        self.assertEqual((log[0]["author"], log[0]["speaker"], log[0]["source"]), ("ai", "human", "note:1"))
        page = self.cli("context", "history", a, "--after", str(summary["seq"]), "--limit", "1")
        self.assertEqual(page["entries"][0]["supersedes"], old["id"])
        self.cli("context", "show", status=2)
        self.cli("context", "history", a, "--limit", "-1", status=2)

    def test_reload_guards(self):
        settings = {"@mw_ui": "%17", "@mw_layout": tui.LAYOUT, "@mw_borrowed": "%22"}   # 借用中でもよい
        command = '"/old/venv/bin/python3 -m meme_workflow ui"'
        respawn = ("respawn-pane", "-k", "-t", "%17", "-c", str(self.home), tui.self_command("ui"))
        with patch.object(tui, "option", side_effect=settings.get), patch.object(tui, "tmux") as tmux, \
                patch.object(tui, "tmux_ok", return_value=True) as ok, patch.object(tui, "stop_ui") as stop, \
                patch.object(tui, "set_option") as record:
            for details in ("other %17 0 42 " + command, "meme-workflow %18 0 42 " + command,
                            "meme-workflow %17 0 42 /bin/sh", ""):
                tmux.return_value = details
                with self.assertRaises(store.Error):
                    tui.reload_manager()
            tmux.return_value = "meme-workflow %17 0 42 " + command
            settings["@mw_layout"] = "unsupported"
            with self.assertRaises(store.Error):
                tui.reload_manager()
            settings["@mw_layout"] = tui.LAYOUT
            ok.assert_not_called()
            stop.assert_not_called()

            stop.side_effect = store.Error("unavailable", "still running")     # 止まらなければ起動しない
            with self.assertRaises(store.Error):
                tui.reload_manager()
            self.assertNotIn(respawn, [c.args for c in ok.call_args_list])
            record.assert_not_called()

            stop.side_effect = lambda pid: self.assertNotIn(respawn, [c.args for c in ok.call_args_list])
            self.assertEqual(tui.reload_manager()["pane"], "%17")
            stop.assert_called_with(42)
            ok.assert_called_with(*respawn)
            record.assert_called_once_with("@mw_source", data.source_version())

            stop.reset_mock()
            tmux.return_value = "meme-workflow %17 1 42 " + command            # 落ちている一覧は、止めずに起動する
            tui.reload_manager()
            stop.assert_not_called()
        self.assertIn("Run meme-workflow", self.cli("reload", status=1)["message"])

    def test_parent_line_is_typed_into_a_shell(self):
        from meme_workflow.providers import claude
        os.environ["MEME_WORKFLOW_CLAUDE_HOME"] = home = str(self.home / "a b")
        guide = " ".join(shlex.quote(a) for a in data.guide_args())
        mark = "MEME_WORKFLOW_GUIDE=%s " % data.guide_env()["MEME_WORKFLOW_GUIDE"]
        for resume, flag in ((False, "--session-id"), (True, "--resume")):
            line = sessions.parent_line("pid", claude.parent_argv("sid", "fable", resume, ["/x y"]), resume)
            # 再開では引数の指示が会話に届かないので、渡したという印は付けない(hook が渡す)
            self.assertEqual(line, "MEME_WORKFLOW_PARENT_ID=pid %sMEME_WORKFLOW_CLAUDE_HOME='%s' "
                                   "claude %s sid %s --model fable --add-dir '/x y'" % (
                                       "" if resume else mark, home, flag, guide))
        os.environ["MEME_WORKFLOW_CLAUDE_HOME"] = str(self.home)
        self.assertEqual(sessions.parent_line("pid", claude.parent_argv("sid", "", False, [])),
                         "MEME_WORKFLOW_PARENT_ID=pid %sMEME_WORKFLOW_CLAUDE_HOME=%s claude --session-id sid %s" % (
                             mark, self.home, " ".join(shlex.quote(a) for a in data.guide_args())))
