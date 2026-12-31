"""session handoff: 指示文の保存、起動の行、二重起動の防止、起動しなかったとき。何も起動せず、打ち込む行と記録を見る。"""
import argparse
from contextlib import closing
import json
import os
from pathlib import Path
import shlex
import tempfile
import unittest
from unittest.mock import patch
from uuid import uuid4

from meme_workflow import cli, codex_threads, data, handoffs, sessions, store, tui

CALLER = str(uuid4())
PROMPT = "目的: it's \"壊れない\" $(touch marker) `x` \\ ;\n\n# 事実\n" + "長い文。" * 3000 + "\n最後の行\n"


class Handoff(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(dir="/tmp")
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name).resolve()
        self.root, self.other, self.outside = self.home / "demo", self.home / "other", self.home / "out"
        self.sub = self.root / "it's sub"
        for folder in (self.sub, self.other, self.outside, self.home / "sessions"):
            folder.mkdir(parents=True)
        self.installed = {"claude", "tmux"}         # 有ることにするコマンド。実物も代役も置かない
        for patcher in (patch.dict(os.environ, {
                "HOME": str(self.home), "MEME_WORKFLOW_CLAUDE_HOME": str(self.home), "PATH": str(self.home),
                "CLAUDE_CODE_SESSION_ID": CALLER}, clear=True),
                patch.object(handoffs.shutil, "which", side_effect=lambda name: name if name in self.installed else None)):
            patcher.start()
            self.addCleanup(patcher.stop)
        data.projects_path().write_text(json.dumps({"projects": [
            dict(name="demo", root=str(self.root), default_model="fable"), dict(name="other", root=str(self.other))]}))
        self.live(CALLER, self.sub)
        self.opened, self.starts = [], True

    def live(self, sid, cwd, **more):
        (self.home / "sessions" / (sid + ".json")).write_text(json.dumps(
            dict(dict(sessionId=sid, pid=os.getpid(), cwd=str(cwd), name="呼んだ側", status="idle"), **more)))

    def open_window(self, group, cwd, command="", product=""):
        """tui.open_window の代わり。starts が真なら、すぐにセッションとして登録する。"""
        self.opened.append((group, cwd, command))
        if self.starts and not product:
            words = shlex.split(command)
            self.live(words[words.index("--session-id") + 1], cwd)
        return "%7"

    def handoff(self, body=PROMPT, title="集計の直し", request="r1", **options):
        (self.home / "prompt").write_text(body, encoding="utf-8")
        args = argparse.Namespace(**dict(dict(title=title, prompt_file=str(self.home / "prompt"), prompt=None, project=None, cwd=None,
                                              model=None, request_id=request), **options))
        with patch.object(tui, "open_window", self.open_window), closing(store.connect()) as db:
            return handoffs.handoff(db, args)

    def fails(self, code, text="", **options):
        with self.assertRaises(store.Error) as caught:
            self.handoff(**options)
        self.assertEqual(caught.exception.code, code)
        self.assertIn(text, str(caught.exception))
        return caught.exception

    def rows(self):
        with closing(store.connect()) as db:
            return [dict(r) for r in db.execute("SELECT * FROM handoffs")]

    def test_saves_the_instructions_and_types_one_short_line(self):
        data.note_path(CALLER).parent.mkdir()
        data.note_path(CALLER).write_text("# 目的\n元の目的\n")
        result = self.handoff()
        path = store.state_dir() / "handoffs" / (result["session_id"] + ".md")
        self.assertEqual(result, dict(session_id=result["session_id"], title="集計の直し", project="demo", cwd=str(self.sub),
                                      model=None, pane="%7", state="started", source_session=CALLER, prompt_file=str(path)))
        text = path.read_text(encoding="utf-8")
        self.assertTrue(text.endswith("# 依頼\n\n" + PROMPT))
        head = text[:text.index("# 依頼")]
        for part in (CALLER, "元の目的", str(data.note_path(CALLER)), "ユーザへの報告と質問は、このセッションで直接行う"):
            self.assertIn(part, head)
        self.assertEqual((path.stat().st_mode & 0o777, path.parent.stat().st_mode & 0o777), (0o600, 0o700))
        (group, cwd, line), = self.opened
        self.assertEqual((group, cwd), ("demo", str(self.sub)))
        self.assertNotIn("\n", line)
        self.assertLess(len(line.encode()), 1024)           # 端末が1行として受け取れる長さ
        words = shlex.split(line)
        self.assertEqual(words[words.index("claude") + 1:], [
            "引き継ぎ: %s を読んで、そこに書かれた依頼を始めてください" % path,
            "--session-id", result["session_id"], *data.guide_args(), "--model", "fable"])
        self.assertNotIn("marker", line)                    # 依頼文は打ち込まない

    def test_command_line(self):
        with patch.object(tui, "open_window", self.open_window), patch("builtins.print") as out:
            (self.home / "p").write_text("依頼")
            self.assertEqual(cli.main(["session", "handoff", "--title", "題", "--prompt-file", str(self.home / "p"), "--model",
                                       "opus", "--request-id", "x", "--json"]), 0)
            reply = json.loads(out.call_args[0][0])
            self.assertEqual((reply["ok"], reply["data"]["title"], reply["data"]["model"]), (True, "題", "opus"))
            self.assertIn("--model opus", self.opened[0][2])
            for missing in ("--title", "--prompt-file", "--request-id"):
                argv = ["session", "handoff", "--title", "t", "--prompt-file", str(self.home / "p"), "--request-id", "y"]
                at = argv.index(missing)
                self.assertEqual(cli.main(argv[:at] + argv[at + 2:] + ["--json"]), 2)
        self.assertEqual(len(self.opened), 1)

    def test_still_starting_then_registered(self):
        self.starts = False
        pane = lambda *a: "%7 1" if a[0] == "display-message" else "Do you trust this folder?\n"
        with patch.object(handoffs, "WAIT", 0), patch.object(sessions, "tmux", side_effect=pane) as tmux:
            error = self.fails("timeout", "Do you trust this folder?")
            self.assertTrue(error.retryable)
            self.assertNotIn("kill-pane", str(tmux.call_args_list))
            self.live(self.rows()[0]["id"], self.sub)
            self.assertEqual(self.handoff()["state"], "started")       # 同じ ID で、続きを待てる
        self.assertEqual(len(self.opened), 1)

    def test_called_from_codex(self):
        """Codex の会話から呼ぶと Codex で始める。ID は起動してから分かる。Claude Code と同じ形で答える。"""
        codex, new = ("01a2b0b7-%s-72c3-9e4f-da849947025a" % n for n in ("224a", "224b"))
        del os.environ["CLAUDE_CODE_SESSION_ID"]
        self.fails("unavailable", "Executable not found: codex", **self.calling(codex))
        self.installed.add("codex")
        (self.home / "codex/thread-writer-locks").mkdir(parents=True)
        (self.home / "codex/thread-writer-locks" / (new + ".lock")).touch()
        shown = iter(["zsh|", "codex|~", "codex|%s... | Working" % new[:29]])
        with patch.object(codex_threads, "tmux", side_effect=lambda *a: next(shown) if "%7" in a else ""), \
                patch.object(handoffs, "ended", return_value=""), patch.object(handoffs.time, "sleep"):
            result = self.handoff(model="gpt-6.2-sol", **self.calling(codex))
            again = self.handoff(model="gpt-6.2-sol", **self.calling(codex))
        self.assertEqual({k: result[k] for k in ("session_id", "state", "project", "cwd", "source_session")},
                         dict(session_id=new, state="started", project="(other)", cwd=str(self.other), source_session=codex))
        self.assertEqual((again, len(self.opened)), (result, 1))
        self.assertIn(codex, Path(result["prompt_file"]).read_text())
        name, prompt, *options = shlex.split(self.opened[0][2])
        self.assertEqual((name, prompt), ("codex", "引き継ぎ: %s を読んで、そこに書かれた依頼を始めてください" % result["prompt_file"]))
        self.assertEqual(options[-2:], ["--model", "gpt-6.2-sol"])
        with closing(store.connect()) as db:
            self.assertEqual(handoffs.titles(db), {new: "集計の直し"})

    def calling(self, sid):
        """Codex の会話 sid から呼ぶ。場所は other。"""
        os.environ.update(CODEX_SESSION_ID=sid, CODEX_THREAD_ID=sid)
        return dict(cwd=str(self.other))

    def test_selection_stays_when_a_session_is_added(self):
        """行を選んでいないとき、作業中の親だけの Project に待機中のセッションが増えても、右の行は変わらない。"""
        def pane(number):
            return data.TmuxPane("mw-demo", number, 0, "%%%d" % number, "claude", str(self.root), False, 80, 24)
        self.live(CALLER, self.root, status="busy", tmux="x:@0.%1")
        with patch.object(tui, "list_panes", return_value=[pane(1), pane(2)]), patch.object(tui, "tmux", return_value=""):
            screen = tui.Screen(None)
            screen.reload()
            self.assertEqual((screen.ws, screen.inner, screen.target_pane()), ("demo", {}, "%1"))
            added = str(uuid4())
            self.live(added, self.root, tmux="x:@0.%2")
            screen.reload()
            self.assertEqual([c.row.session_id for c in screen.group()[1]], [added, CALLER])     # 並びは待機中が先
            self.assertEqual((screen.ws, screen.level, screen.target_pane()), ("demo", tui.PROJECTS, "%1"))
            (self.home / "sessions" / (CALLER + ".json")).unlink()
            screen.reload()
            self.assertEqual(screen.target_pane(), "%2")       # 見ていた行が無くなれば、残った行


if __name__ == "__main__":
    unittest.main()
