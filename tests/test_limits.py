"""担当の上限。時刻、プロセス、担当の出力は偽物を渡す。止める部分だけ、自分で起動した sleep で確かめる。"""
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

from meme_workflow import limits, parent_guard, quotes, store, worker_guard
from meme_workflow.limits import Process

A, B = "11111111-1111-1111-1111-111111111111", "22222222-2222-2222-2222-222222222222"
SHELL = "/bin/zsh -c source /x/.claude/shell-snapshots/s.sh && eval '%s' < /dev/null"


class Judge(unittest.TestCase):
    """実行前の判定。文字列と、呼ばれるスクリプトの中身を見る。"""
    def setUp(self):
        self.files = {}

    def look(self, text):
        return worker_guard.look(text, "/w", lambda path, cwd: self.files.get(os.path.basename(path)))

    def test_screen_tools(self):
        self.files = {"ui.py": "subprocess.run(['axe', 'tap', '-x', '1'])", "shot.sh": "xcrun simctl io booted screenshot a.png",
                      "outer.sh": "for i in 1 2; do bash shot.sh; done", "web.mjs": "const b = await chromium.launch()", "plain.py": "print(1)"}
        for text in ("xcrun simctl io booted screenshot a.png", "cd x && U=%s; xcrun simctl boot $U" % A, "axe describe-ui --udid " + A,
                     'U="$(xcrun simctl create a b)"', "python3 /tmp/ui.py", "bash outer.sh", "node web.mjs", "pnpm exec playwright test",
                     "cat > /tmp/new.sh <<'E'\naxe tap -x 1\nE\nbash /tmp/new.sh", "(sleep 1; screencapture a.png) &", "open -a Simulator",
                     "node --input-type=module -e 'await chromium.launch()'", "xcrun devicectl device install app --device x y.app",
                     "xcodebuild test -scheme AppUITests", "xcodebuild test -scheme App -only-testing:AppUITests/A",
                     "cat > T.swift <<'E'\nXCUIApplication()\nE\nxcodebuild test -project T.xcodeproj -scheme T", "zsh -lc 'axe tap -x 1'"):
            with self.subTest(text):
                self.assertTrue(self.look(text).screen)
        for text in ("git commit -m 'xcrun simctl io booted screenshot'", "grep -rn 'axe tap' .", "xcrun simctl list devices", "echo axe tap # axe tap",
                     "meme-workflow report --file - <<'E'\nxcrun simctl io x\naxe tap\nE", "python3 plain.py", "python3 -c 'KEYS = [\"simctl\", \"axe\", \"chromium\"]'", "xcodebuild test -scheme App -only-testing:AppTests",
                     "cat > ui.py <<'E'\naxe tap -x 1\nE", "pnpm exec playwright test --list 2>&1 | tail", "pnpm test 2>&1 | tail -5", "xcrun devicectl list devices", "ls a.png"):
            with self.subTest(text):
                self.assertFalse(self.look(text).screen)

    def test_fixed_sleep(self):
        for text, stops in (("sleep 61", True), ("sleep 60", False), ("sleep 40; sleep 40; date", True), ("sleep 2m", True), ("sleep $N", False),
                            ("(sleep 300; kill $P) & wait", False), ("python3 -c 'import time; time.sleep(90)'", True),
                            ("for i in 1 2 3; do test -f x && break; sleep 30; done", False), ("echo 'sleep 100'", False)):
            with self.subTest(text):
                self.assertEqual(self.reason(text), worker_guard.WAIT if stops else None)

    def reason(self, text, **state):
        return worker_guard.problem(self.look(text), dict(dict(mode="edit", asked=False, used=0, device=None), **state))

    def test_who_may_look(self):
        look = "xcrun simctl io booted screenshot a.png"
        self.assertIsNone(self.reason(look))
        self.assertIsNone(self.reason(look, used=299))
        self.assertEqual(self.reason(look, used=300), worker_guard.USED)
        self.assertEqual(self.reason(look, used=300, asked=True), worker_guard.USED)
        self.assertEqual(self.reason(look, mode="inspect"), worker_guard.INSPECT)
        self.assertIsNone(self.reason(look, mode="inspect", asked=True))
        self.assertIsNone(self.reason("pnpm test", mode="inspect", used=300))

    def test_wider_checks(self):
        boot = "xcrun simctl boot %s"
        for text, device, expected in (
                (boot % A, None, None), (boot % A, [A], None), (boot % B, [A], worker_guard.SECOND), (boot % A + "; " + boot % B, None, worker_guard.SECOND),
                ("xcrun simctl create x y", None, None), ("xcrun simctl create x y", [A], worker_guard.SECOND), ("xcrun simctl shutdown " + B, [A], None),
                ("xcrun simctl ui %s appearance dark" % A, [A], worker_guard.LOOK), ("xcrun simctl ui %s appearance" % A, [A], None),
                ("node -e \"chromium.launch(); a({colorScheme:'dark'}); a({colorScheme:'light'})\"", None, worker_guard.LOOK)):
            with self.subTest(text, device=device):
                self.assertEqual(self.reason(text, device=device), expected)
                self.assertIsNone(self.reason(text, device=device, asked=True))

    def test_hook_answers(self):
        """1回の起動で動く hook。壊れた入力や状態では、何も言わずに通す。"""
        with tempfile.TemporaryDirectory() as folder:
            guard = Path(folder) / "guard.py"
            guard.write_bytes(Path(worker_guard.__file__).read_bytes())
            state = Path(folder) / "state.json"
            state.write_text(json.dumps(dict(mode="inspect", asked=False, used=0, device=None)))
            given = json.dumps(dict(tool_name="Bash", cwd="/", tool_input=dict(command="axe tap -x 1")))

            def hook(text, *command, **env):
                ran = subprocess.run([sys.executable, "-I", *(command or [str(guard)])], input=text, capture_output=True, text=True,
                                     env=dict(os.environ, **env))
                self.assertEqual((ran.returncode, ran.stderr), (0, ""))
                return json.loads(ran.stdout)["hookSpecificOutput"] if ran.stdout else None
            self.assertEqual(hook(given)["permissionDecision"], "deny")
            codex = (parent_guard.__file__, "--codex", "/none")
            self.assertIn(worker_guard.INSPECT, hook(given, *codex, MEME_WORKFLOW_LIMITS=folder, MEME_WORKFLOW_DISPATCH="d")["permissionDecisionReason"])
            self.assertIsNone(hook(given, *codex, MEME_WORKFLOW_LIMITS="", MEME_WORKFLOW_DISPATCH=""))           # 親と、ふだんの会話
            (Path(folder) / "notice-001.txt").write_text("止めた")
            quiet = given.replace("axe tap -x 1", "true")
            self.assertEqual(hook(quiet), dict(hookEventName="PreToolUse", additionalContext="止めた"))
            self.assertIsNone(hook(quiet))
            self.assertIsNone(hook("{"))
            state.unlink()
            self.assertIsNone(hook(given))


class Clocked(unittest.TestCase):
    """偽の時刻とプロセスで、数え方と止め方を見る。"""
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.folder, self.now, self.sent = Path(temp.name), 0.0, []

    def limits(self, provider="claude", mode="edit", asked=None, minutes=5, output=lambda pid: ""):
        self.rows = {10: Process(10, 1, 10, "s", provider + " --print"), 99: Process(99, 1, 99, "s", "someone else")}
        self.limit = limits.Limits(self.folder, provider, mode, asked, minutes, 10, "/", lambda: self.now, lambda: dict(self.rows),
                                   lambda pid, number: self.sent.append((pid, number)), output)
        return self.limit

    def spawn(self, pid, args, parent=10, group=None):
        self.rows[pid] = Process(pid, parent, group or (pid if parent == 10 else self.rows[parent].group), "s", args)

    def run_for(self, seconds):
        for _ in range(seconds):
            self.now += 1
            self.limit.tick()

    def used(self):
        return round(json.loads((self.folder / "state.json").read_text())["used"])

    def tool(self, id, command, done=False):
        block = dict(type="tool_result", tool_use_id=id) if done else dict(type="tool_use", id=id, name="Bash", input=dict(command=command))
        self.limit.event(dict(type="user" if done else "assistant", message=dict(content=[block])))

    def notices(self):
        return "\n".join(p.read_text() for p in sorted(self.folder.glob("notice-*")))

    def test_only_screen_time_counts(self):
        self.limits()
        self.spawn(20, SHELL % "xcodebuild build; axe tap -x 1")
        self.spawn(21, "/usr/bin/xcodebuild build", 20)
        self.run_for(100)
        self.assertEqual(self.used(), 0)
        del self.rows[21]
        self.run_for(1)                         # ビルドが終わったことに気づく回
        self.run_for(50)
        self.assertEqual(self.used(), 50)
        del self.rows[20]
        self.run_for(100)
        self.assertLessEqual(self.used(), 51)

    def test_a_short_call_is_counted_from_the_record(self):
        self.limits()
        for _ in range(10):
            self.tool("a", "axe tap -x 1")
            self.now += 0.5
            self.tool("a", "", done=True)
            self.now += 5
            self.limit.tick()
        self.assertEqual(self.used(), 50)          # 呼び出しの5秒と、合間の45秒

    def other(self, id, name="Edit", done=False, **given):
        block = dict(type="tool_result", tool_use_id=id) if done else dict(type="tool_use", id=id, name=name, input=given)
        self.limit.event(dict(type="user" if done else "assistant", message=dict(content=[block])))

    def turn(self, call, ran=2, model=10):
        """1つの呼び出しと、その後のモデルの時間。"""
        call(done=False)
        self.run_for(ran)
        call(done=True)
        self.run_for(model)

    def test_model_time_between_screen_calls_counts(self):
        shot, old = self.folder / "a.png", self.folder / "old.png"
        for path in (shot, old):
            path.touch()
        os.utime(old, (1, 1))
        tap = lambda done: self.tool("t", "axe tap -x 1", done)
        look = lambda path: lambda done: self.other("r", "Read", done, file_path=str(path))
        edit, test = lambda done: self.other("e", done=done), lambda done: self.tool("p", "pnpm test", done)
        for calls, expected in (((tap, tap, tap), 26), ((tap, edit, tap), 4), ((tap, test, tap), 4), ((edit, tap, edit), 2),
                                ((tap, look(shot), tap), 26), ((tap, look(old), tap), 4), ((look(shot), tap), 2)):
            with self.subTest(expected=expected, calls=len(calls)):
                self.limits()
                for call in calls:
                    self.turn(call)
                self.assertEqual(round(self.limit.state["used"]), expected)

    def test_a_picture_waiting_for_a_test_is_not_counted(self):
        shot = self.folder / "a.png"
        shot.touch()
        self.limits()
        self.turn(lambda done: self.tool("t", "axe tap -x 1", done))
        self.tool("p", "pnpm test")
        self.other("r", "Read", file_path=str(shot))
        self.run_for(80)
        self.assertEqual(round(self.limit.state["used"]), 2)

    def test_captured_pictures_after_the_budget(self):
        shot, old = self.folder / "a.png", self.folder / "old.png"
        for path in (shot, old):
            path.touch()
        os.utime(old, (1, 1))
        for path, used, expected in ((shot, 300, worker_guard.USED), (shot, 299, None), (old, 300, None), (self.folder / "none.png", 300, None)):
            state = dict(mode="edit", asked=False, used=used, device=None, first=time.time() - 60)
            self.assertEqual(worker_guard.judge(dict(tool_name="Read", tool_input=dict(file_path=str(path))), state), expected)

    def test_the_total_with_model_time_ends_a_call(self):
        """合間を足した合計で、次の呼び出しを断り、動いているものも打ち切る。"""
        tap = lambda done: self.tool("t", "axe tap -x 1", done)
        self.limits()
        self.turn(tap, 10, 285)
        state = json.loads((self.folder / "state.json").read_text())
        found = worker_guard.look("axe tap -x 1")
        for passed, expected in ((285, None), (291, worker_guard.USED)):
            with patch.object(worker_guard.time, "time", return_value=state["since"] + passed):
                self.assertEqual(worker_guard.problem(found, state), expected)
        self.tool("u", "bash hidden; axe tap -x 1")
        self.spawn(20, SHELL % "bash hidden; axe tap -x 1")
        self.run_for(4)
        self.assertEqual(self.sent, [])
        self.run_for(3)
        self.assertEqual(self.sent[0], (20, signal.SIGTERM))

    def test_budget_ends_a_running_command(self):
        self.limits(minutes=60)
        self.spawn(20, SHELL % "bash hidden")           # 文字列では分からない
        self.spawn(21, "/x/simctl io booted recordVideo a", 20)
        self.spawn(30, SHELL % "pnpm test")
        self.run_for(299)
        self.assertEqual(self.sent, [])
        self.run_for(3)
        self.assertEqual(set(self.sent), {(20, signal.SIGTERM), (21, signal.SIGTERM)})
        self.assertIn(worker_guard.USED, self.notices())
        self.run_for(3)
        self.assertIn((21, signal.SIGKILL), self.sent)
        self.assertFalse({30, 10, 99} & {pid for pid, _ in self.sent})

    def test_every_command_has_a_limit(self):
        """背景で動かしたもの、親が先に終わったもの、別のグループに分かれたものも止める。"""
        saved = self.folder / "out"
        saved.write_text("途中まで\n")
        self.limits(minutes=2, output=lambda pid: str(saved))
        self.spawn(20, SHELL % "pnpm test & disown")
        self.spawn(21, "node vitest", 20)
        self.spawn(22, "node worker", 21, group=22)
        self.run_for(1)
        del self.rows[20]
        self.rows[21] = self.rows[21]._replace(parent=1)
        self.run_for(118)
        self.assertEqual(self.sent, [])
        self.run_for(3)
        self.assertEqual({pid for pid, _ in self.sent}, {21, 22})
        self.assertIn("上限で止めた", self.notices())       # 出力のファイルを持っていた親が、もう居ない
        self.rows = {k: v for k, v in self.rows.items() if k in (10, 99)}
        self.spawn(40, SHELL % "pnpm test")
        self.run_for(122)
        self.assertRegex(saved.read_text(), r"^途中まで\n\n\[meme-workflow\] このコマンドを上限で止めた.*2分まで")

    def test_reused_numbers_are_not_ours(self):
        self.limits(minutes=1)
        self.spawn(20, SHELL % "pnpm test")
        self.spawn(21, "node vitest", 20)
        self.run_for(1)
        self.rows[21] = Process(21, 1, 21, "later", "someone else")
        self.rows[23] = Process(23, 1, 21, "later", "their child")
        self.run_for(70)
        self.assertEqual({pid for pid, _ in self.sent}, {20})

    def test_inspect_and_second_device(self):
        self.limits(mode="inspect")
        self.spawn(20, SHELL % "bash hidden")
        self.spawn(21, "/x/ms-playwright/chrome-headless-shell --a", 20)
        self.run_for(1)
        self.assertIn(20, dict(self.sent))
        self.assertIn(limits.INSPECT, self.notices())
        for asked, stops in ((None, True), ("見て", False)):
            self.sent.clear()
            self.limits(asked=asked)
            self.spawn(20, SHELL % "bash hidden")
            self.spawn(21, "/x/simctl boot " + A, 20)
            self.run_for(2)
            self.assertEqual(self.limit.state["device"], [A])
            self.spawn(21, "/x/simctl boot " + B, 20)
            self.run_for(1)
            self.assertEqual(bool(self.sent), stops)

    def test_ui_tests_run_in_the_simulator(self):
        self.limits()
        self.spawn(20, SHELL % "pnpm ios")
        self.spawn(21, "/usr/bin/xcodebuild test -scheme App -destination id=" + A, 20)
        self.run_for(10)
        self.assertEqual(self.used(), 0)
        self.rows[50] = Process(50, 1, 50, "s", "/L/CoreSimulator/Devices/%s/data/AppUITests-Runner.app/AppUITests-Runner" % A)
        self.run_for(11)
        self.assertEqual(self.used(), 10)

    def test_codex(self):
        """MCP サーバーはコマンドに数えない。画面の操作の時間が尽きたら、それを受け持つサーバーだけを止める。"""
        def item(kind, id, **fields):
            self.limit.event(dict(type="item." + kind, item=dict(id=id, **fields)))
        self.limits("codex", minutes=1)
        self.spawn(11, "node /mcp/index.js")
        self.spawn(12, "/x/node_repl")
        self.run_for(5)
        item("started", "a", type="command_execution", command="/bin/zsh -lc 'pnpm test'")
        self.spawn(20, "node vitest")
        self.run_for(70)
        self.assertEqual({pid for pid, _ in self.sent}, {20})
        self.assertIn("1分まで", self.notices())
        del self.rows[20]
        item("completed", "a", type="command_execution", exit_code=143)
        self.sent.clear()
        item("started", "b", type="mcp_tool_call", server="node_repl", tool="js")
        self.run_for(299)
        self.assertEqual(self.sent, [])
        self.run_for(2)
        self.assertEqual(self.sent, [(12, signal.SIGTERM)])

    def test_only_what_it_started_is_stopped(self):
        """本物のプロセスで確かめる。動かすのは、自分で起動した sleep だけ。"""
        worker = subprocess.Popen(["/bin/sh", "-c", "sh -c 'sleep 41 & sleep 42 & wait' & wait"], start_new_session=True, stderr=subprocess.DEVNULL)
        other = subprocess.Popen(["/bin/sleep", "43"], start_new_session=True)
        try:
            time.sleep(0.3)
            limit = limits.Limits(self.folder, "claude", "edit", None, 0.4 / 60, worker.pid, output=lambda pid: "")
            with patch.object(limit, "agent", lambda rows: rows.get(worker.pid)), patch.object(limit, "is_command", lambda *_: True):
                limit.tick()
                ours = {pid for command in limit.commands.values() for pid in command.members}
                self.assertEqual(len(ours), 3)
                time.sleep(0.5)
                limit.tick()
                worker.wait(5)
                time.sleep(0.2)
            self.assertFalse(ours & set(limits.table()))
            self.assertIsNone(other.poll())
        finally:
            for process in (worker, other):
                if process.poll() is None:
                    os.killpg(process.pid, signal.SIGKILL)
                process.wait()

    def test_a_broken_limit_does_not_stop_the_work(self):
        with patch.object(limits, "table", side_effect=OSError), patch.object(limits, "EVERY", 0.01):
            with limits.watching(str(self.folder), "claude", "edit", None, 5, 10) as limit:
                time.sleep(0.05)
                limit.event({})
        with limits.watching(None) as limit:
            limit.event({})

    def test_minutes(self):
        self.assertEqual(limits.allowed_minutes({}), 5)
        self.assertEqual(limits.allowed_minutes(dict(worker=dict(command_minutes=12))), 12)
        for wrong in (0, -1, "9", True, None):
            with self.assertRaises(store.Error):
                limits.allowed_minutes(dict(worker=dict(command_minutes=wrong)))


class Quotes(unittest.TestCase):
    """引用が、ユーザの発言にあるか。"""
    def found(self, quote, *rows, codex=False):
        with tempfile.TemporaryDirectory() as folder:
            path = Path(folder) / "t.jsonl"
            path.write_text("\n".join(json.dumps(r, ensure_ascii=False) for r in rows), encoding="utf-8")
            with patch.object(quotes.wake, "is_codex", return_value=codex), patch.object(quotes.data, "transcript_path", return_value=str(path)), \
                    patch.object(quotes.codex_threads, "transcript_path", return_value=str(path)):
                try:
                    quotes.check("12345678", quote)
                    return True
                except store.Error:
                    return False

    def test_only_the_user_counts(self):
        text = "実機の画面でも\n確かめて"

        def user(content, kind="human", **more):
            return dict(type="user", origin=dict(kind=kind), message=dict(content=content), **more)
        for row, expected in ((user(text), True), (user([dict(type="text", text=text)]), True), (user(text, "task-notification"), False),
                              (user(text, "peer"), False), (user(text, None), False), (user("[meme-workflow] " + text), False),
                              (user("引き継ぎ: /x を読んで " + text), False), (user(text, isMeta=True), False), (user(text, isSidechain=True), False),
                              (dict(type="assistant", message=dict(content=text)), False),
                              (dict(type="attachment", attachment=dict(type="queued_command", origin=dict(kind="human"), prompt=text)), True),
                              (dict(type="attachment", attachment=dict(type="queued_command", origin=dict(kind="peer"), prompt=text)), False),
                              (user([dict(type="tool_result", content=text)], None, toolUseResult=dict(answers={"q": text})), True),
                              (user([dict(type="tool_result", content=text)], None, toolUseResult=dict(stdout=text)), False)):
            with self.subTest(str(row)):
                self.assertEqual(self.found("画面でも 確かめて", row), expected)
        self.assertFalse(self.found("画面", user(text)))

    def test_the_quote_asks_for_the_screen(self):
        for text, expected in (("英語になってるかくらい自分で確認しろよ", True), ("確認は別のエージェントにスキルを使ってレビューし捺せろ", True),
                               ("そもそもアプリとして機能のデグレが疑われる", True), ("スクショを撮って", True), ("Check it on the simulator", True),
                               ("ＵＩが汚い", True), ("さっさとやって", False), ("プログラム的に改善してほしい", False), ("build it quickly", False),
                               ("さっさと再開しろ", False)):
            with self.subTest(text):
                self.assertEqual(self.found(text, dict(type="user", origin=dict(kind="human"), message=dict(content=text))), expected)

    def test_codex(self):
        def message(text, role="user"):
            return dict(type="response_item", payload=dict(type="message", role=role, content=[dict(type="input_text", text=text)]))
        for row, expected in ((message("画面で確かめて"), True), (message("画面で確かめて", "assistant"), False),
                              (message("[meme-workflow] 画面で確かめて"), False), (message("<hook>画面で確かめて</hook>"), False)):
            with self.subTest(str(row)):
                self.assertEqual(self.found("画面で確かめて", row, codex=True), expected)
