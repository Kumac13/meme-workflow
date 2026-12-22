"""Regression coverage for the project editor and details."""

import curses
import os
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch

from meme_workflow import cli, data, tui
from meme_workflow.cli import project_ui


class ProjectFolders(unittest.TestCase):
    def test_create_and_edit_with_visible_field_order(self):
        with TemporaryDirectory() as directory:
            home = Path(directory).resolve()
            primary = home / "primary"
            (primary / "src").mkdir(parents=True)
            extra = home / "追加"
            extra.mkdir()
            env = {"HOME": str(home), "MEME_WORKFLOW_CLAUDE_HOME": str(home), "PATH": str(home)}
            with patch.dict(os.environ, env, clear=True):
                self.run_form(primary, extra)

    def run_form(self, primary, extra):
        window = Mock()
        window.getmaxyx.return_value = (24, 44)
        screen = project_ui.Screen(window)

        def keys(text):
            for key in text:
                screen.handle_adder(key)

        screen.start_add(None)
        screen.draw()
        frame = "\n".join(call.args[2] for call in window.addstr.call_args_list)
        labels = ("Project name", "Source folders", "Primary (one required)", "Additional folders (optional)",
                  "+ _ Add folder", "Description", "Model")
        for label in (*labels[:4], *labels[5:], "Add folder", "Tab: Complete", "Ctrl-G: Save"):
            self.assertIn(label, frame)
        keys("\x07")
        self.assertEqual(screen.adder["field"], tui.F_PATH)
        self.assertEqual(screen.message, "Primary folder is required")
        keys("~/missing\x07")
        self.assertEqual(screen.message, "Primary not found: ~/missing")
        keys("\x15~/primary\nsrc\n" + str(extra) + "\n\n説明\nsonnet\n")
        self.assertIsNone(screen.adder)
        project = data.load_projects()[0][0]
        self.assertEqual(project.name, "primary")
        self.assertEqual(project.root, str(primary))
        self.assertEqual(project.subdirs, ["src", str(extra)])

        details = "\n".join(project_ui.project_lines(project, width=41))
        for label in ("# Project name", "# Source folders", "  Primary",
                      "  Additional folders", "src", str(extra), "説明"):
            self.assertIn(label, details)
        self.assertEqual(project_ui.folder_picker_parts(data.project_dirs(project)),
                         ["[1] Primary", "[2] src"])

        screen.start_edit(screen.group()[0])
        screen.handle_adder(curses.KEY_DOWN)
        self.assertEqual(screen.adder["field"], tui.F_PATH)
        screen.handle_adder(curses.KEY_UP)
        keys("\x15新しい名前\x07")
        saved = data.load_projects()[0][0]
        self.assertEqual(saved.name, "新しい名前")
        self.assertEqual(saved.subdirs, project.subdirs)
        self.assertEqual(saved.description, "説明")
        self.assertEqual(saved.default_model, "sonnet")

    def test_entrypoint_installs_and_restores_screen(self):
        def verify_layout():
            self.assertIs(tui.Screen, project_ui.Screen)
            self.assertEqual(tui.LAYOUT, project_ui.LAYOUT)

        with patch.object(tui, "main", side_effect=verify_layout) as run:
            self.assertEqual(cli.main(["ui"]), 0)
        run.assert_called_once_with()
        self.assertIsNot(tui.Screen, project_ui.Screen)
        self.assertNotEqual(tui.LAYOUT, project_ui.LAYOUT)

    def test_reload_upgrades_compatible_manager_after_success(self):
        legacy = tui.LAYOUT
        with patch.object(tui, "option", return_value=legacy), patch.object(tui, "set_option") as setting:
            with patch.object(tui, "reload_manager", return_value={"message": "List reloaded."}) as reload:
                with patch("sys.stdout"):
                    self.assertEqual(cli.main(["reload", "--json"]), 0)
                reload.assert_called_once_with()
            setting.assert_called_once_with("@mw_layout", project_ui.LAYOUT)
        self.assertEqual(tui.LAYOUT, legacy)
