"""Black-box key sequences from a1b5af0. Real pane tests: bash tests/e2e.sh."""
import curses
import json
import os
from contextlib import closing
from pathlib import Path
import shlex
import tempfile
import time
import unittest
from unittest.mock import Mock, patch

from meme_workflow import data, store, tui


def busy(screen):
    """裏の処理か、待たせているキーが残っているか。"""
    return screen.work or screen.task or screen.next or screen.held or screen.due


def finish(screen):
    """run を通さずに始めた裏の処理を、終わらせる。"""
    while screen.work or screen.task or screen.next:
        for work in (screen.work, screen.task):
            if work is not None:
                work.join(5)
        screen.collect()


class Terminal:
    """Drive the curses event loop and retain the text of the last frame."""

    size = (42, 72)
    screen = None

    def getmaxyx(self):
        return self.size

    def erase(self):
        self.lines = [""] * self.size[0]

    def addstr(self, y, x, value, attr):
        line = self.lines[y].ljust(x)
        self.lines[y] = line[:x] + value + line[x + len(value):]

    def refresh(self):
        self.text = "\n".join(line.rstrip() for line in self.lines)

    def timeout(self, ms):
        self.wait = ms

    def get_wch(self):
        try:
            return next(self.keys)
        except StopIteration:
            if self.screen is None or not busy(self.screen):
                raise
            time.sleep(0.001)                # 裏の処理の結果が出るまで待つ
            raise curses.error("no input") from None


class OriginalScreen(unittest.TestCase):
    def replace(self, obj, name, **kwargs):
        p = patch.object(obj, name, **kwargs)
        self.addCleanup(p.stop)
        return p.start()

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name).resolve()
        env = patch.dict(os.environ, dict(HOME=str(self.home), PATH=str(self.home),
                                         MEME_WORKFLOW_CLAUDE_HOME=str(self.home)), clear=True)
        env.start()
        self.addCleanup(env.stop)
        data.normalize_dir.cache_clear()
        self.addCleanup(data.normalize_dir.cache_clear)
        self.main = self.home / "main"
        for path in ("main/src/lib", "main/scripts", "other", "new/docs", "shared repo"):
            (self.home / path).mkdir(parents=True)
        self.config = self.home / "projects.json"
        self.config.write_text(json.dumps({"version": 1, "projects": [
            dict(name="main", root="~/main", description="Demo work", default_model="demo",
                 subdirs=["src", "~/shared repo"], custom=123),
            dict(name="other", root="~/other")]}))
        self.sid = "00000000-0000-0000-0000-000000000001"
        self.live = data.Row(self.sid, "busy", name="Review", cwd=str(self.main), pane="%1",
                             subagents=[data.Subagent("helper", "helper detail", False, 0)])
        self.rows = [self.live]
        self.panes = [data.TmuxPane("demo", 0, i, "%" + str(i), "sh", str(self.main), False,
                                    80, 24) for i in (1, 2)]
        self.replace(data, "build_rows", return_value=self.rows)
        self.replace(tui, "list_panes", return_value=self.panes)
        self.replace(curses, "color_pair", return_value=0)
        self.tmux = self.replace(tui, "tmux", return_value="")
        self.ok = self.replace(tui, "tmux_ok", return_value=True)
        self.window = Terminal()
        self.screen = tui.Screen(self.window)
        self.window.screen = self.screen
        self.screen.slot = Mock(ui="%0", borrowed="")
        self.replace(tui, "raw_panes", return_value=self.panes)
        self.screen.slot.focused.return_value = False
        self.launch = self.replace(self.screen, "launch")

    def press(self, *keys):
        self.window.keys = iter(keys)
        with self.assertRaises(StopIteration):
            self.screen.run()
        return self.window.text

    def test_list_levels_subagents_toggle_and_bounds(self):
        frame = self.press()
        for label in ("PROJECTS", "Demo work", "Review", "busy", "helper", "N: new project"):
            self.assertIn(label, frame)
        self.assertIn("SESSIONS", self.press("j"))
        self.assertEqual(self.screen.target_pane(), "%1")
        self.press(curses.KEY_DOWN)
        self.assertEqual((self.screen.ws, self.screen.level), ("other", tui.PROJECTS))
        self.assertIn("No sessions in other", self.press("\n"))
        self.assertIn("Nothing to open", self.press("i"))
        self.press(curses.KEY_UP, "q")
        self.assertEqual(self.screen.level, tui.PROJECTS)
        self.assertIn("No more rows", self.press("k"))
        self.press("G")
        self.assertEqual(self.screen.ws, "other")
        self.press("g", "a", "j", "j")
        self.assertEqual(self.screen.target_pane(), "%2")
        self.assertIn("No Claude Code session", self.window.text)
        self.press("a")
        self.assertNotIn(("main", ("pane", "%2")), self.screen.lines())
        self.rows.extend(data.Row(str(i), "ended", cwd=str(self.main)) for i in range(5))
        self.press("g")
        self.assertEqual(len(self.screen.lines()), 6)
        self.press("h")
        self.assertEqual(len(self.screen.lines()), 8)
        self.press("h")
        self.assertEqual(len(self.screen.lines()), 6)

    def delegate(self, *workers, status="idle", parent="%1"):
        """DB に Worker を置く。(ペイン, 状態, 起動した会話, 題, 会話の行を持つか) の並び。親は main の Review。"""
        self.live.state = "busy" if status == "busy" else "idle"
        self.replace(data, "load_live_sessions", return_value={self.sid: dict(
            sessionId=self.sid, pid=1, status=status, tmux="x:@0." + parent)})
        self.replace(tui.workers, "identity", side_effect=lambda row: row["state"])
        tags = []
        with closing(store.connect()) as db:
            db.execute("INSERT INTO projects(id,name,root) VALUES('p','main',?)", (str(self.main),))
            for pane, state, launcher, title, talks in workers:
                n = pane[1:]
                db.execute("INSERT INTO contexts(id,project_id,title) VALUES(?,'p',?)", ("c" + n, title))
                db.execute("INSERT INTO workers(id,context_id,project_id,cwd,provider,mode) "
                           "VALUES(?,?,'p',?,'claude','edit')", ("worker" + n, "c" + n, str(self.main)))
                db.execute("INSERT INTO dispatches(id,worker_id,context_id,request_id,digest,prompt,history_seq,"
                           "state,parent_session,pane) VALUES(?,?,?,'r','d','p',0,?,?,?)",
                           ("d" + n, "worker" + n, "c" + n, state, launcher, pane))
                tags.append(pane + " d" + n)
                self.panes.append(data.TmuxPane("mw-job", 0, int(n), pane, "python", str(self.main), False, 80, 24))
                if talks:
                    self.rows.append(data.Row("talk" + n, "busy", name="talk" + n, cwd=str(self.main), pane=pane,
                                              subagents=[data.Subagent("inner" + n, "", False, 0)]))
        self.replace(tui.sessions, "tmux", return_value="\n".join(tags))

    def listed(self, *keys):
        """一覧の main の行(字下げを含む)。"""
        lines = self.press(*keys).splitlines()
        return lines[1:next(i for i, line in enumerate(lines) if line.startswith(" other"))]

    def test_workers_are_listed_under_the_session_that_started_them(self):
        self.rows.append(data.Row("second", "idle", name="Second", cwd=str(self.main)))
        self.delegate(("%7", "running", self.sid, "Fix the\n list", False), ("%8", "running", self.sid, "With talk", True),
                      ("%9", "running", None, "Nobody", False), ("%10", "running", "elsewhere", "Not here", False))
        rows = self.listed()
        self.assertEqual([row.split("  running")[0].rstrip() for row in rows if "Second" not in row and "Review" not in row],
                         ["   ├ Fix the list", "   ├ With talk", "   └ helper detail", "   Nobody", "   Not here"])
        self.assertTrue(rows[0].startswith("   Review") and rows[4].startswith("   Second"), rows)
        # 担当の行は飛ばし、セッションの行だけを動く
        main = [("main", None), ("main", ("pane", "%1")), ("main", ("session", "second"))]
        self.assertEqual(self.screen.lines(), main + [("other", None)])
        for keys, key in ((("g", "j"), main[1][1]), (("j",), main[2][1]), (("k",), main[1][1]), (("G", "k"), main[2][1])):
            self.press(*keys)
            self.assertEqual((self.screen.ws, self.screen.current().key), ("main", key))
        self.press("g", "j", "\n")
        self.screen.slot.show.assert_called_with("%1", True)
        self.screen.slot.focus.assert_called_once_with()
        for _ in range(4):
            self.press(tui.NEXT_KEY)
            self.assertIn(self.screen.target_pane(), ("%1", ""))
        self.assertNotIn("View only", self.window.text)

    TITLES = "通しテスト3本を順番に実行して結果をまとめる", "右のペインを読めるようにする"

    def test_project_with_only_tasks(self):
        self.rows.clear()
        self.delegate(("%7", "running", self.sid, "Alone", True), ("%8", "running", None, "Quiet", False))
        data.load_live_sessions.return_value = {}
        frame = self.press()
        self.assertIn("   Alone", frame)
        self.assertIn("busy", frame.splitlines()[0])        # 要約は、動いている担当から出す
        self.assertEqual(self.screen.lines(), [("main", None), ("other", None)])
        self.assertIn("No sessions in main", self.press("\n"))
        self.assertIn("Nothing to open", self.press("i"))
        self.press("j")
        self.assertEqual(self.screen.ws, "other")
        self.press("k", tui.NEXT_KEY, tui.PREV_KEY, "g", "G", "g", "x", "e", "\x1b")
        self.assertEqual((self.screen.ws, self.screen.target_pane()), ("main", ""))
        self.screen.level = tui.SESSIONS
        self.assertIn("Nothing in main", self.press("x"))
        self.press("j", "k")
        self.assertEqual((self.screen.ws, self.screen.level), ("main", tui.PROJECTS))

    def test_input_switch_and_back(self):
        self.assertIn("INPUT", self.press("i"))
        self.screen.slot.show.assert_called_with("%1", True)
        self.assertEqual(self.screen.back_level, tui.PROJECTS)
        self.press("\n")
        self.assertEqual(self.screen.level, tui.SESSIONS)
        self.assertIn("C-q: back to list", self.press(curses.KEY_ENTER))
        self.assertEqual(self.screen.back_level, tui.SESSIONS)
        self.screen.slot.focused.return_value = True
        self.assertIn("Nothing in other", self.press(tui.NEXT_KEY))
        self.screen.slot.show.assert_called_with("")
        self.screen.slot.leave_placeholder.assert_called_once_with()
        self.screen.slot.focused.return_value = False
        self.press(tui.PREV_KEY, "o")
        self.screen.slot.restore.assert_called()
        self.ok.assert_called_with("switch-client", "-t", "%1")
        self.press("\x1b", "q")
        self.ok.assert_called_with("switch-client", "-l")

    def add_sessions(self, project, *states):
        """project の下にセッションを足す。稼働中のものにはペインも付ける。行の key の並びを返す。"""
        keys = []
        for state in states:
            n = str(len(self.rows) + 10)
            pane = "" if state == "ended" else "%" + n
            cwd = str(self.home / project)
            self.rows.append(data.Row(n, state, name=project + n, cwd=cwd, pane=pane))
            if pane:
                self.panes.append(data.TmuxPane("demo", 1, int(n), pane, "sh", cwd, False, 80, 24))
            keys.append(("pane", pane) if pane else ("session", n))
        return keys

    def test_add_completion_validation_and_persistence(self):
        self.assertIn("~/_", self.press("N"))
        self.assertIn("Not a directory", self.press("\x15", *"~/missing", "\n", "\n"))
        self.assertIn("~/new/_", self.press("\x15", *"~/ne", "\t"))
        self.assertIn("docs/_", self.press("\n", "d", "\t"))
        # 説明とモデルは空の行の下にある。モデルで Enter を押すと空の行に戻り、もう一度 Enter で保存する
        self.press(curses.KEY_DOWN, curses.KEY_DOWN, *"Example", "\n", *"local", "\n")
        self.assertEqual(self.screen.adder["field"], len(self.screen.adder["values"]) - 1)
        self.assertIn("Added project", self.press("\n"))
        project = data.load_projects()[0][-1]
        self.assertEqual((project.name, project.description, project.default_model,
                          project.subdirs), ("new", "Example", "local", ["docs"]))
        self.assertEqual(self.screen.ws, "new")
        self.assertIn("Already registered", self.press("N", "\x15", *"~/new", "\n", "\n"))
        self.press("\x1b")
        self.assertIsNone(self.screen.adder)
        self.launch.assert_not_called()

    def test_edit_dirs_rename_and_note_reference(self):
        data.set_note_project(self.sid, "main", str(self.main))
        self.press("e", "\x15", *"renamed", "\n", "\n")
        self.assertIn("scripts  src", self.press("\x15", "s", "\t"))
        self.assertIn("src/lib/_", self.press("\x15", *"src/l", "\t"))
        self.assertIn("No matching directory", self.press("\x15", "z", "\t"))
        self.press("\x15", *"src", curses.KEY_DOWN, curses.KEY_UP, curses.KEY_BACKSPACE, "c")
        self.assertIn("Saved project", self.press("\n", "\n", "\n"))
        saved = json.loads(self.config.read_text())["projects"][0]
        self.assertEqual((saved["name"], saved["custom"]), ("renamed", 123))
        self.assertIn("project: renamed", data.note_path(self.sid).read_text())

    def test_picker_cancel_and_provider_arguments(self):
        self.assertIn("Dir:", self.press("n", "1"))
        self.press("9", "s", "\x1b")
        self.launch.assert_not_called()
        self.press("s", "2")                                # 素の s は、何もしない
        self.launch.assert_not_called()
        self.assertIsNone(self.screen.picker)
        self.press("n", "1", "2")
        self.assertEqual(self.launch.call_args.args[:2], ("main", str(self.main / "src")))
        self.press("n", "\n", "1")
        self.assertEqual(shlex.split(self.launch.call_args.args[-1]),
                         ["MEME_WORKFLOW_GUIDE=" + data.guide_env()["MEME_WORKFLOW_GUIDE"], "claude", *data.guide_args(),
                          "--model", "demo", "--add-dir", str(self.home / "shared repo")])
        self.press("G", "n", "\n")
        self.launch.assert_called_with("other", str(self.home / "other"), data.claude_command(None))

    def test_session_edit_move_clear_and_cancel(self):
        edit = self.replace(tui, "edit_note")
        self.press("\n", "e")
        edit.assert_called_once_with(self.window, self.live)
        self.press("m", "9", "\x1b")
        self.assertFalse(data.note_path(self.sid).exists())
        self.press("m", "2")
        self.assertIn("project: other", data.note_path(self.sid).read_text())
        self.press("m", "0")
        self.assertNotIn("project: other", data.note_path(self.sid).read_text())

    def test_ended_and_non_tmux_sessions(self):
        self.live.pane = ""
        self.assertIn("not in a tmux pane", self.press("\n", "i"))
        self.assertIn("Only ended", self.press("r"))
        self.live.state = "ended"
        self.assertIn("Press r to resume", self.press("\n"))
        self.assertIn("already ended", self.press("x"))
        self.press("r")
        self.assertEqual(shlex.split(self.launch.call_args.args[-1]),
                         ["claude", "--resume", self.sid, *data.guide_args(), "--add-dir", str(self.home / "shared repo")])
        self.live.cwd = str(self.main / "missing")
        self.assertIn("Could not find", self.press("r"))

    def test_close_cancel_and_confirm(self):
        close = self.replace(tui, "close_session", return_value=True)
        wait = self.replace(tui, "wait_exit")
        self.assertIn("busy", self.press("\n", "x"))
        self.press("n")
        close.assert_not_called()
        self.press("x", "y")
        close.assert_called_once_with(self.live)
        wait.assert_called_once_with([self.live.pid])
        self.assertIn("Not a Claude Code session", self.press("a", "j", "m"))
        self.press("x", "y")
        self.ok.assert_called_with("kill-pane", "-t", "%2")

    def test_walk_rows_across_projects(self):
        """j / k / g / G は、Project の行もセッションの行も続けて動き、NOTE と右のペインが付いていく。"""
        self.live.has_note, self.live.note_text = True, "# 目的\nNOTE-LIVE"
        for sid, cwd, body in (("done", str(self.main), "NOTE-DONE"), ("lost", "", "NOTE-LOST")):
            self.rows.append(data.Row(sid, "ended", name=sid, cwd=cwd, has_note=True, note_text="# 目的\n" + body))
        self.add_sessions("other", "idle")
        top = ("main", tui.PROJECTS, "# main")
        live, done = ("main", tui.SESSIONS, "NOTE-LIVE", "%1"), ("main", tui.SESSIONS, "NOTE-DONE", "")
        lost = (data.OTHER, tui.SESSIONS, "NOTE-LOST", "")
        self.press()
        for step, (key, (ws, level, note, pane)) in enumerate((
                ("j", live), ("k", (*top, "%1")), ("j", live), ("j", done),
                ("j", ("other", tui.PROJECTS, "# other", "%13")), ("j", ("other", tui.SESSIONS, "No note yet", "%13")),
                ("k", ("other", tui.PROJECTS, "# other", "%13")), ("k", done),
                ("G", lost), ("j", lost),
                ("g", (*top, "")),                          # 右は、main で最後に選んだ行(終了済み)のまま
                ("j", live), ("k", (*top, "%1")), ("\n", live), ("q", (*top, "%1")))):
            with self.subTest(step=step, key=key):
                frame = self.press(key)
                self.assertEqual((self.screen.ws, self.screen.level, self.screen.target_pane()), (ws, level, pane))
                shown = [word for word in ("# main", "# other", "NOTE-LIVE", "NOTE-DONE", "NOTE-LOST", "No note yet") if word in frame]
                self.assertEqual(shown, [note])
                self.assertIn((" SESSIONS  " + ws) if level == tui.SESSIONS else " PROJECTS", frame)
                self.assertEqual("No more rows" in frame, step == 9)

    def share_pane(self):
        """%1 に2つ、%2 に1つの会話を置く。%1 では、後ろの行の ID のほうが小さい。"""
        self.live.purpose = "TALK-A"
        self.small = data.Row("00000000-0000-0000-0000-000000000000", "idle", name="TALK-B", cwd=str(self.main), pane="%1")
        self.last = data.Row("00000000-0000-0000-0000-000000000009", "idle", name="TALK-C", cwd=str(self.main), pane="%2")
        self.rows += [self.small, self.last]
        for row in self.rows:
            row.has_note, row.note_text = True, "NOTE-" + row.title

    def test_confirmation_never_reaches_another_session(self):
        self.share_pane()
        close = self.replace(tui, "close_session", return_value=True)
        self.replace(tui, "wait_exit")
        a, b, c = self.rows
        for name, steps in (("one to two", ([a], [a, b])), ("two to one", ([a, b], [b])),
                            ("one to two to other one", ([a], [a, b], [b])), ("replaced", ([a], [b])),
                            ("default row is another", ([a, c], [c, a, b]))):
            with self.subTest(name):
                self.rows[:] = steps[0]
                self.press("g", "j", "x")
                self.assertIsNotNone(self.screen.confirm)
                for rows in steps[1:]:
                    self.rows[:] = rows
                    self.screen.reload()
                self.assertEqual((self.screen.confirm, self.screen.message), (None, "Cancelled"))
                self.press("y")
                close.assert_not_called()
        # 選んでいる会話が変わらなければ、ほかの会話が増えても確認は続く
        self.rows[:] = [a, b]
        self.press("g", "j", "j", "x")
        self.rows[:] = [c, a, b]
        self.press("y")
        close.assert_called_once_with(b)

    def test_broken_projects_file_while_running(self):
        """動いている間に projects.json が壊れても、一覧は警告を出して動き続け、直せば戻る。"""
        good = self.config.read_text()
        self.press("j")
        self.config.write_text("{broken")
        self.screen.reload()
        self.screen.draw()
        frame = self.window.text
        self.assertIn("invalid JSON", frame)
        self.assertEqual([g.group for g, _ in self.screen.groups], [data.OTHER])
        self.assertEqual((self.screen.ws, self.screen.level), (data.OTHER, tui.PROJECTS))
        self.assertIn("Review", frame)
        self.assertEqual((self.press("j"), self.screen.target_pane())[1], "%1")
        self.config.write_text(good)
        self.screen.reload()
        self.assertEqual([g.group for g, _ in self.screen.groups], ["main", "other"])

    def test_process_guard(self):
        kill = self.replace(os, "kill")
        self.live.pid = 314
        ps = self.replace(tui.subprocess, "run", return_value=Mock(stdout="/bin/sh\n"))
        self.assertFalse(tui.close_session(self.live))
        kill.assert_not_called()
        ps.return_value.stdout = "/usr/local/bin/claude\n"
        self.assertTrue(tui.close_session(self.live))
        kill.assert_called_once_with(314, tui.signal.SIGTERM)
