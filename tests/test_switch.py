"""行を移した後の、右のペインの切り替え。時間ではなく、呼ばれた回数と tmux を起動した回数で確かめる。"""
from concurrent.futures import ThreadPoolExecutor
import curses
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import threading
import time
import unittest
from unittest.mock import DEFAULT, Mock, patch

import test_original_tui
from meme_workflow import data, reads, tui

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
        self.replace(tui, "manager_visible", return_value=True)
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

    def test_split_panes_are_adopted_before_the_switch(self):
        """入れ替えた後だと、分けたペインが移った先の会話のものになる。"""
        events = []
        self.replace(self.screen, "adopt_strays", side_effect=lambda ui: events.append("adopt"))
        self.slot.show.side_effect = lambda pane: events.append(pane)
        self.press_only("G", WAIT)
        self.assertEqual(events, ["adopt", "%3"])

    def test_keys_work_before_the_list_is_read(self):
        """起動では、キーを割り当て、画面を出してから、一覧を読む。読む前の画面に「無い」とは書かない。"""
        events = []
        self.replace(self.screen, "label", side_effect=lambda ui: events.append("keys"))
        self.reload.side_effect = lambda: events.append(self.window.text)
        self.screen.groups, self.screen.ws = [], None
        self.screen.recall = lambda: setattr(self.screen, "ws", "main") or setattr(self.screen, "level", tui.SESSIONS) or True
        self.screen.take_over()
        self.assertEqual((events[0], len(events)), ("keys", 2))
        self.assertIn("SESSIONS", events[1])
        self.assertNotRegex(events[1], "No (projects|sessions)")

    def test_place_is_read_again_before_hiding(self):
        """まとめて読んだ後に、利用者が管理画面へ戻ってきた。"""
        self.replace(tui, "manager_visible", side_effect=[False, True])
        self.screen.look(Mock(full=False, answers={}))
        self.slot.restore.assert_not_called()

    def background(self, during=lambda: None, **build):
        """一覧の見直しを裏で始め、読んでいる間に during を行ってから、答えを受け取らせる。"""
        self.screen.ticks, self.screen.reading = tui.RELOAD_TICKS - 1, None
        started, go = threading.Event(), threading.Event()
        self.addCleanup(go.set)
        build = build or dict(return_value=self.rows + [data.Row("00000000-0000-0000-0000-000000000004", "idle", name="New",
                                                                 cwd=str(self.main), pane="%2")])

        def slow(*_):
            started.set()
            go.wait(5)
            return DEFAULT
        with patch.object(tui, "raw_panes", return_value=self.panes, side_effect=slow), patch.object(data, "build_rows", **build):
            self.screen.tick()
            self.assertTrue(started.wait(5))
            first = self.screen.reading
            self.screen.tick()                      # 終わるまでは、待たずに戻り、2つ目も始めない
            self.assertIs(self.screen.reading, first)
            during()
            go.set()
            first.join(5)
            self.screen.tick()
            test_original_tui.finish(self.screen)
            if self.screen.reading is None and self.screen.due:
                self.screen.read_ahead()
            again = self.screen.reading
            if again is not None:
                again.join(5)
        return again

    def names(self):
        return [c.row.name for _, children in self.screen.groups for c in children if c.row is not None]

    def test_list_is_read_in_the_background(self):
        self.assertIsNone(self.background())
        self.assertIn("New", self.names())
        self.reload.assert_not_called()

    def test_answer_is_dropped_when_keys_came_while_reading(self):
        def keys():
            self.window.keys = iter("Gh")
            with patch.object(self.screen, "reload"), patch.object(self.screen, "label"):
                self.assertRaises(StopIteration, self.screen.run)
        self.assertIsNotNone(self.background(keys))         # 捨てて、読み直している
        self.assertNotIn("New", self.names())
        self.assertEqual((self.screen.target_pane(), self.screen.all_ended), ("%3", True))
        self.screen.tick()                                  # 読み直した答えは使う
        test_original_tui.finish(self.screen)
        self.assertIn("New", self.names())
        self.assertEqual((self.screen.target_pane(), self.screen.all_ended), ("%3", True))

    def test_waits_are_short_only_while_something_is_pending(self):
        """行を移した後の切り替えと記録、裏の読み取りの答え待ち、何も無いときの順。どの後でも tick は進む。"""
        with patch.object(tui, "raw_panes", return_value=self.panes), patch.object(tui, "RELOAD_TICKS", 99):
            real = self.screen.read_ahead

            def read():
                real()
                self.screen.reading.join(5)
            self.replace(self.screen, "read_ahead", side_effect=read)
            self.press_only("G", *[WAIT] * 4)
        short, long = tui.MOVED_MS, tui.TICK_MS
        self.assertEqual(self.window.waits[1:], [short, long, short, long, short])
        self.assertEqual(self.screen.ticks, 1)

    def test_pressing_h_does_not_read_in_the_input_thread(self):
        with patch.object(tui, "raw_panes", return_value=self.panes):
            self.press_only("h")
            self.assertTrue(self.screen.due)
            self.screen.read_ahead()                    # run が、次の入力を待つ前に始める
            self.screen.reading.join(5)
            self.screen.tick()
            test_original_tui.finish(self.screen)
        self.assertEqual((self.screen.due, self.screen.all_ended), (False, True))
        self.assertEqual(data.build_rows.call_args.args, (True,))

    def test_list_stays_when_reading_fails(self):
        before = self.names()
        self.background(side_effect=OSError("unreadable"))
        self.assertEqual((self.names(), self.screen.message), (before, "unreadable"))
        with patch.object(tui, "raw_panes", return_value=[]), patch.object(tui, "list_panes", return_value=[]):
            self.screen.tick()
            self.screen.reading.join(5)
            self.screen.tick()
            test_original_tui.finish(self.screen)
        self.assertEqual(self.names(), before)

    # --- 裏の処理の途中に押したキー ---

    def until(self, check):
        """check が真になるまで、キー入力の無い時間を過ごす。"""
        end = time.monotonic() + 5
        while not check():
            self.assertLess(time.monotonic(), end)
            time.sleep(0.001)
            yield WAIT

    def play(self, keys):
        with patch.object(self.screen, "label"), patch.object(tui, "raw_panes", return_value=self.panes):
            self.window.keys = keys
            self.assertRaises(StopIteration, self.screen.run)

    def idle(self):
        return not test_original_tui.busy(self.screen) and self.screen.reading is None and not self.screen.moved

    def test_rows_passed_during_a_switch_are_skipped(self):
        go, shown, drawn = threading.Event(), [], []
        self.addCleanup(go.set)

        def show(pane, *_):
            shown.append(pane)
            go.wait(5)
        self.slot.show.side_effect = show

        def keys():
            yield "j"
            yield from self.until(lambda: shown)
            for key in "jjkjj":                       # 切り替えの途中でも、すぐ受け取って描く
                yield key
                drawn.append((self.screen.ws, self.screen.level))
                self.assertEqual(len(shown), 1)
            go.set()
            yield from self.until(lambda: len(shown) > 1 and self.idle())
        self.play(keys())
        self.assertEqual(drawn[0], ("other", tui.PROJECTS))
        self.assertEqual((shown[0], set(shown[1:])), ("%1", {self.screen.target_pane()}))
        self.assertEqual(self.screen.target_pane(), "%3")

    def closing(self, keys, exits=lambda: None):
        """閉じている間に keys を行う。(閉じた会話の並び) を返す。"""
        self.go, closed = threading.Event(), []
        self.addCleanup(self.go.set)
        with patch.object(tui, "close_session", side_effect=lambda row: closed.append(row.name) or True), \
                patch.object(tui, "wait_exit", side_effect=lambda *_: (self.go.wait(5), exits())):
            self.play(keys(closed))
        return closed

    def test_same_row_is_not_closed_twice(self):
        def ended():
            self.live.state, self.live.pane = "ended", ""

        def keys(closed):
            yield from "jxy"
            yield from self.until(lambda: closed)
            yield from "xy"                            # 同じ行。結果が一覧に出るまで待たせる
            self.assertIsNone(self.screen.confirm)
            self.go.set()
            yield from self.until(self.idle)
        self.assertEqual(self.closing(keys, ended), ["Review"])

    def test_row_that_went_away_does_not_pass_the_key_to_another(self):
        def keys(closed):
            yield from "jxy"
            yield from self.until(lambda: closed)
            yield from "xy"
            self.go.set()
            yield from self.until(self.idle)
            self.assertEqual((self.screen.confirm, self.screen.message), (None, "Cancelled"))
        self.assertEqual(self.closing(keys, lambda: self.rows.remove(self.live)), ["Review"])

    def test_keys_held_behind_another_do_not_reach_another_row(self):
        """最初の y も待たされたとき。後ろの x y は、閉じた行に打ったもので、次に選ばれた行のものではない。"""
        def keys(closed):
            yield from "jx"
            wait = threading.Event()
            self.addCleanup(wait.set)
            self.assertIsNone(self.screen.work)
            self.screen.begin(lambda _: wait.wait(5), lambda _: None)
            yield from "yxy"
            self.assertEqual(closed, [])
            wait.set()
            yield from self.until(lambda: closed)
            self.go.set()
            yield from self.until(self.idle)
            self.assertEqual((self.screen.confirm, self.screen.message), (None, "Cancelled"))
        self.assertEqual(self.closing(keys, lambda: self.rows.remove(self.live)), ["Review"])

    def test_other_row_can_be_chosen_while_closing(self):
        def keys(closed):
            yield from "jxy"
            yield from self.until(lambda: closed)
            yield from "Gx"
            self.assertEqual(self.screen.target_pane(), "%3")
            self.assertIn("Far", self.screen.message)
            self.go.set()
            yield from self.until(lambda: self.screen.op is None and self.idle())
            self.assertIn('Close Claude Code session "Far"', self.screen.message)      # 問いの文を、前の結果で消さない
            yield "n"
            yield from self.until(lambda: "Closed" in self.screen.message)
        self.assertEqual(self.closing(keys), ["Review"])

    def test_no_prompt_opens_before_a_rotated_session_takes_the_focus(self):
        """R で閉じるのを待つ間に入力欄を開くと、続きの文字が、右に出た新しいセッションに入る。"""
        def keys(closed):
            yield from "jR1"
            yield from self.until(lambda: closed)
            yield "N"
            self.assertIsNone(self.screen.adder)
            self.launch.assert_not_called()
            self.go.set()
            yield from self.until(lambda: self.launch.called and self.idle())
        with patch.object(data, "pid_alive", return_value=False):
            self.assertEqual(self.closing(keys), ["Review"])
        self.launch.assert_called_once()

    def test_moving_a_session_does_not_pull_back_the_selection(self):
        go = threading.Event()
        self.addCleanup(go.set)

        def keys():
            yield from "jm2"
            yield from self.until(lambda: self.screen.task)
            yield "G"
            go.set()
            yield from self.until(lambda: self.screen.op is None and self.idle())
        with patch.object(data, "assign_project", side_effect=lambda *_: (go.wait(5), "other")[1]) as assign:
            self.play(keys())
        assign.assert_called_once()
        self.assertEqual((self.screen.target_pane(), self.screen.message), ("%3", 'Moved to "other"'))

    def test_nothing_is_borrowed_after_the_end(self):
        """終了の処理が右を戻した後に、待っていた切り替えが動き出しても、借りない。"""
        with patch.object(tui.threading, "main_thread", return_value=Mock(is_alive=lambda: False)):
            self.screen.move_right()
            self.screen.look(Mock(full=False, answers={}))
        self.slot.show.assert_not_called()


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

    def test_two_runs_and_records_match(self):
        """準備に時間がかかるので、1つのサーバーで続けて確かめる。ペインを終わらせるのは最後。"""
        for pane in (self.a, self.b, self.a, "", self.c):
            with self.subTest(pane=pane):
                self.assertLessEqual(self.runs(pane), 2)
                self.check(pane)
        self.assertEqual(self.runs(self.c), 0)
        self.assertFalse(self.slot.moved)

        def stop(number):
            """number 番目のコマンドを失敗させる。"""
            def change(real, args):
                ends = [i for i, arg in enumerate((*args, ";")) if arg == ";"]
                start = ends[number - 1] + 1 if number else 0
                return real(*args[:start], "has-session", "-t", "=missing", *args[ends[number]:])
            return change
        for number in range(4):
            with self.subTest("送信が途中で止まる", number=number):
                self.slot.show(self.a)
                self.broken(self.b, stop(number))
                self.check(self.b)

        with self.subTest("tmux は行ったが、結果を受け取れない"):     # 直後の読み取りもできなければ、次の切り替えで直る
            self.slot.show(self.a)
            self.broken(self.b, lambda real, args: real(*args) and False)
            self.check(self.b)
            with patch.object(tui, "raw_panes", return_value=[]), patch.object(tui, "option", return_value=""):
                self.broken(self.a, lambda real, args: real(*args) and False)
            self.slot.show(self.c)
            self.check(self.c)

        def vanish(pane):
            def change(real, args):
                tui.tmux("kill-pane", "-t", pane)
                return real(*args)
            return change
        with self.subTest("読み取った直後に、出すペインか、返すペインが終わる"):
            self.slot.show(self.a)
            self.broken(self.b, vanish(self.b))               # 2つ目の swap-pane で止まる
            self.check("")
            self.slot.show(self.a)
            self.broken(self.c, vanish(self.a))               # 1つ目の swap-pane で止まる
            self.assertEqual((self.homes().get(self.c), self.slot.borrowed, tui.option("@mw_borrowed")),
                             (tui.MANAGER, self.c, self.c))
            self.assertEqual(self.homes()[self.placeholder], "c")

    def test_the_rest_is_sent_after_a_failure(self):
        tui.send_all([("set-option", "-t", "=a:", "@one", "1"), ("kill-pane", "-t", "%99"), ("set-option", "-t", "=a:", "@two", "2")])
        self.assertEqual(tui.tmux("show-options", "-v", "-t", "=a:", "@two").strip(), "2")

    def test_size_is_kept(self):
        """meme-workflow の裏の窓は右の枠と同じ大きさにそろえ、出し入れで会話の大きさを変えない。"""
        def size(pane):
            return tui.tmux("display-message", "-p", "-t", pane, "#{pane_width} #{pane_height}").strip()
        x, y = self.window("mw-x"), self.window("mw-y")
        for width in ("200", "150"):
            tui.tmux("resize-window", "-t", self.ui, "-x", width, "-y", "40")
            self.slot.show(x)
            self.slot.show(y)              # x も y も、ここまでに枠の大きさになる
            frame = size(y)
            for pane in (x, y, "", x):
                with self.subTest(width=width, pane=pane):
                    self.assertLessEqual(self.runs(pane), 2)
                    self.assertEqual((size(x), size(y)), (frame, frame))
        new = tui.open_window("x", "/")
        self.assertEqual(size(new), frame)
        tui.tmux("resize-window", "-t", self.ui, "-x", "180", "-y", "45")
        frame = size(x)                    # 借りている間に枠が変わってから、元の場所へ戻す
        self.slot.restore()
        self.assertEqual(size(x), frame)
        self.assertEqual(tui.tmux("show-options", "-wv", "-t", x, "window-size"), "")       # 端末に映せば、その大きさに合う
        before = size(self.a)
        self.slot.show(self.a)
        self.assertEqual(size(self.placeholder), before)       # 利用者の窓は変えない

    def test_the_end_waits_for_the_switch(self):
        """切り替えの途中で終了しても、終わってから戻す。"""
        real, started, go = tui.send, threading.Event(), threading.Event()

        def send(steps):
            started.set()
            go.wait(5)
            return real(steps)

        def switch():
            with tui.RIGHT:
                self.slot.show(self.a)
        with patch.object(tui, "send", side_effect=send):
            worker = threading.Thread(target=switch)
            worker.start()
            started.wait(5)
            threading.Timer(0.1, go.set).start()
            self.slot.restore()
            worker.join(5)
        self.check("")

    def test_entering_takes_two_runs(self):
        with patch.object(tui.subprocess, "run", wraps=subprocess.run) as run:
            self.slot.show(self.a, True)
            self.assertTrue(self.slot.focus())
        self.assertEqual(run.call_count, 2)
        self.check(self.a)
        self.assertTrue(self.slot.focused())

    def test_reads_are_sent_together(self):
        def look():
            with reads.together("test"):
                return tui.raw_panes(), tui.option("@mw_borrowed")

        def count(action):
            with patch.object(tui.subprocess, "run", wraps=subprocess.run) as run:
                return action(), run.call_count
        first = look()
        self.assertEqual(count(look), (first, 1))
        tui.set_option("@mw_borrowed", "%9")                 # 前の回の答えは使わない
        self.assertEqual(look()[1], "%9")

        def change():
            with reads.together("test"):
                tui.set_option("@mw_borrowed", "%8")         # 書いた後は、読み直す
                return tui.option("@mw_borrowed")
        self.assertEqual(change(), "%8")

        def focused():
            with reads.together("focus"):
                self.slot.borrowed = self.placeholder
                before = self.slot.focused()
            with reads.together("focus"):                    # まとめて読んだ後に、利用者が右へ移る
                subprocess.run(["tmux", "select-pane", "-t", self.placeholder], check=True)
                return before, self.slot.focused()
        self.assertEqual(focused(), (False, True))

        def gone():
            with reads.together("gone"):
                return tui.tmux("display-message", "-p", "-t", "=c:", "#{pane_id}").strip(), len(tui.raw_panes())
        gone()
        tui.tmux("kill-session", "-t", "=c")                 # 対象が無くなり、まとめた送信が途中で止まる
        self.assertEqual(gone(), ("", 4))

        look()
        with reads.together("test"), ThreadPoolExecutor(1) as other:      # ほかのスレッドには渡さない
            self.assertIsNone(other.submit(reads.answer, ("list-panes", "-a", "-F", data.PANE_FORMAT)).result())
            self.assertIsNotNone(reads.answer(("list-panes", "-a", "-F", data.PANE_FORMAT)))


if __name__ == "__main__":
    unittest.main()
