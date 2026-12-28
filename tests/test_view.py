"""担当のペインの文面。Claude Code の stream-json と Codex の --json の形のイベントを渡して確かめる。"""
import guard
from datetime import datetime
import io
import json
import threading
import unittest
from unittest.mock import patch

from meme_workflow import view, workers

CWD = "/work/demo"


def block(**kw):
    return dict(type="assistant", message={"role": "assistant", "content": [kw]},
                parent_tool_use_id=None, session_id="s")


def text(value):
    return block(type="text", text=value)


def tool(id, name, **args):
    return block(type="tool_use", id=id, name=name, input=args)


def outcome(id, error=False, content="SECRET"):
    return dict(type="user", message={"role": "user", "content": [
        dict(tool_use_id=id, type="tool_result", content=content, is_error=error)]},
        parent_tool_use_id=None, session_id="s", tool_use_result={"stdout": "SECRET"})


class ViewCase(unittest.TestCase):
    def setUp(self):
        self.out, self.seconds = io.StringIO(), 0
        self.view = view.View(self.out, now=lambda: datetime(2026, 1, 2, 15, 52), clock=lambda: self.seconds)
        self.view.cwd = CWD

    def play(self, *events, provider="claude"):
        for event in events:
            self.view.event(provider, event)
        return self.out.getvalue()

    def test_head(self):
        self.view.head("題\x1b[31m赤", "inspect", "目的: 直す\n\n1. \x1b]0;x\x07調べる\n", "id-1", CWD)
        self.assertEqual(self.out.getvalue(), "\n".join([
            "題赤", "", "状態  作業中(終わると、いちばん下に結果が出る)", "権限  調査・検証(ファイルは変更しない)",
            "開始  2026-01-02 15:52", "", "── 依頼 " + "─" * 52, "", "目的: 直す", "", "1. 調べる", "", "ID id-1",
            "", "── 作業 " + "─" * 52, "", ""]))
        self.play(text("始める"), tool("1", "Read", file_path="a"))
        self.assertTrue(self.out.getvalue().endswith("─\n\n始める\n\n15:52  読む  a\n"))      # 空行は重ねない

    def test_work(self):
        shown = self.play(
            dict(type="system", subtype="init", cwd=CWD, session_id="s", tools=["Bash"]),
            block(type="thinking", thinking="SECRET", signature="x"),
            text("まず読む。\n\n- **表**"),
            tool("1", "Read", file_path=CWD + "/meme_workflow/tui.py"), outcome("1"),
            tool("2", "Bash", command="pytest", description="通しテスト3本を実行"), outcome("2", True),
            tool("3", "Bash", command="\n git status \nrm x"), tool("4", "Edit", file_path=CWD + "/README.md"),
            tool("5", "Grep", pattern="a b", path=CWD + "/src"), tool("6", "mcp__x__y"),
            dict(tool("7", "Read", file_path="/sub"), parent_tool_use_id="6"),
            dict(type="rate_limit_event", rate_limit_info={}), text(""))
        self.assertEqual(shown, "\n".join([
            "", "まず読む。", "", "- **表**", "", "15:52  読む  meme_workflow/tui.py", "15:52  コマンド  通しテスト3本を実行",
            "15:52  失敗  コマンド  通しテスト3本を実行", "15:52  コマンド  git status", "15:52  変更  README.md",
            "15:52  探す  a b (src)", "15:52  ツール  mcp__x__y", ""]))

    def test_details_fit_in_90_columns(self):
        shown = self.play(tool("1", "Bash", command="長" * 200), tool("2", "Write", file_path="/x/" + "d" * 200 + "/name.py"))
        for line in shown.splitlines():
            self.assertLessEqual(view.data.text_width(line), 90)
        self.assertIn("…", shown.splitlines()[0])
        self.assertTrue(shown.endswith("/name.py\n"))

    def ended(self, *args):
        self.seconds = 3723
        self.view.end(*args)
        return self.out.getvalue()

    def test_result_is_shown_once(self):
        self.play(text("報告の全文\n2行目"))
        self.assertEqual(self.ended("succeeded", None, "報告の全文\n2行目\n"),
                         "\n── 完了  所要 1時間02分03秒 " + "─" * 32 + "\n\n報告の全文\n2行目\n")

    def test_last_words_before_an_explicit_report_are_kept(self):
        self.play(text("報告しました"))
        shown = self.ended("succeeded", None, "本文")
        self.assertLess(shown.index("報告しました"), shown.index("── 完了"))
        self.assertTrue(shown.endswith("本文\n"))

    def test_question_hides_the_envelope(self):
        self.play(text('{"question":"どちら?"}'))
        shown = self.ended("waiting_input", None, "どちら?\nA か B")
        self.assertIn("── 質問  所要", shown)
        self.assertTrue(shown.endswith("\n\nどちら?\nA か B\n"))
        self.assertNotIn("{", shown)

    def test_failures(self):
        self.assertIn("次にすること  利用上限に達している。", self.ended("failed", "limit", None, workers.HINTS["limit"]))
        shown = self.ended("failed", "invalid_output")
        self.assertIn("理由  担当の CLI の出力を読み取れなかった。\n"
                      "次にすること  親が、変更が途中で残っていないかを担当に確かめさせてから、依頼を出し直す。\n", shown)
        shown = self.ended("failed", "new_code")
        self.assertIn("理由  原因を特定できなかった。", shown)
        self.assertNotIn("new_code", shown)
        self.assertTrue(self.ended("cancelled").rstrip("─\n ").endswith("── 停止  所要 1時間02分03秒"))

    def test_control_sequences(self):
        raw = "a\x1b[1;31mb\x1b]8;;http://x\x1b\\c\x1b]0;t\x07d\x1bPq\x1b\\e\x9b2Jf\x00\x08g\u202eh\r\ni\tj\rk\x1b(Bl\x1b]open\nm"
        self.assertEqual(view.clean(raw), "abcdefgh\ni    j\nkl\nm")
        self.assertNotIn("\x1b", self.play(text(raw), tool("1", "Bash", description="x\x1b[2J\ny"), tool("2", "Read")))
        self.assertIn("コマンド  x y\n", self.out.getvalue())

    def test_codex(self):
        def item(event, **kw):
            return dict(type="item." + event, item=kw)
        run = dict(id="i1", type="command_execution", command="/bin/zsh -lc 'git log\nx'", aggregated_output="SECRET")
        shown = self.play(
            dict(type="thread.started", thread_id="t"), dict(type="turn.started"),
            item("completed", id="i0", type="reasoning", text="SECRET"),
            item("started", **run, exit_code=None, status="in_progress"),
            item("completed", **run, exit_code=1, status="failed"),
            item("completed", id="i2", type="file_change", status="completed",
                 changes=[{"path": CWD + "/a.py", "kind": "update"}, {"path": "b.py", "kind": "add"}]),
            item("completed", id="i3", type="agent_message", text="終わり"),
            dict(type="turn.completed", usage={}), provider="codex")
        self.view.flush()
        self.assertEqual(shown + "\n終わり\n\n", self.out.getvalue())
        self.assertEqual(shown, "15:52  コマンド  git log\n15:52  失敗  コマンド  git log\n15:52  変更  a.py ほか1件\n")


class ScreenCase(unittest.TestCase):
    def test_broken_input_and_output_do_not_stop_the_caller(self):
        out = io.StringIO()
        screen = view.Screen(view.View(out))
        screen.start()
        for event in (None, 1, [], {}, {"type": "assistant"}, {"type": "assistant", "message": {"content": ["x", None]}},
                      block(type="tool_use", id=[], name=None, input="x"), tool("1", "Bash", command=5)):
            screen.show("event", "claude", event)
        screen.show("event", "claude", text("続く"))
        screen.close()
        self.assertFalse(screen.is_alive())
        screen.view.flush()
        self.assertIn("続く", out.getvalue())

        class Closed(io.StringIO):
            def write(self, _):
                raise OSError("closed")
        screen = view.Screen(view.View(Closed()))
        screen.start()
        screen.show("end", "succeeded", None, "x")
        screen.close()
        self.assertFalse(screen.is_alive())

    def test_blocked_terminal_does_not_block_the_caller(self):
        release = threading.Event()
        self.addCleanup(release.set)

        class Blocked(io.StringIO):
            def write(self, _):
                release.wait(10)
        screen = view.Screen(view.View(Blocked()))
        screen.start()
        screen.show("end", "succeeded", None, "x")
        for _ in range(100):
            screen.show("event", "claude", text("x"))
        screen.close(timeout=0.1)
        self.assertTrue(screen.is_alive())

    def test_text_appears_without_waiting_for_the_next_event(self):
        shown = threading.Event()

        class Out(io.StringIO):
            def flush(self):
                shown.set()
        screen = view.Screen(view.View(Out()))
        with patch.object(view, "HOLD", 0.05):
            screen.start()
            screen.show("event", "claude", text("考え中"))
            self.assertTrue(shown.wait(3))
        screen.close()


class Titles(unittest.TestCase):
    def test_headline(self):
        for title, prompt, expected in (
                (None, "目的: 右のペインを直す\n詳細", "右のペインを直す"), (None, "\n## 目的\n\n- **一覧**を直す", "一覧を直す"),
                (None, "目的\uff1aA", "A"), (None, "```\n---\n調べて", "調べて"), (None, "目的地を調べる", "目的地を調べる"),
                (" \n", "x", "x"), ("題\x1b[1m\nの", "x", "題 の"), (None, "---", None)):
            with self.subTest(prompt=prompt, title=title):
                self.assertEqual(workers.headline(title, prompt), expected)
        self.assertLessEqual(view.data.text_width(workers.headline(None, "長" * 200)), 80)


if __name__ == "__main__":
    unittest.main()
