"""担当のペインの文面。Claude Code の stream-json と Codex の --json の形のイベントを渡して確かめる。"""
import io
import threading
import unittest

from meme_workflow import view


def block(**kw):
    return dict(type="assistant", message={"role": "assistant", "content": [kw]},
                parent_tool_use_id=None, session_id="s")


def text(value):
    return block(type="text", text=value)


class ScreenCase(unittest.TestCase):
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


if __name__ == "__main__":
    unittest.main()
