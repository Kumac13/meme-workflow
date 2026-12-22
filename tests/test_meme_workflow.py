"""Project registration and editing through the English manager UI."""

import os
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch

from meme_workflow import data, tui


class ProjectUI(unittest.TestCase):
    def test_register_display_and_edit_project(self):
        with TemporaryDirectory() as tmp:
            home = Path(tmp).resolve()
            (home / "main/src").mkdir(parents=True)
            (home / "共有").mkdir()
            env = {"HOME": str(home), "MEME_WORKFLOW_CLAUDE_HOME": str(home)}
            with patch.dict(os.environ, env, clear=True), patch.object(tui, "list_panes", return_value=[]):
                self.check_project(home)

    def check_project(self, home):
        window = Mock()
        window.getmaxyx.return_value = (40, 44)
        screen = tui.Screen(window)
        screen.reload()

        def keys(text):
            for key in text:
                screen.handle_adder(key)

        def frame():
            window.addstr.reset_mock()
            screen.draw()
            return "\n".join(call.args[2] for call in window.addstr.call_args_list)

        screen.start_add(None)
        body = frame()
        for label in ("PATH", "NAME", "DESC", "MODEL", "DIR"):
            self.assertIn(label, body)

        keys("\x15\n\n\n\n\t")
        self.assertIn("Set PATH to a directory first", frame())
        keys("\n")
        self.assertIn("Not a directory", frame())

        keys("~/main\n\x15作業\n日本語の説明\nsonnet\nsrc\n~/共有\n\n")
        self.assertIn('Added project "作業"', frame())
        details = frame()
        for line in ("PROJECT", "root: ~/main", "subdirs: src",
                     "more dirs (claude --add-dir): ~/共有", "default_model: sonnet",
                     "日本語の説明", "e: edit settings"):
            self.assertIn(line, details)
        self.assertEqual(data.load_projects()[0][0].root, str(home / "main"))

        screen.key_projects("e", *screen.group())
        self.assertIn("作業_", frame())
        keys("\x15新しい名前\n\n\n\n\n\n")
        self.assertIn('Saved project "新しい名前"', frame())
        project = data.load_projects()[0][0]
        self.assertEqual(project.name, "新しい名前")
        self.assertEqual(project.subdirs, ["src", "~/共有"])
        self.assertEqual(project.description, "日本語の説明")
