"""Codex の会話の行。DB は一時フォルダに作った sqlite、tmux と open は偽物を使う。"""
from contextlib import closing
import json
import os
import sqlite3
import subprocess
import sys
import threading
import time
import unittest
from unittest.mock import patch

import test_original_tui
import test_wake
from meme_workflow import codex_threads, data, notice, store, tui, wake

CLI, APP, CHILD, PAST = ("01a2b0b7-%s-72c3-9e4f-da849947025a" % n for n in ("224a", "224b", "224c", "224d"))
REFUSED = "Not a Claude Code session"
TITLE = 'tui.terminal_title=["thread-id","run-state","activity"]'


class Codex(unittest.TestCase):
    base = test_original_tui.OriginalScreen
    replace, press, delegate, set_state, listed = base.replace, base.press, base.delegate, base.set_state, base.listed
    del base            # 残すと、元のテストもここで集まる

    def setUp(self):
        test_original_tui.OriginalScreen.setUp(self)
        self.codex = self.home / "codex"
        self.codex.mkdir()
        self.thread(PAST, name="Past")
        self.thread(CHILD, name="Review by guardian", source='{"subagent":{"other":"guardian"}}', kind="guardian_review")

    def db(self, name, *statements):
        with closing(sqlite3.connect(self.codex / name)) as db, db:
            for sql, values in statements:
                db.execute(sql, values)

    def thread(self, sid, name=None, cwd="main", source="vscode", kind="user", originator="codex-tui", turns=()):
        self.db("state_5.sqlite", ("CREATE TABLE IF NOT EXISTS threads(id TEXT PRIMARY KEY, name TEXT, title TEXT, cwd TEXT, "
                                   "recency_at_ms INTEGER, source TEXT, thread_source TEXT, originator TEXT)", ()),
                ("INSERT INTO threads VALUES(?,?,?,?,1000,?,?,?)",
                 (sid, name, "最初の発言\nの全文", str(self.home / cwd), source, kind, originator)))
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

    def test_pane_with_the_id_is_a_selectable_row(self):
        self.thread(CLI, name="Fix the build")
        self.pane(CLI[:29] + "... | Ready")
        item = self.only()
        self.assertEqual((item.group, item.key, item.row.session_id, item.row.title), ("main", ("pane", "%5"), CLI, "Fix the build"))
        self.assertTrue(item.selectable)
        self.assertRegex(self.press("g", "j"), r"(?m)^   Fix the build +Codex  idle +\d+d$")
        self.assertRegex(self.window.text, r"─ NOTE +Codex ─")
        self.press("\n")
        self.assertEqual(self.screen.target_pane(), "%5")
        self.screen.slot.show.assert_called_with("%5")
        self.screen.slot.focus.assert_called_once_with()

    def test_state_follows_the_title(self):
        self.thread(CLI, turns=["inProgress"])
        short = CLI[:29] + "..."
        for title, state in ((short + " | Ready", "idle"), (short + " | Working", "busy"), (short + " | Working ⠴", "busy"),
                             ("[ ! ] Action Required | " + short, "idle"), ("[ . ] Action Required | " + short, "idle"),
                             (short, "busy")):                  # 状態が出ていなければ、最新の発言から
            with self.subTest(title):
                self.pane(title)
                self.assertEqual(self.only().row.shown_state, state)
        self.assertEqual(self.only().row.title, "最初の発言 の全文")      # 名前がまだ無い

    def test_waiting_only_when_ready_and_a_worker_runs(self):
        self.thread(CLI)
        self.delegate(("%7", "running", CLI, "Work", False))
        for title, state in ((CLI + " | Ready", "waiting"), ("[ ! ] Action Required | " + CLI, "idle"), (CLI + " | Working", "busy")):
            self.pane(title)
            self.assertEqual(self.only().row.shown_state, state)
        self.set_state("%7", "waiting_input")
        self.pane(CLI + " | Ready")
        self.assertEqual(self.only().row.shown_state, "idle")

    def test_new_conversation_is_listed_before_the_first_message(self):
        self.pane(CLI[:29] + "... | Ready")
        item = self.only()
        self.assertEqual((item.group, item.key, item.row.state), ("main", ("pane", "%5"), "idle"))

    def test_other_titles_are_not_conversations(self):
        self.thread(CLI)
        for title, command in ((CLI[:29] + "... | Ready", "zsh"),       # 強制終了した後に残った題
                               ("Fix the build | main", "codex"), (CLI[:20], "codex"), ("f" + CLI, "codex"),
                               (CHILD[:29] + "... | Working", "codex")):  # 自動審査の子
            with self.subTest(title):
                self.pane(title, command)
                self.assertEqual(self.items(), [])

    def test_workers_are_listed_under_the_codex_parent(self):
        self.thread(APP, name="Desktop chat", cwd="Documents/Codex/x", originator="Codex Desktop",
                    turns=["inProgress", "completed"])          # 古い inProgress は見ない
        self.delegate(("%7", "running", APP, "Fix the list", False), ("%8", "succeeded", APP, "Old work", False))
        item = self.only()
        self.assertEqual((item.group, item.pane, item.row.state, item.row.shown_state), ("main", None, "idle", "waiting"))
        rows = self.listed()
        at = next(i for i, row in enumerate(rows) if row.startswith("   Desktop chat"))
        self.assertTrue(rows[at + 1].startswith("   └ Fix the list"), rows)
        self.assertFalse(any("Past" in row or "guardian" in row or "Old work" in row for row in rows), rows)
        self.set_state("%7", "succeeded")
        self.assertEqual(self.items(), [])                      # 担当が一覧から消えれば、親も消える
        self.screen.all_ended = True
        self.assertEqual(self.only().row.shown_state, "idle")

    def test_parent_row_in_each_project(self):
        self.thread(CLI, cwd="other")
        self.pane(CLI + " | Ready")
        self.delegate(("%7", "running", CLI, "In main", False), ("%8", "running", CLI, "In other", False))
        with closing(store.connect()) as db:
            db.execute("INSERT INTO projects(id,name,root) VALUES('o','other',?)", (str(self.home / "other"),))
            db.execute("UPDATE workers SET project_id='o' WHERE id='worker8'")
            db.execute("UPDATE dispatches SET title='In other' WHERE id='d8'")      # 話題は main のもの
        items = self.items()
        self.assertEqual([(i.group, i.key, i.pane.pane_id) for i in items],
                         [("main", ("session", CLI, "main"), "%5"), ("other", ("pane", "%5"), "%5")])
        for group, title in (("main", "In main"), ("other", "In other")):
            children = self.screen.group(group)[1]
            at = next(i for i, c in enumerate(children) if c.row is not None and c.row.session_id == CLI)
            self.assertEqual((children[at + 1].sub.title, children[at + 1].tree), (title, "└ "))
        self.screen.ws, self.screen.level = "main", tui.SESSIONS
        self.screen.inner["main"] = items[0].key
        self.screen.reload()
        self.assertEqual((self.screen.ws, self.screen.current().key), ("main", items[0].key))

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

    def test_reads_each_database_once_and_starts_nothing(self):
        self.thread(CLI)
        self.pane(CLI + " | Ready")
        self.delegate(("%7", "running", CLI, "Work", False), ("%8", "running", APP, "More", False))
        self.screen.reload()
        self.tmux.reset_mock()
        with patch.object(codex_threads, "query", wraps=codex_threads.query) as query, \
                patch("subprocess.Popen", side_effect=AssertionError("外部コマンドを起動した")):
            self.screen.reload()
        self.assertEqual([c.args[0] for c in query.call_args_list], ["state_5.sqlite", "thread_history_1.sqlite"])
        with_codex = self.tmux.call_count
        for path in self.codex.iterdir():
            path.unlink()
        self.tmux.reset_mock()
        self.screen.reload()
        self.assertEqual(self.tmux.call_count, with_codex)

    def test_a_note_with_the_same_id_does_not_make_a_second_row(self):
        self.thread(CLI, name="Fix")
        self.pane(CLI + " | Ready")
        self.rows.append(data.Row(CLI, "ended", cwd=str(self.main), has_note=True))
        self.screen.reload()
        self.assertEqual([c.row.provider for c in self.screen.group("main")[1] if c.row and c.row.session_id == CLI], ["codex"])

    def test_claude_rows_keep_their_order_and_pane(self):
        self.rows.append(data.Row("later", "idle", name="Later", cwd=str(self.main), since_ms=9 * 10 ** 12))
        self.thread(CLI, name="Fix")
        self.pane(CLI + " | Ready")
        self.screen.reload()
        self.assertEqual([c.row.title for c in self.screen.group("main")[1] if c.kind == "session"], ["Fix", "Review", "Later"])
        self.live.pane = "%5"                                   # Claude Code の居るペインは、題に関わらず Claude Code の行
        self.assertEqual(self.items(), [])

    def test_claude_operations_are_refused(self):
        self.thread(CLI, name="Fix")
        self.pane(CLI + " | Ready")
        self.press("g", "j")
        self.assertEqual(self.screen.current().row.session_id, CLI)
        with patch.object(tui, "close_session") as close, patch.object(tui, "edit_note") as edit:
            for key in ("e", "m", "f", "R"):
                with self.subTest(key):
                    self.assertIn(REFUSED, self.press(key))
                    self.assertEqual((self.screen.confirm, self.screen.mover, self.screen.modeler), (None, None, None))
            close.assert_not_called()
            edit.assert_not_called()
        self.launch.assert_not_called()

    def select(self):
        self.screen.reload()
        self.screen.ws, self.screen.level, self.screen.inner["main"] = "main", tui.SESSIONS, self.only().key

    def test_resume(self):
        self.thread(CLI, name="Fix", cwd="main/src")
        self.delegate(("%7", "running", CLI, "Work", False))
        self.select()
        with patch.object(wake, "ensure") as ensure:
            self.press("r")
            self.launch.assert_called_once_with("main", str(self.main / "src"),
                                                "codex resume %s -c '%s' --add-dir '%s'" % (
                                                    CLI, TITLE, self.home / "shared repo"), "Codex")
            ensure.assert_called_once_with(CLI)             # 閉じている間に終わった担当の分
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

    def test_desktop_is_neither_closed_nor_resumed(self):
        self.thread(APP, name="Chat", originator="Codex Desktop")
        self.delegate(("%7", "running", APP, "Work", False))
        self.select()
        with patch.object(tui, "close_session") as close:
            for key in ("x", "r"):
                self.assertIn("Not a Codex CLI session", self.press(key))
                self.assertIsNone(self.screen.confirm)
            close.assert_not_called()
        self.launch.assert_not_called()

    def test_start_is_confirmed_once(self):
        """一覧が起動を見届けた窓は、終わったときに閉じる。"""
        self.thread(CLI)
        self.pane(CLI + " | Ready")
        for _ in range(2):
            self.screen.reload()
        marks = [c.args[-1] for c in self.tmux.call_args_list if c.args[0] == "if-shell" and c.args[3] == "%5"]
        self.assertEqual(len(marks), 1)
        self.assertRegex(marks[0], r"@mw_pane 'started \d+'")

    def test_enter_without_a_pane(self):
        for originator, opened in (("Codex Desktop", True), ("codex-tui", False)):
            with self.subTest(originator):
                for path in self.codex.iterdir():
                    path.unlink()
                self.thread(APP, name="Chat", originator=originator)
                if opened:
                    self.delegate(("%7", "running", APP, "Work", False))
                self.screen.reload()
                self.screen.ws, self.screen.level, self.screen.inner["main"] = "main", tui.SESSIONS, self.only().key
                with patch.object(tui.subprocess, "run") as run:
                    run.return_value.returncode = 0
                    frame = self.press("\n")
                    calls = [c.args[0] for c in run.call_args_list if c.args[0][0] == "open"]
                    self.assertEqual(calls, [["open", "codex://threads/" + APP]] if opened else [])
                    self.assertEqual("This session is not in a tmux pane" in frame, not opened)
                    run.return_value.returncode = 1
                    if opened:
                        self.assertIn("Could not open the session", self.press("\n"))

    def test_caller(self):
        names = ("CODEX_THREAD_ID", "CODEX_SESSION_ID", "CLAUDE_CODE_SESSION_ID")
        env, ids = {}, (CLI, APP, PAST)
        self.assertIsNone(wake.caller())
        for name, sid in zip(names, ids):                       # 後のものほど優先する
            env[name] = sid
            with patch.dict(os.environ, env):
                self.assertEqual(wake.caller(), sid)
                self.assertEqual(wake.caller(CHILD), CHILD)


class Queue(test_wake.Case):
    """Codex の親への知らせ。codex は、受け取った引数を記録する偽物にする。"""

    def setUp(self):
        super().setUp()
        self.sid = CLI
        (self.home / "codex").mkdir()
        with closing(sqlite3.connect(self.home / "codex/state_5.sqlite")) as db, db:
            db.execute("CREATE TABLE threads(id TEXT)")
            db.execute("INSERT INTO threads VALUES(?)", (CLI,))
        (self.home / "bin").mkdir()
        fake = self.home / "bin/codex"
        fake.write_text("#!%s\n" % sys.executable + "import json, sys\nfrom pathlib import Path\nhome = Path(%r)\n"
                        "with open(home / 'calls', 'a') as f:\n    f.write(json.dumps(sys.argv[1:]) + '\\n')\n"
                        "sys.exit((home / 'fail').exists())\n" % str(self.home))
        fake.chmod(0o700)
        for name, value in (("POLL", 0.05), ("RECONCILE", 0.1), ("SETTLE", 0.05), ("GONE", 0.6), ("QUEUE_RETRY", 0.2)):
            self.patch(patch.object(wake, name, value))
        self.db = self.connect()

    def calls(self):
        path = self.home / "calls"
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    def queued(self, did, state="succeeded"):
        return ["queue", "--thread", CLI, "--message", notice.message("題", state, did)]

    def state(self, did):
        return tuple(self.db.execute("SELECT state,notified FROM dispatches WHERE id=?", (did,)).fetchone())

    def test_each_end_is_queued_once(self):
        done, asked, other = self.dispatch(self.db), self.dispatch(self.db, "waiting_input"), self.dispatch(self.db, sid=APP)
        wake.watch(CLI)
        self.assertEqual(self.calls(), [self.queued(done), self.queued(asked, "waiting_input")])
        self.assertEqual([self.state(d)[1] for d in (done, asked, other)], ["sent", "sent", None])
        wake.watch(CLI)
        self.assertEqual(len(self.calls()), 2)

    def test_waits_for_a_running_worker_longer_than_a_missing_parent(self):
        gone = subprocess.Popen(["sleep", "1.2"])           # GONE より長く動く担当
        self.addCleanup(gone.kill)
        threading.Thread(target=gone.wait, daemon=True).start()
        did = self.dispatch(self.db, "running", pid=gone.pid, pane="%999")
        with patch.object(wake.workers.providers, "output", return_value="%%999 %d meme_workflow.runner %s" % (gone.pid, did)):
            wake.watch(CLI)
        self.assertEqual(self.calls(), [self.queued(did, "interrupted")])

    def test_failure_leaves_the_result_untold(self):
        did = self.dispatch(self.db)
        for case in ("fails", "missing"):
            with self.subTest(case):
                if case == "fails":
                    (self.home / "fail").touch()
                else:
                    (self.home / "bin/codex").unlink()
                    os.environ["PATH"] = str(self.home / "bin")
                wake.watch(CLI)                             # やり直した後、親がいないときと同じく終わる
                self.assertEqual(self.state(did), ("succeeded", None))
        self.assertGreater(len(self.calls()), 1)
        self.assertEqual(wake.remaining(self.db, CLI), [store.project(self.db, "demo")["id"]])

    def test_retry_delivers(self):
        did = self.dispatch(self.db)
        (self.home / "fail").touch()
        thread = threading.Thread(target=wake.watch, args=(CLI,), daemon=True)
        thread.start()
        end = time.monotonic() + 5
        while not self.calls() and time.monotonic() < end:
            time.sleep(0.02)
        (self.home / "fail").unlink()
        thread.join(5)
        self.assertEqual((self.calls()[-1], self.state(did)[1]), (self.queued(did), "sent"))

    def test_read_by_the_parent_first(self):
        did = self.dispatch(self.db)
        row = self.db.execute(notice.SELECT, (CLI,)).fetchone()
        wake.workers.received(self.db, wake.workers.attempt(self.db, did), CLI)
        self.assertTrue(wake.enqueue(self.db, row, CLI))
        self.assertEqual((self.calls(), self.state(did)[1]), ([], "read"))

    def test_other_parents_are_not_queued(self):
        self.dispatch(self.db, sid=APP)                     # Codex の会話でも、稼働中の Claude Code でもない
        wake.watch(APP)
        self.dispatch(self.db)
        (self.home / "sessions/x.json").write_text(json.dumps(dict(sessionId=CLI, pid=os.getpid(), status="idle", tmux="")))
        with patch.object(wake, "LIMIT", 0.4), patch.object(wake, "deliver") as deliver:    # Claude Code は入力欄に打ち込む
            wake.watch(CLI)
        deliver.assert_called()
        self.assertEqual(self.calls(), [])


if __name__ == "__main__":
    unittest.main()
