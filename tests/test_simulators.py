"""作業用のシミュレータの印、片付け、直接の作成の拒否。simctl は差し替え、本物は呼ばない。"""
import json
import os
import sqlite3
import time
from unittest.mock import patch
import unittest

from meme_workflow import codex_threads, parent_guard, simulators, store, watch
from test_worktrees import A, B, CODEX, Case

UDID = "AAAAAAAA-0000-4000-8000-000000000000"
WORK = "33333333-3333-4333-8333-333333333333"


class Simulators(Case):
    def setUp(self):
        super().setUp()
        (self.home / "Library/Developer/CoreSimulator/Devices").mkdir(parents=True)
        self.patch(patch.object(simulators.shutil, "which", return_value="/usr/bin/xcrun"))
        self.calls, self.device = [], {}
        self.patch(patch.object(simulators, "simctl", self.simctl))

    def simctl(self, *args, timeout):
        self.calls.append(args)
        return json.dumps({"devices": {"os": [self.device]}}) if args[0] == "list" else UDID + "\n"

    def put(self, name, state="Shutdown", used="2020-01-01T00:00:00Z"):
        self.device = dict(name=name, udid=UDID, state=state, lastUsedAt=used)

    def swept(self):
        """2回まわして、一覧の取得のほかに呼んだもの。"""
        self.calls.clear()
        keeper = watch.Keeper()
        for _ in range(2):
            keeper.simulators(self.db, keeper.look())
        return [c for c in self.calls if c[0] != "list"]

    def test_the_owner_is_read_back_from_the_name(self):
        for env, kind, id in ((dict(CODEX_SESSION_ID=CODEX), "codex", CODEX),
                              (dict(CODEX_SESSION_ID=CODEX, CLAUDE_CODE_SESSION_ID=A), "claude", A),
                              (dict(CODEX_SESSION_ID=CODEX, CLAUDE_CODE_SESSION_ID=A, MEME_WORKFLOW_DISPATCH=WORK), "dispatch", WORK)):
            with patch.dict(os.environ, env):
                name = simulators.marked("確認 [1] 用", *simulators.owner())
            self.assertEqual(simulators.read_mark(name), ("確認 [1] 用", kind, id))
        with self.assertRaisesRegex(store.Error, "No owner"):
            simulators.owner()

    def test_only_a_simulator_of_an_ended_session_is_deleted(self):
        self.put(simulators.marked("x", "claude", A), "Booted")
        self.assertEqual(self.swept(), [("shutdown", UDID), ("delete", UDID)])
        self.open(A)
        self.assertEqual(self.swept(), [])
        self.open()
        for name in ("iPhone 16", "x [mw:claude:%s" % A, "x [mw:claude:%s] 2" % A, "x [mw:claude:%s]" % A[:8],
                     "x [mw:other:%s]" % A, simulators.marked("x", "dispatch", WORK)):
            self.put(name)
            self.assertEqual(self.swept(), [], name)

    def test_the_session_it_was_handed_to_keeps_it(self):
        self.db.execute("""INSERT INTO handoffs(id,request_id,digest,title,project,cwd,source,state,launched)
                           VALUES(?,'r','x','t','p','/',?,'started',0)""", (B, A))
        self.put(simulators.marked("x", "claude", A))
        self.open(B)
        self.assertEqual(self.swept(), [])
        self.open()
        self.assertEqual(self.swept(), [("delete", UDID)])

    def test_a_running_worker_keeps_the_simulator(self):
        self.worker(A)
        self.db.execute("UPDATE dispatches SET id=?, state='running'", (WORK,))
        for kind, id in (("dispatch", WORK), ("claude", A)):
            self.put(simulators.marked("x", kind, id))
            self.assertEqual(self.swept(), [])
        self.db.execute("UPDATE dispatches SET state='succeeded'")
        self.put(simulators.marked("x", "dispatch", WORK))
        self.assertEqual(self.swept(), [("delete", UDID)])

    def test_codex_waits_48_hours_after_the_last_use(self):
        folder = codex_threads.home()
        folder.mkdir(parents=True, exist_ok=True)
        self.patch(patch.object(codex_threads, "lock_owners", return_value=({}, {}, set(), {}, {})))
        self.patch(patch.object(codex_threads, "locked", return_value=False))
        db = sqlite3.connect(folder / codex_threads.STATE_DB)
        self.addCleanup(db.close)
        db.execute("CREATE TABLE threads(id TEXT, updated_at INTEGER)")
        db.execute("INSERT INTO threads VALUES(?,0)", (CODEX,))
        db.commit()
        name = simulators.marked("x", "codex", CODEX)

        def used(hours):
            return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() - hours * 3600))
        self.put(name, used=used(49))
        self.assertEqual(self.swept(), [("delete", UDID)])
        for value in (used(47), "unreadable", None):            # None は、台のフォルダも無い
            self.put(name, used=value)
            self.assertEqual(self.swept(), [], value)
        self.put(name, used=used(49))
        db.execute("UPDATE threads SET updated_at=?", (time.time() - 47 * 3600,))
        db.commit()
        self.assertEqual(self.swept(), [])
        db.execute("DELETE FROM threads")
        db.commit()
        self.assertEqual(self.swept(), [])


class Hook(unittest.TestCase):
    def test_only_a_simulator_really_made_is_refused(self):
        def reasons(command):
            payload = dict(tool_name="Bash", cwd="/", tool_input=dict(command=command))
            return parent_guard.judge_worker(payload), parent_guard.judge_codex(payload, [])
        for command in ("xcrun simctl create x 'iPhone 16'", "/usr/bin/xcrun simctl clone A b", "simctl --set /tmp/x create x y",
                        'ID=$(xcrun simctl create "x" "iPhone 16") && xcrun simctl boot "$ID"', 'echo "$(xcrun simctl clone a b)"',
                        "cd /tmp\nfor i in 1 2; do xcrun --sdk iphonesimulator simctl create $i y; done",
                        "bash -c 'xcrun simctl create x y'", "timeout 60 xcrun simctl create x y"):
            self.assertEqual(reasons(command), (parent_guard.SIMULATOR,) * 2, command)
        for command in ("grep -rn 'xcrun simctl create' .", "echo xcrun simctl create x y", "xcrun simctl list devices",
                        "find . | xargs grep simctl create", "cat > a.md <<'EOF'\nxcrun simctl create x y\nEOF",
                        "xcrun simctl boot create", "meme-workflow simulator create x 'iPhone 16'"):
            self.assertEqual(reasons(command), (None, None), command)


if __name__ == "__main__":
    unittest.main()
