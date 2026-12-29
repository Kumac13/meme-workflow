"""What the parent may do, and the note it writes. No CLI is started except git in a temporary repository."""
import contextlib
import io
import json
import os
from pathlib import Path
import shlex
import sqlite3
import subprocess
import sys
from unittest.mock import patch

from meme_workflow import cli, data, parent_guard, store
from test_original_data import Original, load_hook

SID = "abcdef12-0000-4000-8000-000000000000"
SHA, URL = "a" * 40, "https://github.com/o/r/pull/1"
MERGE = "gh pr merge %s --match-head-commit %s --merge" % (URL, SHA)
RULES = Path(parent_guard.__file__).with_name("codex_parent.rules")


class Guard(Original):
    def setUp(self):
        super().setUp()
        os.environ["PATH"] = "/usr/bin:/bin"
        os.environ.update(GIT_CONFIG_NOSYSTEM="1", GIT_AUTHOR_NAME="a", GIT_AUTHOR_EMAIL="a@b", GIT_COMMITTER_NAME="a", GIT_COMMITTER_EMAIL="a@b")
        self.write("work/src/app.py", "x")
        self.write("work/README.md", "x")
        for args in (["init", "-q", "-b", "main"], ["add", "."], ["commit", "-qm", "x"], ["branch", "topic"], ["checkout", "-q", "topic"],
                     ["commit", "-q", "--allow-empty", "-m", "y"]):
            subprocess.run(["git", "-C", str(self.root), *args], check=True, capture_output=True)
        self.transcript = self.home / "t.jsonl"
        self.transcript.touch()
        self.replace = patch.object(parent_guard.time, "sleep")
        self.replace.start()
        self.addCleanup(self.replace.stop)

    def judge(self, tool, agent=None, **given):
        payload = dict(session_id=SID, transcript_path=str(self.transcript), cwd=str(self.root), tool_name=tool, tool_input=given)
        return parent_guard.judge(dict(payload, agent_id=agent) if agent else payload)[0]

    def each(self, expected, commands, **more):
        for command in commands:
            with self.subTest(command):
                self.assertEqual(self.judge("Bash", command=command, **more), expected)

    def branch(self, name):
        subprocess.run(["git", "-C", str(self.root), "checkout", "-q", name], check=True, capture_output=True)

    def test_own_commands_run_without_a_prompt(self):
        self.each("allow", [
            "meme-workflow worker start --prompt-file - --json <<'EOF'\n$(x) `y` > z; git push --force\nEOF",
            "git add -A && git commit -F - <<'EOF'\nfix $x\nEOF\ngit push -u origin topic",
            "git push", "git push origin HEAD", "git diff main 2>/dev/null", "git show HEAD:README.md", "git -C . stash push -m x",
            "git fetch origin && git rebase origin/main", "git worktree add -b x .claude/worktrees/x main", "git checkout main",
            "git merge main", "gh pr create --body-file - <<'EOF'\nx\nEOF", "gh pr diff 1", "gh api repos/{owner}/{repo}/pulls/1/files",
            "gh api repos/o/r/issues/1/comments -f body=x", "git restore --staged x", "git clean -nd", "git add -A && git diff --cached"])

    def test_irreversible_asks_and_into_main_stops_without_an_answer(self):
        asks = [
            "gh api --method PATCH /repos/o/r/git/refs/heads/x -f sha=1", "gh -R o/r pr close 1 -d", "git -C . push -uf origin topic",
            "git push --force-with-lease", "git push origin +topic", "git push origin :topic", "git push origin topic --delete",
            "git reset --hard", "git restore x", "git clean -fd", "git stash drop", "git stash clear",
            "git checkout -- src/app.py", "git checkout src/app.py", "git checkout HEAD src/app.py", "git status; git checkout .",
            "git checkout 'src/*.py'", "git checkout ':/'", "git restore --staged --worktree x"]
        main = [
            MERGE, "gh api -XPUT repos/o/r/pulls/1/merge", "gh api --method PATCH /repos/o/r/git/refs/heads/main -f sha=1",
            "gh api graphql -f query='mutation{mergePullRequest(input:{})}'", "git push origin main", "git push origin topic:refs/heads/main",
            "git push --force origin topic:main", "git push origin +topic:main", "git push --mirror", "git checkout main && git push",
            "git checkout main && git merge topic", "git checkout -B main topic", "git checkout -f -B main topic", "git switch -Cmain topic",
            "git worktree add -B main p topic", "git branch -f main topic", "git update-ref refs/heads/main topic", "git rebase topic main",
            "git pull origin topic:main", "gh repo sync"]
        self.each("ask", asks)
        self.each("ask", asks + ["bash -c 'git push --force'", "for i in 1; do git reset --hard; done"], agent="helper")
        self.each("deny", main)
        self.each("deny", main + ["bash -c 'git push origin main'", "codex resume x 'merge #1'"], agent="helper")
        self.branch("main")
        self.each("deny", ["git push", "git push origin HEAD", "git merge topic", "git cherry-pick topic", "git rebase topic", "git reset --keep topic",
                           "git reset --hard topic", "git checkout HEAD && git merge topic"])
        self.each("allow", ["git merge --ff-only origin/main", "git pull --ff-only", "git reset HEAD~1", "git reset README.md", "git checkout topic"])

    def reason(self, command, **more):
        return parent_guard.judge(dict(dict(session_id=SID, transcript_path=str(self.transcript), cwd=str(self.root), tool_name="Bash",
                                            tool_input={"command": command}, tool_use_id="now"), **more))

    def github(self, **changes):
        """gh の応答の代わり。None を渡すと、取れなかったことになる。"""
        pr = dict(number=1, title="件名", state="OPEN", url=URL, headRefOid=SHA, headRefName="topic", baseRefName="main", changedFiles=3,
                  additions=10, deletions=2, commits=[{}, {}], headRepository={"nameWithOwner": "o/r"})
        pushes = changes.pop("pushes", None)
        found = patch.object(parent_guard, "gh_json", lambda args, *_: pushes if args[0] == "api" else dict(pr, **changes) if changes.get("number", 1) else None)
        found.start()
        self.addCleanup(found.stop)

    def test_merge_needs_the_users_own_choice_for_this_version(self):
        """動作確認の結果だけを受け取って merge した事故と、答えに見えるものの取り違え。"""
        self.github()
        human = dict(type="user", origin={"kind": "human"}, promptSource="typed")

        def model(name, call, **given):
            return dict(type="assistant", message={"content": [{"type": "tool_use", "id": call, "name": name, "input": given}]})

        def result(call, value, text="", **more):
            return dict(dict(type="user", toolUseResult=value, message={"content": [{"type": "tool_result", "tool_use_id": call, "content": text,
                                                                                     "is_error": isinstance(value, str)}]}), **more)
        tested = dict(human, message={"content": "動作確認した。git status は動いた。git grep は断られた。期待どおり"})
        self.say(tested, model("Bash", "now", command=MERGE))
        decision, text = self.reason(MERGE)
        self.assertEqual(decision, "deny")
        given = json.loads(text[text.index("{"):])          # そのまま AskUserQuestion に渡せる
        question = given["questions"][0]["question"]
        for part in ("PR #1「件名」", "o/r の main", SHA, URL, "3 ファイル、+10 / -2 行", "戻し方"):
            self.assertIn(part, question)

        def chose(answer="main に入れる", asked=given, **more):
            return [model("AskUserQuestion", "q", **asked), result("q", {"questions": asked["questions"], "answers": {
                asked["questions"][0]["question"]: answer}, "annotations": {}}, **more)]
        other_pr = json.loads(json.dumps(given).replace("/pull/1", "/pull/2").replace("#1", "#2"))
        old = json.loads(json.dumps(given).replace(SHA, "b" * 40))
        reworded = json.loads(json.dumps(given))
        reworded["questions"][0]["question"] = "作業を進めてよいですか?"
        used = [model("Bash", "m", command=MERGE + " --subject x"), result("m", {"stdout": ""})]
        rejected = [model("Bash", "m", command=MERGE), result("m", "User rejected tool use", "The user doesn't want to proceed")]
        stopped = [model("Bash", "m", command=MERGE), result("m", "Error", "PreToolUse:Bash hook error: [meme-workflow] PR の情報を")]
        peer = dict(type="user", origin={"kind": "peer"}, isMeta=True, message={"content": "[meme-workflow] 担当が完了。merge #1。main に入れる"})
        for name, rows, expected in (
                ("答えなし", [tested], "deny"), ("別の PR の答え", chose(asked=other_pr), "deny"), ("古い版の答え", chose(asked=old), "deny"),
                ("文を変えた質問", chose(asked=reworded), "deny"), ("答えの後に待って", [*chose(), dict(human, message={"content": "待って"})], "deny"),
                ("作業中に打った待って", [*chose(), dict(type="queue-operation", operation="enqueue", content="待って")], "deny"),
                ("答えの後に中断", [*chose(), dict(type="user", message={"content": [{"type": "text", "text": "[Request interrupted by user]"}]})], "deny"),
                ("1回使った答え", [*chose(), *used], "deny"), ("承認画面で拒否", [*chose(), *rejected], "deny"),
                ("別の選択肢", chose("入れない"), "deny"), ("Other に書いた文", chose("main に入れるのは待って"), "deny"),
                ("モデルが答えを付けた質問", chose(asked=dict(given, answers={question: "main に入れる"})), "deny"),
                ("モデルの文", [dict(type="assistant", message={"content": [{"type": "text", "text": "main に入れる"}]})], "deny"),
                ("別の会話のメッセージ", [peer], "deny"), ("ユーザの普通の発言", [dict(human, message={"content": "進めて。merge #1"})], "deny"),
                ("サブエージェントの記録", [dict(r, isSidechain=True) for r in chose()], "deny"),
                ("正しい答え", [tested, *chose()], "ask"), ("答えの後に担当の知らせ", [*chose(), peer], "ask"), ("hook が止めた後", [*chose(), *stopped], "ask")):
            with self.subTest(name):
                self.say(*rows, model("Bash", "now", command=MERGE))
                self.assertEqual(self.reason(MERGE)[0], expected)
        self.say(*chose())
        self.assertIn("許可すると、PR #1「件名」を、o/r の main に入れます", self.reason(MERGE)[1])
        self.assertEqual(self.reason("git status && " + MERGE)[0], "deny")
        for change in (dict(state="MERGED"), dict(headRefOid="b" * 40), dict(baseRefName="release"), dict(number=None)):
            with self.subTest(change):
                self.github(**change)
                self.assertEqual(self.reason(MERGE)[0], "deny")

    def test_a_local_merge_is_answered_for_its_commits(self):
        self.branch("main")
        command = "git merge --ff-only topic"
        text = self.reason(command)[1]
        given = json.loads(text[text.index("{"):])["questions"]
        self.assertIn("1 個", given[0]["question"])
        rows = [dict(type="assistant", message={"content": [{"type": "tool_use", "id": "q", "name": "AskUserQuestion", "input": {"questions": given}}]}),
                dict(type="user", toolUseResult={"answers": {given[0]["question"]: "main に入れる"}},
                     message={"content": [{"type": "tool_result", "tool_use_id": "q", "content": "x"}]})]
        self.say(*rows)
        self.assertEqual(self.reason(command)[0], "ask")
        for args in (["checkout", "-q", "topic"], ["commit", "-q", "--allow-empty", "-m", "z"], ["checkout", "-q", "main"]):
            subprocess.run(["git", "-C", str(self.root), *args], check=True, capture_output=True)
        self.assertEqual(self.reason(command)[0], "deny")               # 版が変わった

    def test_the_approval_says_what_is_lost(self):
        self.write("work/src/app.py", "changed")
        self.write("work/new.txt", "x")
        subprocess.run(["git", "-C", str(self.root), "update-ref", "refs/remotes/origin/topic", "topic"], check=True)
        for command, parts in (("git reset --hard main", ["src/app.py", "1 個(", " y"]), ("git restore src/app.py", ["1 ファイル(src/app.py)"]),
                               ("git clean -fd", ["new.txt"]), ("git push --force origin main:topic", ["topic", " y"]),
                               ("git push origin --delete topic", ["topic のブランチ", " y"]), ("git push origin --delete gone", ["分かりません"]),
                               ("git clean -fd && git restore src/app.py", ["new.txt", "src/app.py"])):
            with self.subTest(command):
                decision, text = self.reason(command)
                self.assertEqual(decision, "ask")
                for part in parts + ["対象", "戻し方"]:
                    self.assertIn(part, text)
        self.assertTrue((self.root / "new.txt").exists())

    def test_codex_merges_only_after_the_user_typed_it(self):
        self.github()

        def turn(n, text, trigger="user", more=()):
            return [dict(type="event_msg", payload=dict(type="task_started", turn_id=str(n), turn_attribution=dict(turn_trigger=trigger))),
                    *[dict(type="event_msg", timestamp="2026-01-02T00:00:00.5Z", payload=dict(type="item_completed", item=dict(
                        type="UserMessage", content=[dict(type="text", text=t)]))) for t in (text, *more)]]

        def told(text):
            return dict(type="response_item", payload=dict(type="message", role="assistant", content=[dict(type="output_text", text=text)]))

        def ran(output):
            return [dict(type="response_item", payload=dict(type="custom_tool_call", call_id="c", name="exec", input=MERGE)),
                    dict(type="response_item", payload=dict(type="custom_tool_call_output", call_id="c", output=output))]
        cli, first, shown = dict(type="session_meta", payload=dict(source="cli")), turn(1, "直して"), told("%s\n版: %s" % (URL, SHA))
        push = [dict(after=SHA, timestamp="2026-01-01T00:00:00Z")]
        for name, rows, pushes, refused in (
                ("正しい答え", [cli, *first, shown, *turn(2, "merge #1\n")], None, False), ("答えなし", [cli, *first, shown, *turn(2, "動いた")], None, True),
                ("別の PR", [cli, *first, shown, *turn(2, "merge #2")], None, True), ("ほかの文も入る", [cli, *first, shown, *turn(2, "merge #1 して")], None, True),
                ("codex queue", [cli, *first, shown, *turn(2, "merge #1", "queue")], None, True), ("会話の最初", [cli, shown, *turn(2, "merge #1")], None, True),
                ("作業中の追加の発言", [cli, *first, shown, *turn(2, "直して", more=["merge #1"])], None, True),
                ("後に別の発言", [cli, *first, shown, *turn(2, "merge #1", more=["待って"])], None, True),
                ("モデルの文", [cli, *first, shown, told("merge #1"), *turn(2, "動いた"), told("merge #1")], None, True),
                ("担当", [dict(type="session_meta", payload=dict(source="exec")), *first, shown, *turn(2, "merge #1")], None, True),
                ("1回使った答え", [cli, *first, shown, *turn(2, "merge #1"), *ran("rejected by user")], None, True),
                ("hook が止めた後", [cli, *first, shown, *turn(2, "merge #1"), *ran("blocked: [meme-workflow] x")], None, False),
                ("違う版を示した", [cli, *first, told(URL + " " + "b" * 40), *turn(2, "merge #1")], push, True),
                ("版を示さず、答えの前の push", [cli, *first, *turn(2, "merge #1")], push, False),
                ("版を示さず、答えの後の push", [cli, *first, *turn(2, "merge #1")], [dict(push[0], timestamp="2026-01-03T00:00:00Z")], True),
                ("版を示さず、push が分からない", [cli, *first, *turn(2, "merge #1")], None, True)):
            with self.subTest(name):
                self.github(pushes=pushes)
                self.say(*rows)
                self.assertEqual(bool(self.codex(MERGE, transcript_path=str(self.transcript), turn_id="2")), refused)
        self.assertTrue(self.codex(MERGE))
        self.assertTrue(self.codex(MERGE, transcript_path=str(self.transcript), turn_id="2", agent_id="x"))
        for command, refused in (("codex resume x", False), ("codex resume --last", False), ("codex -m m resume x -c a=b", False), ("codex resume x 'merge #1'", True),
                                 ("codex resume --last 'merge #1'", True), ("codex fork x hi", True), ("codex queue --thread x --message y", True)):
            with self.subTest(command):
                self.assertEqual(bool(self.codex(command)), refused)

    def test_text_that_only_mentions_a_command_is_not_run(self):
        commands = ["rg 'git reset --hard' README.md", 'grep -rn "git push --force" .', "echo 'git push origin main'",
                    "git commit -m \"$(cat <<'EOF'\ngit push --force\nEOF\n)\""]
        for command in commands:
            with self.subTest(command):
                self.assertIsNone(self.judge("Bash", agent="helper", command=command))
                self.assertIsNone(self.codex(command))

    def codex(self, command, **more):
        return parent_guard.judge_codex(dict(more, tool_name="Bash", cwd=str(self.root), tool_input={"command": command}), parent_guard.rules_of(RULES))

    def test_codex_is_refused_only_where_no_approval_would_appear(self):
        """元に戻せない操作では、rules が承認を出す書き方には触れず、すり抜ける書き方だけを断る。main に入る操作は断る。"""
        approved = ["git push --force origin x", "git push origin --delete x", "git reset --hard", "git stash drop",
                    "git checkout -- x", "git restore -- x", "git clean -fd", "git merge --ff-only x"]
        approved += [form for _, forms in parent_guard._FORMS for form in forms]        # 断るときに案内する形
        rules = parent_guard.rules_of(RULES)
        for command in approved + ["git reset --hard 'HEAD~1'", "git stash drop 'stash@{0}'"]:
            self.assertTrue(parent_guard.plain(command) and parent_guard.decided(shlex.split(command), rules, "prompt"), command)
        for command in approved + ["git push -u origin x", "git commit -m 'a\n\n--force'", "git -C . commit -m x", "git restore --staged x",
                                   'git checkout "$b"', "git fetch && git checkout new", "gh api -X DELETE repos/o/r/issues/comments/1", "git push --tags"]:
            with self.subTest(command):
                self.assertIsNone(self.codex(command))
        for command in ["gh pr merge 1", MERGE, "git push origin main", "git push --all origin", "git push origin x --force", "git push origin +x", "git push origin :x", "git push origin x:main", "git push --no-verify origin main",
                        "git -C . push --force origin x", "git push --force origin x 2>&1", "bash -c 'git reset --hard'", "for i in 1; do git stash drop; done",
                        "gh -R o/r pr merge 1", "gh pr close 1 -d", "gh api -X PUT repos/o/r/pulls/1/merge", "git fetch origin x:main", "git restore x",
                        "git rebase -x ls main", "git diff --output=x"]:
            with self.subTest(command):
                self.assertTrue(self.codex(command))
        self.assertIn("git push origin --delete", self.codex("gh api -X DELETE repos/o/r/git/refs/heads/x"))      # 案内する形
        with patch.object(sys, "stdin", io.StringIO(json.dumps(dict(tool_name="Bash", tool_input={"command": "git push -f"})))), \
                contextlib.redirect_stdout(io.StringIO()) as out:
            parent_guard.main(["--codex", "/missing"])                  # rules が無ければ、承認は出ない
        self.assertEqual(json.loads(out.getvalue())["hookSpecificOutput"]["permissionDecision"], "deny")

    def test_codex_follows_the_folder_a_command_moves_to(self):
        main = self.home / "main"
        subprocess.run(["git", "-C", str(self.root), "worktree", "add", "-q", str(main), "main"], check=True, capture_output=True)
        for command in ["cd M && git push", "cd M; git push origin HEAD", "cd M && git rebase topic", "cd M && git pull --ff-only . topic", "pushd M && git push",
                        "(cd M && git push)", "bash -c 'cd M && git push'", "env -C M git push", "if true; then cd M; fi; git push", "f() { cd M; }; f; git push",
                        'cd "$d" && git push', "cd - && git merge topic", 'git checkout "$b" && git push', "git checkout main && cd src && git push"]:
            with self.subTest(command):
                self.assertTrue(self.codex(command.replace("M", str(main))))
        for command in ["(cd M && git status) && git push", "cd M && git push origin topic", "cd M && git pull --ff-only", 'cd "$d" && git rebase origin/main',
                        "cd src && git push", 'cd "$d" && git checkout topic']:
            with self.subTest(command):
                self.assertIsNone(self.codex(command.replace("M", str(main))))
        topic, self.root = self.root, main
        for command, refused in (("cd T && git push", False), ("cd T | cat; git push", True), ("(cd T); git push", True), ("false || cd T; git push", True)):
            with self.subTest(command):
                self.assertEqual(bool(self.codex(command.replace("T", str(topic)))), refused)

    def test_other_commands_search_and_edits_are_refused(self):
        self.each("deny", [
            "cat src/app.py", "cd src && git status", "git log | head", "git status > out", "git status $(x)", "git status `x`",
            'git commit -m "$(cat x)"', "git status <<EOF\nx\nEOF", "bash -c 'git status'", "/tmp/git status", "GIT_DIR=x git status",
            "git -c alias.x='!ls' x", "git x", "git rebase -x ls main", "git config core.pager x", "git grep x", "git ls-files", "git log -Sx",
            "gh search code x", "git show HEAD:src", "git diff --no-index a b", "git diff --output=x", "git apply x", "git am x", "git rm x",
            "gh api -X PUT repos/o/r/contents/README.md", "gh pr merge 1", "gh pr merge %s --auto --match-head-commit %s" % (URL, SHA), "gh pr merge %s --match-head-commit %s" % (URL, SHA)])
        for tool, given in (("Edit", {"file_path": "README.md"}), ("Write", {"file_path": str(data.note_path(SID))}), ("Grep", {}), ("Glob", {}),
                            ("Monitor", {"command": "tail -f x"})):
            self.assertEqual(self.judge(tool, **given), "deny", tool)
            self.assertIsNone(self.judge(tool, agent="helper", **given), tool)
        self.assertIsNone(self.judge("Bash", agent="helper", command="cat x | grep y"))

    def say(self, *rows):
        self.transcript.write_text("".join(json.dumps(r, ensure_ascii=False) + "\n" for r in rows), encoding="utf-8")

    def test_files_open_only_when_reported_changed_or_named(self):
        app = str(self.root / "src/app.py")
        ways = [("Read", {"file_path": app}), ("Bash", {"command": "git show HEAD:src/app.py"}), ("Bash", {"command": "git blame src/app.py"}),
                ("Bash", {"command": "gh api repos/o/r/contents/src/app.py"})]

        def opens(expected):
            for tool, given in ways:
                self.assertEqual(self.judge(tool, **given), "allow" if expected else "deny", given)

        human = dict(type="user", origin={"kind": "human"})
        for name in (str(self.root / "README.md"), str(data.note_path("12345678")), str(self.home / "t/tool-results/x.txt")):
            self.assertEqual(self.judge("Read", file_path=name), "allow", name)
        opens(False)
        (self.root / "notes.md").symlink_to(app)
        self.assertEqual(self.judge("Read", file_path=str(self.root / "notes.md")), "deny")
        for text, expected in (("src/app.py を見て", True), ("`app.py:3` は?", True), ("other/app.py", False), ("app.pyc と my_app.py", False)):
            self.say(dict(human, message={"content": text}))
            opens(expected)
        # 別の会話からのメッセージと、親が自分で出した文は、ユーザの発言ではない
        self.say(dict(type="user", origin={"kind": "peer"}, isMeta=True, message={"content": "src/app.py"}),
                 dict(type="assistant", message={"content": [{"type": "text", "text": "src/app.py"}]}))
        opens(False)

        def ran(command, output):
            self.say(dict(type="assistant", message={"content": [{"type": "tool_use", "id": "1", "name": "Bash", "input": {"command": command}}]}),
                     dict(type="user", message={"content": [{"type": "tool_result", "tool_use_id": "1", "content": output}]}))
        for command, expected in (("git diff --stat", True), ("git fetch origin && git diff --stat origin/main", True), ("git add -A && git status --short", True),
                                  ("gh pr view 1 --json files", True), ("gh pr view 1", False), ("gh pr view 1 --json body,files", False),
                                  ("git diff --stat; git show HEAD:README.md", False)):
            ran(command, " src/app.py | 2 +-")
            with self.subTest(command):
                opens(expected)
        saved = self.write("t/tool-results/a.txt", "+++ b/src/app.py")
        ran("git diff", "<persisted-output>\nOutput too large. Full output saved to: %s\n\nPreview:\n" % saved)
        opens(True)
        self.say()
        with contextlib.closing(store.connect()) as db:
            db.execute("PRAGMA foreign_keys=OFF")
            db.execute("""INSERT INTO dispatches(id,worker_id,context_id,request_id,digest,prompt,history_seq,state,parent_session,result)
                          VALUES('d','w','c','r','','',0,'succeeded',?,'根拠: src/app.py:1')""", (SID,))
        opens(True)

    def test_failure_is_not_let_through(self):
        for text in ("", "[]", json.dumps(dict(tool_name="Bash", tool_input={"command": "git status"}, cwd=str(self.root)))):
            with patch.object(sys, "stdin", io.StringIO(text)), contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(parent_guard.main(), 0)
            self.assertEqual(json.loads(out.getvalue())["hookSpecificOutput"]["permissionDecision"], "allow" if "git" in text else "deny")
        settings = json.loads(Path(data.guide_args()[-1]).read_text(encoding="utf-8"))
        hook = settings["hooks"]["PreToolUse"][0]["hooks"][0]
        self.assertEqual(hook["onFailure"], "block")
        # checkout の中を指すと、別のブランチに切り替えたときに、開いている親がすべて止まる
        self.assertEqual(Path(hook["args"][-1]).parent, store.state_dir())
        self.assertEqual(Path(hook["args"][-1]).read_bytes(), Path(parent_guard.__file__).read_bytes())


class Note(Original):
    def setUp(self):
        super().setUp()
        os.environ["CLAUDE_CODE_SESSION_ID"] = SID
        self.path = data.note_path(SID)

    def cli(self, *args, text="", code=0):
        stdin = io.TextIOWrapper(io.BytesIO(text.encode()))
        with patch.object(sys, "stdin", stdin), contextlib.redirect_stdout(io.StringIO()) as out:
            self.assertEqual(cli.main(["note", *args, "--json"]), code, out.getvalue())
        return json.loads(out.getvalue())

    def prompt(self):
        with patch.object(sys, "stdin", io.StringIO(json.dumps(dict(session_id=SID, cwd=str(self.root))))), \
                contextlib.redirect_stdout(io.StringIO()) as out:
            load_hook().main()
        return out.getvalue()

    def test_write_keeps_fields_and_user_edits(self):
        self.assertIn("note write", self.prompt())
        self.cli("write", "--file", "-", "--task", "7", "--status", "実装", text="# 目的\n直す\n")
        meta, body = data.parse_note(self.path.read_text(encoding="utf-8"))
        self.assertEqual((meta["task"], meta["status"], meta["cwd"], body), ("7", "実装", str(self.root), "# 目的\n直す"))
        self.assertEqual(self.prompt(), "")                     # 自分で書いた分は送り返されない
        edited = self.path.read_text(encoding="utf-8") + "ユーザが足した\n"
        self.path.write_text(edited, encoding="utf-8")
        for args in (("write", "--file", "-"), ("set", "--status", "修正")):
            self.assertEqual(self.cli(*args, text="上書き", code=1)["error"]["code"], "conflict")
            self.assertEqual(self.path.read_text(encoding="utf-8"), edited)
        self.assertIn("ユーザが足した", self.cli("show")["data"]["text"])
        self.cli("set", "--status", "修正", "--task", "", "--worktree", "fix")
        meta, body = data.parse_note(self.path.read_text(encoding="utf-8"))
        self.assertEqual((meta.get("task"), meta["status"], meta["worktree"]), (None, "修正", "fix"))
        self.assertIn("ユーザが足した", body)

    def test_a_line_starting_with_a_hash_is_kept(self):
        """雛形にユーザが1行だけ書いたとき。見出しのように見えても、項目だけでも、消さずに渡す。"""
        for old, new in (("# 目的\n", "# 目的\n#2322 の続きを直す\n"), ("status:", "status: 計画")):
            self.path.unlink(missing_ok=True)
            self.prompt()
            edited = self.path.read_text(encoding="utf-8").replace(old, new, 1)
            self.path.write_text(edited, encoding="utf-8")
            self.assertEqual(self.cli("write", "--text", "上書き", code=1)["error"]["code"], "conflict")
            self.assertEqual(self.path.read_text(encoding="utf-8"), edited)
            self.assertIn(new.strip().splitlines()[-1], self.prompt())
        self.path.unlink()
        self.cli("write", "--text", "# 目的\n一度も渡していない雛形には書ける")

    def test_workers_cannot_write(self):
        os.environ["MEME_WORKFLOW_DISPATCH"] = "d"
        self.assertEqual(self.cli("write", "--file", "-", text="x", code=1)["error"]["code"], "forbidden")
        self.assertFalse(self.path.exists())
