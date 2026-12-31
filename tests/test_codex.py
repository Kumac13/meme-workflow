"""Codex の会話の行。DB は一時フォルダに作った sqlite、tmux と open は偽物を使う。"""
import argparse
from contextlib import closing
import curses
import io
import json
import os
import re
import shlex
import sqlite3
import threading
import time
import unittest
from unittest.mock import MagicMock, Mock, patch

import test_orchestration
import test_original_tui
import test_wake
from meme_workflow import codex_threads, data, journal, notice, providers, runner, sessions, store, tui, wake, workers
from meme_workflow.providers import codex

CLI, APP, CHILD, PAST = ("01a2b0b7-%s-72c3-9e4f-da849947025a" % n for n in ("224a", "224b", "224c", "224d"))
CLAUDE = CLI[:14] + "4" + CLI[15:]      # Claude Code の ID は、UUID の版が 4
DESKTOP = "/Applications/Some App.app/Contents/Resources/codex-cli/codex -c features.x=true app-server --analytics-default-enabled"
TITLE = 'tui.terminal_title=["thread-id","run-state","activity"]'
# 親は、ファイルを書けず、サンドボックスの外で動かすものを人が承認する
ACCESS = "--sandbox read-only --ask-for-approval on-request -c 'approvals_reviewer=\"user\"'"


class Case(unittest.TestCase):
    base = test_original_tui.OriginalScreen
    replace, press, delegate, listed = base.replace, base.press, base.delegate, base.listed
    del base            # 残すと、元のテストもここで集まる

    def setUp(self):
        test_original_tui.OriginalScreen.setUp(self)
        self.codex = self.home / "codex"
        self.codex.mkdir()
        self.replace(codex_threads, "_links", new={})
        self.replace(codex_threads, "_locks", new=(float("-inf"), None, True))
        self.replace(codex_threads, "_closed", new=set())
        self.output = self.replace(codex_threads, "output", side_effect=self.answer)
        self.clock = self.replace(codex_threads.time, "monotonic", return_value=1000)
        self.held = {}          # pid → (端末, 開いているロックの ID)。lsof と ps の偽の答え
        self.broken = False     # lsof が失敗する
        self.thread(PAST, name="Past")
        self.thread(CHILD, name="Review by guardian", source='{"subagent":{"other":"guardian"}}', kind="guardian_review")

    def answer(self, command, *args, strict=False):
        if command == "ps":
            return "".join("%5s %s\n" % (pid, tty) for pid, (tty, _) in self.held.items())
        self.assertIn(str(self.codex / "thread-writer-locks"), args)
        self.assertTrue(strict)
        if self.broken:
            return None
        return "".join("p%s\n" % pid + "".join("f5\nn/x/%s.lock\n" % sid for sid in ids) for pid, (_, ids) in self.held.items())

    def daemon(self):
        """共有のデーモンの pid は 90。"""
        (self.codex / "app-server-daemon").mkdir(exist_ok=True)
        (self.codex / "app-server-daemon/daemon.pid").write_text('{"pid": 90}')

    def note(self, sid, **fields):
        """会話の Note。data.build_rows は、動いている Claude Code でない Note を、終了したセッションの行にする。"""
        self.rows.append(data.Row(sid, "ended", cwd=str(self.main), has_note=True, **fields))

    def later(self):
        self.clock.return_value += codex_threads.LOOK_EVERY

    def lock(self, sid):
        (self.codex / "thread-writer-locks").mkdir(exist_ok=True)
        (self.codex / "thread-writer-locks" / (sid + ".lock")).touch()

    def db(self, name, *statements):
        with closing(sqlite3.connect(self.codex / name)) as db, db:
            for sql, values in statements:
                db.execute(sql, values)

    def thread(self, sid, name=None, cwd="main", source="vscode", kind="user", originator="codex-tui", turns=(), moved=0):
        rollout = self.codex / (sid + ".jsonl")
        rollout.write_text(json.dumps(dict(type="event_msg", payload=dict(type="token_count", info=dict(last_token_usage=dict(
            input_tokens=87498, cached_input_tokens=87373, total_tokens=87651))))) + "\n")
        self.db("state_5.sqlite", ("CREATE TABLE IF NOT EXISTS threads(id TEXT PRIMARY KEY, name TEXT, title TEXT, cwd TEXT, recency_at_ms "
                                   "INTEGER, source TEXT, thread_source TEXT, originator TEXT, archived INTEGER, updated_at_ms INTEGER, "
                                   "model TEXT, rollout_path TEXT)", ()),
                ("INSERT INTO threads VALUES(?,?,?,?,1000,?,?,?,0,?,'gpt-6.2-sol',?)",
                 (sid, name, "最初の発言\nの全文", str(self.home / cwd), source, kind, originator, int((moved or time.time()) * 1000), str(rollout))))
        self.db("thread_history_1.sqlite", ("CREATE TABLE IF NOT EXISTS thread_turns(thread_id TEXT, rollout_ordinal INTEGER, "
                                            "status TEXT, started_at INTEGER, completed_at INTEGER)", ()),
                *(("INSERT INTO thread_turns VALUES(?,?,?,1,2)", (sid, i, status)) for i, status in enumerate(turns)))

    def pane(self, title, command="codex", pane="%5"):
        self.panes[:] = [p for p in self.panes if p.pane_id != pane]
        self.panes.append(data.TmuxPane("work", 0, 0, pane, command, str(self.main), False, 80, 24, title))

    def items(self):
        self.screen.reload()
        return [c for _, children in self.screen.groups for c in children if c.row is not None and c.row.provider == "codex"]

    def only(self):
        item, = self.items()
        return item

    def select(self):
        self.screen.reload()
        item = self.only()
        self.screen.ws, self.screen.level, self.screen.inner[item.group] = item.group, tui.SESSIONS, item.key


class Codex(Case):
    def test_pane_with_the_id_is_a_selectable_row(self):
        self.thread(CLI, name="Fix the build")
        self.pane(CLI[:29] + "... | Ready")
        item = self.only()
        self.assertEqual((item.group, item.key, item.row.session_id, item.row.title), ("main", ("pane", "%5"), CLI, "Fix the build"))
        self.assertTrue(item.selectable)
        self.assertRegex(self.press("g", "j"), r"(?m)^   Fix the build +S:87k  idle +\d+d$")
        self.assertRegex(self.window.text, r"─ NOTE +sol 87k ─")
        self.press("\n")
        self.assertEqual(self.screen.target_pane(), "%5")
        self.screen.slot.show.assert_called_with("%5", True)
        self.screen.slot.focus.assert_called_once_with()

    def test_question_is_hidden_after_codex_closed_its_database(self):
        """Codex が DB を閉じると -wal と -shm が無くなり、読み取り専用では開けない。"""
        self.thread(CLI, name="Fix", turns=["completed"])
        self.delegate(("%7", "waiting_input", CLI, "Ask", False))
        for path in self.codex.glob("*.sqlite"):
            with closing(sqlite3.connect(path)) as db:
                db.execute("PRAGMA journal_mode=WAL")
            for end in ("-wal", "-shm"):                        # macOS の sqlite は、閉じても残す
                path.with_name(path.name + end).unlink(missing_ok=True)
        self.assertFalse(any("Ask" in row for row in self.listed()))
        self.assertFalse(list(self.codex.glob("*.sqlite-*")))   # 読むだけで、何も作らない

    def test_list_is_unchanged_when_the_database_cannot_be_read(self):
        self.thread(CLI)
        self.pane("codex")
        self.delegate(("%7", "running", CLI, "Work", False))
        for path in self.codex.iterdir():
            path.unlink()
        before = self.press()
        self.pane(CLI + " | Ready")
        self.thread(CLI)
        state, history = self.codex / "state_5.sqlite", self.codex / "thread_history_1.sqlite"
        good = {path: path.read_bytes() for path in (state, history)}
        self.assertNotEqual(self.press(), before)
        for path in (state, history):
            for damage in ("missing", "broken", "columns"):
                with self.subTest(path=path.name, damage=damage):
                    for each, body in good.items():
                        each.write_bytes(body)
                    path.unlink()
                    if damage == "broken":
                        path.write_text("これは DB ではない" * 100)
                    elif damage == "columns":
                        self.db(path.name, ("CREATE TABLE threads(id TEXT)", ()), ("CREATE TABLE thread_turns(id TEXT)", ()))
                    self.assertEqual(self.press(), before)
                    self.assertEqual(path.exists(), damage != "missing")      # 読むだけで、作らない

    def test_note_operations(self):
        self.thread(CLI, name="Fix")
        self.pane(CLI + " | Ready")
        self.press("g", "j")
        self.assertEqual(self.screen.current().row.session_id, CLI)
        with patch.object(tui, "close_session") as close, patch.object(tui, "edit_note") as edit:
            self.press("e")
            edit.assert_called_once_with(self.window, self.screen.current().row)
            self.assertIn("Move to:", self.press("m"))
            self.assertIn("Cancelled", self.press("\x1b"))
            self.pane(CLI[:29] + "... | Ready")
            self.db("state_5.sqlite", ("DELETE FROM threads WHERE id=?", (CLI,)))
            for key in ("e", "m", "f", "R"):                    # ID の残りが分からないと、Note の名前が決まらない
                with self.subTest(key):
                    self.assertIn("The ID of this session is not known yet", self.press(key))
                    self.assertEqual((self.screen.confirm, self.screen.mover, self.screen.modeler), (None, None, None))
            self.lock(CLI)                                      # ロックのファイルがあれば分かる
            self.assertIn("Move to:", self.press("m"))
            close.assert_not_called()
            edit.assert_called_once()
        self.launch.assert_not_called()

    def test_resume(self):
        self.thread(CLI, name="Fix", cwd="main/src")
        self.note(CLI)
        self.delegate(("%7", "running", CLI, "Work", False))
        self.select()
        with patch.object(wake, "ensure") as ensure:
            self.press("r")
            self.launch.assert_called_once_with("main", str(self.main / "src"),
                                                "codex resume %s -c '%s' %s" % (CLI, TITLE, ACCESS), "Codex")
            ensure.assert_not_called()                      # 起こさない。閉じている間に終わった分は、次の発言のときに hook が渡す
            self.pane(CLI + " | Ready")
            self.assertIn("Only ended sessions can be resumed", self.press("r"))
        self.launch.assert_called_once()

    def test_close(self):
        self.thread(CLI, name="Fix")
        self.pane(CLI + " | Working")
        self.select()
        self.tmux.side_effect = lambda *args: "/dev/ttys005\n" if "#{pane_tty}" in args else ""
        foreground = " 11 11 12 -zsh\n 12 12 12 /opt/bin/codex\n 13 13 12 node\n"
        for table, closed in ((foreground, True), (" 11 11 11 -zsh\n 12 12 11 codex\n", False), ("", False)):
            with self.subTest(table), patch.object(tui.subprocess, "run") as run, patch.object(os, "kill") as kill, \
                    patch.object(tui, "wait_exit") as wait:
                run.return_value.stdout = table
                self.assertIn('Close Codex session "Fix" (busy)? (y/n)', self.press("x"))
                kill.assert_not_called()
                self.assertIn(('Closed "Fix"' if closed else 'Could not close "Fix"'), self.press("y"))
                self.assertEqual([c.args for c in kill.call_args_list], [(12, tui.signal.SIGTERM)] if closed else [])
                if closed:
                    wait.assert_called_once_with([12])
        self.tmux.assert_any_call("if-shell", "-F", "-t", "%5", "#{m:started*,#{@mw_pane}}", "set-option -p -t %5 @mw_pane 'closing'")

    def test_running_worker_is_not_a_conversation(self):
        """担当の会話の ID は動いている間に保存され、担当の行だけになる。"""
        self.thread(CLI, name="[meme-workflow] あなたは", source="exec")
        self.lock(CLI)
        self.held = {"50": ("?? codex", [CLI])}
        self.delegate(("%7", "running", None, "Work", False))
        self.assertEqual(self.only().row.session_id, CLI)
        shown = []

        def poll():                     # 会話の行が消えるまで動き続け、消えなければ10回で終わる
            shown.append(len(self.items()))
            return None if shown[-1] and len(shown) < 10 else 0
        process = Mock(pid=1, returncode=0, poll=poll, stdin=MagicMock(), stderr=io.BytesIO(), stdout=io.BytesIO(
            json.dumps(dict(type="thread.started", thread_id=CLI)).encode()))
        with closing(store.connect()) as db:
            db.execute("UPDATE workers SET provider='codex'")
            db.execute("UPDATE dispatches SET pid=?,checkout=?", (os.getpid(), str(self.main)))
            with patch.object(providers, "probe", return_value=dict(modes=["edit"])), \
                    patch.object(runner.subprocess, "Popen", return_value=process):
                runner.execute(db, workers.attempt(db, "d7"), "topic", providers.Response(), "token", threading.Event(), Mock())
            row = workers.attempt(db, "d7")
        self.assertEqual((row["state"], row["provider_id"], shown[-1]), ("running", CLI, 0))
        self.assertTrue(any("Work" in line for line in self.listed()))

    def test_new_asks_what_to_start(self):
        """設定が既定の Project で、Claude Code と Codex のどちらでも始められる。"""
        which = self.replace(tui.shutil, "which", return_value="/bin/codex")
        self.assertIn("No sessions in other. Press n to start Claude Code or Codex", self.press("j", "j", "\n"))
        self.assertIn("n: new session", self.window.text)
        self.assertIn("\n PROJECTS  other\n Start:   [1] Claude Code (default)   [2] Codex   Esc: cancel", self.press("n"))
        self.press("3", "x", "j", curses.KEY_DOWN)              # ほかのキーは受けない
        self.assertEqual((self.screen.starter.group, self.screen.ws), ("other", "other"))
        self.assertIn("Cancelled", self.press("\x1b"))
        self.assertIsNone(self.screen.starter)
        self.launch.assert_not_called()
        self.press("n", "2")
        self.launch.assert_called_once_with("other", str(self.home / "other"), "codex -c '%s' %s" % (TITLE, ACCESS), "Codex")
        for key in ("1", "\n", "\r", curses.KEY_ENTER):
            with self.subTest(key):
                self.press("n", key)
                self.launch.assert_called_with("other", str(self.home / "other"), data.claude_command(None))
        self.assertIn("Dir:", self.press("g", "n", "2"))        # 場所の選び方は Claude Code と同じ
        self.press("2")
        self.launch.assert_called_with("main", str(self.main / "src"), "codex -c '%s' %s" % (
            TITLE, ACCESS), "Codex")         # default_model は Claude Code のものなので渡さない
        self.launch.reset_mock()
        which.return_value = None
        self.assertIn("Codex CLI executable not found", self.press("n", "2"))
        self.assertEqual((self.screen.starter, self.screen.picker), (None, None))
        self.launch.assert_not_called()

    def test_claude_parent_that_is_starting(self):
        """p の直後は、Note だけの行の state が起動中に変わる。並べ替えで落ちず、作業中のものと並べる。"""
        def note(sid, since):
            return data.Row(sid, "ended", name=sid, cwd=str(self.main), since_ms=since)
        self.thread(CLI, name="Fix")
        self.delegate()
        with closing(store.connect()) as db:
            db.execute("INSERT INTO parents(id,project_id,provider_id,cwd,pane,selected,state) "
                       "VALUES('p','p','opened',?,'%9',1,'starting')", (str(self.main),))
        self.panes.append(data.TmuxPane("mw-main", 0, 0, "%9", "sh", str(self.main), False, 80, 24))
        self.replace(sessions, "tmux", side_effect=lambda *a: "p|%d|1\n" % time.time() if "%9" in a else "")
        for title, first in (("Ready", [(CLI, "idle"), ("opened", "starting")]),
                             ("Working", [("opened", "starting"), (CLI, "busy")])):
            self.pane(CLI + " | " + title)
            for since in (3, 2, 1):                             # ほかの Note の前、間、後ろ
                with self.subTest(title=title, since=since):
                    self.rows[:] = sorted([note("opened", since), note("a", 2), note("b", 1)], key=data.row_order)
                    self.screen.reload()
                    self.assertEqual([(r.session_id, r.state) for r in self.screen.rows], first + [("a", "ended"), ("b", "ended")])

    def test_desktop_conversation(self):
        """開いている間は、アプリがほかの会話と一緒に持っているので閉じられない。閉じた後は、Claude Code と同じく r で再開できる。"""
        self.replace(tui.shutil, "which", return_value="/bin/codex")
        self.thread(APP, name="Chat", originator="Codex Desktop")
        self.note(APP)
        self.lock(APP)
        self.held = {"91": ("?? " + DESKTOP, [APP])}
        self.select()
        with patch.object(tui, "close_session") as close:
            for key in ("x", "R"):
                self.assertIn("Not a Codex CLI session", self.press(key))
                self.assertEqual((self.screen.confirm, self.screen.modeler), (None, None))
            close.assert_not_called()
        self.assertIn("Only ended sessions can be resumed", self.press("r"))
        self.launch.assert_not_called()
        self.held = {}
        self.later()
        self.select()
        with patch.object(wake, "ensure"):
            self.press("r")
        self.assertIn("codex resume %s -c " % APP, self.launch.call_args.args[2])

    def test_close_without_a_pane(self):
        """tmux の外の CLI は、Claude Code と同じく x と R で終わらせられる。"""
        self.replace(tui.shutil, "which", return_value="/bin/codex")
        self.thread(CLI, name="Fix")
        self.lock(CLI)
        self.held = {"50": ("ttys09 codex", [CLI])}
        self.select()
        with patch.object(os, "kill") as kill, patch.object(tui, "wait_exit"), patch.object(data, "pid_alive", return_value=False):
            self.assertIn('Close Codex session "Fix"? (y/n)', self.press("x"))
            self.assertIn('Closed "Fix"', self.press("y"))
            kill.assert_called_once_with(50, tui.signal.SIGTERM)
            self.launch.assert_not_called()
            self.press("R", "\n")
            self.assertEqual(kill.call_count, 2)
            self.launch.assert_called_once()
        self.held = {"90": ("??", [CLI])}
        self.daemon()
        self.assertIn("This session is not in a tmux pane", self.press("x"))    # デーモンは、ほかの会話も持っている

    def test_side_panes_close_after_the_conversation(self):
        """隣のペインを閉じる判断も Claude Code と同じ。Codex が終わって、続けて2回見当たらないとき。"""
        side = tui.Side("work", "%5", "tig", "", True, "/")
        self.replace(tui, "side_panes", return_value=({"%5", "%6"}, {"%6": side}))
        killed = lambda: [c.args for c in self.tmux.call_args_list if c.args[0] == "kill-pane"]
        self.thread(CLI, name="Fix")
        self.pane(CLI + " | Ready")
        for title, command, gone in ((CLI + " | Ready", "codex", False), ("分からない題", "codex", False), ("分からない題", "zsh", True)):
            self.pane(title, command)
            for _ in range(3):
                self.screen.reload()
                for write in self.screen.later:
                    write()
                self.screen.later.clear()
            self.assertEqual(bool(killed()), gone, (title, command))

    def test_conversation_held_by_desktop_opens_in_the_app(self):
        held = {"91": ("?? " + DESKTOP, [CLI])}
        self.delegate(("%7", "running", CLI, "Work", False))
        for case, originator, pane in (("cli", "codex-tui", False), ("cli in a pane", "codex-tui", True),
                                       ("desktop", "Codex Desktop", False)):
            with self.subTest(case):
                for name in ("state_5.sqlite", "thread_history_1.sqlite"):
                    (self.codex / name).unlink(missing_ok=True)
                self.thread(CLI, name="Fix", originator=originator)
                self.lock(CLI)
                self.held = held
                if pane:
                    self.pane(CLI + " | Ready")
                else:
                    self.panes[:] = [p for p in self.panes if p.pane_id != "%5"]
                self.later()
                self.select()
                self.screen.slot.focus.reset_mock()
                with patch.object(tui.subprocess, "run") as run:
                    for key in ("\n", "i"):
                        run.reset_mock()
                        run.return_value.returncode = 0
                        self.assertNotIn("not in a tmux pane", self.press(key))
                        self.assertEqual([c.args[0] for c in run.call_args_list], [["open", "codex://threads/" + CLI]])
                        run.return_value.returncode = 1
                        self.assertIn("Could not open the session", self.press(key))
                self.assertIn("Only ended sessions can be resumed", self.press("r"))
                self.screen.slot.focus.assert_not_called()
                self.launch.assert_not_called()


class LikeClaude(Case):
    """同じ場面を Claude Code と Codex で作り、一覧の出方が同じことを確かめる。違うのは Codex の印だけ。"""

    def scene(self, provider, state="idle", cwd="other", pane=True, note=None, workers=()):
        """会話 CLI の行がある画面。state が ended なら閉じている。pane が偽なら、開いているが tmux の外。"""
        sid = CLI if provider == "codex" else CLAUDE
        self.rows[1:] = []
        self.panes[2:] = []
        self.held = {}
        for path in [*self.codex.glob("*.sqlite"), *self.codex.glob("thread-writer-locks/*")]:
            path.unlink()
        if note is not None:
            note.setdefault("note_text", "---\ntask: 7\n---\n# 目的\n本文")
        opened = state != "ended"
        if provider == "claude":
            talk = self.home / "projects/x" / (sid + ".jsonl")
            talk.parent.mkdir(parents=True, exist_ok=True)
            talk.touch()
            (self.home / "sessions").mkdir(exist_ok=True)
            if opened or note is not None:
                self.rows.append(data.Row(sid, state, name="Fix", cwd=str(self.home / cwd), pane="%5" if pane and opened else "",
                                          model="sol" if opened else "", context_tokens=87498 if opened else 0,
                                          has_note=note is not None, since_ms=0 if opened else 5, **(note or {})))
        else:
            self.thread(CLI, name="Fix", cwd=cwd, turns=["completed" if state == "idle" else "inProgress"])
            self.lock(CLI)
            if opened:
                self.held = {"50": ("ttys05 codex", [CLI])}
            if note is not None:
                self.note(CLI, since_ms=5, **note)
        if opened and pane:
            self.pane(CLI + (" | Ready" if state == "idle" else " | Working") if provider == "codex" else "x",
                      "codex" if provider == "codex" else "claude")
            self.panes[-1].path = str(self.home / cwd)
        with closing(store.connect()) as db:
            for table in ("dispatches", "workers", "contexts", "projects"):
                db.execute("DELETE FROM " + table)
        self.delegate(*[("%%%d" % (7 + i), worker, sid, "Work %d" % i, False) for i, (worker, _) in enumerate(workers)])
        with closing(store.connect()) as db:
            db.execute("INSERT INTO projects(id,name,root) VALUES('o','other',?)", (str(self.home / "other"),))
            for i, (_, project) in enumerate(workers):
                if project == "other":
                    db.execute("UPDATE workers SET project_id='o' WHERE id=?", ("worker%d" % (7 + i),))
        live = dict(tui.data.load_live_sessions())
        if provider == "claude" and opened:
            live[sid] = dict(sessionId=sid, pid=1, status=state)
        self.replace(data, "load_live_sessions", return_value=live)
        self.later()
        self.screen.reload()
        found = []
        for group, children in self.screen.groups:
            for c in children:
                if c.row is not None and c.row.session_id == sid:
                    found.append((group.group, c.key if c.key[0] == "pane" else c.key[0], c.pane and c.pane.pane_id, c.row.shown_state, c.row.title, c.row.task,
                                  c.row.status, c.row.has_note, c.row.note_text, c.tree))
                elif c.kind == "sub" and c.sub.title.startswith("Work"):
                    found.append((group.group, c.sub.title, c.sub.state, c.tree))
        return found

    def both(self, **scene):
        claude, codex = (self.scene(provider, **dict(scene, note=scene.get("note") and dict(scene["note"])))
                         for provider in ("claude", "codex"))
        self.assertEqual(claude, codex)
        self.assertLessEqual(sum(len(f) > 4 for f in codex), 1)         # 1つの会話は1行まで
        return codex

    def test_question_follows_whether_the_parent_is_open(self):
        """質問を残して終わった担当は、親が開いている間だけ返事待ち。DB の状態は変えない。"""
        job = (("waiting_input", "main"),)
        for note, state, pane in ((None, "idle", True), (dict(purpose="目的の行"), "busy", False)):     # 2つ目は、開き直した後
            with self.subTest(note=note, state=state, pane=pane):
                self.screen.all_ended = False
                self.assertIn(("main", "Work 0", "waiting_input", ""), self.both(state=state, pane=pane, note=note, workers=job))
                self.assertEqual([f for f in self.both(state="ended", note=note, workers=job) if len(f) == 4], [])
                self.screen.all_ended = True
                done = self.both(state="ended", note=note, workers=job)
                self.assertIn(("main", "Work 0", "succeeded", ""), done)
                with closing(store.connect()) as db:
                    self.assertEqual(db.execute("SELECT state FROM dispatches").fetchone()[0], "waiting_input")
                self.assertEqual(done, self.both(state="ended", note=note, workers=(("succeeded", "main"),)))

class Notes(Case):
    """Codex の会話の Note。ここでは、本物の data.build_rows とファイルを使う。"""

    def setUp(self):
        real = data.build_rows
        super().setUp()
        data.build_rows.side_effect = real
        self.replace(data, "load_live_sessions", return_value={})
        self.thread(CLI, name="Fix", cwd="other")
        self.pane(CLI + " | Ready")

    def move(self, key):
        self.select()
        self.press("m", key)
        return self.only()

    def test_move(self):
        self.assertEqual(self.only().group, "other")
        item = self.move("1")
        self.assertEqual((item.group, item.key, self.screen.ws, self.screen.current().key), ("main", ("pane", "%5"), "main", item.key))
        self.assertIn('Moved to "main"', self.window.text)
        self.assertIn("project: main", data.note_path(CLI).read_text())
        self.panes[:] = [p for p in self.panes if p.pane_id != "%5"]    # 閉じても、同じ Project に残る
        self.assertEqual((self.only().group, self.only().row.state), ("main", "ended"))
        self.assertEqual(self.move("0").group, "other")
        self.assertIn("Override removed. Now in other", self.window.text)
        self.assertNotIn("project:", data.note_path(CLI).read_text())

    def test_fork_and_rotate(self):
        self.replace(tui.shutil, "which", return_value="/bin/codex")
        self.launch.return_value = "%6"
        data.set_note_project(CLI, "main", str(self.home / "other"))
        self.select()
        models = [("gpt-6.2-sol", 3), ("gpt-6.3-astra", 1), ("gpt-6.1-sol", 6), ("gpt-hidden", 2), ("gpt-6-luna", 9)]
        self.assertIn("Model:   [1] default (codex default)   Esc: cancel", self.press("f"))
        self.press("\x1b")
        (self.codex / "models_cache.json").write_text(json.dumps(dict(models=[
            dict(slug=m, priority=n, visibility="hide" if m == "gpt-hidden" else "list") for m, n in models])))
        self.assertIn("Model:   [1] default (codex default)   [2] gpt-6.3-astra   [3] gpt-6.2-sol   [4] gpt-6-luna   Esc: cancel",
                      re.sub(r"(\S)\s+(\[\d\]|Esc)", r"\1   \2", self.press("f")))
        self.press("5", "4")
        self.assertIn("--model gpt-6-luna", self.launch.call_args.args[2])
        self.screen.pending.clear()
        self.select()
        self.press("f", "\n")
        group, cwd, command, product = self.launch.call_args.args
        name, prompt, *options = shlex.split(command)
        self.assertEqual((group, cwd, product, name, options[:2]), ("main", str(self.home / "other"), "Codex", "codex", ["-c", TITLE]))
        self.assertIn("引き継ぎ元の Note %s を読んで" % data.note_path(CLI), prompt)
        self.thread(APP, name="New", cwd="other")                       # 起動した会話も、元と同じ Project に出す
        self.pane(APP + " | Ready", pane="%6")
        self.assertEqual({i.row.session_id: i.group for i in self.items()}, {CLI: "main", APP: "main"})
        self.assertIn("project: main", data.note_path(APP).read_text())
        self.launch.reset_mock()
        with patch.object(tui, "close_session", return_value=True) as close, patch.object(tui, "wait_exit"), \
                patch.object(data, "pid_alive", return_value=False):
            self.pane(CLI + " | Working")
            self.lock(CLI)
            self.held = {"90": ("??", [CLI])}
            self.daemon()
            self.screen.reload()
            self.screen.inner["main"] = ("pane", "%5")
            self.assertIn("Not rotated", self.press("R", "\n"))         # 共有のデーモンの中で、作業が続く
            close.assert_not_called()
            self.pane(CLI + " | Ready")
            self.assertIn('Rotated "', self.press("R", "\n"))
            close.assert_called_once()
        self.launch.assert_called_once()


class DefaultTitle(Case):
    """設定を変えずに起動した codex。lsof と ps の答えは偽物にする。"""

    def setUp(self):
        super().setUp()
        self.replace(codex_threads, "tmux", side_effect=lambda *args: "\n".join(
            "%s /dev/ttys0%s" % (p.pane_id, p.pane_id[1:]) for p in self.panes))
        (self.codex / "app-server-daemon").mkdir()
        (self.codex / "app-server-daemon/daemon.pid").write_text('{"pid": 90}')

    def linked(self):
        return {c.pane.pane_id: c.row.session_id for c in self.items() if c.pane is not None}

    def test_alone_and_with_the_daemon(self):
        self.thread(CLI, name="Fix the build")
        self.thread(APP)                                        # 名前がまだ無い。最初の発言が題に出る
        self.pane("⠧ Fix the build | main")
        self.pane("[ ! ] Action Required | 最初の発言 の全文 | main", pane="%6")
        self.held = {"50": ("ttys05", [CLI, PAST]), "90": ("??", [APP, "spare"])}     # 起動時から余分に1つ開いている
        self.assertEqual(self.linked(), {"%5": CLI, "%6": APP})
        for title, state in (("Fix the build | main", "idle"), ("⠧ Fix the build | main", "busy"),
                             ("[ . ] Action Required | Fix the build | main", "idle")):
            self.pane(title)
            row = next(c.row for c in self.items() if c.pane.pane_id == "%5")
            self.assertEqual((row.shown_state, row.title), (state, "Fix the build"))
        self.pane("Fix the build | main")
        self.delegate(("%7", "running", CLI, "Work", False))
        self.screen.reload()
        self.screen.ws, self.screen.level, self.screen.inner["main"] = "main", tui.SESSIONS, ("pane", "%5")
        self.assertRegex(self.press(), r"(?m)^   Fix the build +S:87k  waiting.*\n   └ Work +running$")
        self.press("\n")
        self.screen.slot.show.assert_called_with("%5", True)

    def test_resume_through_the_daemon_that_still_holds_it(self):
        self.thread(CLI, name="Fix")
        self.lock(CLI)
        self.held = {"90": ("??", [CLI])}
        self.delegate(("%7", "running", CLI, "Work", False))
        self.select()
        self.replace(wake, "ensure")
        self.press("r")
        self.launch.assert_called_once_with("main", str(self.main), "codex resume " + CLI, "Codex")
        self.launch.reset_mock()
        self.held = {}
        self.note(CLI)
        self.later()
        self.press("r")
        self.assertIn("codex resume %s -c " % CLI, self.launch.call_args.args[2])

    def test_undecided_panes_stay_plain(self):
        self.thread(CLI, name="Same")
        self.thread(APP, name="Same")
        self.thread("01a2b0b7-0000-72c3-9e4f-da849947025a", name="Elsewhere", cwd="other")
        for title, command, held in (
                ("Same | main", "codex", {"90": ("??", [CLI, APP])}),               # 同じ場所に同じ名前が2つ
                ("Same | main", "codex", {"50": ("ttys05", [CLI, APP])}),
                ("Same | main", "codex", {"51": ("ttys09", [CLI])}),                # 別の端末の Codex
                ("Same | main", "codex", {"91": ("??", [CLI])}),                    # Desktop が開いている
                ("Same | main", "codex", {"50": ("ttys05", [PAST]), "90": ("??", [CLI])}),   # 単独なのに、デーモンの会話
                ("Same | main", "codex", {}),
                ("main", "codex", {"50": ("ttys05", [CLI])}),                       # 最初の発言の前、/new の後
                ("Other | main", "codex", {"50": ("ttys05", [CLI])}),
                ("Same | elsewhere", "codex", {"50": ("ttys05", [CLI])}),
                ("Elsewhere | other", "codex", {"50": ("ttys05", ["01a2b0b7-0000-72c3-9e4f-da849947025a"])}),
                ("Same | main", "zsh", {"50": ("ttys05", [CLI])})):                 # 終わった後に残った題
            with self.subTest(title=title, held=held):
                self.held = held
                self.pane(title, command)
                self.later()
                self.assertEqual(self.items(), [])
                self.screen.plain = True
                self.screen.reload()
                self.assertIn(("main", ("pane", "%5")), self.screen.lines())
                self.screen.plain = False


class Parent(test_wake.Case):
    """親を Codex で開く。tmux の答えは偽物で、ペインの題を差し替えて進める。"""

    def setUp(self):
        super().setUp()
        self.installed = {"codex", "claude"}        # 有ることにするコマンド。実物も代役も置かない
        self.patch(patch.object(sessions.shutil, "which", side_effect=lambda name: name if name in self.installed else None))
        self.locks = self.home / "codex/thread-writer-locks"
        self.locks.mkdir(parents=True)
        self.configure()
        self.opened, self.marks, self.pane = [], {}, ("zsh", "host")
        self.patch(patch.object(tui, "open_window", self.open_window))
        self.patch(patch.object(sessions, "tmux", self.tmux))
        self.patch(patch.object(sessions, "tmux_ok", self.mark))
        self.patch(patch.object(wake, "ensure"))
        self.db = self.connect()

    def configure(self, **orchestrator):
        (self.home / "projects.json").write_text(json.dumps({"projects": [
            dict(name="demo", root=str(self.root), subdirs=["sub", "/x y"], orchestrator=orchestrator)]}))

    def open_window(self, group, cwd, command="", product=""):
        self.opened.append((group, cwd, command, product))
        self.pane = ("zsh", "host")
        return "%%%d" % (10 + len(self.opened))

    def mark(self, *args):
        self.marks[args[3], args[4]] = args[5]
        return True

    def tmux(self, *args):
        pane = args[args.index("-t") + 1] if "-t" in args else ""
        if (pane, "@mw_parent") not in self.marks or pane != "%%%d" % (10 + len(self.opened)):
            return ""
        values = {"#{@mw_parent}": self.marks[pane, "@mw_parent"], "#{@mw_parent_at}": self.marks[pane, "@mw_parent_at"],
                  "#{pane_pid}": "7", "#{pane_current_command}": self.pane[0], "#{pane_title}": self.pane[1]}
        return "|".join(values[name] for name in args[-1].split("|")) + "\n"

    def shown(self, sid, state="Ready"):
        """codex が起動して、題に会話の ID を出した。"""
        (self.locks / (sid + ".lock")).touch()
        self.pane = ("codex", "%s... | %s" % (sid[:29], state))

    def saved(self):
        with closing(sqlite3.connect(self.home / "codex/state_5.sqlite")) as db, db:
            db.execute("CREATE TABLE IF NOT EXISTS threads(id TEXT)")
            db.execute("INSERT INTO threads VALUES(?)", (CLI,))

    def state(self):
        row, = self.db.execute("SELECT * FROM parents WHERE provider='codex'")
        row = sessions.refresh(self.db, row, {})
        return row["state"], row["provider_id"], row["pane"]

    def test_open_and_record(self):
        self.db.execute("INSERT INTO contexts(id,project_id,title) VALUES('c',?,'話題')", (store.project(self.db, "demo")["id"],))
        parent = sessions.open_parent(self.db, "demo", "c", provider="codex", model="gpt")
        self.assertEqual(self.opened, [("demo", str(self.root), "MEME_WORKFLOW_PARENT_ID=%s MEME_WORKFLOW_CLAUDE_HOME=%s "
                                        "codex -c '%s' %s --model gpt" % (parent["id"], self.home, TITLE, ACCESS), "Codex")])
        self.assertEqual((parent["provider"], parent["provider_id"], parent["state"], parent["context_id"], parent["pane"]),
                         ("codex", None, "starting", "c", "%11"))
        self.home.joinpath("codex").mkdir(exist_ok=True)
        self.home.joinpath("codex/config.toml").write_text("[mcp_servers.meme-gtd]\ncommand='x'\n")       # 登録があるときだけ、確認なしで通す
        self.assertIn('mcp_servers.meme-gtd.default_tools_approval_mode="approve"', codex.parent_argv(None, ""))
        self.assertEqual(self.state(), ("starting", None, "%11"))       # まだシェルが前にいる
        self.shown(CLI)
        self.assertEqual(self.state(), ("idle", CLI, "%11"))            # 最初の発言の前でも ID が分かる
        self.assertEqual(self.db.execute("SELECT provider_id FROM parents").fetchone()[0], CLI)
        self.shown(CLI, "Working")
        self.assertEqual(self.state()[0], "busy")
        again = sessions.open_parent(self.db, "demo", provider="codex")
        self.assertEqual((again["pane"], again["id"], again["context_id"], len(self.opened)), ("%11", parent["id"], "c", 1))
        note = data.note_path(CLI).read_text()                          # ID が分かった時点で、Claude Code の親と同じ Note ができる
        self.assertEqual(data.parse_note(note)[0], dict(task="", status="", cwd=str(self.root), context_id="c"))
        with patch.dict(os.environ, MEME_WORKFLOW_PARENT_ID=parent["id"]):
            current = journal.projects(self.db, argparse.Namespace(action="current"))
        self.assertEqual((current["name"], current["context_id"]), ("demo", "c"))

    def test_reopen(self):
        parent = sessions.open_parent(self.db, "demo", provider="codex")
        self.shown(CLI)
        self.state()
        self.pane = ("zsh", self.pane[1])                               # 終わった後も題は残る
        self.assertEqual(self.state(), ("ended", CLI, None))
        self.assertEqual(sessions.open_parent(self.db, "demo", provider="codex")["provider_id"], None)
        self.assertNotIn(" resume ", self.opened[-1][2])                # 一度も発言していない会話は再開できない
        self.shown(CLI)
        self.state()
        self.saved()
        self.pane = ("zsh", self.pane[1])
        again = sessions.open_parent(self.db, "demo", provider="codex")
        self.assertIn("codex resume %s -c " % CLI, self.opened[-1][2])
        self.assertEqual((again["id"], again["provider_id"], self.state()[:2]), (parent["id"], CLI, ("starting", CLI)))
        wake.ensure.assert_not_called()                                 # 起こさない。次の発言のときに hook が渡す
        self.shown(APP)                                                 # 中で別の会話に移った
        self.assertEqual(self.state()[:2], ("idle", APP))


class Notice(test_wake.Case):
    """担当の知らせ。Codex の親は起こさず、次の発言のときに hook が1回だけ渡す。"""

    def setUp(self):
        super().setUp()
        self.sid = CLI
        (self.home / "codex").mkdir()
        with closing(sqlite3.connect(self.home / "codex/state_5.sqlite")) as db, db:
            db.execute("CREATE TABLE threads(id TEXT)")
            db.execute("INSERT INTO threads VALUES(?)", (CLI,))
        self.db = self.connect()

    def prompt(self, text="つづき"):
        """Codex でユーザが発言したときに、hook が渡した知らせの行。"""
        out = test_orchestration.hook(session_id=CLI, turn_id="t", prompt=text, cwd=str(self.root), hook_event_name="UserPromptSubmit")
        return [line for line in out.splitlines() if line.startswith("[meme-workflow] 担当")]

    def test_parent_is_not_started(self):
        """終わっても、質問で止まっても、Codex は何も起動しない。保存した分を、次の発言で1回だけ渡す。"""
        states = ("succeeded", "waiting_input", "failed", "cancelled", "interrupted")
        dids = {state: self.dispatch(self.db, state) for state in states}
        with patch.object(wake.subprocess, "Popen") as start:               # run もここを通る。何も起動しない
            wake.ensure(CLI)
            start.assert_not_called()
            wake.ensure(self.dispatch(self.db, sid=CLAUDE) and CLAUDE)      # Claude Code の親には、これまでどおり知らせる
            start.assert_called_once()
            start.reset_mock()
            with patch.object(wake, "POLL", 0.005), patch.object(wake, "GONE", 0.02), patch.object(wake, "send") as send:
                wake.watch(CLI)                                             # 前の版が起動したものが残っていても送らない
            send.assert_not_called()
            self.assertEqual([self.notified(self.db, did) for did in dids.values()], [None] * len(states))
            self.assertEqual(self.prompt(), [notice.message("題", state, did) for state, did in dids.items()])
            self.assertEqual({self.notified(self.db, did) for did in dids.values()}, {"hook"})
            self.assertEqual(self.prompt(), [])
            start.assert_not_called()                                       # tmux も使わないので、入力欄に書き込まない


if __name__ == "__main__":
    unittest.main()
