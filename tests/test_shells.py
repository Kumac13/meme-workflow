"""Claude Code が終わった窓を閉じるか残すか。tmux の答えを差し替え、判断する関数を直接呼ぶ。"""
from contextlib import redirect_stdout
import io
import os
import time
import unittest
from unittest.mock import patch

from meme_workflow import shells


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
                (now, "0", {}, ["kill-pane", "kept"]), ("started 1", "137", {}, ["kill-pane", "kept"]),
                ("closing", "143", {}, ["kill-pane", "kept"]),                     # x と R
                ("started 1", "0", dict(child=True), ["kept"]),                    # 残った子か、C-z で止めた Claude Code
                ("kept", "0", {}, []), ("shell", "0", {}, []), ("", "0", {}, []),  # 履歴から同じ行を実行しても閉じない
                ("started 1", "0", dict(shell=os.getpid()), [])):
            with self.subTest(tag=tag, status=status, **more):
                self.assertEqual(self.end(tag, status, **more), changes)


if __name__ == "__main__":
    unittest.main()
