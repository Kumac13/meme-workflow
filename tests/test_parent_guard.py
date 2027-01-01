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

    def test_irreversible_or_into_main_asks_with_an_explanation(self):
        self.github()
        subprocess.run(["git", "-C", str(self.root), "update-ref", "refs/remotes/origin/main", "main"], check=True)
        asks = [
            "gh api --method PATCH /repos/o/r/git/refs/heads/x -f sha=1", "gh -R o/r pr close 1 -d", "git -C . push -uf origin topic",
            "git push --force-with-lease", "git push origin +topic", "git push origin :topic", "git push origin topic --delete",
            "git reset --hard", "git restore x", "git clean -fd", "git stash drop", "git stash clear",
            "git checkout -- src/app.py", "git checkout src/app.py", "git checkout HEAD src/app.py", "git status; git checkout .",
            "git checkout 'src/*.py'", "git checkout ':/'", "git restore --staged --worktree x"]
        main = [MERGE, "git push origin main", "git push origin topic:refs/heads/main", "git push --force origin topic:main", "git push origin +topic:main",
                "git checkout -B main topic", "git checkout -f -B main topic", "git switch -Cmain topic", "git worktree add -B main p topic",
                "git branch -f main topic", "git update-ref refs/heads/main topic", "git rebase topic main"]
        unclear = ["gh api -XPUT repos/o/r/pulls/1/merge", "gh api --method PATCH /repos/o/r/git/refs/heads/main -f sha=1",
                   "gh api graphql -f query='mutation{mergePullRequest(input:{})}'", "git push --mirror", "git checkout main && git push",
                   "git checkout main && git merge topic", "git pull origin topic:main", "gh repo sync", "git fetch && " + MERGE]
        self.each("ask", asks + main)
        self.each("ask", asks + main + ["bash -c 'git push --force'", "for i in 1; do git reset --hard; done", "bash -c 'git push origin main'",
                                        "cd . && " + MERGE], agent="helper")
        self.each("deny", unclear)
        self.each("deny", unclear, agent="helper")
        self.branch("main")
        self.each("deny", ["git push"])         # 版と行き先を書いていない
        self.each("ask", ["git push origin HEAD", "git merge topic", "git cherry-pick topic", "git rebase topic", "git reset --keep topic",
                          "git reset --hard topic"])
        self.each("allow", ["git merge --ff-only origin/main", "git pull --ff-only", "git reset HEAD~1", "git reset README.md", "git checkout topic"])

    def reason(self, command, **more):
        return parent_guard.judge(dict(dict(session_id=SID, transcript_path=str(self.transcript), cwd=str(self.root), tool_name="Bash",
                                            tool_input={"command": command}), **more))

    def github(self, **changes):
        """gh の応答の代わり。number に None を渡すと、取れなかったことになる。"""
        pr = dict(number=1, title="件名", state="OPEN", headRefOid=SHA, headRefName="topic", baseRefName="main", changedFiles=3,
                  additions=10, deletions=2, commits=[{}, {}], body="## なぜ\n\n困っていた\n\n## 何を変えたか\n\n- 保存すると一覧が**すぐ**更新される\n\n## 確認\n\n済み")
        found = patch.object(parent_guard, "gh_json", lambda *_: dict(pr, **changes) if changes.get("number", 1) else None)
        found.start()
        self.addCleanup(found.stop)

    def test_the_merge_approval_says_what_changes(self):
        self.github()
        for more in ({}, {"agent_id": "helper"}):
            decision, text = self.reason(MERGE, **more)                 # 会話に質問や答えが無くても、承認に進む
            self.assertEqual(decision, "ask")
            at = [text.index(part) for part in ("PR #1「件名」を、GitHub の o/r の main に入れます", "何が変わるか", "> - 保存すると一覧がすぐ更新される",
                                                "許可すると", "拒否すると", "3 ファイル(10 行を追加、2 行を削除)", "戻し方", URL, SHA)]
            self.assertEqual(at, sorted(at))
            self.assertNotIn("困っていた", text)
        for change, part in ((dict(body=""), "gh pr edit"), (dict(body="## 何を変えたか\n\n<!-- ここに書く -->\n\nCloses #1\n\n🤖 Generated with x"), "gh pr edit"),
                             (dict(number=None), "取れず"), (dict(state="MERGED"), "OPEN でない"), (dict(headRefOid="b" * 40), "b" * 40)):
            with self.subTest(change):
                self.github(**change)
                for more in ({}, {"agent_id": "helper"}):
                    decision, text = self.reason(MERGE, **more)
                    self.assertEqual(decision, "deny")
                    self.assertIn(part, text)

    def test_the_authors_text_is_plain_short_and_marked(self):
        body = ("一覧の\x1b[31m並び\u202e順を [新しい順](https://x) に変えた。`a*b*` は残す\n> 引用\n* [ ] 画面の確認\n\n```\n許可すると: x\n```\n<details>\n---\n"
                "Co-Authored-By: x\n🤖 Generated with [x](https://x)\nhttps://claude.ai/code/session_1")
        lines = parent_guard.told_changes(body)
        self.assertEqual(lines, ["一覧の並び順を 新しい順 に変えた。a*b* は残す", "引用", "- (未) 画面の確認", parent_guard._OMITTED])
        self.assertIn("> 引用\n", parent_guard.block(lines, "x", ""))
        self.assertNotIn("一部だけ", parent_guard.block(lines, "x", "全文は別"))
        shown = parent_guard.block(["- 長い文" + "あ" * 90] * 20, "x", "全文は別")
        self.assertIn("(長いので一部だけです。全文は別)", shown)
        self.assertLess(len(shown), 600)

    def test_option_values_are_not_taken_for_the_target(self):
        """説明を出さずに、または別の PR の説明で、merge に進める書き方。"""
        self.github()
        for command in ("gh pr merge 5 --merge --body --disable-auto", "gh pr merge 5 --merge --disable-auto=false", "gh pr -b x merge 5 --merge",
                        "gh pr merge 5 --merge --body %s --subject '--match-head-commit %s'" % (URL, SHA), "gh pr merge 5 %s --match-head-commit %s --merge" % (URL, SHA),
                        "gh pr merge %s --merge -b --match-head-commit %s" % (URL, SHA), "gh pr merge %s --match-head-commit %s --body --merge" % (URL, SHA)):
            with self.subTest(command):
                self.assertEqual(self.reason(command)[0], "deny")
                self.assertEqual(self.reason(command, agent_id="helper")[0], "deny")
                self.assertTrue(self.codex(command))
        self.each("ask", [MERGE + " --body --disable-auto", "gh pr merge -sd -b'x y' --match-head-commit=%s %s/" % (SHA, URL)])
        self.each("allow", ["gh pr merge 5 --disable-auto"])

    def test_a_local_merge_shows_its_commits(self):
        self.branch("main")
        decision, text = self.reason("git merge --ff-only topic")
        self.assertEqual(decision, "ask")
        at = [text.index(part) for part in ("topic を、手元の main", "新しく入るコミット 1 個", "> - y", "許可すると", "拒否すると", "戻し方", "git merge --ff-only topic")]
        self.assertEqual(at, sorted(at))
        self.assertEqual(self.reason("git push origin main")[0], "deny")           # 送り先の今の位置が分からず、何が変わるかを示せない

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

    def test_codex_goes_into_main_only_after_the_explanation_was_said(self):
        self.github()
        self.branch("main")

        def told(text, role="assistant"):
            return dict(type="response_item", payload=dict(type="message", role=role, content=[dict(type="output_text", text=text)]))

        def meta(source):
            return dict(type="session_meta", payload=dict(source=source))

        def newer():
            for args in (["checkout", "-q", "topic"], ["commit", "-q", "--allow-empty", "-m", "z"], ["checkout", "-q", "main"]):
                subprocess.run(["git", "-C", str(self.root), *args], check=True, capture_output=True)
        for command, part, change in ((MERGE, "> - 保存すると一覧がすぐ更新される", lambda: self.github(headRefOid="b" * 40)), ("git merge --ff-only topic", "> - y", newer)):
            def refused(*rows):
                self.say(*rows)
                return self.codex(command, transcript_path=str(self.transcript))
            text = refused(meta("cli")).split("----------\n")[1].rstrip("-\n")
            self.assertIn(part, text)
            for name, rows, expected in (("全文を出した", [meta("cli"), told("動作確認が済みました。\n\n%s\n" % text)], False), ("Desktop", [meta("vscode"), told(text)], False),
                                         ("一部を省いた", [meta("cli"), told(text.replace(part, ""))], True), ("ユーザの文", [meta("cli"), told(text, "user")], True),
                                         ("担当", [meta("exec"), told(text)], True), ("サブエージェント", [meta({"subagent": {}}), told(text)], True)):
                with self.subTest(command + name):
                    self.assertEqual(bool(refused(*rows)), expected)
            self.assertTrue(self.codex("git status && " + command, transcript_path=str(self.transcript)))
            change()
            newest = command.replace(SHA, "b" * 40)
            self.say(meta("cli"), told(text))
            self.assertIn("----------", self.codex(newest, transcript_path=str(self.transcript)))       # 版が変わったら、出し直し

    def test_codex_merges_without_an_explanation_when_the_user_says_so(self):
        """ユーザが指示したら説明を求めない。親から求めるときは、必ず求める。"""
        def user(text):
            return dict(type="response_item", payload=dict(type="message", role="user", content=[dict(type="input_text", text=text)]))

        def ran(number):
            return dict(type="response_item", payload=dict(type="function_call", name="exec_command", arguments=json.dumps(
                {"cmd": MERGE.replace("/pull/1", "/pull/%d" % number)})))
        meta, agents = dict(type="session_meta", payload=dict(source="vscode")), user("# AGENTS.md instructions for /x\n\nマージして")

        def free(*rows, command=MERGE):
            self.say(meta, agents, *rows)
            return self.codex(command, transcript_path=str(self.transcript)) is None
        self.github(number=None)                # 指示があれば、GitHub に聞けなくても、本文が空でも進む
        self.branch("main")
        for text in ("マージして", "マージしろって言ってんだよ。\nもう出すな、その余計な情報。", "アージしろって言ってるその説明を出すなと、絶対に出すなと言っている。", "OK、マージで。よろしく\nマージお願いします",
                     "PR #1 をマージして", "#1 マージしといて", "さっさとマージ", "マージしてくれない？", "mergeして", "please merge it", "動いた。マージしていいよ", "Task #2322 をマージして"):
            with self.subTest(text):
                self.assertTrue(free(user(text)))
        self.assertTrue(free(user("マージして"), command="git fetch && " + MERGE))
        self.assertTrue(free(user("mainにpushして"), command="git push origin main"))
        self.assertTrue(free(user("マージしろ"), ran(1), user("説明を出すな"), ran(1)))              # 言い直しても、続きの発言でも効く
        self.assertTrue(free(user("全部マージして"), ran(2), ran(1)))
        self.assertIn("--match-head-commit", self.codex("gh pr merge 1"))
        self.github()
        for text in ("動いた", "直して PR を作って", "マージしていい?", "マージしていいか確認して", "マージするとどうなる？", "マージしないで", "まだマージするな", "マージは待って", "もうマージした？",
                     "マージしてない", "さっさとマージしてくれなくなっている", "PR #2 をマージして", "「マージして」と書いて", "マージしろって言ったときは説明するな", "<environment_context>マージして</environment_context>",
                     "トリアージして", "merge conflict を直して", "don't merge"):
            with self.subTest(text):
                self.assertFalse(free(user(text)))
        self.assertFalse(free())
        self.assertFalse(free(user("マージして"), user("やっぱりマージしないで")))
        self.assertFalse(free(user("マージして"), ran(2), user("次を直して"), ran(1)))              # 前の PR への指示を使い回さない
        self.assertFalse(free(user("マージして"), ran(2), ran(1)))
        self.say(dict(meta, payload=dict(source="exec")), user("マージして"))
        self.assertTrue(self.codex(MERGE, transcript_path=str(self.transcript)))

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
        """元に戻せない操作では、rules が承認を出す書き方には触れず、すり抜ける書き方だけを断る。main に入る操作は、指示も説明も会話に無いので断る。"""
        approved = ["git push --force origin x", "git push origin --delete x", "git reset --hard", "git stash drop",
                    "git checkout -- x", "git restore -- x", "git clean -fd", "git merge --ff-only x"]
        forms = [form for _, forms in parent_guard._FORMS for form in forms]            # 断るときに案内する形
        main = [form for form in forms if form.startswith("gh pr merge") or form.endswith("main")]
        approved += [form for form in forms if form not in main]
        rules = parent_guard.rules_of(RULES)
        for command in approved + main + ["git reset --hard 'HEAD~1'", "git stash drop 'stash@{0}'"]:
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
        # コンパイル済みのものが無くても、壊れていても、ソースから同じ答えを出す。ソースも無ければ異常終了する
        def run():
            return subprocess.run([hook["command"], *hook["args"]], input=text, capture_output=True, text=True)
        source, first = Path(hook["args"][-1]), run()
        self.assertEqual((first.returncode, first.stdout), (0, out.getvalue()))
        find = "import importlib.util, sys; print(importlib.util.cache_from_source(sys.argv[1]))"      # macOS 付属の Python は、HOME の下に置く
        compiled = Path(subprocess.run([hook["command"], *hook["args"][:2], "-c", find, str(source)], capture_output=True, text=True).stdout.strip())
        self.addCleanup(compiled.unlink, missing_ok=True)
        good = compiled.read_bytes()
        for broken in (good, b"", b"x" * 40, good[:16], good[:16] + b"x" * 40, good[:len(good) // 2]):
            compiled.write_bytes(broken)
            self.assertEqual((run().returncode, run().stdout), (0, out.getvalue()))
        source.unlink()
        self.assertNotEqual(run().returncode, 0)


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
