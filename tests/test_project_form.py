"""Project form and detail presentation on the 44-column manager pane."""
import guard
import curses
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from meme_workflow import data, tui
from test_original_tui import Terminal


class ProjectForm(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.home = Path(folder.name).resolve()
        env = patch.dict(os.environ, {"HOME": str(self.home), "PATH": str(self.home),
                                      "MEME_WORKFLOW_CLAUDE_HOME": str(self.home)}, clear=True)
        env.start()
        self.addCleanup(env.stop)
        data.normalize_dir.cache_clear()
        self.addCleanup(data.normalize_dir.cache_clear)
        (self.home / "main/src").mkdir(parents=True)
        (self.home / "shared files").mkdir()
        data.add_project("~/main", "demo", subdirs=["src", "~/shared files"])
        self.window = Terminal()
        self.window.size = (24, 44)
        self.screen = tui.Screen(self.window)
        self.screen.reload()

    def frame(self):
        self.screen.draw()
        self.assertTrue(all(data.text_width(line) < 44 for line in self.window.text.splitlines()))
        return self.window.text

    def test_new_project_hides_previous_details(self):
        self.screen.start_add(None)
        text = self.frame()
        self.assertIn("Create project", text)
        self.assertNotIn("demo", text)
        self.assertNotIn("shared files", text)
        self.assertNotIn("PATH", text)
        self.assertNotIn("DIR", text)
        self.assertIn("Primary folder (one required)\n   ~/_", text)
        self.assertIn("Additional folders (optional)", text)
        self.assertIn("One per row, absolute or from Primary", text)
        self.assertIn("+ Add folder", text)
        self.assertIn("Enter on the blank folder row: save", text)
        self.assertIn("Up/Down: move  Tab: complete  C-u: clear", text)
        self.assertIn("Enter: next  Esc: cancel", text)
        self.assertTrue(text.isascii(), text)
        self.screen.handle_adder("\x15")
        for ch in "~/main":
            self.screen.handle_adder(ch)
        self.assertIn("Name         main\n", self.frame())      # 名前にはフォルダ名が入る
        self.screen.handle_adder("\x15")
        self.screen.handle_adder("\n")
        self.screen.handle_adder("\t")
        self.assertIn("Set the Primary folder first", self.frame())

    def test_edit_and_detail_use_the_same_folder_order(self):
        self.assertIn("# Primary folder (one required)\n   ~/main\n"
                      " # Additional folders (optional)\n   1  src\n   2  ~/shared files", self.frame())
        self.screen.start_edit(self.screen.group()[0])
        text = self.frame()
        self.assertIn("Edit project", text)
        self.assertIn("Primary folder (one required)\n   ~/main", text)
        self.assertIn("   1  src\n   2  ~/shared files\n   + Add folder", text)
        labels = ["Name ", "Primary folder", "Additional folders", "Add folder", "Description ", "Model "]
        self.assertEqual(sorted(labels, key=text.index), labels)
        for _ in range(4):
            self.screen.handle_adder(curses.KEY_DOWN)
        self.assertIn("Enter: save", self.frame())
        order = []
        for _ in range(3):
            self.screen.handle_adder(curses.KEY_DOWN)
            order.append(self.screen.adder["field"])
        self.assertEqual(order, [tui.F_DESC, tui.F_MODEL, tui.F_MODEL])
        for _ in range(9):
            self.screen.handle_adder(curses.KEY_UP)
        self.assertEqual(self.screen.adder["field"], tui.F_NAME)

    def test_long_paths_and_many_subfolders(self):
        main = str(self.home / ("長い名前" * 15 + "main-folder"))
        subs = ["directory-" + str(i) for i in range(30)] + ["nested/" * 12 + "last-folder"]
        Path(main).mkdir()
        project = data.Project("long", main, subs)
        lines = data.project_lines(project, width=41)
        self.assertTrue(lines[2].endswith("main-folder"))
        self.assertEqual(lines[3], "# Additional folders (optional)")
        self.assertIn(data.short_path(main), lines)
        self.assertIn(subs[-1], lines)
        self.screen.start_edit(data.Item("project", ("project", "long"), project=project))
        self.assertIn("main-folder", self.frame())
        for _ in range(32):
            self.screen.handle_adder(curses.KEY_DOWN)
        self.assertIn("last-folder_", self.frame())
        self.screen.handle_adder(curses.KEY_DOWN)
        self.assertIn("Add folder", self.frame())
