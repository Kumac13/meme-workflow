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
from unittest.mock import patch

from meme_workflow import cli, data, skills_cli
from test_orchestration import run

NODE = shutil.which("node")


class SkillsTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.home = Path(folder.name).resolve()
        self.skills = self.home / ".agents/skills"
        self.target = self.skills / "meme-workflow/SKILL.md"

    def cli(self, *args, code=0, spawn=False, **env_vars):
        """spawn が真のときと、導入済みの CLI を試すときだけ、本物の入口から起動する。"""
        env = dict(os.environ, HOME=str(self.home), PATH="/usr/bin:/bin")
        for key in ("MEME_WORKFLOW_CLAUDE_HOME", "MEME_WORKFLOW_STATE_DIR", "PYTHONPATH",
                    "CODEX_HOME", "CODEX_SESSION_ID", "CODEX_THREAD_ID", "MEME_WORKFLOW_DISPATCH"):
            env.pop(key, None)
        env.update(env_vars)
        installed = env.get("MEME_WORKFLOW_TEST_CLI")
        if not (installed or spawn):
            with patch.dict(os.environ, env, clear=True), patch.object(os, "getcwd", return_value=str(self.home)):
                status, out, err = run(cli.main, ["skills", *args])
            self.assertEqual(status, code, err + out)
            return out
        if installed:
            cmd = [installed]
        else:
            cmd = [sys.executable, "-m", "meme_workflow"]
            env["PYTHONPATH"] = str(Path(__file__).resolve().parents[1])
        res = subprocess.run([*cmd, "skills", *args], cwd=self.home, env=env,
                             capture_output=True, text=True, timeout=10)
        self.assertEqual(res.returncode, code, res.stderr + res.stdout)
        return res.stdout

    def test_parent_response_conditions(self):
        for guide in (data.PARENT_GUIDE.read_text(), self.cli("get", "orchestration")):
            for phrase in ("黙れ", "受諾の返事もせず", "前提と証拠", "期限で範囲を削らない", "並行化",
                           "報告条件", "実環境", "報告到着、検証合格、依頼達成", "worker update"):
                self.assertIn(phrase, guide)
            for phrase in ("何を任せたかを", "途中経過としてすぐ", "済んだらユーザに報告"):
                self.assertNotIn(phrase, guide)

    def test_apology_and_silence_in_parent_instructions(self):
        with patch.dict(os.environ, MEME_WORKFLOW_STATE_DIR=str(self.home / "state")):
            args = data.guide_args()
        prompt = Path(args[args.index("--append-system-prompt-file") + 1]).read_text()
        for name, guide in (("Claude", prompt), ("orchestration", self.cli("get", "orchestration")),
                            ("feedback", self.cli("get", "orchestration", "--reference", "feedback"))):
            with self.subTest(guide=name):
                for phrase in ("誤った断定、指示違反、不要な手間", "指摘や要求を待たず", "次に発言できるときの冒頭",
                               "自分の誤りとその影響", "一度だけ短く謝る", "原因が不明でも推測せず",
                               "判明した自分の過失", "事実説明だけで済ませず", "受け身、条件付きの謝罪、自己弁護",
                               "沈黙の指定中は謝罪のためにも発言しない", "「謝罪不要」と言われたら謝罪は省く",
                               "その問いには直接答え、実況は再開しない", "誤りを訂正して作業を続ける"):
                    self.assertIn(phrase, guide)
                self.assertNotIn("謝罪は一切しない", guide)

    def test_feedback_corrects_unverified_success_and_dropped_tests(self):
        feedback = self.cli("get", "orchestration", "--reference", "feedback")
        for cue, mistake, correction in (
                ("実機で確認したのか", "私が実機で確かめずに成功と断定", "実機では未確認です"),
                ("5分で", "私が期限を範囲縮小の許可と取り違え", "必要な通し試験を外しました")):
            with self.subTest(cue=cue):
                example = next(line for line in feedback.splitlines() if cue in line)
                self.assertEqual(example.count("申し訳ありません"), 1)
                self.assertLess(example.index(mistake), example.index("申し訳ありません"))
                self.assertIn(correction, example)
        self.assertIn("通し試験を戻し、単体試験と並行", feedback)
        quiet = next(line for line in feedback.splitlines() if "謝罪はいらない" in line)
        self.assertIn("実機では未確認です", quiet)
        self.assertNotIn("申し訳ありません", quiet)

    def test_guides(self):
        references = json.loads(self.cli("list", "--json", spawn=True))["data"]["references"]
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
        rules = home / "rules/meme-workflow.rules"
        other = home / "rules/default.rules"
        other.parent.mkdir()
        other.write_text("personal")
        args = ("install", "--agent", "codex", "--json")
        env = dict(CODEX_HOME=str(home))
        self.cli(*args, **env)
        self.cli(*args, "--codex-parent", "--dry-run", **env)
        self.assertEqual(target.read_bytes(), b"personal\r\nno newline")
        first = self.cli(*args, "--codex-parent", **env)
        self.assertIn("after-hook", first)
        self.assertFalse(rules.exists())            # hook が働く前に入れると、確認が抜ける
        self.assertTrue((home / "hooks/meme-workflow-guard.py").exists())       # 登録より先に置く
        hook = dict(type="command", command="python3 -I ~/.codex/hooks/meme-workflow-guard.py --codex")
        (home / "hooks.json").write_text(json.dumps(dict(hooks=dict(PreToolUse=[dict(matcher="Bash", hooks=[hook])]))))
        self.cli(*args, "--codex-parent", **env)
        self.assertFalse(rules.exists())            # 登録しただけで、信頼していない
        config.write_text('developer_instructions="personal"\n[hooks.state."%s/hooks.json:pre_tool_use:0:0"]\ntrusted_hash = "x"\n' % home)
        trusted = config.read_text()
        self.assertTrue(target.read_bytes().startswith(b"personal\r\nno newline\n"))
        self.assertEqual(target.stat().st_mode & 0o777, 0o640)
        self.assertFalse((self.home / ".codex").exists())
        original = target.read_bytes() + b"\nafter"
        target.write_bytes(original)
        ino = target.stat().st_ino
        self.cli(*args, "--codex-parent", **env)
        self.assertEqual(target.stat().st_ino, ino)
        self.assertEqual(sorted(p.name for p in rules.parent.iterdir()), ["default.rules", "meme-workflow.rules"])
        self.assertEqual([p.name for p in (home / "hooks").iterdir()], ["meme-workflow-guard.py"])      # 規則の抜けを塞ぐ
        self.assertEqual(other.read_text(), "personal")         # ほかの rules には触れない
        self.assertEqual(config.read_text(), trusted)
        with patch.dict(os.environ, env):
            self.assertEqual(skills_cli.status()[-1]["action"], "installed")
            config.write_text(trusted + "enabled = false\n")
            self.assertEqual(skills_cli.status()[-1]["action"], "unguarded")     # 規則だけが残ったことを doctor が知らせる
            config.write_text(trusted)
        written = rules.read_bytes()
        rules.write_bytes(written + b"edited")
        self.assertEqual(json.loads(self.cli(*args, "--codex-parent", code=1, **env))["error"]["code"], "conflict")
        self.assertEqual(rules.read_bytes(), written + b"edited")
        rules.write_bytes(written)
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
            self.assertIn("--speaker parent", guide)
        self.assertEqual(self.cli(*args, MEME_WORKFLOW_DISPATCH="worker"), "")
        self.assertEqual(self.cli(*args, CODEX_SESSION_ID="root", CODEX_THREAD_ID="child"), "")
        self.assertFalse((self.home / ".local/state").exists())

    @unittest.skipUnless(NODE, "requires node to exercise Codex functions.exec example")
    def test_task_worker_operations(self):
        guide = self.cli("get", "orchestration", "--reference", "task")
        logic = guide.split("```js\n")[1].split("```")[0]
        checks = Path(__file__).with_name("task_steps.js").read_text()
        # PATH を渡さなくても動くよう、node 自身に実体の場所を聞く
        node = subprocess.run([NODE, "-p", "process.execPath"], capture_output=True, text=True, check=True, timeout=10).stdout.strip()
        subprocess.run([node, "-"], input=logic + checks, text=True, check=True, cwd=self.home, timeout=10,
                       env=dict(HOME=str(self.home), PATH="/usr/bin:/bin"))
