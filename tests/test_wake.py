"""担当が終わったことを親に知らせる処理。隔離した tmux と、入力欄をまねた偽の Claude Code を使う。"""
import contextlib
import json
import os
from pathlib import Path
import shutil
import signal
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from unittest.mock import patch
import uuid

from meme_workflow import data, notice, store, wake, workers

ROOT = Path(__file__).resolve().parents[1]
RULE = "\x1b[38;5;244m" + "─" * 80
FOOTER = "  \x1b[38;5;220m⏵⏵ auto mode on\x1b[39m"
# 実物の入力欄と同じ形を描き、送られた文を記録する。control の中身で画面と状態を切り替える
PARENT = r'''
import json, os, select, sys, termios, time, tty, unicodedata
from pathlib import Path
home, sid = Path(sys.argv[1]), sys.argv[2]
record = home / "sessions" / (sid + ".json")
text, prompted, shown = "", 0, None
tty.setraw(0)
def show(mode):
    global shown
    if shown == (mode, text):
        return
    shown = (mode, text)
    status = {"busy": "busy", "dialog": "waiting"}.get(mode, "idle")
    tmp = record.with_suffix(".tmp")
    tmp.write_text(json.dumps(dict(sessionId=sid, pid=os.getpid(), cwd=os.getcwd(), status=status, kind="interactive",
        tmux="x:@0." + os.environ["TMUX_PANE"], promptedAt=prompted, statusUpdatedAt=1)))
    os.replace(tmp, record)
    rule = "\x1b[38;5;244m" + "─" * os.get_terminal_size().columns + "\x1b[39m\r\n"
    out = "\x1b[2J\x1b[Hreply\r\n"
    if mode == "dialog":
        out += rule + "  Do you want to proceed?\r\n  ❯ 1. Yes\r\n    2. No\r\n"
    elif text:
        # 実物と同じく、幅で折り返した続きの行は字下げする
        rows, used = [""], 0
        for c in text:
            cells = 2 if unicodedata.east_asian_width(c) in "WF" else 1
            if used + cells > os.get_terminal_size().columns - 3:
                rows.append("")
                used = 0
            rows[-1] += c
            used += cells
        out += rule + "❯\xa0" + "\r\n  ".join(rows) + "\x1b7\r\n" + rule + "  footer\x1b8"
    else:
        out += rule + "❯\xa0\x1b7\x1b[2mTry something\x1b[0m\r\n" + rule + "  footer\x1b8"
    sys.stdout.write(out)
    sys.stdout.flush()
while True:
    mode = (home / "control").read_text()
    show(mode)
    if not select.select([0], [], [], .03)[0]:
        continue
    for c in os.read(0, 65536).decode():
        if c == "\r":
            with open(home / "sent", "a") as f:
                f.write(json.dumps([mode, text]) + "\n")
            text, prompted = "", int(time.time() * 1000)
        elif c == "\x15":
            text = ""
        elif c == "\x04":
            sys.exit()
        else:
            text += c
            race = home / "race"
            if race.exists():         # 知らせが打ち込まれた直後に、ユーザが打ち始めた
                race.unlink()
                text += "USER"
'''


def screen(*lines, x=2, y=None, mode=0, width=80, height=24):
    y = next(i for i, line in enumerate(lines) if "❯" in line) if y is None else y
    return "%d|0|0|0|%d|%d|%d|%d\n" % (mode, x, y, width, height) + "\n".join(lines) + "\n"


class Box(unittest.TestCase):
    """実物(2.1.357)の画面から取った形。"""
    def test_empty(self):
        hint = "\x1b[39m❯\xa0\x1b[2mTry \"edit <filepath> to…\""
        for line in ("\x1b[39m❯\xa0", "❯ ", "❯", hint):
            self.assertEqual(wake.parse_box(screen("reply", RULE, line, "\x1b[0m" + RULE, FOOTER)), "", line)
        # 罫線の色 38;5;2 を薄字と間違えない
        self.assertEqual(wake.parse_box(screen(RULE, "\x1b[38;5;2m❯\xa0draft", RULE)), "draft")
        self.assertEqual(wake.parse_box(screen(RULE, "\x1b[38;2;9;2;9m❯\xa0draft", RULE)), "draft")

    def test_draft(self):
        self.assertEqual(wake.parse_box(screen(RULE, "❯\xa0下書き", RULE, FOOTER, x=8)), "下書き")
        self.assertEqual(wake.parse_box(screen(RULE, "❯\xa0line1", "  line2", RULE, FOOTER, x=7, y=2)), "line1\n  line2")
        self.assertEqual(wake.parse_box(screen("  ❯ /model   Switch", RULE, "❯\xa0/mod", RULE, x=6, y=2)), "/mod")

    def test_anything_else_is_not_an_input_box(self):
        plain = "─" * 80
        for name, value in {
            "shell mode": screen(RULE, "!\xa0", RULE, y=1),
            "spaces only": screen(RULE, "❯\xa0   ", RULE, x=5),
            "trust": screen(plain, " Trust this folder?", "", " ❯ No, exit", "   Yes", x=1),
            "question": screen(plain, "  Ask", "  red or blue?", "  ❯ 1. Red", "    2. Blue", plain, y=3),
            "transcript": screen("❯ old message", plain, "  Showing detailed transcript", x=0, y=3),
            "history": screen("  ❯ 16s ago", "  ⌕ Filter history…", x=4, y=1),
            "shell": screen("$ claude", "$ ", y=1),
            "no lower rule": screen(RULE, "❯\xa0", "  footer"),
            "copy mode": screen(RULE, "❯\xa0", RULE, mode=1),
            "narrow": screen(RULE, "❯\xa0", RULE, width=30),
            "broken": "",
        }.items():
            with self.subTest(name):
                self.assertIsNone(wake.parse_box(value))

    def test_label_cannot_become_an_operation(self):
        text = notice.label("!rm\r\n/clear\x1b[31m @file #1 `x` $HOME \\ \u202e\u200b終")
        self.assertFalse(set(text) & set("!/@#`$\\\r\n\x1b\u202e\u200b"), text)
        self.assertTrue(text.isprintable())
        self.assertEqual(len(notice.label("長" * 100)), 40)
        line = notice.message("/a\n!b", "failed", "id")
        self.assertTrue(line.startswith("[meme-workflow] 担当「／a ！b」が失敗しました。"), line)


class Case(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name).resolve()
        (self.home / "sessions").mkdir()
        self.root = self.home / "project"
        self.root.mkdir()
        clean = {k: v for k, v in os.environ.items()
                 if not k.startswith(("MEME_WORKFLOW", "CLAUDE", "TMUX"))}
        self.patch(patch.dict(os.environ, dict(clean, MEME_WORKFLOW_CLAUDE_HOME=str(self.home), LANG="en_US.UTF-8",
                                               PATH=str(self.home / "bin") + ":" + os.environ["PATH"]), clear=True))
        (self.home / "projects.json").write_text(json.dumps(
            {"projects": [{"name": "demo", "root": str(self.root), "worker": {"max_parallel": 9}}]}))
        self.sid = str(uuid.uuid4())

    def patch(self, patcher):
        patcher.start()
        self.addCleanup(patcher.stop)

    def connect(self):
        db = store.connect()
        self.addCleanup(db.close)
        return db

    def dispatch(self, db, state="succeeded", title="題", sid=None, pid=None, pane=None):
        """終わった(または動いている)試行を1つ置く。"""
        project = store.project(db, "demo")["id"]
        cid, wid, did = (str(uuid.uuid4()) for _ in range(3))
        db.execute("INSERT INTO contexts(id,project_id,title) VALUES(?,?,?)", (cid, project, title))
        db.execute("INSERT INTO workers(id,context_id,project_id,cwd,provider,mode) VALUES(?,?,?,?,'claude','inspect')",
                   (wid, cid, project, str(self.root)))
        db.execute("""INSERT INTO dispatches(id,worker_id,context_id,request_id,digest,prompt,history_seq,state,
                      parent_session,pid,pane) VALUES(?,?,?,'r','d','p',0,?,?,?,?)""",
                   (did, wid, cid, state, sid or self.sid, pid, pane))
        return did

    def notified(self, db, did):
        return db.execute("SELECT notified FROM dispatches WHERE id=?", (did,)).fetchone()[0]

    def hook(self, prompt="x", **env):
        before = time.monotonic()
        out = subprocess.run([sys.executable, "-I", str(ROOT / "hooks/note-sync.py")], capture_output=True, text=True,
                             input=json.dumps({"session_id": self.sid, "prompt": prompt, "cwd": str(self.home),
                                               "hook_event_name": "UserPromptSubmit"}), env=dict(os.environ, **env))
        self.assertEqual((out.returncode, out.stderr), (0, ""))
        self.assertLess(time.monotonic() - before, 3)
        self.assertIn("このセッションの Note", out.stdout)       # ほかの同期は続ける
        return [line for line in out.stdout.splitlines() if line.startswith("[meme-workflow] 担当")]


class Journal(Case):
    def test_migration_keeps_old_data(self):
        db = self.connect()
        did = self.dispatch(db)
        old = [tuple(r) for r in db.execute("SELECT id,state,prompt FROM dispatches")]
        for column in ("parent_session", "notified", "title"):
            db.execute("ALTER TABLE dispatches DROP COLUMN " + column)
        db.close()
        barrier = threading.Barrier(4)

        def connect():
            barrier.wait()
            store.connect().close()

        threads = [threading.Thread(target=connect) for _ in range(4)]      # 同時に開いても1回だけ足す
        for t in threads:
            t.start()
        for t in threads:
            t.join()
        db = self.connect()
        self.assertEqual([tuple(r) for r in db.execute("SELECT id,state,prompt FROM dispatches")], old)
        row = db.execute("SELECT parent_session,notified,title FROM dispatches WHERE id=?", (did,)).fetchone()
        self.assertEqual(tuple(row), (None, None, None))
        self.assertEqual(db.execute("PRAGMA user_version").fetchone()[0], 1)    # 動いている古い版も開ける
        self.assertEqual(self.hook(), [])                   # 移行前の試行は知らせない

    def test_hook_delivers_once(self):
        db = self.connect()
        done, asked = self.dispatch(db, title="調査"), self.dispatch(db, "waiting_input")
        typed, other = self.dispatch(db), self.dispatch(db, sid=str(uuid.uuid4()))
        self.dispatch(db, "running")
        db.execute("UPDATE dispatches SET notified='typing:0' WHERE id=?", (typed,))
        lines = self.hook(prompt="[meme-workflow] … worker result %s で" % typed)   # 入力欄から届いた分は繰り返さない
        self.assertEqual(lines, [notice.message("調査", "succeeded", done), notice.message("題", "waiting_input", asked)])
        self.assertEqual([self.notified(db, d) for d in (done, asked, typed, other)], ["hook", "hook", "sent", None])
        self.assertEqual(self.hook(), [])
        # 状態が変われば、あらためて知らせる
        workers.transition(db, workers.attempt(db, done), "interrupted", "runner_lost")
        self.assertEqual(self.hook(), [notice.message("調査", "interrupted", done)])
        unknown = self.dispatch(db, "unknown")
        self.assertEqual(self.hook(), [])                   # 一時的なものは知らせない
        db.execute("UPDATE dispatches SET updated_at=datetime('now','-1 minute') WHERE id=?", (unknown,))
        self.assertEqual(len(self.hook()), 1)

    def test_notice_uses_the_title_of_the_attempt(self):
        db = self.connect()
        old, new = self.dispatch(db, title="話題"), self.dispatch(db, title="話題")
        db.execute("UPDATE dispatches SET title='今回の作業' WHERE id=?", (new,))
        self.assertEqual([r["title"] for r in db.execute(notice.SELECT, (self.sid,))], ["話題", "今回の作業"])
        self.assertEqual(self.hook(), [notice.message("話題", "succeeded", old),
                                       notice.message("今回の作業", "succeeded", new)])

    def test_hook_never_blocks_the_user(self):
        self.assertEqual(self.hook(), [])                   # DB が無い
        self.assertFalse(store.state_dir().exists())
        db = self.connect()
        did = self.dispatch(db)
        db.execute("BEGIN EXCLUSIVE")
        self.assertEqual(self.hook(), [])
        db.execute("COMMIT")
        self.assertEqual(self.notified(db, did), None)
        broken = self.home / "broken"
        broken.mkdir()
        (broken / "workflow.db").write_text("not a database" * 100)
        self.assertEqual(self.hook(MEME_WORKFLOW_STATE_DIR=str(broken)), [])
        self.assertEqual(len(self.hook()), 1)

    def test_parent_that_read_the_result_is_not_told(self):
        db = self.connect()
        did = self.dispatch(db)

        def read(action, *extra, **env):
            subprocess.run([sys.executable, "-m", "meme_workflow", "worker", action, did, *extra, "--json"], check=True,
                           capture_output=True, env=dict(os.environ, PYTHONPATH=str(ROOT), **env))
            return self.notified(db, did)

        self.assertIsNone(read("result"))                                               # 人が手で読んだ
        self.assertIsNone(read("result", CLAUDE_CODE_SESSION_ID=str(uuid.uuid4())))     # 別の会話が読んだ
        self.assertEqual(read("wait", "--timeout", "0", CLAUDE_CODE_SESSION_ID=self.sid), "read")
        db.execute("UPDATE dispatches SET notified=NULL")
        self.assertEqual(read("result", "--parent-session", self.sid), "read")
        self.assertEqual(self.hook(), [])
        self.assertEqual(wake.remaining(db, self.sid), [])


@unittest.skipUnless(shutil.which("tmux"), "requires tmux")
class Wake(Case):
    def setUp(self):
        super().setUp()
        (self.home / "bin").mkdir()
        wrapper = self.home / "bin/tmux"
        wrapper.write_text('#!/bin/sh\nexec "%s" -S "%s/socket" -f /dev/null "$@"\n' % (shutil.which("tmux"), self.home))
        wrapper.chmod(0o700)
        self.addCleanup(subprocess.run, [str(wrapper), "kill-server"], capture_output=True)
        (self.home / "parent.py").write_text(PARENT)
        self.control("idle")
        self.pane = self.open_parent()
        for name, value in (("POLL", 0.1), ("RECONCILE", 0.3), ("SETTLE", 0.1), ("GONE", 1)):
            self.patch(patch.object(wake, name, value))
        self.db = self.connect()

    def control(self, mode):
        (self.home / "control").write_text(mode)

    def open_parent(self):
        pane = self.tmux("new-session", "-d", "-P", "-F", "#{pane_id}", "-x", "100", "-y", "30", "-c", str(self.root),
                         sys.executable, str(self.home / "parent.py"), str(self.home), self.sid).strip()
        self.until(lambda: wake.locate(self.sid))
        return pane

    def tmux(self, *args):
        return subprocess.run(["tmux", *args], check=True, capture_output=True, text=True).stdout

    def until(self, check, seconds=8):
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            value = check()
            if value:
                return value
            time.sleep(0.05)
        self.fail((check, self.tmux("capture-pane", "-p", "-t", self.pane) if hasattr(self, "pane") else ""))

    def sent(self):
        path = self.home / "sent"
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    def watch(self):
        thread = threading.Thread(target=wake.watch, args=(self.sid,), daemon=True)
        thread.start()
        self.addCleanup(thread.join, 5)
        return thread

    def finished(self, thread, seconds=8):
        thread.join(seconds)
        self.assertFalse(thread.is_alive())

    def message(self, did, state="succeeded", title="題"):
        return ["idle", notice.message(title, state, did)]

    def test_two_at_once_are_sent_separately_and_only_once(self):
        dids = [self.dispatch(self.db, state) for state in ("succeeded", "failed")]
        threads = [self.watch(), self.watch()]          # 重ねて起動しても、送るのは1つだけ
        for thread in threads:
            self.finished(thread, 15)
        self.assertEqual(self.sent(), [self.message(dids[0]), self.message(dids[1], "failed")])
        self.assertEqual({self.notified(self.db, d) for d in dids}, {"sent"})
        wake.watch(self.sid)
        self.assertEqual(len(self.sent()), 2)

    def test_waits_while_busy_or_asking_or_in_copy_mode(self):
        did = self.dispatch(self.db)
        self.control("busy")
        self.until(lambda: not wake.locate(self.sid))
        thread = self.watch()
        for prepare, undo in ((lambda: None, lambda: None),
                              (lambda: self.control("dialog"), lambda: None),
                              (lambda: (self.tmux("copy-mode", "-t", self.pane), self.control("idle")),
                               lambda: self.tmux("send-keys", "-t", self.pane, "-X", "cancel"))):
            prepare()
            time.sleep(0.8)
            self.assertEqual((self.sent(), self.notified(self.db, did)), ([], None))
            undo()
        self.finished(thread)
        self.assertEqual(self.sent(), [self.message(did)])

    def test_draft_is_left_alone(self):
        did = self.dispatch(self.db)
        self.tmux("send-keys", "-t", self.pane, "-l", "書きかけ")
        self.until(lambda: wake.box(self.pane) == "書きかけ")
        thread = self.watch()
        time.sleep(0.8)
        self.assertEqual((wake.box(self.pane), self.sent()), ("書きかけ", []))
        self.tmux("send-keys", "-t", self.pane, "Enter")
        self.finished(thread)
        self.assertEqual(self.sent(), [["idle", "書きかけ"], self.message(did)])

    def test_user_typing_right_after_the_text(self):
        did = self.dispatch(self.db)
        (self.home / "race").touch()
        thread = self.watch()
        self.until(lambda: "USER" in (wake.box(self.pane) or ""))
        time.sleep(1)
        self.assertIn("USER", wake.box(self.pane))          # Enter を押さず、ユーザの文字も消さない
        self.assertEqual(self.sent(), [])
        self.tmux("send-keys", "-t", self.pane, "Enter")    # ユーザが送れば届いたことになり、二度は送らない
        self.finished(thread)
        self.assertEqual(len(self.sent()), 1)
        self.assertEqual(self.notified(self.db, did), "sent")

    def test_text_erased_by_the_user_is_typed_again(self):
        did = self.dispatch(self.db)
        (self.home / "race").touch()
        thread = self.watch()
        self.until(lambda: "USER" in (wake.box(self.pane) or ""))
        self.tmux("send-keys", "-t", self.pane, "C-u")
        self.finished(thread)
        self.assertEqual(self.sent(), [self.message(did)])

    def say(self, text):
        """ユーザの発言。promptedAt が進むまで待つ。"""
        self.tmux("send-keys", "-t", self.pane, "-l", text)
        self.until(lambda: wake.box(self.pane) == text)
        self.tmux("send-keys", "-t", self.pane, "Enter")
        self.until(lambda: (wake.locate(self.sid) or (None, "0"))[1] != "0")

    def test_unsent_text_survives_reopening_the_parent(self):
        """開き直した直後の親には promptedAt が無い。前の値と違うだけで、送ったことにしない。"""
        self.say("先の発言")
        did = self.dispatch(self.db)
        (self.home / "race").touch()
        thread = self.watch()
        self.until(lambda: "USER" in (wake.box(self.pane) or ""))
        self.tmux("send-keys", "-t", self.pane, "C-d")
        self.finished(thread)
        self.assertRegex(self.notified(self.db, did), r"^typing:[1-9]")
        self.pane = self.open_parent()
        self.assertEqual(wake.locate(self.sid)[1], "0")
        self.finished(self.watch())
        self.assertEqual(self.sent(), [["idle", "先の発言"], self.message(did)])
        self.assertEqual(self.notified(self.db, did), "sent")

    def test_missing_text_counts_as_sent_only_after_a_later_prompt(self):
        self.say("先の発言")
        now = int(wake.locate(self.sid)[1])
        # 桁が違っても数値として比べる。数値でなければ、送ったことにしない
        for old, value in (("0", "sent"), ("999", "sent"), (str(now - 1), "sent"),
                           (str(now), None), (str(now + 1), None), ("", None), ("abc", None)):
            with self.subTest(old):
                did = self.dispatch(self.db)
                self.db.execute("UPDATE dispatches SET notified=? WHERE id=?", ("typing:" + old, did))
                row = next(r for r in self.db.execute(notice.SELECT, (self.sid,)) if r["id"] == did)
                wake.deliver(self.db, row, self.sid)
                self.assertEqual(self.notified(self.db, did), value)
        self.assertEqual(len(self.sent()), 1)

    def unknown(self):
        """確かめ直しても unknown のままの担当(プロセスはあるが、ペインが runner のものではない)。"""
        did = self.dispatch(self.db, "unknown", pid=os.getpid(), pane=self.pane)
        self.db.execute("UPDATE dispatches SET updated_at=datetime('now','-1 minute') WHERE id=?", (did,))
        return did

    def test_unknown_is_told_once_and_its_end_is_told_later(self):
        did = self.unknown()
        thread = self.watch()
        self.until(lambda: self.notified(self.db, did) == "sent")
        time.sleep(1)
        self.assertEqual(self.sent(), [self.message(did, "unknown")])       # 待っている間に繰り返さない
        self.assertTrue(thread.is_alive())
        workers.transition(self.db, workers.attempt(self.db, did), "succeeded")
        self.finished(thread)
        self.assertEqual(self.sent(), [self.message(did, "unknown"), self.message(did)])

    def test_waiting_for_a_told_unknown_still_ends(self):
        did = self.unknown()
        for told in ("sent", "hook", "read"):
            self.db.execute("UPDATE dispatches SET notified=? WHERE id=?", (told, did))
            self.assertEqual(len(wake.remaining(self.db, self.sid)), 1, told)
        with patch.object(wake, "LIMIT", 0.5):
            self.finished(self.watch(), 5)
        thread = self.watch()
        time.sleep(0.5)
        self.assertTrue(thread.is_alive())
        self.tmux("send-keys", "-t", self.pane, "C-d")      # 親が消えた
        self.finished(thread, 5)
        self.assertEqual((self.sent(), self.notified(self.db, did)), ([], "read"))

    def test_told_elsewhere_while_typing(self):
        did = self.dispatch(self.db)
        real, state = wake.mark, {}

        def mark(db, row, value, old):
            if value == old and not state:
                state["raced"] = True
                db.execute("UPDATE dispatches SET notified='hook' WHERE id=?", (did,))
            return real(db, row, value, old)

        with patch.object(wake, "mark", mark):
            wake.watch(self.sid)
        self.until(lambda: wake.box(self.pane) == "")       # 自分の文だけを消し、送らない
        self.assertEqual((self.sent(), self.notified(self.db, did)), ([], "hook"))

    def test_parent_gone_leaves_it_to_the_hook(self):
        self.dispatch(self.db)
        self.control("busy")
        thread = self.watch()
        time.sleep(0.3)
        self.tmux("send-keys", "-t", self.pane, "C-d")
        self.finished(thread, 5)
        self.assertEqual((self.sent(), len(self.hook())), ([], 1))

    def test_never_types_into_another_program(self):
        """記録が残っていても、そのペインの前面で親が動いていなければ打ち込まない。"""
        self.dispatch(self.db)
        other = self.tmux("new-window", "-d", "-P", "-F", "#{pane_id}", "/bin/cat").strip()
        record = data.load_live_sessions()[self.sid]
        for change in ({"tmux": "x:@0." + other}, {"pid": os.getpid()}, {"tmux": ""}, {"kind": "print"}):
            with self.subTest(change), patch.object(data, "load_live_sessions",
                                                    return_value={self.sid: dict(record, **change)}):
                self.assertIsNone(wake.locate(self.sid))
        self.assertTrue(wake.locate(self.sid))

    def test_lost_runner_is_reported(self):
        gone = subprocess.Popen(["true"])
        gone.wait()
        did = self.dispatch(self.db, "running", pid=gone.pid, pane="%999")
        self.finished(self.watch())
        self.assertEqual(self.sent(), [self.message(did, "interrupted")])
        self.assertEqual(workers.public(workers.attempt(self.db, did))["hint"], workers.HINTS["runner_lost"])

    def test_worker_start_wakes_the_caller(self):
        """CLI から通しで。裏の処理は窓を作らず、伝え終わると残らない。"""
        fake = self.home / "bin/claude"
        fake.write_text("#!" + sys.executable + r'''
import json, sys, time
if "--help" in sys.argv:
    print("--print --output-format stream-json --verbose --permission-mode --model --tools --strict-mcp-config "
          "--disallowedTools --allowedTools --restricted dontAsk --resume \"auto\"")
elif "--version" in sys.argv:
    print("fixture")
else:
    slow = "slow" in sys.stdin.read()
    time.sleep(60 if slow else 1)
    print(json.dumps(dict(type="result", session_id="conversation", result="done")))
''')
        fake.chmod(0o700)

        def cli(*args, prompt="work"):
            out = subprocess.run([sys.executable, "-m", "meme_workflow", *args, "--json"], input=prompt, text=True,
                                 capture_output=True, env=dict(os.environ, PYTHONPATH=str(ROOT), CLAUDE_CODE_SESSION_ID=self.sid))
            self.assertEqual(out.returncode, 0, out.stdout)
            return json.loads(out.stdout)["data"]

        def watchers():
            return subprocess.run(["pgrep", "-f", "meme_workflow.wake " + self.sid], capture_output=True, text=True).stdout.split()

        context = cli("context", "create", "--project", "demo", "--title", "通し")["id"]
        common = ("--cwd", str(self.root), "--context", context, "--mode", "inspect", "--prompt-file", "-", "--provider", "claude")
        first = cli("worker", "start", *common, "--request-id", "1", "--title", "最初の調査")
        self.assertEqual(first["parent_session"], self.sid)
        self.until(lambda: len(self.sent()) == 1, 15)
        self.assertEqual(self.sent(), [self.message(first["dispatch_id"], title="最初の調査")])
        # 担当を動かすプロセスが SIGKILL で落ちても届く
        second = cli("worker", "send", first["worker_id"], "--request-id", "2", "--prompt-file", "-", prompt="slow")
        row = self.until(lambda: next((r for r in [workers.attempt(self.db, second["dispatch_id"])] if r["child_pid"]), None))
        self.until(lambda: len(watchers()) == 1, 15)        # 重ねて起動した側は、待っているものがあれば終わる
        os.killpg(row["child_pid"], signal.SIGKILL)
        os.kill(row["pid"], signal.SIGKILL)
        self.until(lambda: len(self.sent()) == 2, 20)
        self.assertIn(second["dispatch_id"], self.sent()[1][1])
        self.until(lambda: not watchers())
        sessions = self.tmux("list-sessions", "-F", "#{session_name}").split()
        self.assertEqual([s for s in sessions if not s.startswith("mw-job-")], ["0"])


if __name__ == "__main__":
    unittest.main()
