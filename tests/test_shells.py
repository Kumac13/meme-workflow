"""Claude Code が終わった窓を閉じるか残すか。本物の fish と、使い捨ての tmux サーバーで確かめる。"""
import guard
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
import unittest
from unittest.mock import patch

from meme_workflow import shells, tui

FISH, TMUX = shutil.which("fish"), shutil.which("tmux")


class Judge(unittest.TestCase):
    def test_idle(self):
        for command, extra, idle in (
                ("-fish", {}, True), ("/opt/homebrew/bin/fish", {}, True), ("bash -l", {}, True),
                ("fish serve.fish", {}, False), ("bash -c while true; do :; done", {}, False), ("python3 x.py", {}, False),
                ("-fish", {11: (10, "??", "server")}, False),          # 端末を離れた子
                ("-fish", {11: (1, "ttys001", "server")}, False),      # 親の変わったプロセス
                ("-fish", {11: (1, "ttys002", "server")}, True),
                ("-fish", {11: (1, "ttys001", "caffeinate -i -t 300")}, True),     # 強制終了した Claude Code の残り
                ("-fish", {11: (10, "ttys001", "caffeinate -i make")}, False)):
            with self.subTest(command=command, extra=extra):
                self.assertEqual(shells.is_idle({10: (1, "ttys001", command), **extra}, 10), idle)
        self.assertFalse(shells.is_idle({}, 10))
        # 端末の分からないプロセスどうしは、同じ端末として扱わない
        self.assertEqual(shells.others({10: (1, "??", "-fish"), 11: (1, "??", "x")}, 10), [])
        # 自分と、自分が動かした ps は数えない
        self.assertEqual(shells.others({10: (1, "t", "-fish"), 11: (10, "t", "me"), 12: (11, "t", "ps")}, 10, 11), [])

    def test_unreadable_state_keeps_the_pane(self):
        with patch.object(shells, "processes", return_value={}), patch.object(shells, "SETTLE", 0):
            self.assertFalse(shells.settled(10))
        table = {10: (1, "t", "-fish")}
        with patch.object(shells, "processes", return_value=table), patch.object(shells, "typed_ahead", return_value=True):
            self.assertFalse(shells.settled(10))

    def test_window_vanishing_while_opening(self):
        """最後の窓が閉じて tmux セッションが消えるのと重なっても、窓を作れる。"""
        def tmux(*args):
            return "%7\n" if args[0] == "new-session" else ""
        with patch.object(tui, "tmux", side_effect=tmux), patch.object(tui, "tmux_ok", return_value=True):
            self.assertEqual(tui.open_window("demo", "/"), "%7")

    def test_borrowed_pane_vanishing_while_returning(self):
        """戻す直前に借りたペインが消えても、置き場を管理画面へ戻す。"""
        slot = object.__new__(tui.Slot)
        slot.placeholder, slot.ui, slot.borrowed = "%9", "%0", "%1"
        panes = [tui.data.TmuxPane(s, 0, 0, p, "sh", "/", True, 80, 24)
                 for s, p in ((tui.MANAGER, "%0"), (tui.MANAGER, "%1"), ("mw-a", "%9"))]
        with patch.object(tui, "option", return_value="%0"), patch.object(tui, "raw_panes", return_value=panes), \
                patch.object(tui, "set_option"), patch.object(tui, "tmux_ok", return_value=False), \
                patch.object(tui, "side_panes", return_value=(set(), {})), \
                patch.object(tui, "tmux") as tmux:
            slot.restore()
        tmux.assert_called_once_with("move-pane", "-d", "-h", "-s", "%9", "-t", "%0")
        self.assertTrue(slot.moved)


@unittest.skipUnless(FISH and TMUX, "needs fish and tmux")
class Window(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name).resolve()
        for folder in ("bin", ".config/fish"):
            (self.home / folder).mkdir(parents=True)
        wrapper = self.home / "bin/tmux"
        wrapper.write_text('#!/bin/sh\nexec "%s" -S "%s/socket" -f /dev/null "$@"\n' % (TMUX, self.home))
        wrapper.chmod(0o755)
        (self.home / ".config/fish/config.fish").write_text(
            # ログインシェルが /etc/paths の分を PATH の前に足し、本物の claude が先に見つかるのを防ぐ
            "set -gx PATH '%s/bin' /usr/bin /bin\n" % self.home +
            "set -g fish_greeting\nfunction fish_prompt; echo 'PROMPT> '; end\n"
            "function claude; echo CLAUDE; $argv; end\n")
        env = patch.dict(os.environ, dict(HOME=str(self.home), PATH="%s/bin:/usr/bin:/bin" % self.home, SHELL=FISH,
                                          TERM="xterm-256color", LANG="en_US.UTF-8"), clear=True)
        env.start()
        self.addCleanup(env.stop)
        self.addCleanup(subprocess.run, ["tmux", "kill-server"], capture_output=True)
        subprocess.run(["tmux", "new-session", "-d", "-s", "user", "-x", "200", "-y", "40"], check=True)

    def until(self, check):
        end = time.time() + 10
        while not check():
            if time.time() > end:
                self.fail(tui.tmux("capture-pane", "-p", "-t", self.pane))
            time.sleep(.05)

    def screen(self):
        return tui.tmux("capture-pane", "-p", "-J", "-t", self.pane)

    def alive(self):
        return self.pane in tui.tmux("list-panes", "-a", "-F", "#{pane_id}").split()

    def tag(self):
        return tui.tmux("display-message", "-p", "-t", self.pane, "#{@mw_pane}").strip()

    def keys(self, *keys):
        tui.tmux("send-keys", "-t", self.pane, *keys)

    def open(self, program, started="started 1"):
        self.pane = tui.open_window("demo", str(self.home), "claude " + program)
        self.until(lambda: "\nCLAUDE" in "\n" + self.screen())
        if started:
            tui.mark_pane(self.pane, "starting", started)
            self.assertEqual(self.tag(), started)

    def test_closes_after_any_end(self):
        for program, end in (("cat", ("C-d",)), ("sh -c 'read x; kill -KILL $$'", ("Enter",)),
                             ("sh -c 'read x; exit 3'", ("Enter",))):
            with self.subTest(program=program):
                self.open(program)
                self.keys(*end)
                self.until(lambda: not self.alive())
        self.assertNotIn("mw-demo", tui.tmux("list-sessions", "-F", "#{session_name}").split())
        now = "started %d" % time.time()
        self.open("cat", now)                                    # 起動してすぐでも、正常に終われば閉じる
        self.keys("C-d")
        self.until(lambda: not self.alive())
        self.open("sh -c 'read x; exit 143'", now)               # x と R
        tui.mark_pane(self.pane, "started", "closing")
        self.keys("Enter")
        self.until(lambda: not self.alive())

    def test_failed_start_stays_readable(self):
        for registered in (False, True):                         # 登録の直後に落ちたものも、起動の失敗
            with self.subTest(registered=registered):
                started = "started %d" % time.time() if registered else None
                self.open("sh -c 'read x; echo BROKEN; exit 3'", started)
                self.keys("Enter")
                self.until(lambda: "PROMPT>" in self.screen().partition("This shell stays open")[2])
                self.assertIn("BROKEN", self.screen())
                self.assertEqual(self.tag(), "failed")

    def test_running_process_keeps_the_pane(self):
        self.open("sh -c 'sleep 60 & read x'")
        self.keys("Enter")
        self.until(lambda: self.tag() == "kept")
        self.assertTrue(self.alive())
        self.assertNotIn(self.pane, tui.idle_panes())            # 動いているものがあるので、a で出せる

    def test_suspended_claude_keeps_the_pane_for_good(self):
        self.open("sleep 5")
        self.keys("C-z")
        self.until(lambda: self.tag() == "kept")
        self.keys("fg", "Enter")                                 # 利用者がシェルを使い始めた
        self.until(lambda: "Send job" in self.screen())
        self.until(lambda: self.pane in tui.idle_panes())
        self.assertTrue(self.alive())

    def test_next_line_typed_by_the_user_keeps_the_pane(self):
        self.open("sh -c 'sleep 1'")
        self.keys("echo MINE", "Enter")
        self.until(lambda: "\nMINE" in self.screen())
        self.assertEqual((self.alive(), self.tag()), (True, "kept"))

    def test_leftover_replies_of_the_terminal_do_not_keep_the_pane(self):
        self.open("sh -c 'sleep 1'")
        self.keys("-l", "\x1b[O")                                # 改行の無い、端末からの知らせの残り
        self.until(lambda: not self.alive())

    def test_other_shells_are_never_closed(self):
        self.pane = tui.open_window("demo", str(self.home))
        self.assertEqual(self.tag(), "shell")
        line = "claude true; " + tui.cleanup_command(self.pane)
        user = tui.tmux("list-panes", "-t", "=user:", "-F", "#{pane_id}").strip()
        for pane in (self.pane, user):                           # 履歴から同じ行を実行しても閉じない
            self.pane = pane
            self.keys("-l", line + "; echo DONE")
            self.keys("Enter")
            self.until(lambda: "\nDONE" in self.screen())
            self.assertTrue(self.alive())
        self.until(lambda: list(tui.idle_panes()) == [user])     # s のシェルは、一覧から隠す対象にならない
