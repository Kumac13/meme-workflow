"""Project form and detail presentation on the 44-column manager pane."""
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
        self.assertIn("プロジェクトを作成", text)
        self.assertNotIn("demo", text)
        self.assertNotIn("shared files", text)
        self.assertNotIn("PATH", text)
        self.assertNotIn("DIR", text)
        self.assertIn("メインフォルダ（必須・1つ）\n   ~/_", text)
        self.assertIn("サブフォルダ（任意・複数）", text)
        self.assertIn("1行に1件", text)
        self.assertIn("＋ フォルダを追加", text)
        self.assertIn("最後の空行で Enter を押すと保存", text)
        self.assertIn("Tab 補完", text)
        self.assertIn("Ctrl-u 消去", text)
        self.screen.handle_adder("\x15")
        for _ in range(4):
            self.screen.handle_adder("\n")
        self.screen.handle_adder("\t")
        self.assertIn("先にメインフォルダを指定してください", self.frame())

    def test_edit_and_detail_use_the_same_folder_order(self):
        self.assertIn("# メインフォルダ（必須・1つ）\n   ~/main\n"
                      " # サブフォルダ（任意・複数）\n   1  src\n   2  ~/shared files", self.frame())
        self.screen.start_edit(self.screen.group()[0])
        text = self.frame()
        self.assertIn("プロジェクトを編集", text)
        self.assertIn("メインフォルダ（必須・1つ）\n   ~/main", text)
        self.assertIn("   1  src\n   2  ~/shared files\n  ＋ フォルダを追加", text)
        for _ in range(5):
            self.screen.handle_adder(curses.KEY_DOWN)
        self.assertIn("Enter 保存", self.frame())

    def test_long_paths_and_many_subfolders(self):
        main = str(self.home / ("長い名前" * 15 + "main-folder"))
        subs = ["directory-" + str(i) for i in range(30)] + ["nested/" * 12 + "last-folder"]
        Path(main).mkdir()
        project = data.Project("long", main, subs)
        lines = data.project_lines(project, width=41)
        self.assertTrue(lines[2].endswith("main-folder"))
        self.assertEqual(lines[3], "# サブフォルダ（任意・複数）")
        self.assertIn(data.short_path(main), lines)
        self.assertIn(subs[-1], lines)
        self.screen.start_edit(data.Item("project", ("project", "long"), project=project))
        self.assertIn("main-folder", self.frame())
        for _ in range(33):
            self.screen.handle_adder(curses.KEY_DOWN)
        self.assertIn("last-folder_", self.frame())
        self.screen.handle_adder(curses.KEY_DOWN)
        self.assertIn("フォルダを追加", self.frame())
