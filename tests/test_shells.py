"""Claude Code が終わった窓を閉じるか残すか。本物の fish と、使い捨ての tmux サーバーで確かめる。"""
import guard
from contextlib import redirect_stdout
import io
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

from meme_workflow import shells, tui

ROOT = Path(__file__).resolve().parents[1]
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


class End(unittest.TestCase):
    def end(self, tag, status, child=False, shell=None):
        """片付けのコマンドを動かし、tmux への変更だけを返す。"""
        shell, changes = shell or os.getppid(), []

        def tmux(*args):
            if args[0] == "display-message":
                return "2 1 mw-demo" if "session_windows" in args[-1] else ("%d %s" % (shell, tag)).strip()
            if args[0] in ("kill-pane", "set-option"):
                changes.append(args[0] if args[0] == "kill-pane" else args[-1])
            return ""

        table = {shell: (1, "t", "-fish"), **({1: (shell, "t", "server")} if child else {})}
        with patch.dict(os.environ, TMUX_PANE="%1"), patch.object(shells, "tmux", tmux), \
                patch.object(shells, "processes", return_value=table), patch.object(shells, "SETTLE", 0), \
                patch.object(shells, "typed_ahead", return_value=False), redirect_stdout(io.StringIO()) as out:
            shells.main(status)
        self.assertEqual("This shell stays open" in out.getvalue(), changes == ["failed"])
        return changes

    def test_which_panes_are_closed(self):
        now = "started %d" % time.time()
        for tag, status, more, changes in (
                ("starting", "3", {}, ["failed"]), (now, "3", {}, ["failed"]),     # 登録の直後に落ちたものも、起動の失敗
                (now, "0", {}, ["kill-pane", "kept"]),
                ("started 1", "0", dict(child=True), ["kept"]),                    # 残った子か、C-z で止めた Claude Code
                ("kept", "0", {}, []), ("shell", "0", {}, []), ("", "0", {}, []),  # 履歴から同じ行を実行しても閉じない
                ("started 1", "0", dict(shell=os.getpid()), [])):
            with self.subTest(tag=tag, status=status, **more):
                self.assertEqual(self.end(tag, status, **more), changes)

    def test_next_line_typed_by_the_user(self):
        code = "import sys; sys.path.insert(0, sys.argv[1]); from meme_workflow import shells; print(shells.typed_ahead())"
        for text, typed in ((b"echo MINE\n", True), (b"\x1b[O", False)):          # 改行の無いものは、端末からの知らせの残り
            with self.subTest(text):
                user, terminal = os.openpty()
                self.addCleanup(os.close, user)
                self.addCleanup(os.close, terminal)
                os.write(user, text)
                out = subprocess.run([sys.executable, "-I", "-c", code, str(ROOT)], stdin=terminal, check=True,
                                     capture_output=True, text=True).stdout
                self.assertEqual(out, "%s\n" % typed)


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

    def test_closes_after_an_abnormal_end(self):
        pane = tui.open_window("demo", str(self.home), "claude sh -c 'read x; kill -KILL $$'")
        self.until(pane, lambda: "\nCLAUDE" in "\n" + tui.tmux("capture-pane", "-p", "-J", "-t", pane))
        tui.mark_pane(pane, "starting", "started 1")
        self.assertEqual(tui.tmux("display-message", "-p", "-t", pane, "#{@mw_pane}").strip(), "started 1")
        tui.tmux("send-keys", "-t", pane, "Enter")
        self.until(pane, lambda: pane not in tui.tmux("list-panes", "-a", "-F", "#{pane_id}").split())

    def until(self, pane, check):
        end = time.time() + 10
        while not check():
            if time.time() > end:
                self.fail(tui.tmux("capture-pane", "-p", "-t", pane))
            time.sleep(.05)
