"""会話の隣にペインを開くキー。本物のペインの動きは、通しテスト(sides / side_folders / outside)で確かめる。"""
import guard
import curses
import unittest
from types import SimpleNamespace
from unittest.mock import patch

import test_original_tui
from meme_workflow import checkouts, tui


class SideKeys(unittest.TestCase):
    replace, press = test_original_tui.OriginalScreen.replace, test_original_tui.OriginalScreen.press

    def setUp(self):
        test_original_tui.OriginalScreen.setUp(self)
        self.window.text = ""
        self.slot = self.screen.slot
        self.slot.borrowed, self.slot.open_side.return_value = "%1", "%8"
        self.requests = self.replace(tui, "take_requests", return_value=[])
        self.sides = self.replace(tui, "side_panes", return_value=(set(), {}))
        self.notify = self.replace(tui, "notify")
        self.latest = self.replace(checkouts, "latest", return_value="")
        self.find = self.replace(checkouts, "find", side_effect=lambda folder: checkouts.Checkout(folder, folder, "main", ""))
        self.files = self.replace(checkouts, "changed_files", return_value=[])
        self.replace(tui.shutil, "which", side_effect=lambda name: "/bin/" + name)

    def ask(self, *requests):
        self.requests.return_value = list(requests)
        return self.press(tui.OPEN_KEY)

    def opened(self):
        """開いたもの。(種類, 向き, フォルダ, コマンド)"""
        calls = [c.args for c in self.slot.open_side.call_args_list]
        self.slot.open_side.reset_mock()
        return [(kind, flag, folder, tuple(command)) for kind, flag, folder, _, command in calls]

    def test_each_key(self):
        main = str(self.main)
        self.files.return_value = ["a b.py"]
        for key, call in (("t", ("tig", "", main, ("/bin/tig", "status"))), ("s", ("shell", "-v", main, ())),
                          ("v", ("shell", "-h", main, ())), ("e", ("vim", "", main, ("/bin/vim", "--", main + "/a b.py")))):
            with self.subTest(key=key):
                self.screen.level, self.screen.inside = tui.PROJECTS, False
                self.assertIn("INPUT", self.ask((key, "%0")))
                self.assertEqual((self.opened(), self.screen.back_level), ([call], tui.PROJECTS))
        self.launch.assert_not_called()

    def test_plain_letters_do_nothing(self):
        for level in ("q", "\n"):
            self.press(level)
            frame = self.press("s", "t", "v")
            self.assertEqual((self.opened(), self.screen.picker, self.screen.message), ([], None, ""))
            self.assertIn("prefix then h/j/k/l: move", frame)
            self.assertNotIn("[: copy", frame)                   # 一覧では効かない
            self.assertIn("prefix then t: tig, e: vim, s/v: shell", frame)
        self.press("i")
        for text in ("prefix then t: tig, e: vim, s/v: shell", "prefix then q: close tig/vim/shell",
                     "prefix then h/j/k/l: move, [: copy"):
            self.assertIn(text, self.window.text)

    def test_folder_order(self):
        main, one = str(self.main), str(self.main / "src")
        shell, tig = (tui.Side(tui.MANAGER, "%1", kind, "-h", True, str(self.main / "scripts")) for kind in ("shell", "tig"))
        self.sides.return_value = (set(), {"%5": shell, "%6": tig})
        self.latest.return_value = one
        self.ask(("t", "%5"))                                    # 隣のシェルの中
        self.assertEqual([c[2] for c in self.opened()], [str(self.main / "scripts")])
        self.latest.assert_not_called()
        for key in "tsv":                                        # tig の中、会話の中、一覧
            for origin in ("%6", "%1", "%0"):
                self.ask((key, origin))
                self.assertEqual([c[2] for c in self.opened()], [one])
        self.latest.assert_called_with(self.sid)
        self.latest.return_value = ""
        self.ask(("t", "%1"))
        self.assertEqual([c[2] for c in self.opened()], [main])

    def test_not_a_repository(self):
        self.find.side_effect = None
        self.find.return_value = None
        for key in "te":
            self.assertIn("Not a git repository", self.ask((key, "%0")))
            self.assertEqual(self.opened(), [])
        self.ask(("s", "%0"))
        self.assertEqual([c[0] for c in self.opened()], ["shell"])

    def test_messages_when_nothing_opens(self):
        self.assertIn("No changed files in main", self.ask(("e", "%0")))
        self.files.return_value = None
        self.assertIn("Could not read", self.ask(("e", "%0")))
        self.slot.open_side.return_value = ""
        self.assertIn("Could not open a pane", self.ask(("t", "%0")))
        self.opened()
        with patch.object(tui.shutil, "which", return_value=None):
            self.assertIn("tig is not installed", self.ask(("t", "%0")))
        self.press("G")
        self.assertIn("No running session", self.ask(("t", "%0")))
        self.assertEqual(self.opened(), [])

    def test_reason_is_shown_where_the_user_is(self):
        self.ask(("e", "%0"))
        self.notify.assert_not_called()                          # 一覧にいれば、左の下だけ
        self.slot.focused.return_value = True
        for prepare, reason in ((lambda: None, "No changed files in main"),
                                (lambda: self.find.configure_mock(side_effect=None, return_value=None), "Not a git repository")):
            prepare()
            self.assertIn(reason, self.ask(("e", "%1")))
            self.notify.assert_called_once_with(reason)
            self.notify.reset_mock()

    def test_choosing_again(self):
        """選ぶ画面を出したまま、もう一度押すと、そのキーの動きをする。"""
        self.files.return_value = ["a.py", "b.py"]
        self.slot.focused.return_value = True
        self.assertIn("Open in vim", self.ask(("e", "%1")))
        self.slot.focused.return_value = False
        self.slot.focus.side_effect = lambda: setattr(self.slot.focused, "return_value", True) or True
        self.ask(("s", "%0"))
        self.assertEqual(([c[:2] for c in self.opened()], self.screen.chooser), ([("shell", "-v")], None))
        self.ask(("e", "%1"))
        self.slot.focused.return_value = False
        self.assertIn("1/2", self.ask(("e", "%0")))
        self.slot.focus.reset_mock()
        self.press("\x1b")
        self.slot.focus.assert_called_once_with()                # 最初に右で押したので、やめると右へ戻る

    def test_choosing_a_file(self):
        self.files.return_value = ["dir/file%02d.py" % i for i in range(60)] + ["bad\nname"]
        self.slot.focused.return_value = True
        self.assertIn("Open in vim   main   1/61", self.ask(("e", "%1")))
        self.tmux.assert_any_call("select-pane", "-t", self.slot.ui)
        self.assertEqual(self.screen.level, self.screen.back_level)
        self.assertIn("file59.py", self.press("G", "k"))         # 画面より多くても、選んでいる行が見える
        self.assertIn("bad?name", self.press("j", "j"))
        for keys in (("g", curses.KEY_DOWN, "\n"), ("0", "s", "2")):      # 番号でも選べる
            self.press(*keys)
            self.assertEqual(self.opened()[0][3], ("/bin/vim", "--", str(self.main / "dir/file01.py")))
            self.ask(("e", "%1"))
        self.press("q")
        self.ask(("e", "%1"))
        self.slot.focus.reset_mock()
        self.press("\x1b")
        self.assertEqual((self.screen.chooser, self.opened()), (None, []))
        self.slot.focus.assert_called_once_with()                # 会話の中に居たので、そこへ戻る

    def test_next_project_while_choosing(self):
        self.files.return_value = ["a.py", "b.py"]
        for ch, step in ((tui.NEXT_KEY, 1), (tui.PREV_KEY, -1)):
            with self.subTest(step=step), patch.object(self.screen, "switch_project") as switch:
                self.ask(("e", "%0"))
                self.assertIsNotNone(self.screen.chooser)
                self.press(ch)
                self.assertIsNone(self.screen.chooser)
                switch.assert_called_once_with(step)
        self.assertEqual(self.opened(), [])

    def test_ignored_while_answering(self):
        self.press("\n", "x")
        self.assertIn("Close Claude Code session", self.ask(("t", "%0")))        # 問いは消さない
        self.assertIsNotNone(self.screen.confirm)
        self.notify.assert_called_once_with("Waiting for y or n to close. Press n first")
        self.press("n")
        for key, doing in (("m", "Choosing where to move a session"), ("f", "Choosing a model"), ("N", "Editing a project"),
                           ("n", "Choosing what to start")):
            self.press(key)
            self.notify.reset_mock()
            self.ask(("t", "%0"))
            self.notify.assert_called_once_with(doing + ". Press Esc first")
            self.press("\x1b")
        self.notify.reset_mock()
        self.screen.picker = ("demo", [("a", "a"), ("b", "b")], None)
        self.ask(("t", "%0"))
        self.notify.assert_called_once_with("Choosing a folder for a new session. Press Esc first")
        self.assertEqual(self.opened(), [])

    def test_side_closed_while_looking(self):
        """ペインを調べている間に隣のペインが閉じても、よそのペインと間違えて幅を決め直さない。"""
        living = {"%0", "%1", "%8"}
        side = tui.Side(tui.MANAGER, "%1", "tig", "-h", True, str(self.main))

        def look(result):
            living.discard("%8")               # 1つ目を調べた直後に閉じる
            return result
        self.replace(tui, "raw_panes", side_effect=lambda: look(
            [SimpleNamespace(pane_id=p, session=tui.MANAGER, path=str(self.main)) for p in sorted(living)]))
        self.sides.side_effect = lambda: look((set(living), {"%8": side} if "%8" in living else {}))
        self.slot.placeholder, self.screen.window_size = "%2", 200
        self.screen.adopt_strays("%0")
        self.assertEqual(self.screen.window_size, 200)

    def test_session_ended_while_choosing(self):
        self.files.return_value = ["a.py", "b.py"]
        self.ask(("e", "%0"))
        self.slot.borrowed = "%2"
        self.assertIn("The session has ended", self.press("1"))
        self.assertEqual(self.opened(), [])


if __name__ == "__main__":
    unittest.main()
