"""CLI and legacy Note regressions. No user tmux, accounts, settings or network."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
from uuid import uuid4

from meme_workflow import cli, data, store, tui

ROOT = Path(__file__).resolve().parents[1]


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
        cmd = [sys.executable, "-m", "meme_workflow", *args]
        result = subprocess.run(cmd if legacy else cmd + ["--json"], cwd=self.child, input=body,
                                encoding="utf-8", capture_output=True, timeout=10)
        self.assertEqual(result.returncode, status, result.stderr + result.stdout)
        if legacy:
            return result.stdout
        output = json.loads(result.stdout)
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

    def test_legacy_note_and_session(self):
        sid = str(uuid4())
        note = data.ensure_note(sid, str(self.root))
        self.assertEqual(self.cli("path", sid, legacy=True), str(note) + "\n")
        self.assertIn("[" + sid + "]", self.cli("list", legacy=True))
        self.assertEqual(self.cli("session", "show", sid)["role"], "session")
        self.cli("project", "assign", sid, "nested", legacy=True)
        self.assertEqual(self.cli("session", "list", "--project", "nested")["sessions"][0]["state"], "ended")
        self.cli("project", "clear", sid, legacy=True)
        self.assertEqual(self.cli("session", "list", "--project", "nested")["sessions"], [])
        self.assertIn("--resume " + sid, tui.resume_command(sid))
        run = [sys.executable, str(ROOT / "hooks/note-sync.py")]
        def sync():
            return subprocess.check_output(run, input=json.dumps({"session_id": sid}), text=True)
        self.assertIn("未記入", sync())          # 雛形のままの間は、記入されるまで毎回指示を出す
        self.assertIn("未記入", sync())
        note.write_text(note.read_text() + "追記")
        self.assertIn("追記", sync())
        self.assertFalse(sync())

    def test_close_checks_identity(self):
        row = data.Row("12345678", "idle", pid=42)
        with patch.object(tui, "is_claude_process", return_value=False) as check, patch("os.kill") as kill:
            self.assertFalse(tui.close_session(row))
            kill.assert_not_called()
            check.return_value = True
            self.assertTrue(tui.close_session(row))
            kill.assert_called_once_with(42, tui.signal.SIGTERM)

    def test_reload_guards(self):
        settings = {"@mw_ui": "%17", "@mw_layout": tui.LAYOUT, "@mw_borrowed": ""}
        command = '"/old/venv/bin/python3 -m meme_workflow ui"'
        with patch.object(tui, "option", side_effect=settings.get), patch.object(tui, "tmux") as tmux, \
                patch.object(tui, "tmux_ok", return_value=True) as respawn:
            for details in ("meme-workflow 1 %17 " + command, "other 0 %17 " + command,
                            "meme-workflow 0 %18 " + command, "meme-workflow 0 %17 /bin/sh"):
                tmux.return_value = details
                with self.assertRaises(store.Error):
                    tui.reload_manager()
            tmux.return_value = "meme-workflow 0 %17 " + command
            settings["@mw_borrowed"] = "%22"
            with self.assertRaises(store.Error):
                tui.reload_manager()
            settings["@mw_borrowed"] = ""
            respawn.assert_not_called()
            self.assertEqual(tui.reload_manager()["pane"], "%17")
            respawn.assert_called_once_with("respawn-pane", "-k", "-t", "%17", "-c", str(self.home),
                                            tui.self_command("ui"))
        self.assertIn("Run meme-workflow", self.cli("reload", status=1)["message"])

    def test_help_preserves_usage_and_errors(self):
        for args in (["--help"], ["-h"], ["project", "--help"], ["bogus"], ["project", "add"]):
            result = subprocess.run([sys.executable, "-m", "meme_workflow", *args],
                                    capture_output=True, text=True, timeout=10)
            self.assertEqual((result.returncode, result.stdout), (2, ""))
            if args[-1] in ("--help", "-h"):
                self.assertTrue(result.stderr.startswith(cli.USAGE))
                self.assertIn("project add MAIN_FOLDER [--name NAME]", result.stderr)
                self.assertIn("press e in PROJECTS to add optional subfolders", result.stderr)
                self.assertIn("meme-workflow worker start", result.stderr)
            else:
                self.assertEqual(result.stderr, cli.USAGE)

    def test_original_empty_project_launch(self):
        screen = tui.Screen(None)
        screen.reload()
        unconfigured = data.Item("project", ("project", data.OTHER), group=data.OTHER)
        with patch.object(screen, "launch") as launch:
            screen.start(unconfigured, True)
            launch.assert_called_once_with(data.OTHER, str(self.home), "claude")
        self.assertFalse(store.state_dir().exists())

    def test_parent_is_told_to_use_the_skill(self):
        from meme_workflow.providers import claude
        for resume in (False, True):
            argv = claude.parent_argv("sid", "fable", resume, ["/x"])
            self.assertEqual(argv[:3], ["claude", "--resume" if resume else "--session-id", "sid"])
            prompt = argv[argv.index("--append-system-prompt") + 1]
            self.assertIn("meme-workflow-orchestration", prompt)
            self.assertNotIn("\n", prompt)
            self.assertEqual(argv[-4:], ["--model", "fable", "--add-dir", "/x"])

    def test_codex_alternative(self):
        response = self.cli("parent", "open", "--project", "demo", "--provider", "codex", status=1)
        self.assertIn("Codex Desktop", response["message"])
