"""行を移した後の、右のペインの切り替え。時間ではなく、呼ばれた回数と tmux を起動した回数で確かめる。"""
import curses
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import test_original_tui
from meme_workflow import data, tui

TMUX = shutil.which("tmux")
WAIT = object()        # キー入力の代わりに置くと、そこで待ちが時間切れになる


class Window(test_original_tui.Terminal):
    def __init__(self):
        self.wait, self.waits = tui.TICK_MS, []

    def get_wch(self):
        self.waits.append(self.wait)       # この入力を待つ長さ
        ch = next(self.keys)
        if ch is WAIT:
            raise curses.error("no input")
        return ch


class Follow(unittest.TestCase):
    replace, press = test_original_tui.OriginalScreen.replace, test_original_tui.OriginalScreen.press

    def setUp(self):
        test_original_tui.OriginalScreen.setUp(self)
        self.window = self.screen.scr = Window()
        self.panes.append(data.TmuxPane("demo", 0, 3, "%3", "sh", str(self.home / "other"), False, 80, 24))
        self.rows.append(data.Row("00000000-0000-0000-0000-000000000003", "idle", name="Far",
                                  cwd=str(self.home / "other"), pane="%3"))
        self.visible = self.replace(tui, "manager_visible", return_value=True)
        self.press()
        self.window.waits.clear()
        self.reload = self.replace(self.screen, "reload", wraps=self.screen.reload)
        self.bind = self.replace(self.screen, "bind")
        self.slot = self.screen.slot

    def press_only(self, *keys):
        """run の始めの reload を除いて、keys の間に起きたことだけを数える。"""
        with patch.object(self.screen, "label"):
            self.press(*keys)
        self.assertEqual(self.reload.call_count, 1)
        self.bind.assert_not_called()

    def shown(self):
        return [c.args[0] for c in self.slot.show.call_args_list]

    def test_first_timeout_after_a_move_only_switches(self):
        self.screen.ticks = tui.RELOAD_TICKS - 1         # 次の tick なら reload する
        self.press_only("G", "k", WAIT)
        self.assertEqual((self.shown(), self.screen.ticks), (["%3"], tui.RELOAD_TICKS - 1))
        self.assertEqual(self.window.waits, [tui.TICK_MS, tui.MOVED_MS, tui.MOVED_MS, tui.TICK_MS])
        self.press(WAIT)
        self.assertEqual((self.screen.ticks, self.reload.call_count), (tui.RELOAD_TICKS, 3))   # 次からは、いつもの見直し

    def test_only_the_last_row_of_a_run_is_shown(self):
        self.press_only("j", "j", "j", WAIT)
        self.assertEqual(self.shown(), ["%3"])
        self.slot.show.reset_mock()
        self.reload.reset_mock()
        self.press_only(tui.NEXT_KEY, tui.NEXT_KEY, WAIT)              # 一覧での C-j も同じ
        self.assertEqual(self.shown(), ["%1"])

    def test_the_wait_stays_long_when_nothing_moved(self):
        self.press_only("k", "J", "\n", "q")
        self.assertEqual(set(self.window.waits), {tui.TICK_MS})

    def test_not_switched_while_closing_or_hidden(self):
        self.press_only("j", "x", WAIT)
        self.assertIsNotNone(self.screen.confirm)
        self.slot.show.assert_not_called()
        self.press("n")
        self.reload.reset_mock()
        self.visible.return_value = False
        self.press_only("G", WAIT)
        self.slot.show.assert_not_called()
        self.slot.restore.assert_not_called()

    def test_split_panes_are_adopted_before_the_switch(self):
        """入れ替えた後だと、分けたペインが移った先の会話のものになる。"""
        events = []
        self.replace(self.screen, "adopt_strays", side_effect=lambda ui: events.append("adopt"))
        self.slot.show.side_effect = lambda pane: events.append(pane)
        self.press_only("G", "k", WAIT)
        self.assertEqual(events, ["adopt", "%3"])


@unittest.skipUnless(TMUX, "needs tmux")
class Swap(unittest.TestCase):
    """使い捨ての tmux サーバーで、本物のペインを入れ替える。"""

    def setUp(self):
        temp = tempfile.TemporaryDirectory(dir="/tmp")
        self.addCleanup(temp.cleanup)
        home = Path(temp.name).resolve()
        wrapper = home / "tmux"
        wrapper.write_text('#!/bin/sh\nexec "%s" -S "%s/socket" -f /dev/null "$@"\n' % (TMUX, home))
        wrapper.chmod(0o755)
        env = patch.dict(os.environ, dict(HOME=str(home), PATH="%s:/usr/bin:/bin" % home, SHELL="/bin/sh",
                                          LANG="en_US.UTF-8", TERM="xterm-256color"), clear=True)
        env.start()
        self.addCleanup(env.stop)
        self.addCleanup(tui.tmux, "kill-server")
        self.ui = self.window(tui.MANAGER)
        self.placeholder = tui.tmux("split-window", "-h", "-d", "-t", self.ui, "-P", "-F", "#{pane_id}", "exec cat").strip()
        self.a, self.b, self.c = (self.window(name) for name in "abc")
        for name, value in (("@mw_ui", self.ui), ("@mw_placeholder", self.placeholder), ("@mw_borrowed", "")):
            tui.set_option(name, value)
        self.slot = tui.Slot()

    def window(self, session):
        return tui.tmux("new-session", "-d", "-s", session, "-x", "200", "-y", "50", "-P", "-F", "#{pane_id}", "exec cat").strip()

    def homes(self):
        return {p.pane_id: p.session for p in tui.raw_panes()}

    def check(self, right):
        """right だけが右に出ていて、ほかは元の場所にあり、記録もそのとおり。"""
        want = {self.ui: tui.MANAGER, self.placeholder: tui.MANAGER, self.a: "a", self.b: "b", self.c: "c"}
        if right:
            want[self.placeholder], want[right] = want[right], tui.MANAGER
        homes = self.homes()
        self.assertEqual(homes, {pane: home for pane, home in want.items() if pane in homes})
        self.assertIn(self.placeholder, homes)
        self.assertEqual((self.slot.borrowed, tui.option("@mw_borrowed")), (right, right))

    def runs(self, pane):
        """pane を出すまでに tmux を起動した回数。"""
        with patch.object(tui.subprocess, "run", wraps=subprocess.run) as run:
            self.slot.show(pane)
        return run.call_count

    def test_two_runs_without_side_panes(self):
        for pane in (self.a, self.b, self.a, "", self.c):
            with self.subTest(pane=pane):
                self.assertLessEqual(self.runs(pane), 2)
                self.check(pane)
        self.assertEqual(self.runs(self.c), 0)
        self.assertFalse(self.slot.moved)

    def test_side_panes_still_follow_their_session(self):
        self.slot.show(self.a)
        side = self.slot.open_side("shell", "-v", "/", "shell", ("cat",))
        self.assertTrue(side)
        self.slot.show(self.b)
        self.assertEqual(self.homes()[side], tui.SIDES)
        self.assertLessEqual(self.runs(self.c), 2)            # 裏にあるだけなら、関わらない
        self.slot.show(self.a)
        self.assertEqual((self.homes()[side], self.homes()[self.a]), (tui.MANAGER, tui.MANAGER))
        self.assertEqual((self.slot.borrowed, tui.option("@mw_borrowed")), (self.a, self.a))

    def broken(self, pane, change):
        """まとめた送信だけを、change を通してから行う。"""
        real, sent = tui.tmux_ok, []

        def send(*args):
            if ";" not in args:
                return real(*args)
            sent.append(args)
            return change(real, args)
        with patch.object(tui, "tmux_ok", side_effect=send):
            self.slot.show(pane)
        self.assertEqual(len(sent), 1)

    def test_records_match_when_a_pane_vanishes(self):
        """読み取った直後に、返すペインか、出すペインが終わる。"""
        def vanish(pane):
            def change(real, args):
                tui.tmux("kill-pane", "-t", pane)
                return real(*args)
            return change
        self.slot.show(self.a)
        self.broken(self.b, vanish(self.b))                   # 2つ目の swap-pane で止まる
        self.check("")
        self.slot.show(self.a)
        self.broken(self.c, vanish(self.a))                   # 1つ目の swap-pane で止まる
        self.assertEqual((self.homes().get(self.c), self.slot.borrowed, tui.option("@mw_borrowed")),
                         (tui.MANAGER, self.c, self.c))
        self.assertEqual(self.homes()[self.placeholder], "c")

    def test_records_match_wherever_the_send_stops(self):
        def stop(number):
            """number 番目のコマンドを失敗させる。"""
            def change(real, args):
                ends = [i for i, arg in enumerate((*args, ";")) if arg == ";"]
                start = ends[number - 1] + 1 if number else 0
                return real(*args[:start], "has-session", "-t", "=missing", *args[ends[number]:])
            return change
        for number in range(4):
            with self.subTest(number=number):
                self.slot.show(self.a)
                self.broken(self.b, stop(number))
                self.check(self.b)

    def test_records_match_after_an_unreadable_result(self):
        """tmux は行ったが、結果を受け取れなかった。直後の読み取りもできなければ、次の切り替えで直る。"""
        self.slot.show(self.a)
        self.broken(self.b, lambda real, args: real(*args) and False)
        self.check(self.b)
        with patch.object(tui, "raw_panes", return_value=[]), patch.object(tui, "option", return_value=""):
            self.broken(self.a, lambda real, args: real(*args) and False)
        self.slot.show(self.c)
        self.check(self.c)

    def test_borrowed_pane_that_ended(self):
        self.slot.show(self.a)
        tui.tmux("kill-pane", "-t", self.a)
        self.slot.show(self.b)
        self.check(self.b)


if __name__ == "__main__":
    unittest.main()
