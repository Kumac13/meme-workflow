"""一覧の画面が、どの操作の後も、全部描き直した画面と同じになるか。本物の curses と、使い捨ての tmux サーバーで確かめる。"""
import guard
from contextlib import contextmanager
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

from meme_workflow import tui

ROOT, TMUX = Path(__file__).resolve().parents[1], shutil.which("tmux")
# 一覧の Python が最初に読む。HOME にファイルを置くと、次のことをする。済むとファイルを消す
#   full: 画面を消して、全部描き直す / settle: 届いたキーを処理し終えるのを待つ
#   busy: 消えるまで、キーも大きさの知らせも受け取らない(一覧の見直しに時間がかかっている状態)
HOOK = '''
import curses, os, time
from pathlib import Path
home, wrapper = Path(os.environ["HOME"]), curses.wrapper
class Window:
    def __init__(self, window): self.window = window
    def __getattr__(self, name): return getattr(self.window, name)
    def refresh(self):
        full = (home / "full").exists()
        if full: self.window.clearok(True)
        self.window.refresh()
        if full: (home / "full").unlink()
    def get_wch(self):
        if (home / "busy").exists():
            (home / "waiting").touch()
            while (home / "busy").exists(): time.sleep(.02)
            raise curses.error("busy")     # 見直しの後と同じく、受け取る前に描く
        try:
            return self.window.get_wch()
        except curses.error:
            if (home / "settle").exists(): (home / "settle").unlink()
            raise
def start(run):
    import meme_workflow
    (home / "code").write_text(meme_workflow.__file__)
    wrapper(lambda window: run(Window(window)))
curses.wrapper = start
'''
WIDTH, HEIGHT = 214, 119


@unittest.skipUnless(TMUX, "needs tmux")
class Redraw(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(dir="/tmp")
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name).resolve()
        for folder in ("bin", "hook", "config/session-notes", "config/sessions", "one", "two"):
            (self.home / folder).mkdir(parents=True)
        wrapper = self.home / "bin/tmux"
        wrapper.write_text('#!/bin/sh\nexec "%s" -S "%s/socket" -f /dev/null "$@"\n' % (TMUX, self.home))
        wrapper.chmod(0o755)
        (self.home / "hook/sitecustomize.py").write_text(HOOK)
        projects = ", ".join('{"name": "%s", "root": "%s"}' % (n, self.home / n) for n in ("one", "two"))
        (self.home / "config/projects.json").write_text('{"version": 1, "projects": [%s]}' % projects)
        for n in range(16):
            body = "".join("# 見出し%d の %d\n" % (n, i) if i % 7 == 0 else "\n" if i % 5 == 0 else
                           " " * (i % 3) + ("架空の会話%dの、%d行目の説明を書いた文。" % (n, i)) * (1 + i * (n + 1) % 4) + "\n"
                           for i in range(90))
            (self.home / ("config/session-notes/%08d-0000-4000-8000-000000000000.md" % n)).write_text(
                "---\ntask: %d\nstatus: 実装\ncwd: %s\n---\n# 目的\n架空の会話%dの目的を、一覧の右端を越える長さの、全角の文字だけで書いたもの。幅が変わると途中で切れる\n%s"
                % (n, self.home / ("one" if n % 2 else "two"), n, body))
        env = patch.dict(os.environ, dict(
            HOME=str(self.home), PATH="%s/bin:/usr/bin:/bin" % self.home, SHELL="/bin/sh", TERM="xterm-256color",
            LANG="en_US.UTF-8", PYTHONPATH="%s:%s" % (self.home / "hook", ROOT),
            MEME_WORKFLOW_CLAUDE_HOME=str(self.home / "config")), clear=True)
        env.start()
        self.addCleanup(env.stop)
        self.addCleanup(subprocess.run, ["tmux", "kill-server"], capture_output=True)
        tui.tmux("new-session", "-d", "-s", "user", "-x", str(WIDTH), "-y", str(HEIGHT))
        tui.tmux("set-option", "-g", "default-size", "%dx%d" % (WIDTH, HEIGHT))
        tui.tmux("set-option", "-g", "window-size", "manual")
        self.assertTrue(tui.prepare_manager())
        self.ui = tui.option("@mw_ui")
        self.until(lambda: "PROJECTS" in self.screen())
        self.assertEqual(Path((self.home / "code").read_text()), ROOT / "meme_workflow/__init__.py")
        self.until(lambda: tui.tmux("display-message", "-p", "-t", self.ui, "#{pane_width}").strip() == "53")
        time.sleep(.6)
        self.ask("settle")

    def until(self, check):
        end = time.time() + 30
        while not check():
            if time.time() > end:
                self.fail(self.screen())
            time.sleep(.02)

    def screen(self):
        return tui.tmux("capture-pane", "-p", "-t", self.ui)

    def ask(self, name):
        (self.home / name).touch()
        self.until(lambda: not (self.home / name).exists())
        time.sleep(.05)                     # 書いた内容が tmux に届くのを待つ

    def same(self, label):
        """いまの画面を、全部描き直した画面と比べる。"""
        self.ask("settle")
        now = self.screen().split("\n")
        self.ask("full")
        right = self.screen().split("\n")
        wrong = [(i, a, b) for i, (a, b) in enumerate(zip(now, right)) if a.rstrip() != b.rstrip()]
        with self.subTest(label):
            self.assertEqual((len(wrong), wrong[:3]), (0, []))

    def press(self, key):
        before = self.screen()
        tui.tmux("send-keys", "-t", self.ui, key)
        self.until(lambda: self.screen() != before)

    def resize(self, width=WIDTH, height=HEIGHT):
        tui.tmux("resize-window", "-t", "=%s:" % tui.MANAGER, "-x", str(width), "-y", str(height))
        time.sleep(.4)                      # tmux は、大きさの変化を 0.25 秒ずつまとめて知らせる

    @contextmanager
    def busy(self):
        """この間、一覧はキーも大きさの知らせも受け取らない。"""
        (self.home / "waiting").unlink(missing_ok=True)
        (self.home / "busy").touch()
        self.until((self.home / "waiting").exists)
        yield
        (self.home / "busy").unlink()
        time.sleep(.2)

    def test_keys(self):
        self.press("Enter")
        self.same("Project の中へ")
        for key in ("j", "h", "j", "J", "J", "K", "C-d", "j", "h", "F11", "j", "F12"):
            self.press(key)
            self.same(key)

    def test_size(self):
        for key in ("Enter", "h", "j", "j"):
            self.press(key)
        for size in ((WIDTH, 59), (WIDTH, HEIGHT), (120, HEIGHT), (WIDTH, HEIGHT), (120, 59), (WIDTH, HEIGHT)):
            self.resize(*size)
            self.same(size)
            self.press("j")
            self.same("%s の後の j" % (size,))

    def test_narrower_list(self):
        """右端にまたがる全角文字を curses が書くと、tmux は次の行の先頭へ折り返す(macOS に付属の curses で起きる)。"""
        self.press("Enter")
        for width in (86, 53, 87, 44):
            with self.busy():
                tui.tmux("resize-pane", "-t", self.ui, "-x", str(width))
                time.sleep(.4)
            self.same("一覧の幅 %d" % width)
            self.press("j")
            self.same("一覧の幅 %d の後の j" % width)

    def test_size_restored_while_busy(self):
        """大きさが元に戻っていると、curses は画面が変わったことに気付かない。"""
        for key in ("Enter", "h", "j"):
            self.press(key)
        for size, keys in (((WIDTH, HEIGHT - 1), ("", "j")), ((WIDTH, 59), ("", "h", "J", "F11")), ((120, 59), ("", "K"))):
            for key in keys:
                with self.busy():
                    self.resize(*size)
                    self.resize()
                    if key:
                        tui.tmux("send-keys", "-t", self.ui, key)
                self.same("%s から戻した後の %s" % (size, key or "同じ内容"))


if __name__ == "__main__":
    unittest.main()
