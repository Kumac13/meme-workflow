"""Codex の会話の行。DB は一時フォルダに作った sqlite、tmux と open は偽物を使う。"""
import argparse
import contextlib
from contextlib import closing
import curses
import io
import itertools
import json
import os
import re
import shlex
import sqlite3
import subprocess
import sys
import time
import unittest
from unittest.mock import patch

import test_original_tui
import test_wake
from meme_workflow import cli, codex_threads, data, journal, notice, sessions, store, tui, wake

CLI, APP, CHILD, PAST = ("01a2b0b7-%s-72c3-9e4f-da849947025a" % n for n in ("224a", "224b", "224c", "224d"))
CLAUDE = CLI[:14] + "4" + CLI[15:]      # Claude Code の ID は、UUID の版が 4
OUTPUT = codex_threads.output      # setUp で偽物に替える前のもの
DESKTOP = "/Applications/Some App.app/Contents/Resources/codex-cli/codex -c features.x=true app-server --analytics-default-enabled"
TITLE = 'tui.terminal_title=["thread-id","run-state","activity"]'


class Case(unittest.TestCase):
    base = test_original_tui.OriginalScreen
    replace, press, delegate, set_state, listed = base.replace, base.press, base.delegate, base.set_state, base.listed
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

    def spawn(self, number, parent, path, status="inProgress", **values):
        """Codex のサブエージェントの会話。親の Codex がロックを開いている。"""
        sid = "01a2b0b8-000%d-72c3-9e4f-da849947025a" % number
        spawned = dict(parent_thread_id=parent, depth=1, agent_path=path, agent_nickname="Huygens", agent_role="explorer")
        self.thread(sid, source=json.dumps(dict(subagent=dict(thread_spawn=spawned)), separators=(",", ":")), kind="subagent",
                    cwd="elsewhere", turns=[status] if status else (), **values)
        self.lock(sid)
        self.held.setdefault("50", ("ttys05", []))[1].append(sid)
        return sid

    def item(self, sid, ordinal, kind, **values):
        self.db("thread_history_1.sqlite", ("CREATE TABLE IF NOT EXISTS thread_items(thread_id TEXT, rollout_ordinal INTEGER, "
                                            "item_type TEXT, item_json TEXT)", ()),
                ("INSERT INTO thread_items VALUES(?,?,?,?)", (sid, ordinal, kind, json.dumps(values, separators=(",", ":")))))

    def subs(self):
        """Codex の会話の行の下に出ている行。(枝と題, 状態)"""
        rows = self.listed()
        at = next(i for i, row in enumerate(rows) if " S:87k " in row)
        found = []
        for row in rows[at + 1:]:
            if not row.startswith(("   ├ ", "   └ ")):
                break
            found.append(tuple(row.strip().rsplit(None, 1)))
        return found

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

    def test_question_that_does_not_stop_the_work_is_busy(self):
        self.thread(CLI, name="Fix", turns=["completed", "inProgress"])
        self.item(CLI, 1, "userMessage")
        self.item(CLI, 2, "agentMessage", text='"delivery":"async" と書いただけの発言', delivery=None)
        asked = "[ ! ] Action Required | " + CLI[:29] + "..."
        self.pane(asked)
        self.assertEqual(self.only().row.shown_state, "idle")           # 承認待ちで止まっている
        self.item(CLI, 3, "agentMessage", text="どちらですか", delivery="async", questions=[])
        self.item(CLI, 4, "commandExecution")
        self.assertEqual(self.only().row.shown_state, "busy")           # 質問を出したまま、作業を続けている
        self.item(CLI, 5, "userMessage")
        self.assertEqual(self.only().row.shown_state, "idle")           # 返事の後の承認待ち
        self.item(CLI, 6, "agentMessage", text="もう1つ", delivery="async", questions=[])
        self.db("thread_history_1.sqlite", ("UPDATE thread_turns SET status='completed'", ()))
        self.assertEqual(self.only().row.shown_state, "idle")           # 作業は終わり、返事だけを待っている

    def test_subagents_are_listed_under_the_conversation(self):
        self.thread(CLI, name="Fix", turns=["inProgress"])
        self.pane(CLI[:29] + "... | Working")
        first = self.spawn(1, CLI, "/root/preflight")
        self.spawn(2, CLI, "/root/reference", status="completed")
        self.spawn(3, CLI, "", status=None)                             # 起動した直後で、発言の記録も名前も無い
        self.spawn(4, first, "/root/preflight/deeper")                  # サブエージェントが起動したもの
        self.spawn(5, PAST, "/root/other")                              # 別の会話のもの
        self.assertEqual(self.subs(), [("├ preflight", "running"), ("└ 01a2b0b8", "running")])
        self.assertFalse(any(c.selectable for c in self.screen.group("main")[1] if c.kind == "sub" and c.sub.title == "preflight"))
        self.assertEqual(self.only().row.shown_state, "busy")
        self.pane(CLI + " | Ready")
        self.assertEqual(self.only().row.shown_state, "waiting")        # Claude Code のサブエージェントと同じ
        self.pane("[ ! ] Action Required | " + CLI)
        self.assertEqual(self.only().row.shown_state, "idle")
        self.screen.all_ended = True
        self.assertEqual(self.subs(), [("├ preflight", "running"), ("├ reference", "done"), ("└ 01a2b0b8", "running")])
        self.screen.all_ended = False
        self.pane(CLI + " | Ready")
        self.db("thread_history_1.sqlite", ("UPDATE thread_turns SET status='interrupted' WHERE thread_id=?", (first,)))
        self.assertEqual(self.subs(), [("└ 01a2b0b8", "running")])
        self.db("thread_history_1.sqlite", ("INSERT INTO thread_turns VALUES(?,9,'inProgress',1,NULL)", (first,)))
        self.assertEqual(self.subs()[0], ("├ preflight", "running"))    # 続きを頼まれて、また動いた

    def test_subagents_left_behind_are_finished(self):
        self.thread(CLI, name="Fix")
        self.pane(CLI + " | Ready")
        self.spawn(1, CLI, "/root/silent", moved=time.time() - data.SUBAGENT_SILENCE - 60)
        self.assertEqual(self.subs(), [])
        self.spawn(2, CLI, "/root/killed")
        self.assertEqual(self.subs(), [("└ killed", "running")])
        self.held = {"51": ("ttys05", [CLI])}                           # 強制終了の後、会話だけを再開した
        self.later()
        self.assertEqual(self.subs(), [])
        self.assertEqual(self.only().row.shown_state, "idle")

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
                               (CLI[:29] + "... | Working ⠴", "vim"),   # そのペインで、ほかのプログラムを動かした
                               ("Fix the build | main", "codex"), (CLI[:20], "codex"), ("f" + CLI, "codex"),
                               (CHILD[:29] + "... | Working", "codex")):  # 自動審査の子
            with self.subTest(title):
                self.pane(title, command)
                self.assertEqual(self.items(), [])

    def test_workers_are_listed_under_the_codex_parent(self):
        self.thread(APP, name="Desktop chat", cwd="Documents/Codex/x", originator="Codex Desktop",
                    turns=["inProgress", "completed"])          # 古い inProgress は見ない
        self.delegate(("%7", "running", APP, "Fix the list", False), ("%8", "succeeded", APP, "Old work", False))
        self.lock(APP)
        self.held = {"91": ("?? " + DESKTOP, [APP])}
        item = self.only()
        self.assertEqual((item.group, item.pane, item.row.state, item.row.shown_state), ("main", None, "idle", "waiting"))
        rows = self.listed()
        at = next(i for i, row in enumerate(rows) if row.startswith("   Desktop chat"))
        self.assertTrue(rows[at + 1].startswith("   └ Fix the list"), rows)
        self.assertFalse(any("Past" in row or "guardian" in row or "Old work" in row for row in rows), rows)
        self.set_state("%7", "succeeded")
        self.held = {}
        self.later()
        self.assertEqual(self.items(), [])                      # 閉じた会話は、Note があるときだけ残る
        self.note(APP)
        self.assertEqual(self.only().row.shown_state, "ended")

    def test_closed_parent_is_ended_without_its_question(self):
        """閉じた親は Note があれば ended で残り、担当の質問は出ない。発言の途中で強制終了しても同じ。"""
        self.delegate(("%7", "waiting_input", CLI, "Ask", False))
        self.note(CLI)
        for turn, file, originator in itertools.product(("completed", "inProgress"), (True, False), ("codex-tui", "Codex Desktop")):
            with self.subTest(turn=turn, file=file, originator=originator):
                for path in self.codex.glob("*.sqlite"):
                    path.unlink()
                self.thread(CLI, name="Fix", originator=originator, turns=[turn])
                self.lock(CLI)
                self.held = {"50": ("?? " + DESKTOP if originator == "Codex Desktop" else "ttys09 codex", [CLI])}
                self.later()
                self.assertEqual(self.only().row.shown_state, "idle" if turn == "completed" else "busy")   # 開いている
                self.held = {}
                if not file:
                    (self.codex / "thread-writer-locks" / (CLI + ".lock")).unlink()
                self.later()
                self.assertEqual(self.only().row.shown_state, "ended")
                rows = self.listed()
                at = next(i for i, row in enumerate(rows) if row.startswith("   Fix "))
                self.assertRegex(rows[at], r"^   Fix +ended *$")
                self.assertFalse(any("Ask" in row for row in rows), rows)
                self.held = {"50": ("ttys09 codex", [CLI])}     # また開いた
                self.lock(CLI)
                self.later()
                self.assertNotEqual(self.only().row.shown_state, "ended")
                self.assertRegex("\n".join(self.listed()), r"(?m)^   └ Ask +waiting_input$")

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

    def test_closed_parent_is_not_in_the_summary(self):
        self.thread(CLI, name="Fix", turns=["inProgress"])
        self.delegate(("%7", "waiting_input", CLI, "Ask", False))
        self.lock(CLI)
        self.held = {"50": ("ttys09 codex", [CLI])}
        self.items()
        both = data.project_summary(self.screen.group("main")[1])[0]
        self.held = {}
        self.later()
        self.items()
        text, row = data.project_summary(self.screen.group("main")[1])
        self.assertTrue(both.startswith("+1 "), both)
        self.assertFalse(text.startswith("+"), text)
        self.assertEqual(row.session_id, self.sid)

    def test_closed_conversations_count_as_recent_ended(self):
        """閉じた会話は、終了した Claude Code のセッションと同じ並びで、合わせて直近の3件だけ出る。"""
        self.rows += [data.Row("done%d" % n, "ended", name="Done %d" % n, cwd=str(self.main), since_ms=9 * 10 ** 12 - n)
                      for n in range(data.RECENT_ENDED + 1)]
        self.thread(CLI, name="Fix", turns=["completed"])
        self.thread(APP, name="Old", turns=["completed"])
        self.note(CLI, since_ms=10 ** 13)
        self.note(APP, since_ms=1)

        def ended():
            self.screen.reload()
            return [c.row.title for c in self.screen.group("main")[1] if c.kind == "session" and c.row.state == "ended"]

        self.assertEqual(ended(), ["Fix", "Done 0", "Done 1"])
        self.screen.all_ended = True
        self.assertEqual(ended(), ["Fix", "Done 0", "Done 1", "Done 2", "Done 3", "Old"])
        self.db("state_5.sqlite", ("UPDATE threads SET archived=1 WHERE id=?", (APP,)))
        self.assertNotIn("Old", ended())

    def test_failed_look_keeps_what_was_shown(self):
        self.lock(CLI)
        self.lock(APP)
        self.thread(CLI, name="Cli", turns=["inProgress"])
        self.thread(APP, name="App", originator="Codex Desktop", turns=["completed"])
        self.delegate(("%7", "waiting_input", CLI, "Ask", False), ("%8", "waiting_input", APP, "Ask", False))
        self.note(CLI)
        self.note(APP)

        def shown():
            self.later()
            return {i.row.session_id: i.row.shown_state for i in self.items()}

        def asked():
            return [c.sub.parent for c in self.screen.group("main")[1] if c.kind == "sub" and c.sub.title == "Ask"]

        self.broken = True                                      # 一度も調べられていない
        self.assertEqual(shown(), {CLI: "busy", APP: "idle"})
        self.assertCountEqual(asked(), [CLI, APP])
        self.broken, self.held = False, {"91": ("?? " + DESKTOP, [APP])}
        self.assertEqual(shown(), {CLI: "ended", APP: "idle"})
        self.broken, self.held = True, {}
        for _ in range(2):
            self.assertEqual(shown(), {CLI: "ended", APP: "idle"})
            self.assertEqual(asked(), [APP])                    # 担当の質問も、前の表示のまま
        self.set_state("%8", "succeeded")                       # 担当が終わっても、開いていた親は残る
        self.assertEqual(shown(), {CLI: "ended", APP: "idle"})
        self.broken = False
        self.assertEqual(shown(), {CLI: "ended", APP: "ended"})

    def test_failed_look_keeps_subagents(self):
        self.thread(CLI, name="Fix")
        self.pane(CLI + " | Ready")
        self.spawn(1, CLI, "/root/work")
        self.assertEqual(self.subs(), [("└ work", "running")])
        self.broken = True
        self.later()
        self.assertEqual(self.subs(), [("└ work", "running")])

    def test_failure_is_told_from_nothing_open(self):
        done = subprocess.CompletedProcess
        with patch.object(codex_threads.subprocess, "run") as run:
            for result, plain, strict in ((done([], 1, "", ""), "", ""), (done([], 0, "p1\n", ""), "p1\n", "p1\n"),
                                          (done([], 1, "p1\n", ""), "p1\n", "p1\n"),       # 見られないプロセスがある
                                          (done([], 1, "", "lsof: illegal option"), "", None), (done([], -9, "p1\n", ""), "p1\n", None),
                                          (subprocess.TimeoutExpired("lsof", 5), "", None), (FileNotFoundError(), "", None)):
                with self.subTest(result):
                    run.side_effect = [result, result]
                    self.assertEqual((OUTPUT("lsof"), OUTPUT("lsof", strict=True)), (plain, strict))

    def test_parent_stays_while_it_is_open(self):
        self.thread(APP, name="Chat", cwd="Documents/Codex/x", originator="Codex Desktop", turns=["completed"])
        self.delegate(("%7", "running", APP, "Work", False))
        self.lock(APP)
        self.held = {"91": ("??", [APP])}                       # Desktop が開いている
        self.assertEqual(self.only().row.shown_state, "waiting")
        self.set_state("%7", "succeeded")
        item = self.only()
        self.assertEqual((item.group, item.pane, item.row.shown_state), ("main", None, "idle"))
        self.assertFalse(any("Work" in row for row in self.listed()))
        self.select()
        with patch.object(tui, "open_desktop", return_value=True) as opening:
            self.press("\n")                                    # 担当が終わった後も、親へ行ける
            opening.assert_called_once_with(APP)
        self.panes[:] = [p for p in self.panes if p.pane_id != "%7"]
        self.replace(tui.sessions, "tmux", return_value="")     # 担当のペインが片付いた後も
        self.assertEqual(self.only().group, "main")

        calls = self.output.call_count
        self.held = {}                                          # 閉じた。ロックのファイルは残っている
        self.assertEqual(self.only().row.session_id, APP)
        self.assertEqual(self.output.call_count, calls)         # 続けては調べない
        self.later()
        self.assertEqual(self.items(), [])
        (self.codex / "thread-writer-locks" / (APP + ".lock")).unlink()
        calls = self.output.call_count
        self.later()
        self.assertEqual(self.items(), [])
        self.assertEqual(self.output.call_count, calls)         # ロックのファイルが無ければ、調べるまでもない

    def test_conversation_is_listed_once_in_the_project_of_its_directory(self):
        self.thread(CLI, name="Fix", cwd="other")
        self.pane(CLI + " | Ready")
        self.panes[-1].path = str(self.home / "other")
        self.delegate(("%7", "succeeded", CLI, "Work", False))
        self.assertEqual([(i.group, i.pane.pane_id) for i in self.items()], [("other", "%5")])
        self.output.assert_not_called()                         # ペインにあれば、ロックは調べない

    def test_workers_in_another_project_are_listed_there_alone(self):
        self.thread(CLI, cwd="other")
        self.pane(CLI + " | Ready")
        self.delegate(("%7", "running", CLI, "In main", False), ("%8", "running", CLI, "In other", False))
        with closing(store.connect()) as db:
            db.execute("INSERT INTO projects(id,name,root) VALUES('o','other',?)", (str(self.home / "other"),))
            db.execute("UPDATE workers SET project_id='o' WHERE id='worker8'")
            db.execute("UPDATE dispatches SET title='In other' WHERE id='d8'")      # 話題は main のもの
        items = self.items()
        self.assertEqual([(i.group, i.key, i.pane.pane_id) for i in items],
                         [("other", ("pane", "%5"), "%5")])
        subs = [(g.group, c.sub.title, c.tree) for g, children in self.screen.groups for c in children
                if c.kind == "sub" and c.sub.title.startswith("In ")]
        self.assertEqual(subs, [("main", "In main", ""), ("other", "In other", "└ ")])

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
                                                "codex resume %s -c '%s' --add-dir '%s'" % (
                                                    CLI, TITLE, self.home / "shared repo"), "Codex")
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
        self.launch.assert_called_once_with("other", str(self.home / "other"), "codex -c '%s'" % TITLE, "Codex")
        for key in ("1", "\n", "\r", curses.KEY_ENTER):
            with self.subTest(key):
                self.press("n", key)
                self.launch.assert_called_with("other", str(self.home / "other"), data.claude_command(None))
        self.assertIn("Dir:", self.press("g", "n", "2"))        # 場所の選び方は Claude Code と同じ
        self.press("2")
        self.launch.assert_called_with("main", str(self.main / "src"), "codex -c '%s' --add-dir '%s'" % (
            TITLE, self.home / "shared repo"), "Codex")         # default_model は Claude Code のものなので渡さない
        self.launch.reset_mock()
        which.return_value = None
        self.assertIn("Codex CLI executable not found", self.press("n", "2"))
        self.assertEqual((self.screen.starter, self.screen.picker), (None, None))
        self.launch.assert_not_called()

    def test_new_outside_projects(self):
        self.replace(tui.shutil, "which", return_value="/bin/codex")
        self.config.unlink()
        self.press("n", "2")
        self.launch.assert_called_once_with(data.OTHER, str(self.home), "codex -c '%s'" % TITLE, "Codex")

    def test_default_of_new_follows_the_provider_of_the_project(self):
        self.replace(tui.shutil, "which", return_value="/bin/codex")
        self.press("G")
        settings = json.loads(self.config.read_text())
        settings["projects"][0]["orchestrator"] = dict(provider="codex", model="gpt")
        settings["projects"][1]["orchestrator"] = dict(provider="codex")
        self.config.write_text(json.dumps(settings))
        self.screen.reload()
        self.assertIn("Start:   [1] Claude Code   [2] Codex (default)   Esc: cancel", self.press("n"))
        self.press("\n")
        self.launch.assert_called_once_with("other", str(self.home / "other"), "codex -c '%s'" % TITLE, "Codex")
        self.launch.reset_mock()
        self.press("g", "n", "\n", "2")
        self.launch.assert_called_once_with("main", str(self.main / "src"), "codex -c '%s' --model gpt --add-dir '%s'" % (
            TITLE, self.home / "shared repo"), "Codex")
        self.launch.reset_mock()
        settings["projects"][0]["orchestrator"] = dict(provider="claude", model="gpt")
        self.config.write_text(json.dumps(settings))
        self.screen.reload()
        self.press("n", "\n", "1")
        project =self.screen.group("main")[0].project
        self.launch.assert_called_once_with("main", str(self.main), data.claude_command(project, str(self.main)))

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
        for title, first in (("Ready", [CLI, "opened"]), ("Working", ["opened", CLI])):
            self.pane(CLI + " | " + title)
            for at in (1, 2, 3):                                # ほかの Note の前、間、後ろ
                with self.subTest(title=title, at=at):
                    self.rows[:] = sorted([note("opened", 4 - at), note("a", 2), note("b", 1)], key=data.row_order)
                    if title == "Working":
                        self.db("thread_history_1.sqlite", ("DELETE FROM thread_turns", ()))
                    self.screen.reload()
                    self.assertEqual([(r.session_id, r.state) for r in self.screen.rows if r.state != "ended"],
                                     [(sid, "starting" if sid == "opened" else dict(Ready="idle", Working="busy")[title])
                                      for sid in first])
                    self.assertEqual([r.session_id for r in self.screen.rows][2:], ["a", "b"])
                    self.assertRegex(self.press(), r"(?m)^   Parent opened +starting$")

    def test_parent_opened_in_codex(self):
        self.thread(CLI, name="Fix", cwd="elsewhere")
        self.note(CLI)
        self.delegate(("%7", "running", CLI, "Work", False))
        with closing(store.connect()) as db:
            db.execute("INSERT INTO parents(id,project_id,provider_id,cwd,pane,selected,state,provider) "
                       "VALUES('p','p',?,?,'%5',1,'idle','codex')", (CLI, str(self.main)))
        self.pane(CLI + " | Ready")
        with patch.object(sessions, "tmux", side_effect=lambda *a: "p|codex|%s | Ready\n" % CLI if "%5" in a else "%7 d7\n"):
            self.assertEqual((self.only().group, self.only().key), ("main", ("pane", "%5")))    # 開いた Project に出す
            self.assertRegex(self.press(), r"(?m)^   Parent Fix +S:87k  waiting ")
        self.panes[:] = [p for p in self.panes if p.pane_id != "%5"]
        self.db("state_5.sqlite", ("UPDATE threads SET cwd=?", (str(self.main),)))
        self.select()
        with patch.object(sessions, "open_parent", return_value=dict(pane="%5")) as reopen:
            self.press("r")                                     # 親の記録ごと開き直す
            self.assertEqual(reopen.call_args.kwargs, dict(parent_id="p"))
        self.launch.assert_not_called()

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
            self.assertEqual(bool(killed()), gone, (title, command))

    def test_running_worker_is_not_a_second_row(self):
        """Codex の担当の会話(codex exec)は、担当の行としてだけ出す。"""
        self.delegate(("%7", "running", self.sid, "Work", False))
        (self.codex / "state_5.sqlite").unlink()
        self.thread(PAST, source="exec", originator="codex_exec", turns=["inProgress"])
        self.lock(PAST)
        self.held = {"70": ("ttys07 codex exec", [PAST])}
        self.assertEqual(len(self.items()), 1)
        with closing(store.connect()) as db:
            db.execute("UPDATE workers SET provider='codex', provider_id=? WHERE id='worker7'", (PAST,))
        self.assertEqual(self.items(), [])

    def test_worktree_and_tokens_from_the_record(self):
        self.thread(CLI, name="Fix")
        self.lock(CLI)
        self.held = {"50": ("ttys09 codex", [CLI])}
        tree = str(self.main) + "/.claude/worktrees/"
        call = lambda text: json.dumps(dict(type="response_item", payload=dict(type="custom_tool_call", name="exec", input=text)))
        (self.codex / (CLI + ".jsonl")).write_text("\n".join((
            call("text(await tools.exec_command({cmd:`git status`,workdir:'%sfix-build'}))" % tree),
            call("*** Begin Patch\n*** Update File: /x/README.md\n+%swritten-about\n*** End Patch" % tree),
            json.dumps(dict(type="event_msg", payload=dict(type="token_count", info=dict(last_token_usage=dict(input_tokens=214000))))),
            json.dumps(dict(type="event_msg", payload=dict(type="token_count", info=None))), "")))
        self.assertRegex(self.press(), r"(?m)^   Fix \[wt:fix-build\] +S:214k ")
        (self.codex / (CLI + ".jsonl")).write_text(call("*** Begin Patch\\n*** Add File: %sother/a.md\\n+x\\n*** End Patch" % tree) + "\n")
        self.assertIn("Fix [wt:other]", self.press())
        self.note(CLI, worktree="noted")
        self.assertIn("Fix [wt:noted]", self.press())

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
        for originator, daemon in (("Codex Desktop", True), ("Codex Desktop", False), ("codex-tui", True), ("codex-tui", False)):
            opened = daemon and originator == "Codex Desktop"
            with self.subTest(originator, daemon=daemon):
                (self.codex / "state_5.sqlite").unlink(missing_ok=True)
                self.thread(APP, name="Chat", originator=originator)
                self.lock(APP)
                self.held = {"90": ("??", [APP])} if daemon else {}
                self.daemon()
                self.later()
                self.rows[1:] = []
                self.note(APP)
                self.screen.reload()
                self.screen.ws, self.screen.level, self.screen.inner["main"] = "main", tui.SESSIONS, self.only().key
                with patch.object(tui.subprocess, "run") as run:
                    run.return_value.returncode = 0
                    frame = self.press("\n")
                    calls = [c.args[0] for c in run.call_args_list if c.args[0][0] == "open"]
                    self.assertEqual(calls, [["open", "codex://threads/" + APP]] if opened else [])
                    self.assertEqual("Session has ended. Press r to resume" in frame, not daemon)
                    run.return_value.returncode = 1
                    if opened:
                        self.assertIn("Could not open the session", self.press("\n"))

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

    def test_conversation_not_held_by_desktop_is_unchanged(self):
        self.replace(wake, "ensure")
        self.thread(CLI, name="Fix")
        self.note(CLI)
        self.lock(CLI)
        self.delegate(("%7", "running", CLI, "Work", False))
        for held in ({}, {"91": ("?? " + DESKTOP, [PAST])},             # アプリは別の会話を開いている
                     {"50": ("ttys09 codex", [CLI])},                   # tmux の外の CLI
                     {"50": ("?? /opt/bin/codex exec app-server", [CLI])},
                     {"50": ("?? /x/ChatGPT.app/Contents/Resources/codex-cli/codex exec work", [CLI])}):
            with self.subTest(held=held), patch.object(tui, "open_desktop") as opening:
                self.held = held
                self.later()
                self.select()
                ended = CLI not in sum((ids for _, ids in held.values()), [])
                self.assertIn("Session has ended. Press r to resume" if ended else "This session is not in a tmux pane",
                              self.press("\n"))
                self.launch.reset_mock()
                frame = self.press("r")
                if ended:
                    self.assertIn("codex resume %s -c " % CLI, self.launch.call_args.args[2])
                else:                                               # Claude Code と同じく、開いているものは再開しない
                    self.assertIn("Only ended sessions can be resumed", frame)
                    self.launch.assert_not_called()
                opening.assert_not_called()

    def test_desktop_is_looked_for_at_most_every_five_seconds(self):
        self.thread(CLI, name="Fix")
        self.lock(CLI)
        self.pane(CLI + " | Ready")
        self.select()
        self.output.assert_not_called()                         # ペインにあれば、キーを押すまで調べない
        self.held = {"50": ("ttys05 codex", [CLI])}
        with patch.object(tui, "open_desktop", return_value=True) as opening:
            for _ in range(3):
                self.press("\n")
            self.assertEqual(self.output.call_count, 2)         # lsof と ps を1回ずつ
            self.screen.slot.show.assert_called_with("%5")
            opening.assert_not_called()
            self.held = {"91": ("?? " + DESKTOP, [CLI])}
            self.later()
            self.press("\n")
            opening.assert_called_once_with(CLI)
            self.assertEqual(self.output.call_count, 4)

    def test_caller(self):
        names = ("CODEX_THREAD_ID", "CODEX_SESSION_ID", "CLAUDE_CODE_SESSION_ID")
        env, ids = {}, (CLI, APP, PAST)
        self.assertIsNone(wake.caller())
        for name, sid in zip(names, ids):                       # 後のものほど優先する
            env[name] = sid
            with patch.dict(os.environ, env):
                self.assertEqual(wake.caller(), sid)
                self.assertEqual(wake.caller(CHILD), CHILD)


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

    def test_every_scene_is_listed_alike(self):
        note = dict(task="7", status="実装", purpose="目的の行")
        workers = {"none": (), "running": (("running", "main"),), "done": (("succeeded", "main"),), "asking": (("waiting_input", "main"),),
                   "same project": (("running", "other"),), "two projects": (("running", "main"), ("running", "other"))}
        for all_ended, state, pane, noted, (name, jobs) in itertools.product(
                (False, True), ("idle", "busy", "ended"), (True, False), (None, note), workers.items()):
            with self.subTest(all_ended=all_ended, state=state, pane=pane, note=bool(noted), workers=name):
                self.screen.all_ended = all_ended
                self.both(state=state, pane=pane, note=noted, workers=jobs)

    def test_conversation_is_not_repeated_where_its_workers_are(self):
        """会話の cwd は other、担当は main。担当の行だけが main に出る。"""
        for state, workers in (("running", [("main", "Work 0", "running", "")]), ("succeeded", [])):
            found = self.both(workers=((state, "main"),))
            self.assertEqual([f for f in found if len(f) == 4], workers)
            self.assertEqual([f[:3] for f in found if len(f) > 4], [("other", ("pane", "%5"), "%5")])

    def test_closed(self):
        self.assertEqual(self.both(state="ended"), [])                  # Note が無ければ残らない
        note = dict(purpose="目的の行")
        self.assertEqual([f[:4] for f in self.both(state="ended", note=note)], [("other", "session", None, "ended")])
        self.assertEqual([f[:4] for f in self.both(state="ended", note=note, workers=(("waiting_input", "main"),))],
                         [("other", "session", None, "ended")])

    def test_question_follows_whether_the_parent_is_open(self):
        """質問を残して終わった担当は、親が開いている間だけ返事待ち。DB の状態は変えない。"""
        job = (("waiting_input", "main"),)
        for note, state, pane in itertools.product((None, dict(purpose="目的の行")), ("idle", "busy"), (True, False)):
            with self.subTest(note=note, state=state, pane=pane):
                for _ in range(2):                              # 2回目は、開き直した後
                    self.screen.all_ended = False
                    self.assertIn(("main", "Work 0", "waiting_input", ""), self.both(state=state, pane=pane, note=note, workers=job))
                    self.assertEqual([f for f in self.both(state="ended", note=note, workers=job) if len(f) == 4], [])
                    self.screen.all_ended = True
                    done = self.both(state="ended", note=note, workers=job)
                    self.assertIn(("main", "Work 0", "succeeded", ""), done)
                    with closing(store.connect()) as db:
                        self.assertEqual(db.execute("SELECT state FROM dispatches").fetchone()[0], "waiting_input")
                    self.assertEqual(done, self.both(state="ended", note=note, workers=(("succeeded", "main"),)))

    def test_working_or_unknown_worker_stays_after_the_parent_closed(self):
        for state in ("starting", "running", "stopping", "unknown"):
            with self.subTest(state=state):
                self.assertEqual(self.both(state="ended", workers=((state, "main"),)), [("main", "Work 0", state, "")])

    def test_question_stays_when_the_parent_may_be_open(self):
        job, asked = (("waiting_input", "main"),), [("main", "Work 0", "waiting_input", "")]

        def shown():
            self.screen.reload()
            return [(g.group, c.sub.title, c.sub.state, c.tree) for g, cs in self.screen.groups for c in cs
                    if c.kind == "sub" and c.sub.title.startswith("Work")]

        for provider in ("claude", "codex"):
            for all_ended in (False, True):
                self.screen.all_ended = all_ended
                with self.subTest("no record", provider=provider, all_ended=all_ended):
                    self.scene(provider, "ended", workers=job)
                    if provider == "claude":
                        (self.home / "projects/x" / (CLAUDE + ".jsonl")).unlink()
                    else:
                        self.db("state_5.sqlite", ("DELETE FROM threads WHERE id=?", (CLI,)))
                    self.assertEqual(shown(), asked)
                with self.subTest("cannot look", provider=provider, all_ended=all_ended):
                    self.broken = provider == "codex"
                    codex_threads._closed = set()
                    self.scene(provider, "ended", workers=job)
                    if provider == "claude":
                        (self.home / "sessions").rmdir()
                    self.assertEqual(shown(), asked)
                    self.broken = False

    def frame(self, provider, **scene):
        self.scene(provider, **scene)
        self.screen.ws, self.screen.level = "other", tui.SESSIONS
        self.screen.inner["other"] = next(c.key for c in self.screen.group("other")[1] if c.row is not None)
        return self.press()

    def test_note_and_row(self):
        note = dict(task="7", status="実装", purpose="目的の行", note_text="---\ntask: 7\nstatus: 実装\n---\n# 目的\n目的の行")
        for state in ("idle", "ended"):
            for given in (note, dict(note_text=data.NOTE_TEMPLATE), None):
                if state == "ended" and given is None:
                    continue
                with self.subTest(state=state, note=given):
                    claude, codex = (self.frame(p, state=state, note=given and dict(given)) for p in ("claude", "codex"))
                    row = next(line for line in codex.splitlines() if line.startswith("   " + ("目的の行" if given is note else "Fix")))
                    self.assertEqual("S:87k" in row, state != "ended")
                    self.assertEqual("#7 実装" in row, given is note)
                    self.assertEqual("#7" in codex.split("─ NOTE")[1], given is note)
                    self.assertEqual("No note yet. Press e to create and edit it." in codex, given is None)
                    self.assertEqual(*[re.sub(r" +", " ", re.sub(r" +\d+[smhd]\n", "\n", frame)) for frame in (claude, codex)])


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

    def test_move_from_the_command_line(self):
        for args, group in ((["project", "assign", CLI, "main"], "main"), (["project", "clear", CLI], "other")):
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(cli.main(args), 0)
            self.assertEqual(self.only().group, group)
            self.assertIn("cwd: %s\n" % (self.home / "other"), data.note_path(CLI).read_text())

    def test_desktop_folder_does_not_decide_the_project(self):
        """Desktop が作ったフォルダの会話は、最後に担当を起動した Project に出す。ホームが Project でも同じ。"""
        settings = json.loads(self.config.read_text())
        self.delegate(("%7", "succeeded", APP, "First", False), ("%8", "succeeded", APP, "Second", False))
        with closing(store.connect()) as db:
            db.execute("INSERT INTO projects(id,name,root) VALUES('o','other',?)", (str(self.home / "other"),))
            db.execute("UPDATE workers SET project_id='o' WHERE id='worker8'")
        self.panes[:] = [p for p in self.panes if p.pane_id != "%5"]
        self.lock(APP)
        self.held = {"91": ("?? " + DESKTOP, [APP])}
        for home in (False, True):
            if home:
                settings["projects"].insert(0, dict(name="home", root="~"))
                self.config.write_text(json.dumps(settings))
            for cwd, launched, own in (("Documents/Codex/2026-12-28/x", "other", "home" if home else data.OTHER), ("main", "main", "main")):
                with self.subTest(home=home, cwd=cwd):
                    (self.codex / "state_5.sqlite").unlink()
                    (self.codex / "thread_history_1.sqlite").unlink()
                    self.thread(APP, name="Chat", cwd=cwd, originator="Codex Desktop")
                    self.later()
                    self.assertEqual(self.only().group, launched)
                    self.thread(PAST, name="Chat", cwd=cwd, originator="Codex Desktop")      # 担当を起動していない
                    self.lock(PAST)
                    self.held["91"][1].append(PAST)
                    self.later()
                    self.assertEqual({i.row.session_id: i.group for i in self.items()}[PAST], own)
                    self.held["91"][1].remove(PAST)
                    self.db("state_5.sqlite", ("DELETE FROM threads WHERE id=?", (PAST,)))
        (self.codex / "state_5.sqlite").unlink()
        self.thread(APP, name="Chat", cwd="Documents/Codex/2026-12-28/x", originator="Codex Desktop")
        self.assertEqual(self.move("1").group, "home")                  # 利用者が選んだ Project が先
        self.assertEqual(self.move("0").group, "other")

    def test_note_of_an_unknown_conversation_is_not_a_claude_session(self):
        data.set_note_project(APP, "main", str(self.main))              # 発言の無いまま閉じた Codex の会話
        data.set_note_project(self.sid, "main", str(self.main))
        self.screen.reload()
        self.assertEqual([c.row.session_id for c in self.screen.group("main")[1] if c.row is not None], [self.sid])
        (self.codex / "state_5.sqlite").unlink()
        self.screen.reload()
        self.assertEqual([c.row.session_id for _, children in self.screen.groups for c in children if c.row is not None], [self.sid])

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
        self.screen.slot.show.assert_called_with("%5")

    def test_subagents_and_questions_with_the_default_title(self):
        self.thread(CLI, name="Fix", turns=["inProgress"])
        self.held = {"50": ("ttys05", [CLI])}
        self.spawn(1, CLI, "/root/preflight")
        self.item(CLI, 1, "agentMessage", delivery="async")
        self.pane("[ ! ] Action Required | Fix | main")
        self.assertEqual(self.subs(), [("└ preflight", "running")])
        self.assertEqual(self.only().row.shown_state, "busy")

    def test_parent_with_the_default_title(self):
        self.thread(CLI, name="Fix")
        self.lock(CLI)
        self.held = {"90": ("??", [CLI])}
        self.pane("Fix | main")
        self.delegate(("%7", "running", CLI, "Work", False))
        for state, shown in (("running", "waiting"), ("succeeded", "idle")):
            self.set_state("%7", state)
            item = self.only()
            self.assertEqual((item.key, item.row.shown_state), (("pane", "%5"), shown))
            self.screen.ws, self.screen.level, self.screen.inner["main"] = "main", tui.SESSIONS, item.key
            self.assertNotIn("not in a tmux pane", self.press("\n"))
            self.screen.slot.show.assert_called_with("%5")
        self.pane("main")                                       # /new の後。前の会話は、デーモンが開いている間だけ残る
        self.assertEqual((self.only().pane, self.only().row.session_id), (None, CLI))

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

    def test_long_name_and_repository_root(self):
        long = "とても長い名前で | 縦棒も入る。" * 4
        self.thread(CLI, name=long, cwd="main/src")
        self.panes.append(data.TmuxPane("work", 0, 0, "%5", "codex", str(self.main / "src"), False, 80, 24, long[:45] + "... | main"))
        self.held = {"50": ("ttys05", [CLI])}
        self.assertEqual(self.linked(), {"%5": CLI})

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

    def test_same_conversation_in_two_panes(self):
        self.thread(CLI, name="Fix")
        self.held = {"90": ("??", [CLI])}
        self.pane("Fix | main")
        self.assertEqual(self.linked(), {"%5": CLI})
        self.pane("Fix | main", pane="%6")
        self.later()
        self.assertEqual(self.linked(), {})
        self.pane(CLI + " | Ready", pane="%6")                  # 片方の題に ID が出ていれば、そちら
        self.assertEqual(self.linked(), {"%6": CLI})

    def test_commands_run_only_while_undecided(self):
        self.thread(CLI, name="Fix")
        self.pane("main")
        self.items()
        self.pane("Nothing like this | main")
        self.items()
        self.output.assert_not_called()                         # 合う会話が無ければ調べない
        self.pane("Fix | main")
        self.assertEqual(self.items(), [])
        self.assertEqual(self.output.call_count, 1)
        self.held = {"50": ("ttys05", [CLI])}
        self.clock.return_value += 1
        self.assertEqual(self.items(), [])
        self.assertEqual(self.output.call_count, 1)             # 続けては調べない
        self.later()
        self.assertEqual(self.linked(), {"%5": CLI})
        self.assertEqual(self.output.call_count, 3)
        self.db("state_5.sqlite", ("UPDATE threads SET name='Renamed' WHERE id=?", (CLI,)))
        self.pane("Renamed | main")
        self.later()
        self.assertEqual(self.linked(), {"%5": CLI})            # 名前が変わっても、同じ会話のまま
        self.assertEqual(self.output.call_count, 3)

    def test_moving_to_another_conversation_of_the_same_name(self):
        self.thread(CLI, name="Same")
        self.pane("Same | main")
        self.held = {"50": ("ttys05", [CLI])}
        self.assertEqual(self.linked(), {"%5": CLI})
        self.thread(APP, name="Same")                           # /new の後、同じ名前になった
        self.held = {"50": ("ttys05", [CLI, APP])}
        self.assertEqual(self.linked(), {})
        self.held = {"50": ("ttys05", [APP])}
        self.later()
        self.assertEqual(self.linked(), {"%5": APP})
        self.held = {"50": ("ttys05", [CLI, APP])}
        self.later()
        self.assertEqual(self.linked(), {})


class Parent(test_wake.Case):
    """親を Codex で開く。tmux の答えは偽物で、ペインの題を差し替えて進める。"""

    def setUp(self):
        super().setUp()
        (self.home / "bin").mkdir()
        for name in ("codex", "claude"):
            (self.home / "bin" / name).symlink_to("/usr/bin/true")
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
                                        "codex -c '%s' --model gpt --add-dir '/x y'" % (parent["id"], self.home, TITLE), "Codex")])
        self.assertEqual((parent["provider"], parent["provider_id"], parent["state"], parent["context_id"], parent["pane"]),
                         ("codex", None, "starting", "c", "%11"))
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

    def test_provider_of_the_project(self):
        self.configure(provider="codex", model="gpt")
        parent = sessions.open_parent(self.db, "demo")
        self.assertEqual((parent["provider"], parent["model"]), ("codex", "gpt"))
        claude = sessions.open_parent(self.db, "demo", provider="claude")
        self.assertEqual((claude["provider"], claude["model"], self.opened[-1][3]), ("claude", "", ""))
        self.assertIn(" claude --session-id %s " % claude["provider_id"], self.opened[-1][2])
        # 後から Claude Code の親を選んでいても、設定の製品の親を開く。親を指定すれば、その親の製品で開く
        self.assertEqual(sessions.open_parent(self.db, "demo")["id"], parent["id"])
        self.assertEqual(sessions.open_parent(self.db, "demo", parent_id=claude["id"])["id"], claude["id"])
        self.assertEqual(sessions.open_parent(self.db, "demo", provider="codex", parent_id=claude["id"])["id"], parent["id"])
        self.configure(provider="other")
        with self.assertRaises(store.Error):
            sessions.open_parent(self.db, "demo", new=True)

    def test_old_records_are_claude(self):
        claude = sessions.open_parent(self.db, "demo")
        self.db.execute("ALTER TABLE parents DROP COLUMN provider")
        before = [tuple(r) for r in self.db.execute("SELECT * FROM parents")]
        db = self.connect()
        self.assertEqual([tuple(r)[:-1] for r in db.execute("SELECT * FROM parents")], before)
        self.assertEqual(sessions.refresh(db, db.execute("SELECT * FROM parents").fetchone(), {})["provider"], "claude")
        self.assertEqual(sessions.open_parent(db, "demo")["id"], claude["id"])


class Notice(test_wake.Case):
    """担当の知らせ。Codex の親は起こさず、次の発言のときに hook が1回だけ渡す。"""

    def setUp(self):
        super().setUp()
        self.sid = CLI
        (self.home / "codex").mkdir()
        with closing(sqlite3.connect(self.home / "codex/state_5.sqlite")) as db, db:
            db.execute("CREATE TABLE threads(id TEXT)")
            db.execute("INSERT INTO threads VALUES(?)", (CLI,))
        (self.home / "bin").mkdir()
        for name in ("codex", "tmux"):
            fake = self.home / "bin" / name
            fake.write_text('#!/bin/sh\necho "%s $@" >> "%s/calls"\n' % (name, self.home))
            fake.chmod(0o700)
        self.db = self.connect()

    def prompt(self, text="つづき"):
        """Codex でユーザが発言したときに、hook が渡した知らせの行。"""
        out = subprocess.run([sys.executable, "-I", str(test_wake.ROOT / "hooks/note-sync.py")], capture_output=True, text=True, input=json.dumps(
            dict(session_id=CLI, turn_id="t", prompt=text, cwd=str(self.root), hook_event_name="UserPromptSubmit"))).stdout
        return [line for line in out.splitlines() if line.startswith("[meme-workflow] 担当")]

    def test_parent_is_not_started(self):
        """終わっても、質問で止まっても、Codex は何も起動しない。保存した分を、次の発言で1回だけ渡す。"""
        states = ("succeeded", "waiting_input", "failed", "cancelled", "interrupted")
        dids = {state: self.dispatch(self.db, state) for state in states}
        with patch.object(wake.subprocess, "Popen") as start:
            wake.ensure(CLI)
            start.assert_not_called()
            wake.ensure(self.dispatch(self.db, sid=CLAUDE) and CLAUDE)      # Claude Code の親には、これまでどおり知らせる
            start.assert_called_once()
        with patch.object(wake, "POLL", 0.05), patch.object(wake, "GONE", 0.3):
            wake.watch(CLI)                                                 # 前の版が起動したものが残っていても送らない
        self.assertFalse((self.home / "calls").exists())
        self.assertEqual([self.notified(self.db, did) for did in dids.values()], [None] * len(states))
        self.assertEqual(self.prompt(), [notice.message("題", state, did) for state, did in dids.items()])
        self.assertEqual({self.notified(self.db, did) for did in dids.values()}, {"hook"})
        self.assertEqual(self.prompt(), [])
        self.assertFalse((self.home / "calls").exists())

    def test_what_the_parent_read_is_not_repeated(self):
        for action, options in (("wait", ("--timeout", "5")), ("result", ())):
            did = self.dispatch(self.db)
            subprocess.run([sys.executable, "-m", "meme_workflow", "worker", action, did, *options, "--json"], capture_output=True, check=True,
                           cwd=test_wake.ROOT, env=dict(os.environ, CODEX_SESSION_ID=CLI))
            self.assertEqual((self.notified(self.db, did), self.prompt()), ("read", []), action)

    def test_left_by_the_version_that_used_codex_queue(self):
        """codex queue で送りかけたまま残ったものも、失わずに渡す。"""
        did = self.dispatch(self.db)
        self.db.execute("UPDATE dispatches SET notified='posted:1:0:codex queue' WHERE id=?", (did,))
        self.assertEqual(len(self.prompt()), 1)
        self.assertEqual(self.prompt(), [])

    def test_wait_returns_every_end(self):
        for state in ("succeeded", "waiting_input", "failed", "cancelled", "interrupted"):
            did = self.dispatch(self.db, state)
            out = subprocess.run([sys.executable, "-m", "meme_workflow", "worker", "wait", did, "--timeout", "86400", "--json"],
                                 capture_output=True, text=True, cwd=test_wake.ROOT, env=dict(os.environ, CODEX_SESSION_ID=CLI))
            row = json.loads(out.stdout)["data"]
            self.assertEqual((row["state"], row["timed_out"], self.notified(self.db, did)), (state, False, "read"))


if __name__ == "__main__":
    unittest.main()
