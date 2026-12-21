"""Exercise both the checkout and installed CLI from an unrelated directory.

Set MEME_WORKFLOW_TEST_CLI to the absolute path in a test venv to test a wheel.
"""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest


class SkillsTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.home = Path(folder.name)
        self.skills = self.home / ".agents/skills"
        self.target = self.skills / "meme-workflow/SKILL.md"

    def cli(self, *args, code=0):
        env = dict(os.environ, HOME=str(self.home))
        for key in ("MEME_WORKFLOW_CLAUDE_HOME", "MEME_WORKFLOW_STATE_DIR", "PYTHONPATH"):
            env.pop(key, None)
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
                                           "verification", "feedback", "context"})
        self.assertIn("name: meme-workflow\n", self.cli("get", "operations"))
        full = self.cli("get", "orchestration", "--full")
        self.assertIn("name: meme-workflow-orchestration", full)
        for name in references:
            text = self.cli("get", "orchestration", "--reference", name)
            self.assertTrue(text.startswith("# "))
            self.assertIn(text, full)
        result = self.cli("get", "operations", "--reference", "../README", "--json", code=2)
        self.assertFalse(json.loads(result)["ok"])

    def install(self, *args, code=0):
        return json.loads(self.cli("install", "--agent", "both", "--json", *args, code=code))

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
