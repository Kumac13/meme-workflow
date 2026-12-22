"""Black-box key sequences from a1b5af0. Real pane tests: bash tests/original_e2e.sh."""
import curses
import json
import os
from pathlib import Path
import shlex
import tempfile
import unittest
from unittest.mock import Mock, patch

from meme_workflow import data, tui


class Terminal:
    """Drive the curses event loop and retain the text of the last frame."""

    size = (42, 72)

    def getmaxyx(self):
        return self.size

    def erase(self):
        self.lines = [""] * self.size[0]

    def addstr(self, y, x, value, attr):
        line = self.lines[y].ljust(x)
        self.lines[y] = line[:x] + value + line[x + len(value):]

    def refresh(self):
        self.text = "\n".join(line.rstrip() for line in self.lines)

    def get_wch(self):
        return next(self.keys)


class OriginalScreen(unittest.TestCase):
    def replace(self, obj, name, **kwargs):
        p = patch.object(obj, name, **kwargs)
        self.addCleanup(p.stop)
        return p.start()

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name).resolve()
        env = patch.dict(os.environ, dict(HOME=str(self.home), PATH=str(self.home),
                                         MEME_WORKFLOW_CLAUDE_HOME=str(self.home)), clear=True)
        env.start()
        self.addCleanup(env.stop)
        data.normalize_dir.cache_clear()
        self.addCleanup(data.normalize_dir.cache_clear)
        self.main = self.home / "main"
        for path in ("main/src/lib", "main/scripts", "other", "new/docs", "shared repo"):
            (self.home / path).mkdir(parents=True)
        self.config = self.home / "projects.json"
        self.config.write_text(json.dumps({"version": 1, "projects": [
            dict(name="main", root="~/main", description="Demo work", default_model="demo",
                 subdirs=["src", "~/shared repo"], custom=123),
            dict(name="other", root="~/other")]}))
        self.sid = "00000000-0000-0000-0000-000000000001"
        self.live = data.Row(self.sid, "busy", name="Review", cwd=str(self.main), pane="%1",
                             subagents=[data.Subagent("helper", "helper detail", False, 0)])
        self.rows = [self.live]
        self.panes = [data.TmuxPane("demo", 0, i, "%" + str(i), "sh", str(self.main), False,
                                    80, 24) for i in (1, 2)]
        self.replace(data, "build_rows", return_value=self.rows)
        self.replace(tui, "list_panes", return_value=self.panes)
        self.replace(curses, "color_pair", return_value=0)
        self.tmux = self.replace(tui, "tmux", return_value="")
        self.ok = self.replace(tui, "tmux_ok", return_value=True)
        self.window = Terminal()
        self.screen = tui.Screen(self.window)
        self.screen.slot = Mock(ui="%0")
        self.screen.slot.focused.return_value = False
        self.launch = self.replace(self.screen, "launch")

    def press(self, *keys):
        self.window.keys = iter(keys)
        with self.assertRaises(StopIteration):
            self.screen.run()
        return self.window.text

    def test_list_levels_subagents_toggle_and_bounds(self):
        frame = self.press()
        for label in ("PROJECTS", "Demo work", "Review", "busy", "helper", "N: new project"):
            self.assertIn(label, frame)
        self.assertIn("SESSIONS", self.press("j"))
        self.assertEqual(self.screen.target_pane(), "%1")
        self.press(curses.KEY_DOWN)
        self.assertEqual((self.screen.ws, self.screen.level), ("other", tui.PROJECTS))
        self.assertIn("No sessions in other", self.press("\n"))
        self.assertIn("Nothing to open", self.press("i"))
        self.press(curses.KEY_UP, "q")
        self.assertEqual(self.screen.level, tui.PROJECTS)
        self.assertIn("No more rows", self.press("k"))
        self.press("G")
        self.assertEqual(self.screen.ws, "other")
        self.press("g", "a", "j", "j")
        self.assertEqual(self.screen.target_pane(), "%2")
        self.assertIn("No Claude Code session", self.window.text)
        self.press("a")
        self.assertNotIn(("main", ("pane", "%2")), self.screen.lines())
        self.rows.extend(data.Row(str(i), "ended", cwd=str(self.main)) for i in range(5))
        self.press("g")
        self.assertEqual(len(self.screen.lines()), 6)
        self.press("h")
        self.assertEqual(len(self.screen.lines()), 8)
        self.press("h")
        self.assertEqual(len(self.screen.lines()), 6)

    def test_input_switch_and_back(self):
        self.assertIn("INPUT", self.press("i"))
        self.screen.slot.show.assert_called_with("%1")
        self.assertEqual(self.screen.back_level, tui.PROJECTS)
        self.press("\n")
        self.assertEqual(self.screen.level, tui.SESSIONS)
        self.assertIn("C-q: back to list", self.press(curses.KEY_ENTER))
        self.assertEqual(self.screen.back_level, tui.SESSIONS)
        self.screen.slot.focused.return_value = True
        self.assertIn("Nothing in other", self.press(tui.NEXT_KEY))
        self.screen.slot.show.assert_called_with("")
        self.tmux.assert_called_with("select-pane", "-t", "%0")
        self.screen.slot.focused.return_value = False
        self.press(tui.PREV_KEY, "o")
        self.screen.slot.restore.assert_called()
        self.ok.assert_called_with("switch-client", "-t", "%1")
        self.press("\x1b", "q")
        self.ok.assert_called_with("switch-client", "-l")

    def test_note_header_body_scroll_and_resize(self):
        self.assertIn("No note yet", self.press("\n"))
        self.live.has_note = True
        self.live.task, self.live.status = "#27", "review"
        self.live.note_text = "---\ncustom: hidden\n---\n# Demo\n" + "\n".join(
            "line %02d" % i for i in range(80))
        frame = self.press()
        for word in ("#27", "review", "# Demo", "line 00"):
            self.assertIn(word, frame)
        self.assertNotIn("hidden", frame)
        self.assertNotIn("# Demo", self.press("J"))
        self.press("\x04")
        self.assertEqual(self.screen.note_top, 1 + self.screen.note_h // 2)
        self.assertIn("# Demo", self.press("\x15", "K", "K"))
        self.press("J", "q")
        self.assertEqual(self.screen.note_top, 0)
        self.window.size = (9, 20)
        self.assertIn("Window too small", self.press())

    def test_add_completion_validation_and_persistence(self):
        self.assertIn("PATH", self.press("N"))
        self.assertIn("Not a directory", self.press("\x15", *"~/missing", *(["\n"] * 5)))
        self.assertIn("~/new/_", self.press("\x15", *"~/ne", "\t"))
        self.assertIn("docs/_", self.press("\n", "\n", *"Example", "\n", *"local", "\n", "d", "\t"))
        self.assertIn("Added project", self.press("\n", "\n"))
        project = data.load_projects()[0][-1]
        self.assertEqual((project.name, project.description, project.default_model,
                          project.subdirs), ("new", "Example", "local", ["docs"]))
        self.assertEqual(self.screen.ws, "new")
        self.assertIn("Already registered", self.press("N", "\x15", *"~/new", *(["\n"] * 5)))
        self.press("\x1b")
        self.assertIsNone(self.screen.adder)
        self.launch.assert_not_called()

    def test_edit_dirs_rename_and_note_reference(self):
        data.set_note_project(self.sid, "main", str(self.main))
        self.press("e", "\x15", *"renamed", "\n", "\n", "\n")
        self.assertIn("scripts  src", self.press("\x15", "s", "\t"))
        self.assertIn("src/lib/_", self.press("\x15", *"src/l", "\t"))
        self.assertIn("No matching directory", self.press("\x15", "z", "\t"))
        self.press("\x15", *"src", curses.KEY_DOWN, curses.KEY_UP, curses.KEY_BACKSPACE, "c")
        self.assertIn("Saved project", self.press("\n", "\n", "\n"))
        saved = json.loads(self.config.read_text())["projects"][0]
        self.assertEqual((saved["name"], saved["custom"]), ("renamed", 123))
        self.assertIn("project: renamed", data.note_path(self.sid).read_text())

    def test_picker_cancel_and_provider_arguments(self):
        self.assertIn("Dir:", self.press("n"))
        self.press("9", "s", "\x1b")
        self.launch.assert_not_called()
        self.press("s", "2")
        self.launch.assert_called_with("main", str(self.main / "src"), "")
        self.press("n", "1")
        self.assertEqual(shlex.split(self.launch.call_args.args[-1]),
                         ["claude", "--model", "demo", "--add-dir", str(self.home / "shared repo")])
        self.press("G", "n")
        self.launch.assert_called_with("other", str(self.home / "other"), "claude")

    def test_unregistered_home_and_new_from_other(self):
        self.config.unlink()
        self.press("n")
        self.launch.assert_called_once_with(data.OTHER, str(self.home), "claude")
        self.assertIn("~/main_", self.press("\n", "N"))

    def test_session_edit_move_clear_and_cancel(self):
        edit = self.replace(tui, "edit_note")
        self.press("\n", "e")
        edit.assert_called_once_with(self.window, self.live)
        self.press("m", "9", "\x1b")
        self.assertFalse(data.note_path(self.sid).exists())
        self.press("m", "2")
        self.assertIn("project: other", data.note_path(self.sid).read_text())
        self.press("m", "0")
        self.assertNotIn("project: other", data.note_path(self.sid).read_text())

    def test_ended_and_non_tmux_sessions(self):
        self.live.pane = ""
        self.assertIn("not in a tmux pane", self.press("\n", "i"))
        self.assertIn("Only ended", self.press("r"))
        self.live.state = "ended"
        self.assertIn("Press r to resume", self.press("\n"))
        self.assertIn("already ended", self.press("x"))
        self.press("r")
        self.assertEqual(shlex.split(self.launch.call_args.args[-1]),
                         ["claude", "--resume", self.sid, "--add-dir", str(self.home / "shared repo")])
        self.live.cwd = str(self.main / "missing")
        self.assertIn("Could not find", self.press("r"))

    def test_close_cancel_and_confirm(self):
        close = self.replace(tui, "close_session", return_value=True)
        wait = self.replace(tui, "wait_exit")
        self.assertIn("busy", self.press("\n", "x"))
        self.press("n")
        close.assert_not_called()
        self.press("x", "y")
        close.assert_called_once_with(self.live)
        wait.assert_called_once_with([self.live.pid])
        self.assertIn("Not a Claude Code session", self.press("a", "j", "m"))
        self.press("x", "y")
        self.ok.assert_called_with("kill-pane", "-t", "%2")

    def test_process_guard(self):
        kill = self.replace(os, "kill")
        self.live.pid = 314
        ps = self.replace(tui.subprocess, "run", return_value=Mock(stdout="/bin/sh\n"))
        self.assertFalse(tui.close_session(self.live))
        kill.assert_not_called()
        ps.return_value.stdout = "/usr/local/bin/claude\n"
        self.assertTrue(tui.close_session(self.live))
        kill.assert_called_once_with(314, tui.signal.SIGTERM)
