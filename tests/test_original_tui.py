"""Black-box key sequences from a1b5af0. Real pane tests: bash tests/e2e.sh."""
import contextlib
import curses
import io
import json
import os
from contextlib import closing
from pathlib import Path
import shlex
import tempfile
import unittest
from unittest.mock import Mock, patch

from meme_workflow import cli, data, store, tui


class Terminal:
    """Drive the curses event loop and retain the text of the last frame."""

    size = (42, 72)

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
        return next(self.keys)


class WideTerminal(Terminal):
    """全角を2桁として置く。"""

    def addstr(self, y, x, value, attr):
        cells = self.lines[y] or [" "] * self.size[1]
        for c in value:
            cells[x:x + data.char_width(c)] = [c, ""][:data.char_width(c)]
            x += data.char_width(c)
        self.lines[y] = cells

    def refresh(self):
        self.text = "\n".join("".join(line).rstrip() for line in self.lines)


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
        self.screen.slot = Mock(ui="%0")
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
        self.assertEqual(self.screen.ws, data.SERVERS)
        self.press("g", "a", "j", "j")
        self.assertEqual(self.screen.target_pane(), "%2")
        self.assertIn("No Claude Code session", self.window.text)
        self.press("a")
        self.assertNotIn(("main", ("pane", "%2")), self.screen.lines())
        self.rows.extend(data.Row(str(i), "ended", cwd=str(self.main)) for i in range(5))
        self.press("g")
        self.assertEqual(len(self.screen.lines()), 7)
        self.press("h")
        self.assertEqual(len(self.screen.lines()), 9)
        self.press("h")
        self.assertEqual(len(self.screen.lines()), 7)

    def test_live_sessions_keep_their_color_at_every_level(self):
        curses.color_pair.side_effect = lambda n: n << 8
        busy, idle = 1 << 8, 2 << 8
        for i, (name, state, cwd) in enumerate((
                ("far-busy", "busy", "other"), ("far-idle", "idle", "other"), ("far-ended", "ended", "other"),
                ("near-idle", "idle", "main"), ("near-ended", "ended", "main"))):
            self.rows.append(data.Row(str(i), state, name=name, cwd=str(self.home / cwd)))
        self.panes += [data.TmuxPane("demo", 1, i, "%" + str(i), command, str(self.home / "other"), False, 80, 24)
                       for i, command in ((3, "far-shell"), (4, "far-worker"), (5, "far-waiting"))]
        self.replace(tui.sessions, "dashboard", return_value=(
            {pane: dict(role="worker", project="other", state=state, provider=provider, id=pane, title=provider,
                        dispatch_id="d", context_id="c", cwd="/")
             for pane, state, provider in (("%4", "running", "codex"), ("%5", "waiting_input", "claude"))}, {}, {}))
        store.connect().close()
        self.screen.plain = True
        self.press()
        self.screen.ws, self.screen.inner["main"] = "main", ("pane", "%1")
        calls = []
        self.window.addstr = lambda y, x, value, attr: calls.append((y, x, value, attr))

        def attrs(label):
            """label で始まる最初の行の、題名と右端の属性。"""
            y, x, _, title = next(c for c in calls if c[2].startswith(label))
            return title, next((c[3] for c in calls if c[0] == y and c[1] > x), None)

        dim = curses.A_DIM
        for level in (tui.PROJECTS, tui.SESSIONS, tui.PANE):
            with self.subTest(level=level):
                calls.clear()
                self.screen.level = level
                self.screen.draw()
                away = level != tui.PROJECTS
                expected = {
                    "other": (dim if away else curses.A_BOLD, idle),
                    "far-busy": (0, busy),
                    "far-idle": (0, idle),
                    "near-idle": (0, idle),
                    "far-ended": (dim, dim),
                    "near-ended": (dim, dim),
                    "codex": (0, busy),
                    "claude": (0, dim),
                    "far-shell": (dim if away else 0, None),
                    "└ helper detail": (0, busy),
                    "Review": {tui.PROJECTS: (0, busy), tui.SESSIONS: (curses.A_REVERSE, curses.A_REVERSE),
                               tui.PANE: (curses.A_BOLD, busy)}[level]}
                self.assertEqual({label: attrs(label) for label in expected}, expected)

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

    def set_state(self, pane, state):
        with closing(store.connect()) as db:
            db.execute("UPDATE dispatches SET state=? WHERE pane=?", (state, pane))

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
        self.assertEqual(self.screen.lines(), main + [("other", None), (data.SERVERS, None)])
        for keys, key in ((("g", "j"), main[1][1]), (("j",), main[2][1]), (("k",), main[1][1]), (("G", "k", "k"), main[2][1])):
            self.press(*keys)
            self.assertEqual((self.screen.ws, self.screen.current().key), ("main", key))
        self.press("g", "j", "\n")
        self.screen.slot.show.assert_called_with("%1")
        self.screen.slot.focus.assert_called_once_with()
        for _ in range(4):
            self.press(tui.NEXT_KEY)
            self.assertIn(self.screen.target_pane(), ("%1", ""))
        self.assertNotIn("View only", self.window.text)

    def test_worker_is_listed_with_the_title_of_its_latest_attempt(self):
        self.delegate(("%7", "running", self.sid, "Topic", False), ("%8", "running", self.sid, "Topic", False))
        with closing(store.connect()) as db:
            db.execute("UPDATE dispatches SET title='Fix the pane' WHERE pane='%7'")
        rows = [r.split("  running")[0].strip() for r in self.listed()[1:3]]
        self.assertEqual(sorted(rows), ["├ Fix the pane", "├ Topic"])      # 題の無い古い試行は話題の題

    def test_worker_stays_where_it_was_when_the_parent_is_not_listed(self):
        self.delegate(("%7", "running", self.sid, "Orphan", False))
        self.live.project = "other"                         # 親は別の Project に出ている
        self.assertEqual([r.split("  running")[0].rstrip() for r in self.listed()], ["   Orphan"])
        self.live.project, self.live.state, self.live.subagents = "", "ended", []
        data.load_live_sessions.return_value = {}
        self.rows[:0] = [data.Row("e%d" % i, "ended", name="old", cwd=str(self.main)) for i in range(3)]
        self.assertTrue(self.listed()[0].startswith("   Orphan  "))
        self.assertEqual(self.listed("h")[-2][:19], "   Review" + " " * 10)      # h で親が出れば、その下に並ぶ
        self.assertTrue(self.listed()[-1].startswith("   └ Orphan  "))

    def test_parent_waits_while_its_subagent_runs(self):
        self.delegate()                                     # Worker は居ない
        status = data.load_live_sessions.return_value[self.sid]
        self.live.since_ms = 1
        for live, finished, shown in (("idle", False, "waiting"), ("shell", False, "waiting"),
                                      ("waiting", False, "idle"), ("idle", True, "idle")):
            with self.subTest(live=live, finished=finished):
                status["status"] = live
                self.live.subagents = [data.Subagent("a", "A", finished, 1)]
                self.assertEqual([line.split()[-2] for line in self.press().splitlines()[:2]], [shown, shown])

    def test_parent_waits_only_while_its_worker_runs(self):
        self.live.subagents = []
        curses.color_pair.side_effect = lambda n: n << 8
        self.delegate(("%7", "running", self.sid, "Fix", True))
        attrs = {}
        write = Terminal.addstr

        def addstr(y, x, value, attr):
            attrs[value.strip()] = attr
            write(self.window, y, x, value, attr)

        self.window.addstr = addstr
        status = data.load_live_sessions.return_value[self.sid]
        # 承認や質問の画面(waiting)と作業中は、いまの表示のまま
        for state, live, shown in (("starting", "idle", "waiting"), ("running", "idle", "waiting"),
                                   ("running", "shell", "waiting"), ("stopping", "idle", "waiting"),
                                   ("running", "busy", "busy"), ("running", "waiting", "idle"),
                                   ("unknown", "idle", "idle"), ("waiting_input", "idle", "idle"),
                                   ("succeeded", "idle", "idle"), ("running", "idle", "waiting"),
                                   ("failed", "idle", "idle")):
            with self.subTest(state=state, live=live):
                self.set_state("%7", state)
                status["status"], self.live.state = live, "busy" if live == "busy" else "idle"
                self.rows[1:] = self.rows[1:] if state in ("starting", "running", "stopping") else []
                attrs.clear()
                frame = self.press().splitlines()
                self.assertEqual([line.split()[-1] for line in frame[:2]], [shown, shown])     # Project の要約も同じ
                self.assertEqual(attrs[shown], {"busy": 1, "idle": 2, "waiting": 4}[shown] << 8)
                self.assertEqual(self.live.state, "busy" if live == "busy" else "idle")        # 操作の判断は変えない

    def test_narrow_list_cuts_the_title_and_keeps_the_state(self):
        self.live.name, self.live.task, self.live.status = "長い題のセッション" * 4, "1067", "実装"
        self.live.model, self.live.context_tokens = "opus", 136_000
        self.live.since_ms = 1
        self.delegate(("%7", "waiting_input", self.sid, "とても長い話題の題" * 6, False),
                      ("%8", "running", self.sid, "とても長い話題の題" * 6, False))
        self.screen.scr = self.window = WideTerminal()
        for width in (80, 50, 44, 30):
            with self.subTest(width=width):
                self.window.size = (42, width)
                frame = self.press().splitlines()
                shown = {line.split()[-1]: line for line in frame if line.startswith("   ├ とても")}
                self.assertEqual(set(shown), {"waiting_input", "running"})
                self.assertTrue(all("…  " in line for line in shown.values()), shown)
                self.assertEqual({data.text_width(line) for line in shown.values()}, {width - 1})
                if width >= 44:                             # 左のペインの一番狭い幅
                    self.assertRegex(frame[1], r"136k  waiting \d+d$")

    TITLES = "通しテスト3本を順番に実行して結果をまとめる", "右のペインを読めるようにする"

    def tree(self):
        """担当2つ(どちらもサブエージェントを使い、1つは会話が動いている)と、親のサブエージェント2つ。"""
        self.live.subagents = [data.Subagent("a", "Orca の実装の調査", False, 1), data.Subagent("b", "古い調査", True, 0)]
        self.live.since_ms = 1
        self.delegate(("%7", "running", self.sid, self.TITLES[0], True), ("%8", "succeeded", self.sid, self.TITLES[1], False))
        self.rows[1].subagents = [data.Subagent("c", "画面の記録を最初から最後まで読んで形を調べる", False, 1),
                                  data.Subagent("d", "終わった下調べ", True, 2)]
        with closing(store.connect()) as db:
            db.execute("UPDATE workers SET provider_id='talk-of-8' WHERE id='worker8'")
        self.dead = self.replace(data, "load_subagents", return_value=[data.Subagent("e", "担当の下調べ", True, 1)])
        self.screen.scr = self.window = WideTerminal()

    def test_tasks_are_one_level_under_the_session(self):
        self.tree()
        for width in (80, 50, 44):
            for keys, expected in (
                    ((), [("├", self.TITLES[0], "running"), ("└", "Orca の実装の調査", "running")]),
                    (("h",), [("├", self.TITLES[0], "running"), ("├", self.TITLES[1], "succeeded"),
                              ("├", "Orca の実装の調査", "running"), ("└", "古い調査", "done")])):
                with self.subTest(width=width, keys=keys):
                    self.screen.all_ended = False
                    self.window.size = (42, width)
                    rows = self.listed(*keys)[1:]
                    self.assertEqual(len(rows), len(expected), rows)
                    for row, (branch, title, state) in zip(rows, expected):
                        shown, end = row[5:].rsplit(None, 1)
                        self.assertEqual((row[:5], end), ("   %s " % branch, state))      # 字下げは全部同じ
                        self.assertTrue(title.startswith(shown.rstrip().rstrip("…")), row)
                        self.assertEqual(data.text_width(row), width - 1)                   # 状態は必ず右端
                    self.assertNotIn("│", "".join(rows))
        self.dead.assert_not_called()                       # 担当のサブエージェントは読みもしない

    def test_task_words_are_not_shown(self):
        self.tree()
        for keys in ((), ("h",)):
            frame = self.press(*keys)
            for word in ("Worker", "Subagent", "WORKER", "View only"):
                self.assertNotIn(word, frame)

    def test_tasks_are_never_selected(self):
        self.tree()
        rows = [("main", None), ("main", ("pane", "%1")), ("other", None), (data.SERVERS, None)]
        self.assertEqual((self.press(), self.screen.lines())[1], rows)
        self.press("h")
        self.assertEqual(self.screen.lines(), rows)
        self.press("g", "j", "j")
        self.assertEqual((self.screen.ws, self.screen.level), ("other", tui.PROJECTS))
        self.press("k")
        self.assertEqual((self.screen.current().key, self.screen.target_pane()), (("pane", "%1"), "%1"))

    def test_project_with_only_tasks(self):
        self.rows.clear()
        self.delegate(("%7", "running", self.sid, "Alone", True), ("%8", "running", None, "Quiet", False))
        data.load_live_sessions.return_value = {}
        frame = self.press()
        self.assertIn("   Alone", frame)
        self.assertIn("busy", frame.splitlines()[0])        # 要約は、動いている担当から出す
        self.assertEqual(self.screen.lines(), [("main", None), ("other", None), (data.SERVERS, None)])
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

    def test_replaced_list_leaves_the_selected_worker(self):
        view = dict(ws="main", level=tui.SESSIONS, back_level=tui.SESSIONS, inner={"main": ["pane", "%7"]},
                    homes={}, pending={}, all_ended=False, plain=False)
        self.rows.append(data.Row("first", "idle", name="First", cwd=str(self.main)))
        self.rows.reverse()                                 # 親は、並びの先頭ではない
        self.delegate(("%7", "running", self.sid, "Job", True), ("%8", "succeeded", self.sid, "Done", False),
                      ("%9", "running", "gone", "Orphan", False))
        for known in (True, False):
            for pane, key in (("%7", ("pane", "%1")), ("%8", ("pane", "%1")), ("%9", ("session", "first"))):
                for borrowed in ((pane, "") if known else (pane,)):
                    for inside in ((False, True) if borrowed else (False,)):
                        with self.subTest(known=known, pane=pane, borrowed=borrowed, inside=inside):
                            view["inner"] = {"main": ["pane", pane]}
                            view["level"] = tui.PANE if inside else tui.SESSIONS
                            after = self.replacement({"@mw_view": json.dumps(view) if known else ""}, borrowed, inside)
                            self.assertEqual((after.ws, after.level, after.inside, after.current().key),
                                             ("main", tui.SESSIONS, False, key))
                            self.assertEqual(after.slot.restore.called, bool(borrowed))     # 元の場所へ戻す
                            self.assertEqual(after.slot.leave_placeholder.called, bool(borrowed))
                            after.slot.focus.assert_not_called()
        # 親が別の Project に居れば、そこへ移る。選んでいない Project の記録も直す
        self.live.project = "other"
        view.update(ws="main", level=tui.SESSIONS, inner={"main": ["pane", "%7"]})
        after = self.replacement({"@mw_view": json.dumps(view)}, "%7")
        self.assertEqual((after.ws, after.target_pane()), ("other", "%1"))
        self.live.project = ""
        view.update(ws="other", level=tui.PROJECTS)
        after = self.replacement({"@mw_view": json.dumps(view)})
        self.assertEqual((after.ws, after.level, after.target_pane("main")), ("other", tui.PROJECTS, "%1"))

    def test_replaced_list_without_selectable_rows_returns_to_the_project(self):
        self.rows.clear()
        self.delegate(("%7", "running", None, "Alone", True))
        data.load_live_sessions.return_value = {}
        view = dict(ws="main", level=tui.SESSIONS, back_level=tui.SESSIONS, inner={"main": ["pane", "%7"]},
                    homes={}, pending={}, all_ended=False, plain=False)
        for text in (json.dumps(view), ""):
            after = self.replacement({"@mw_view": text}, "%7", True)
            self.assertEqual((after.ws, after.level, after.inside, after.target_pane()), ("main", tui.PROJECTS, False, ""))
            after.slot.restore.assert_called_once_with()

    def test_job_panes_are_not_sessions_even_without_a_record(self):
        """DB から担当だと分からない間(起動の途中、tmux の応答が無いとき)も、普通のセッションとして出さない。"""
        self.panes.append(data.TmuxPane("mw-job-d1", 0, 0, "%7", "python", str(self.main), False, 80, 24))
        self.rows.append(data.Row("talk", "busy", name="Talk", cwd=str(self.main), pane="%7"))
        self.press("a")
        self.assertEqual(self.screen.lines(), [("main", None), ("main", ("pane", "%1")), ("main", ("pane", "%2")), ("other", None),
                                               (data.SERVERS, None)])
        self.assertNotIn("Talk", self.window.text)

    def test_text_list_matches_the_screen(self):
        self.tree()
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            cli.print_list()
        lines = out.getvalue().splitlines()
        self.assertEqual(lines[2:7], [
            "   ├ %s  running" % self.TITLES[0], "   ├ %s  succeeded" % self.TITLES[1],
            "   ├ Orca の実装の調査  running", "   └ 古い調査  done", " other"])
        self.assertTrue(lines[1].endswith("[%s]" % self.sid))

    def test_last_worker_closes_the_branch(self):
        self.live.subagents = []
        self.delegate(("%7", "running", self.sid, "Only", True), ("%8", "running", None, "Nobody", True))
        self.assertEqual([r.split("  running")[0].rstrip() for r in self.listed()[1:]],
                         ["   └ Only", "   Nobody"])

    def test_input_switch_and_back(self):
        self.assertIn("INPUT", self.press("i"))
        self.screen.slot.show.assert_called_with("%1")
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

    def test_switch_from_an_ended_row_returns_to_the_first_active(self):
        first, _, ended = self.add_sessions("other", "idle", "busy", "ended")
        self.press("G", "k")
        self.assertEqual(self.screen.current().key, ended)
        self.press(tui.NEXT_KEY, tui.PREV_KEY)
        self.assertEqual((self.screen.ws, self.screen.level), ("other", tui.SESSIONS))
        self.assertEqual(self.screen.current().key, first)

    def test_switch_from_the_second_active_returns_to_the_first(self):
        first, second = self.add_sessions("other", "idle", "busy")
        self.press("G", "k")
        self.assertEqual(self.screen.current().key, second)
        self.press(tui.NEXT_KEY, tui.PREV_KEY)
        self.assertEqual((self.screen.ws, self.screen.current().key), ("other", first))

    def test_switch_to_an_ended_only_project_selects_the_first_ended(self):
        first, second = self.add_sessions("other", "ended", "ended")
        self.press("G", "k")
        self.assertEqual(self.screen.current().key, second)
        self.press(tui.NEXT_KEY, tui.PREV_KEY)
        self.assertEqual((self.screen.ws, self.screen.current().key), ("other", first))

    def test_switch_keeps_the_row_when_reload_reorders(self):
        first, second = self.add_sessions("other", "idle", "busy")
        self.press("\n", tui.NEXT_KEY)
        self.assertEqual(self.screen.current().key, first)
        self.rows.reverse()
        self.screen.reload()
        self.assertEqual([c.key for c in self.screen.group()[1]], [second, first])
        self.assertEqual(self.screen.current().key, first)

    def test_switch_both_ways_from_every_level(self):
        (self.home / "third").mkdir()
        config = json.loads(self.config.read_text())
        config["projects"].append(dict(name="third", root="~/third"))
        self.config.write_text(json.dumps(config))
        self.add_sessions("other", "idle")
        ended = {"main": self.add_sessions("main", "busy", "ended")[-1]}
        third, _, ended["third"] = self.add_sessions("third", "idle", "busy", "ended")
        self.press()
        for level in (tui.PROJECTS, tui.SESSIONS, tui.PANE):
            for key, name, first in ((tui.NEXT_KEY, "third", third), (tui.PREV_KEY, "main", ("pane", "%1"))):
                with self.subTest(level=level, project=name):
                    self.screen.inner = dict(ended)
                    self.screen.ws, self.screen.level = "other", level
                    self.screen.inside = level == tui.PANE
                    self.screen.slot.focused.return_value = self.screen.inside
                    self.screen.slot.show.reset_mock()
                    self.press(key)
                    self.assertEqual((self.screen.ws, self.screen.level), (name, level))
                    self.assertEqual(self.screen.current().key, first)
                    if level == tui.PANE:
                        self.screen.slot.show.assert_called_with(first[1])

    def test_note_header_body_scroll_and_resize(self):
        self.assertIn("No note yet", self.press("\n"))
        self.live.has_note = True
        self.live.task, self.live.status = "#27", "review"
        self.live.note_text = "---\ncustom: hidden\n---\n# Demo\n" + "\n".join(
            "line %02d" % i for i in range(80))
        frame = self.press()
        for word in ("#27", "review", "# Demo", "line 00"):
            self.assertIn(word, frame)
        self.assertNotIn("hidden", frame)
        self.assertNotIn("# Demo", self.press("J"))
        self.press("\x04")
        self.assertEqual(self.screen.note_top, 1 + self.screen.note_h // 2)
        self.assertIn("# Demo", self.press("\x15", "K", "K"))
        self.press("J", "q")
        self.assertEqual(self.screen.note_top, 0)
        self.window.size = (9, 20)
        self.assertIn("Window too small", self.press())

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
        self.assertIn("Dir:", self.press("n"))
        self.press("9", "s", "\x1b")
        self.launch.assert_not_called()
        self.press("s", "2")                                # 素の s は、何もしない
        self.launch.assert_not_called()
        self.assertIsNone(self.screen.picker)
        self.press("n", "2")
        self.assertEqual(self.launch.call_args.args[:2], ("main", str(self.main / "src")))
        self.press("n", "1")
        self.assertEqual(shlex.split(self.launch.call_args.args[-1]),
                         ["MEME_WORKFLOW_GUIDE=" + data.guide_env()["MEME_WORKFLOW_GUIDE"], "claude", *data.guide_args(),
                          "--model", "demo", "--add-dir", str(self.home / "shared repo")])
        self.press("G", "k", "n")
        self.launch.assert_called_with("other", str(self.home / "other"), data.claude_command(None))

    def test_unregistered_home_and_new_from_other(self):
        self.config.unlink()
        self.press("n")
        self.launch.assert_called_once_with(data.OTHER, str(self.home), data.claude_command(None))
        self.assertIn("~/main_", self.press("\n", "N"))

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

    def test_resize_keeps_the_confirmation(self):
        close = self.replace(tui, "close_session", return_value=True)
        self.replace(tui, "wait_exit")
        self.press("\n")
        for answer, calls in (("n", 0), ("y", 1)):
            with self.subTest(answer=answer):
                frame = self.press("x", curses.KEY_RESIZE, curses.KEY_RESIZE)
                self.assertIn("Close Claude Code session", frame)
                self.assertEqual(self.screen.confirm, self.screen.current().key)
                self.press(answer)
                self.assertIsNone(self.screen.confirm)
                self.assertEqual(close.call_count, calls)

    def test_resize_keeps_the_message_and_the_input(self):
        self.assertIn("No more rows", self.press("k", curses.KEY_RESIZE))
        self.press("N", "\x15", "\t")
        message, values = self.screen.message, list(self.screen.adder["values"])
        self.assertTrue(message)
        self.assertIn(message, self.press(curses.KEY_RESIZE))
        self.assertEqual(self.screen.adder["values"], values)

    def test_keys_are_bound_before_the_first_frame(self):
        events = []
        self.replace(tui, "setup_window", side_effect=lambda ui: events.append("bind " + ui))
        self.replace(self.screen, "draw", side_effect=lambda: events.append("draw"))
        self.window.text = ""
        self.press()
        self.assertEqual(events, ["bind %0", "draw"])
        self.screen.tick()
        self.assertEqual(events, ["bind %0", "draw"])       # 2度は割り当てない

    def test_keys_are_bound_later_when_the_manager_was_not_ready(self):
        bind = self.replace(tui, "setup_window")
        self.screen.slot.ready.return_value = False
        self.press()
        bind.assert_not_called()
        self.screen.slot.ready.return_value = True
        self.screen.tick()
        bind.assert_called_once_with("%0")

    def test_focus_leaves_the_placeholder(self):
        for borrowed, visible, active, moves in (
                ("", True, "%9", True),         # 右のセッションが終わった・置き場を選んだ
                ("", True, "%0", False),        # 一覧にいる
                ("%1", True, "%1", False),      # 借りたペインの中にいる
                ("", False, "%9", False)):      # 管理画面が見えていない
            with self.subTest(borrowed=borrowed, visible=visible, active=active):
                options = {"@mw_placeholder": "%9", "@mw_ui": "%0", "@mw_borrowed": borrowed}
                self.replace(tui, "option", side_effect=options.get)
                self.replace(tui, "raw_panes", return_value=[])
                self.replace(tui, "manager_visible", return_value=visible)
                self.replace(self.screen, "target_pane", return_value=borrowed)
                self.screen.slot = tui.Slot()
                self.screen.ticks = 0
                self.tmux.reset_mock()
                self.tmux.side_effect = lambda *args: active if args[-1] == "#{pane_id}" else ""
                self.screen.tick()
                selected = [c.args for c in self.tmux.call_args_list if c.args[0] == "select-pane"]
                self.assertEqual(selected, [("select-pane", "-t", "%0")] if moves else [])

    def replacement(self, options, borrowed="", inside=False):
        """options を引き継いで起動した、次の一覧。"""
        self.replace(tui, "option", side_effect=lambda name: options.get(name, ""))
        screen = tui.Screen(self.window)
        screen.slot = Mock(ui="%0", borrowed=borrowed)
        screen.slot.focused.return_value = inside
        screen.take_over()
        return screen

    def test_replaced_list_continues_from_the_same_row(self):
        options = {}
        self.replace(tui, "set_option", side_effect=options.__setitem__)
        self.press("a", "j", "j")
        self.screen.homes = {"%2": "main"}
        self.press("h")
        for inside, level in ((False, tui.SESSIONS), (True, tui.PANE)):
            with self.subTest(inside=inside):
                after = self.replacement(options, "%2", inside)
                self.assertEqual((after.ws, after.target_pane(), after.level, after.back_level, after.inside),
                                 ("main", "%2", level, tui.SESSIONS, inside))
                self.assertEqual((after.homes, after.all_ended, after.plain), ({"%2": "main"}, True, True))
        # 右の中にいるのに記録が別の行なら、実際に出ているペインに合わせる
        self.assertEqual(self.replacement(options, "%1", True).target_pane(), "%1")

    def test_replaced_old_list_is_restored_from_the_borrowed_pane(self):
        for view in ("", "{broken", "[]", '{"ws": "main", "inner": 1}'):
            for borrowed in ("%1", "%2"):           # %2 は Claude Code の無いペイン
                for inside, level in ((False, tui.SESSIONS), (True, tui.PANE)):
                    with self.subTest(view=view, borrowed=borrowed, inside=inside):
                        after = self.replacement({"@mw_view": view}, borrowed, inside)
                        self.assertEqual((after.ws, after.target_pane(), after.level), ("main", borrowed, level))
        self.assertEqual(self.replacement({}).level, tui.PROJECTS)

    def test_worker_conversation_is_not_an_ended_session(self):
        talk, running = "0000****-000000000002", "0000****-000000000003"
        self.rows += [data.Row(running, "busy", cwd=str(self.main)),
                      data.Row(talk, "ended", cwd=str(self.main)),
                      data.Row("0000****-000000000004", "ended", cwd=str(self.main))]
        with closing(store.connect()) as db:
            db.execute("INSERT INTO projects(id,name,root) VALUES('p','main',?)", (str(self.main),))
            db.execute("INSERT INTO contexts(id,project_id,title) VALUES('c','p','t')")
            for i, (provider, sid) in enumerate((("claude", talk), ("claude", running), ("claude", None),
                                                 ("codex", "0000****-000000000004"))):
                db.execute("INSERT INTO workers(id,context_id,project_id,cwd,provider,provider_id,mode) "
                           "VALUES(?,'c','p','/',?,?,'read-only')", (str(i), provider, sid))
        self.screen.all_ended = True
        self.screen.reload()
        self.assertEqual([r.session_id for r in self.screen.rows],
                         [self.sid, "0000****-000000000004"])
        shown = [c.row.session_id for c in self.screen.group("main")[1] if c.row]
        self.assertEqual(shown, [self.sid, "0000****-000000000004"])

    def test_finished_workers_are_hidden_until_all_ended(self):
        store.connect().close()
        worker = dict(role="worker", project="main", state="running", id="w", title="Job")
        self.replace(tui.sessions, "dashboard", return_value=({"%2": worker}, {}, {}))
        for state, always in (("starting", True), ("running", True), ("stopping", True), ("unknown", True),
                              ("waiting_input", True), ("succeeded", False), ("failed", False),
                              ("cancelled", False), ("interrupted", False)):
            worker["state"] = state
            for self.screen.all_ended in (False, True):
                for self.screen.plain in (False, True):
                    with self.subTest(state=state, all_ended=self.screen.all_ended, plain=self.screen.plain):
                        self.screen.reload()
                        shown = [c.sub.title for c in self.screen.group("main")[1] if c.kind == "sub"]
                        self.assertEqual("Job" in shown, always or self.screen.all_ended)
                        self.assertNotIn(("main", ("pane", "%2")), self.screen.lines())

    def test_walk_rows_across_projects(self):
        """j / k / g / G は、Project の行もセッションの行も続けて動き、NOTE と右のペインが付いていく。"""
        self.live.has_note, self.live.note_text = True, "# 目的\nNOTE-LIVE"
        for sid, cwd, body in (("done", str(self.main), "NOTE-DONE"), ("lost", "", "NOTE-LOST")):
            self.rows.append(data.Row(sid, "ended", name=sid, cwd=cwd, has_note=True, note_text="# 目的\n" + body))
        self.add_sessions("other", "idle")
        top = ("main", tui.PROJECTS, "# main")
        live, done = ("main", tui.SESSIONS, "NOTE-LIVE", "%1"), ("main", tui.SESSIONS, "NOTE-DONE", "")
        lost = (data.OTHER, tui.SESSIONS, "NOTE-LOST", "")
        servers = (data.SERVERS, tui.PROJECTS, "# (servers)", "")
        self.press()
        for step, (key, (ws, level, note, pane)) in enumerate((
                ("j", live), ("k", (*top, "%1")), ("j", live), ("j", done),
                ("j", ("other", tui.PROJECTS, "# other", "%13")), ("j", ("other", tui.SESSIONS, "No note yet", "%13")),
                ("k", ("other", tui.PROJECTS, "# other", "%13")), ("k", done),
                ("G", servers), ("j", servers), ("k", lost),
                ("g", (*top, "")),                          # 右は、main で最後に選んだ行(終了済み)のまま
                ("j", live), ("k", (*top, "%1")), ("\n", live), ("q", (*top, "%1")))):
            with self.subTest(step=step, key=key):
                frame = self.press(key)
                self.assertEqual((self.screen.ws, self.screen.level, self.screen.target_pane()), (ws, level, pane))
                shown = [word for word in ("# main", "# other", "# (servers)", "NOTE-LIVE", "NOTE-DONE", "NOTE-LOST", "No note yet") if word in frame]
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

    def test_walk_sessions_sharing_a_pane(self):
        self.share_pane()
        marked = []
        def addstr(y, x, value, attr):
            if x == 0 and attr & curses.A_REVERSE and value and not value.strip():
                marked.append(y)                         # 選択表示は、行の全体を反転の空白で塗ってから書く
            Terminal.addstr(self.window, y, x, value, attr)
        self.replace(self.window, "addstr", create=True, side_effect=addstr)
        self.press()
        for key, title, pane in (("j", "TALK-A", "%1"), ("j", "TALK-B", "%1"), ("j", "TALK-C", "%2"), ("k", "TALK-B", "%1")):
            with self.subTest(key=key, title=title):
                self.press()
                marked.clear()
                frame = self.press(key)
                lines = frame.splitlines()
                self.assertEqual([title in lines[y] for y in marked[-1:]], [True])
                self.assertEqual(len(marked), 2)         # キーの前と後の2回の描画で、1行ずつ
                self.assertEqual([t for t in ("TALK-A", "TALK-B", "TALK-C") if "NOTE-" + t in frame], [title])
                self.assertEqual((self.screen.current().row.title, self.screen.target_pane()), (title, pane))
        self.press("j", "j")
        self.assertEqual((self.screen.ws, self.screen.level), ("other", tui.PROJECTS))      # 最下行まで進める
        # 2行目に使うキーは、2行目の会話に効く
        edit = self.replace(tui, "edit_note")
        self.press("k", "k", "e")
        edit.assert_called_once_with(self.window, self.small)

    def test_pane_selection_picks_the_smallest_session_in_a_shared_pane(self):
        self.share_pane()
        self.screen.reload()
        self.screen.select_pane("main", "%1")
        self.assertIs(self.screen.current().row, self.small)
        self.rows[:] = [self.last, self.live, self.small]       # 既定の行を、%1 の会話ではなくする
        for borrowed, row in (("%1", self.small), ("%2", self.last)):
            for inside in (False, True):
                with self.subTest(borrowed=borrowed, inside=inside):
                    after = self.replacement({}, borrowed, inside)
                    self.assertIs(after.current().row, row)
                    self.assertEqual((after.ws, after.target_pane()), ("main", borrowed))

    def test_selection_stays_on_the_shown_pane_when_sharing_changes(self):
        """右の中にいる間に同じペインの会話が増減しても、右のペインは別の会話のものに替わらない。"""
        self.share_pane()
        a, b, c = self.rows
        third = data.Row("00000000-0000-0000-0000-000000000005", "idle", name="TALK-D", cwd=str(self.main), pane="%1")
        away = data.Row("00000000-0000-0000-0000-000000000006", "idle", name="TALK-E", cwd=str(self.home / "other"), pane="%1")
        gone = data.Row(a.session_id, "ended", name="TALK-A", cwd=str(self.main))       # 終わった会話の行。key は残る
        self.replace(tui, "manager_visible", return_value=True)
        self.replace(tui, "apply_layout")
        for name in ("label", "bind", "adopt_strays"):
            self.replace(self.screen, name)
        slot = self.screen.slot
        slot.borrowed = "%1"
        for inside, level in ((True, tui.PANE), (False, tui.SESSIONS)):
            for name, before, chosen, after, row in (
                    ("one to two", [c, a], a, [c, a, b], a), ("two to one, chosen stays", [c, a, b], a, [c, a], a),
                    ("two to one, chosen left", [c, a, b], a, [c, b], b), ("two to one, chosen ended", [c, a, b], a, [c, b, gone], b),
                    ("smallest of the rest", [c, a, third, b], a, [c, third, b], b), ("replaced by two", [c, a], a, [c, third, b], b),
                    ("other project", [c, a, away], a, [c, away], away)):
                with self.subTest(name, inside=inside):
                    slot.focused.return_value = False
                    self.rows[:] = before
                    self.screen.ws, self.screen.level, self.screen.inside, self.screen.inner = "main", tui.PROJECTS, False, {}
                    self.press(*"j" * (before.index(chosen) + 1))
                    self.assertIs(self.screen.current().row, chosen)
                    slot.focused.return_value = inside
                    slot.show.reset_mock()
                    for rows in (before, after, after):
                        self.rows[:] = rows
                        self.screen.ticks = -1               # 次の tick で読み直す
                        self.screen.tick()
                        self.assertEqual((self.screen.level, self.screen.target_pane()), (level, "%1"))
                    self.assertEqual({call.args for call in slot.show.call_args_list}, {("%1",)})
                    self.assertIs(self.screen.current().row, row)
                    self.assertEqual(self.screen.ws, "other" if row is away else "main")

    def test_selection_returns_to_the_default_row_without_a_session_in_the_pane(self):
        self.share_pane()
        a, b, c = self.rows
        self.rows[:] = [c, a, b]
        self.press("j", "j")
        self.rows[:] = [c]
        self.panes[:] = [p for p in self.panes if p.pane_id != "%1"]
        self.press()
        self.assertIs(self.screen.current().row, c)
        # Project の一覧にいる間は、残った会話が別の Project のものでも、選んでいる Project は動かない
        away = data.Row("00000000-0000-0000-0000-000000000006", "idle", name="TALK-E", cwd=str(self.home / "other"), pane="%2")
        self.press("g")
        self.rows[:] = [away]
        self.press()
        self.assertEqual((self.screen.ws, self.screen.level), ("main", tui.PROJECTS))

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

    def test_help_is_complete_in_the_left_pane(self):
        """左のペインの幅(44〜72 桁)で、キーの案内が1つも欠けない。h と a の案内は、いまの向きに合わせて変わる。"""
        for width in (44, 50, 72):
            self.window.size = (58, width)
            for keys, level, ended, plain in (((), tui.PROJECTS, False, False), (("h", "a"), tui.PROJECTS, True, True),
                                              (("\n",), tui.SESSIONS, True, True), (("h", "a"), tui.SESSIONS, False, False)):
                with self.subTest(width=width, level=level, ended=ended):
                    frame = self.press(*keys)
                    self.assertEqual((self.screen.level, self.screen.all_ended, self.screen.plain), (level, ended, plain))
                    for part in tui.help_parts(level, ended, plain):
                        self.assertIn(part, frame)
                    self.assertIn("h: recent ended" if ended else "h: all ended", frame)
                    self.assertIn("a: hide other panes" if plain else "a: other panes", frame)
                    self.assertIn("J/K: scroll note", frame)
            self.press("q")

    def test_project_row_shows_settings_not_the_note(self):
        self.live.has_note, self.live.note_text = True, "NOTE-LIVE"
        frame = self.press()
        for text in ("─ PROJECT ─", "# main", "  1  src", "  2  ~/shared repo", "Model        demo"):
            self.assertIn(text, frame)
        self.assertNotIn("NOTE-LIVE", frame)
        frame = self.press("j")
        self.assertIn("NOTE-LIVE", frame)
        self.assertNotIn("─ PROJECT", frame)

    def test_session_keys_on_a_project_row(self):
        for key in "xormfR":
            self.assertIn("Press Enter to open the project, then %s on a session" % key, self.press(key))
        self.assertEqual((self.screen.level, self.screen.confirm, self.screen.mover, self.screen.modeler),
                         (tui.PROJECTS, None, None, None))
        self.launch.assert_not_called()

    def test_form_takes_letters_and_cancel_keeps_the_file(self):
        before = self.config.read_bytes()
        for key in "Ne":
            self.assertIn("j_", self.press("g", key, "j"))
            self.assertEqual((self.screen.ws, self.screen.target_pane()), ("main", "%1"))
            self.assertIn("Cancelled", self.press("\x1b"))
            self.assertIsNone(self.screen.adder)
            self.assertEqual(self.config.read_bytes(), before)

    def test_edit_form_starts_with_the_current_values(self):
        frame = self.press("e")
        for text in ("Edit project", "Name         main_", "  ~/main", "  1  src", "  2  ~/shared repo",
                     "Description  Demo work", "Model        demo"):
            self.assertIn(text, frame)

    def test_note_position_and_scroll_keep_the_selection(self):
        self.live.has_note, self.live.note_text = True, "\n".join("line %02d" % i for i in range(80))
        frame = self.press("j")
        height = self.screen.note_h
        self.assertIn(" 1-%d/80 ─" % height, frame)
        for keys, top in ((("J",), 1), (("\x04",), 1 + height // 2), (("\x15",), 1), (("K",), 0)):
            frame = self.press(*keys)
            self.assertIn(" %d-%d/80 ─" % (top + 1, top + height), frame)
            self.assertEqual((self.screen.level, self.screen.target_pane()), (tui.SESSIONS, "%1"))

    def test_plain_pane_never_shows_a_note(self):
        self.live.has_note, self.live.note_text = True, "NOTE-LIVE"
        edit = self.replace(tui, "edit_note")
        frame = self.press("a", "j", "j")
        self.assertEqual(self.screen.target_pane(), "%2")
        self.assertIn("No Claude Code session", frame)
        self.assertNotIn("NOTE-LIVE", frame)
        self.assertIn("Not a Claude Code session", self.press("e"))
        edit.assert_not_called()
        self.assertIn("NOTE-LIVE", self.press("k"))
        self.assertEqual(self.screen.target_pane(), "%1")

    def test_old_switch_keys_do_nothing_in_the_list(self):
        self.add_sessions("other", "idle")
        self.press("j")
        for key in ("\x0e", "\x10"):                       # C-n / C-p
            self.press(key)
            self.assertEqual((self.screen.ws, self.screen.level, self.screen.target_pane()), ("main", tui.SESSIONS, "%1"))

    def test_ended_session_without_a_directory_is_not_resumed(self):
        self.live.state, self.live.cwd = "ended", ""
        self.assertIn("Could not find the directory", self.press("G", "k", "r"))
        self.launch.assert_not_called()

    def test_broken_projects_file_while_running(self):
        """動いている間に projects.json が壊れても、一覧は警告を出して動き続け、直せば戻る。"""
        good = self.config.read_text()
        self.press("j")
        self.config.write_text("{broken")
        self.screen.reload()
        self.screen.draw()
        frame = self.window.text
        self.assertIn("invalid JSON", frame)
        self.assertEqual([g.group for g, _ in self.screen.groups], [data.OTHER, data.SERVERS])
        self.assertEqual((self.screen.ws, self.screen.level), (data.OTHER, tui.PROJECTS))
        self.assertIn("Review", frame)
        self.assertEqual((self.press("j"), self.screen.target_pane())[1], "%1")
        self.config.write_text(good)
        self.screen.reload()
        self.assertEqual([g.group for g, _ in self.screen.groups], ["main", "other", data.SERVERS])

    def test_process_guard(self):
        kill = self.replace(os, "kill")
        self.live.pid = 314
        ps = self.replace(tui.subprocess, "run", return_value=Mock(stdout="/bin/sh\n"))
        self.assertFalse(tui.close_session(self.live))
        kill.assert_not_called()
        ps.return_value.stdout = "/usr/local/bin/claude\n"
        self.assertTrue(tui.close_session(self.live))
        kill.assert_called_once_with(314, tui.signal.SIGTERM)
