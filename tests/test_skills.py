"""Exercise both the checkout and installed CLI from an unrelated directory.

Set MEME_WORKFLOW_TEST_CLI to the absolute path in a test venv to test a wheel.
"""
import hashlib
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
import tempfile
import unittest


class SkillsTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.home = Path(folder.name).resolve()
        self.skills = self.home / ".agents/skills"
        self.target = self.skills / "meme-workflow/SKILL.md"

    def cli(self, *args, code=0, **env_vars):
        env = dict(os.environ, HOME=str(self.home))
        for key in ("MEME_WORKFLOW_CLAUDE_HOME", "MEME_WORKFLOW_STATE_DIR", "PYTHONPATH",
                    "CODEX_HOME", "CODEX_SESSION_ID", "CODEX_THREAD_ID", "MEME_WORKFLOW_DISPATCH"):
            env.pop(key, None)
        env.update(env_vars)
        installed = env.get("MEME_WORKFLOW_TEST_CLI")
        if installed:
            cmd = [installed]
        else:
            cmd = [sys.executable, "-m", "meme_workflow"]
            env["PYTHONPATH"] = str(Path(__file__).resolve().parents[1])
        res = subprocess.run([*cmd, "skills", *args], cwd=self.home, env=env,
                             capture_output=True, text=True, timeout=10)
        self.assertEqual(res.returncode, code, res.stderr + res.stdout)
        return res.stdout

    def test_guides(self):
        references = json.loads(self.cli("list", "--json"))["data"]["references"]
        self.assertEqual(set(references), {"operations", "delegation", "exploration",
                                           "verification", "feedback", "context", "task"})
        self.assertIn("name: meme-workflow\n", self.cli("get", "operations"))
        full = self.cli("get", "orchestration", "--full")
        self.assertIn("name: meme-workflow-orchestration", full)
        for name in references:
            text = self.cli("get", "orchestration", "--reference", name)
            self.assertTrue(text.startswith("# "))
            self.assertIn(text, full)
        result = self.cli("get", "operations", "--reference", "../README", "--json", code=2)
        self.assertFalse(json.loads(result)["ok"])

    def install(self, *args, code=0, **env):
        return json.loads(self.cli("install", "--agent", "both", "--json", *args, code=code, **env))

    def test_managed_upgrade_and_user_edit(self):
        self.install("--dry-run")
        self.assertFalse(self.skills.exists())
        self.install()
        self.assertTrue((self.home / ".claude/skills/meme-workflow-orchestration/SKILL.md").is_file())
        original = self.target.read_bytes()
        before = self.target.stat().st_ino
        self.install()
        self.assertEqual(self.target.stat().st_ino, before)
        self.target.write_bytes(b"previous")
        stamp = self.target.with_name(".meme-workflow.sha256")
        stamp.write_text(hashlib.sha256(b"previous").hexdigest())
        self.install()
        self.assertEqual(self.target.read_bytes(), original)
        self.target.write_text("personal")
        self.assertEqual(self.install(code=1)["error"]["code"], "conflict")
        self.assertEqual(self.target.read_text(), "personal")

    def test_unmanaged_and_symlinks(self):
        self.target.parent.mkdir(parents=True)
        self.target.write_text("unmanaged")
        self.install(code=1)
        self.assertEqual(self.target.read_text(), "unmanaged")
        self.target.unlink()
        self.target.symlink_to(self.home / "missing")
        self.install(code=1)
        self.assertTrue(self.target.is_symlink())
        self.skills.rename(self.home / "outside")
        self.skills.symlink_to(self.home / "outside", target_is_directory=True)
        self.install(code=1)
        self.assertFalse((self.home / "outside/meme-workflow-orchestration").exists())

    def test_codex_parent_opt_in_and_reinstall(self):
        home = self.home / "my codex"
        home.mkdir()
        target = home / "AGENTS.md"
        target.write_bytes(b"personal\r\nno newline")
        target.chmod(0o640)
        config = home / "config.toml"
        config.write_text('developer_instructions="personal"')
        args = ("install", "--agent", "codex", "--json")
        env = dict(CODEX_HOME=str(home))
        self.cli(*args, **env)
        self.cli(*args, "--codex-parent", "--dry-run", **env)
        self.assertEqual(target.read_bytes(), b"personal\r\nno newline")
        self.cli(*args, "--codex-parent", **env)
        self.assertTrue(target.read_bytes().startswith(b"personal\r\nno newline\n"))
        self.assertEqual(target.stat().st_mode & 0o777, 0o640)
        self.assertEqual(config.read_text(), 'developer_instructions="personal"')
        self.assertFalse((self.home / ".codex").exists())
        original = target.read_bytes() + b"\nafter"
        target.write_bytes(original)
        ino = target.stat().st_ino
        self.cli(*args, "--codex-parent", **env)
        self.assertEqual(target.stat().st_ino, ino)
        marker = b"<!-- meme-workflow:codex-parent"
        previous = marker + b" sha256=" + hashlib.sha256(b"old\n").hexdigest().encode()
        target.write_bytes(original.split(marker)[0] + previous + b" -->\nold\n" + marker + b":end -->\n\nafter")
        self.cli(*args, "--codex-parent", **env)
        self.assertEqual(target.read_bytes(), original)

    def test_codex_parent_conflicts_stop_before_skill_writes(self):
        home = self.home / ".codex"
        home.mkdir()
        target = home / "AGENTS.md"
        override = home / "AGENTS.override.md"
        for file in (target, override):
            file.symlink_to(self.home / "missing")
            self.install("--codex-parent", code=1)
            self.assertTrue(file.is_symlink())
            file.unlink()
        override.write_text("alternate")
        self.install("--codex-parent", "--dry-run", code=1)
        override.unlink()
        self.assertFalse(self.skills.exists())
        self.install("--codex-parent")
        raw = target.read_bytes()
        for changed in (raw + raw, raw.replace(b"--current-project", b"edited"), raw[:-12]):
            target.write_bytes(changed)
            self.assertEqual(self.install("--codex-parent", code=1)["error"]["code"], "conflict")
            self.assertEqual(target.read_bytes(), changed)

    def test_codex_parent_below_a_symlink(self):
        (self.home / "var").mkdir()
        link = self.home / "link"
        link.symlink_to(self.home / "var", target_is_directory=True)
        home = link / "deep/codex"
        self.install("--codex-parent", "--dry-run", CODEX_HOME=str(home))
        self.install("--codex-parent", CODEX_HOME=str(home))
        self.assertIn("meme-workflow:codex-parent", (self.home / "var/deep/codex/AGENTS.md").read_text())
        self.assertTrue(link.is_symlink())
        self.assertTrue(self.target.is_file())
        self.install("--codex-parent", CODEX_HOME=str(home))

    def test_codex_parent_rejects_linked_folder_and_broken_parent(self):
        (self.home / "real").mkdir()
        folder = self.home / "codex"
        folder.symlink_to(self.home / "real", target_is_directory=True)
        broken = self.home / "broken"
        broken.symlink_to(self.home / "missing")
        for home in (folder, broken / "codex"):
            error = self.install("--codex-parent", code=1, CODEX_HOME=str(home))["error"]
            self.assertEqual(error["code"], "conflict")
        self.assertEqual(list((self.home / "real").iterdir()), [])
        self.assertFalse(self.skills.exists())

    def test_installed_parent_entry_is_scoped(self):
        target = self.home / ".codex/AGENTS.md"
        self.install()
        self.assertFalse(target.exists())
        self.install("--codex-parent")
        entry = target.read_text()
        self.assertIn("雑談", entry)
        self.assertIn("再委任しない", entry)
        command = shlex.split(entry.split("`")[1])
        self.assertEqual(command[:2], ["meme-workflow", "skills"])
        args = command[2:]
        self.assertEqual(self.cli(*args), "")
        config = self.home / ".config/meme-workflow/projects.json"
        config.parent.mkdir(parents=True)
        config.write_text(json.dumps({"projects": [{"root": str(self.home)}]}))
        for env in ({}, dict(CODEX_SESSION_ID="same", CODEX_THREAD_ID="same")):
            guide = self.cli(*args, **env)
            self.assertEqual(guide, self.cli("get", "orchestration"))
            self.assertLess(guide.index("update_task"), guide.index("## 担当に渡す"))
            self.assertIn("--reference task", guide)
            self.assertIn("--task-next N", guide)
            self.assertIn("--mode task", guide)
        self.assertEqual(self.cli(*args, MEME_WORKFLOW_DISPATCH="worker"), "")
        self.assertEqual(self.cli(*args, CODEX_SESSION_ID="root", CODEX_THREAD_ID="child"), "")
        self.assertFalse((self.home / ".local/state").exists())

    def test_merge_approval_in_parent_guides(self):
        package = Path(__file__).resolve().parents[1] / "meme_workflow"
        for name in ("parent_guide.md", "codex_parent.md"):
            entry = (package / name).read_text()
            self.assertIn("PR マージ前の確認", entry)
            self.assertLess(entry.index("作業版"), entry.index("本人の動作確認を待つ"))
            self.assertLess(entry.index("本人の動作確認を待つ"), entry.index("マージ可否"))
            self.assertIn("承認前にマージを委任しない", entry)
        for options in ((), ("--reference", "delegation")):
            guide = self.cli("get", "orchestration", *options)
            section = guide.split("## PR マージ前の確認")[1].split("\n## ")[0]
            for phrase in ("Task の有無", "URL", "SHA", "取り込み先", "変更点", "検証結果", "未確認・残件",
                           "本人が使う入口", "無関係な設定や並行中の環境を変更しない", "準備できない",
                           "試せる場所", "開き方", "確認箇所と操作", "期待動作", "実測結果", "未確認点",
                           "差し戻し", "更新版", "再提示", "動作確認だけ",
                           "質問ツール", "なければ会話", "一問ずつ", "返答なし", "曖昧", "レビュー", "テスト成功",
                           "`gh pr merge URL --match-head-commit 承認済みSHA`", "`--auto`", "固定を外して再試行せず"):
                self.assertIn(phrase, section)
            steps = ("外部リンク", "作業版", "試せる場所", "質問ツール", "本人の動作確認の結果を待つ",
                     "マージしてよいですか", "明示承認後", "直前")
            for first, second in zip(steps, steps[1:]):
                self.assertLess(section.index(first), section.index(second))

    def test_one_kind_of_worker(self):
        root = Path(__file__).resolve().parents[1]
        texts = [self.cli("get", name, "--full") for name in ("orchestration", "operations")]
        texts += [(root / name).read_text() for name in ("README.md", "meme_workflow/parent_guide.md", "meme_workflow/codex_parent.md",
                                                         "meme_workflow/runner.py", "meme_workflow/workers.py")]
        for text in texts:
            for word in ("標準の子", "標準サブエージェント", "Worker の権限"):
                self.assertNotIn(word, text)

    def test_merge_target_example(self):
        guide = self.cli("get", "orchestration", "--reference", "delegation")
        example = guide.split("```python\n")[1].split("```")[0]
        namespace = {"__builtins__": {}}
        exec(example, namespace)
        matches = namespace["matches_approval"]
        target = dict(url="https://github.com/a/b/pull/2", headRefOid="a" * 40,
                      headRefName="fix", baseRefName="main")
        current = dict(target, state="OPEN")
        self.assertFalse(matches(None, target, target, current))  # 本人が試せていない、または指摘が残る
        self.assertFalse(matches(target, None, target, current))  # 動作確認だけ
        self.assertFalse(matches(target, target, target, None))
        self.assertFalse(matches(target, target, target, dict(current, state="CLOSED")))
        for key, value in (("url", "https://github.com/a/c/pull/2"), ("headRefOid", "b" * 40),
                           ("headRefName", "other"), ("baseRefName", "release")):
            changed = dict(target, **{key: value})
            updated = dict(changed, state="OPEN")
            self.assertFalse(matches(target, target, changed, current))
            self.assertFalse(matches(target, target, target, updated))
            self.assertFalse(matches(target, target, changed, updated))
            self.assertFalse(matches(target, changed, changed, updated))  # 動作確認が旧版
            self.assertFalse(matches(changed, target, changed, updated))  # 承認が旧版
            self.assertTrue(matches(changed, changed, changed, updated))
        self.assertTrue(matches(target, target, target, current))

    def test_current_project_warnings(self):
        config = self.home / ".config/meme-workflow/projects.json"
        config.parent.mkdir(parents=True)
        args = ("get", "orchestration", "--current-project", "--json")
        for broken in ("{broken", "{}", '{"projects":[{}]}'):
            config.write_text(broken)
            error = json.loads(self.cli(*args, code=1))["error"]
            self.assertEqual(error["code"], "invalid_config")
            self.assertIn("projects.json", error["message"])
        self.assertEqual(json.loads(self.cli(*args, MEME_WORKFLOW_DISPATCH="worker"))["data"], "")
        config.write_text('{"projects":[]}')
        self.assertEqual(json.loads(self.cli(*args))["data"], "")
        config.write_text(json.dumps({"projects": [{}, {"root": str(self.home)}]}))
        self.assertIn("--task-report", json.loads(self.cli(*args))["data"])

    @unittest.skipUnless(shutil.which("node"), "requires node to exercise Codex functions.exec example")
    def test_task_worker_operations(self):
        guide = self.cli("get", "orchestration", "--reference", "task")
        self.assertIn("`update_task` で status を変えるのは next にするときだけ", guide)
        logic = guide.split("```js\n")[1].split("```")[0]
        checks = Path(__file__).with_name("task_steps.js").read_text()
        subprocess.run(["node", "-"], input=logic + checks, text=True, check=True, cwd=self.home, timeout=10)
