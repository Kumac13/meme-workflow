"""CLI and legacy Note regressions. No user tmux, accounts, settings or network."""
import guard
import contextlib
import importlib.util
import io
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
from uuid import uuid4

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
        def sync():
            return hook(session_id=sid)
        self.assertIn("未記入", sync())          # 雛形のままの間は、記入されるまで毎回指示を出す
        self.assertIn("未記入", sync())
        note.write_text(note.read_text() + "追記")
        self.assertIn("追記", sync())
        self.assertFalse(sync())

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
            record.assert_called_once_with("@mw_source", tui.source_version())

            stop.reset_mock()
            tmux.return_value = "meme-workflow %17 1 42 " + command            # 落ちている一覧は、止めずに起動する
            tui.reload_manager()
            stop.assert_not_called()
        self.assertIn("Run meme-workflow", self.cli("reload", status=1)["message"])

    def test_open_replaces_only_an_outdated_list(self):
        settings = {"@mw_ui": "%17", "@mw_placeholder": "%18", "@mw_layout": tui.LAYOUT}
        panes = [data.TmuxPane(tui.MANAGER, 0, n, "%%%d" % (17 + n), "python", "/", True, 80, 24) for n in (0, 1)]
        shown = {"#{pane_dead}": "0\n", "#{pane_start_command}": '"%s"\n' % tui.self_command("placeholder")}
        with patch.object(tui, "option", side_effect=lambda name: settings.get(name, "")), \
                patch.object(tui, "raw_panes", return_value=panes), \
                patch.object(tui, "tmux", side_effect=lambda *args: shown[args[-1]]), \
                patch.object(tui, "tmux_ok", return_value=True) as ok, \
                patch.object(tui, "replace_ui") as replace:
            for source, dead, replaced in (("", "0", True), ("old", "0", True),
                                           (tui.source_version(), "0", False), (tui.source_version(), "1", True)):
                with self.subTest(source=source, dead=dead):
                    settings["@mw_source"], shown["#{pane_dead}"] = source, dead
                    replace.reset_mock()
                    self.assertTrue(tui.open_manager())
                    self.assertEqual(replace.called, replaced)
                    ok.assert_called_with("switch-client", "-t", "=" + tui.MANAGER)
            settings["@mw_source"], shown["#{pane_dead}"] = tui.source_version(), "0"
            for placeholder, command in (
                    ("%2", shown["#{pane_start_command}"]),   # 置き場のペインが無くなっている
                    ("%18", '"env URL=x node index.js"'),     # 中身が別のプロセスに替わっている
                    ("%18", '"echo it\'s"'), ("%18", "")):
                with self.subTest(placeholder=placeholder, command=command):
                    settings["@mw_placeholder"], shown["#{pane_start_command}"] = placeholder, command
                    replace.reset_mock()
                    self.assertTrue(tui.open_manager())
                    replace.assert_called_once_with("%17")
            replace.side_effect = store.Error("conflict", "refused")
            with patch("sys.stderr") as stderr:
                self.assertFalse(tui.open_manager())
            self.assertIn("refused", stderr.write.call_args.args[0])

    def test_source_version_follows_the_contents(self):
        package = self.home / "package"
        (package / "sub").mkdir(parents=True)
        for name in ("tui.py", "sub/a.py", "note.txt"):
            (package / name).write_text("x = 1\n")
        with patch.object(tui, "__file__", str(package / "tui.py")):
            first = tui.source_version()
            (package / "note.txt").write_text("x = 2\n")
            os.utime(package / "tui.py", (1, 1))
            self.assertEqual(tui.source_version(), first)
            (package / "sub/a.py").write_text("x = 2\n")
            self.assertNotEqual(tui.source_version(), first)

    def test_ui_process_is_not_the_shell(self):
        python = "/venv/bin/python -m meme_workflow ui"
        for rows, found in (("7 1 %s\n8 7 %s\n" % (python, python), 7),              # シェルが Python に置き換わった
                            ("7 1 fish -c %s\n8 7 %s\n9 8 tmux ls\n" % (python, python), 8),
                            ("7 1 fish -c %s\n9 1 %s\n" % (python, python), 0)):     # 別のペインの一覧
            with self.subTest(rows=rows), patch.object(tui.subprocess, "run") as run:
                run.return_value.stdout = rows
                self.assertEqual(tui.ui_process(7), found)

    def test_stop_waits_for_the_old_list(self):
        code = "import signal, time; signal.signal(15, signal.SIG_IGN); time.sleep(60)"
        old = subprocess.Popen([sys.executable, "-c", code], start_new_session=True)
        self.addCleanup(old.kill)
        with patch.object(tui, "ui_process", return_value=old.pid), \
                patch.object(data, "pid_alive", side_effect=lambda pid: old.poll() is None):
            tui.stop_ui(1)
        self.assertEqual(old.returncode, -tui.signal.SIGKILL)
        with patch.object(tui, "ui_process", return_value=0), patch.object(tui, "REPLACE_WAIT", 0), \
                self.assertRaises(store.Error):
            tui.stop_ui(1)

    def test_take_over_follows_where_the_panes_are(self):
        def pane(session, pane_id):
            return data.TmuxPane(session, 0, 0, pane_id, "sh", "/", True, 80, 24)
        for recorded, borrowed, home, kept in (
                ("%1", "%1", "mw-a", "%1"),
                ("", "%1", "mw-a", "%1"),              # 入れ替えた直後、記録する前に止められた
                ("%5", "", tui.MANAGER, "")):          # 戻した直後、記録を消す前に止められた
            options = {"@mw_ui": "%0", "@mw_placeholder": "%9", "@mw_borrowed": recorded}
            panes = [pane(tui.MANAGER, "%0"), pane(home, "%9"), pane("b", "%5")]
            if borrowed:
                panes.append(pane(tui.MANAGER, borrowed))
            with self.subTest(recorded=recorded, home=home), \
                    patch.object(tui, "option", side_effect=options.get), \
                    patch.object(tui, "raw_panes", return_value=panes), \
                    patch.object(tui, "set_option", side_effect=options.__setitem__), \
                    patch.object(tui, "side_panes", return_value=(set(), {})), \
                    patch.object(tui, "tmux") as tmux:
                slot = tui.Slot()
                slot.take_over()
                self.assertEqual((slot.borrowed, options["@mw_borrowed"]), (kept, kept))
                tmux.assert_not_called()               # ペインは動かさない

    def test_help_preserves_usage_and_errors(self):
        for args in (["--help"], ["-h"], ["project", "--help"], ["bogus"], ["project", "add"]):
            code, out, err = run(cli.main, args)
            self.assertEqual((code, out), (2, ""))
            if args[-1] in ("--help", "-h"):
                self.assertTrue(err.startswith(cli.USAGE))
                self.assertIn("project add MAIN_FOLDER [--name NAME]", err)
                self.assertIn("press e in PROJECTS to add optional subfolders", err)
                self.assertIn("meme-workflow worker start", err)
            else:
                self.assertEqual(err, cli.USAGE)
        result = subprocess.run([sys.executable, "-m", "meme_workflow", "bogus"], capture_output=True, text=True, timeout=10)
        self.assertEqual((result.returncode, result.stdout, result.stderr), (2, "", cli.USAGE))      # 本物の入口

    def test_original_empty_project_launch(self):
        screen = tui.Screen(None)
        screen.reload()
        unconfigured = data.Item("project", ("project", data.OTHER), group=data.OTHER)
        with patch.object(screen, "launch") as launch:
            screen.start(unconfigured)
            screen.handle_starter("\n")
            launch.assert_called_once_with(data.OTHER, str(self.home), data.claude_command(None))
        self.assertFalse(store.state_dir().exists())

    def test_parent_line_is_typed_into_a_shell(self):
        from meme_workflow.providers import claude
        os.environ["MEME_WORKFLOW_CLAUDE_HOME"] = "/a b"
        guide = " ".join(shlex.quote(a) for a in data.guide_args())
        mark = "MEME_WORKFLOW_GUIDE=%s " % data.guide_env()["MEME_WORKFLOW_GUIDE"]
        for resume, flag in ((False, "--session-id"), (True, "--resume")):
            line = sessions.parent_line("pid", claude.parent_argv("sid", "fable", resume, ["/x y"]), resume)
            # 再開では引数の指示が会話に届かないので、渡したという印は付けない(hook が渡す)
            self.assertEqual(line, "MEME_WORKFLOW_PARENT_ID=pid %sMEME_WORKFLOW_CLAUDE_HOME='/a b' "
                                   "claude %s sid %s --model fable --add-dir '/x y'" % (
                                       "" if resume else mark, flag, guide))
        del os.environ["MEME_WORKFLOW_CLAUDE_HOME"]
        self.assertEqual(sessions.parent_line("pid", claude.parent_argv("sid", "", False, [])),
                         "MEME_WORKFLOW_PARENT_ID=pid %sclaude --session-id sid %s" % (mark, guide))

    def test_parent_state_when_the_shell_remains(self):
        now = 1000
        for mark, pid, alive, at, foreground, starting in (
                ("p", None, False, now - 1, "7", True),         # 打ち込んだ直後。まだシェルが前にいる
                ("p", None, False, now - 99, "8", True),        # 認証などで時間がかかっている
                ("p", None, False, now - 99, "7", False),       # 起動に失敗してシェルに戻った
                ("p", 5, False, now - 1, "7", False),           # 登録された claude が終わった
                ("p", 5, True, now - 99, "8", True),
                ("", None, False, "", "8", False)):             # ペインが無い、または別のペイン
            with self.subTest(mark=mark, pid=pid, at=at, foreground=foreground), \
                    patch.object(sessions, "tmux", return_value="%s|%s|7\n" % (mark, at)), \
                    patch.object(sessions.providers, "output", return_value=foreground), \
                    patch.object(data, "pid_alive", return_value=alive), \
                    patch.object(sessions.time, "time", return_value=now):
                self.assertEqual(sessions.is_starting(dict(id="p", pane="%1", pid=pid)), starting)

    def test_codex_alternative(self):
        response = self.cli("parent", "open", "--project", "demo", "--provider", "codex", status=1)
        self.assertIn("Codex CLI executable not found", response["message"])
