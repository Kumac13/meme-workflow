"""Original text CLI contracts and Project editing, without touching any real server."""
import guard
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from meme_workflow import cli, data
from test_orchestration import run


class Compatibility(unittest.TestCase):
    sid = "11111111-2222-3333-4444-555555555555"

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name).resolve()
        env = patch.dict(os.environ, {
            "HOME": str(self.home), "PATH": str(self.home),
            "MEME_WORKFLOW_CLAUDE_HOME": str(self.home),
        }, clear=True)
        env.start()
        self.addCleanup(env.stop)
        data.normalize_dir.cache_clear()  # ~ is relative to a different HOME in each test.
        self.addCleanup(data.normalize_dir.cache_clear)
        self.root = self.home / "work"
        self.external = self.home / "extra tools"
        for path in (self.root / "src", self.external, self.home / "other"):
            path.mkdir(parents=True)
        self.config = self.home / "projects.json"
        self.original = dict(name="main", root="~/work", subdirs=["src", "~/extra tools"],
                             default_model="demo", custom={"preserve": True},
                             worker={"model": "another"}, orchestrator={"provider": "claude"})
        self.config.write_text(json.dumps({"version": 1, "projects": [self.original], "extension": 42}))
        self.note = self.home / "session-notes" / (self.sid + ".md")
        self.note.parent.mkdir()
        self.body = (f"---\ncwd: {self.root}/src\ntask: #42\nstatus: open\ncustom: keep\n"
                     "---\n# 目的\nCLI の確認\n\nproject: keep this line\n")
        self.note.write_text(self.body, encoding="utf-8")
        # Only this executable is visible to the CLI. Record mutations separately.
        stub = self.home / "tmux"
        stub.write_text("""#!/bin/sh
case "$1" in
  list-panes) printf '%s' "$PANES" ;;
  show-options) exit 0 ;;
  *) printf '%s\\n' "$*" >> "$HOME/mutations" ;;
esac
""")
        stub.chmod(0o700)
        os.environ["PANES"] = "".join(
            f"{name}\t0\t0\t%{i}\tsh\t{self.root}\t0\t80\t24\ttitle\n"
            for i, name in enumerate(("10", "2", "work", "meme-workflow")))

    def check_cli(self, *args, out="", err="", status=0):
        with patch.object(os, "getcwd", return_value=str(self.home)):
            self.assertEqual(run(cli.main, list(args)), (status, out, err))

    def add_other(self):
        self.check_cli("project", "add", "--name=second", str(self.home / "other"),
                       out=f'Added project "second" (~/other) to {self.config}\n')

    def test_text_list_path_and_project_assignment(self):
        self.check_cli("path", self.sid, out=f"{self.note}\n")
        self.add_other()
        original = f" main\n   [src] CLI の確認  #42 open  ended  [{self.sid}]\n second\n"
        self.check_cli("list", out=original)
        for clear in (("clear", self.sid), ("assign", self.sid, "--clear")):
            self.check_cli("project", "assign", self.sid, "second",
                           out=f'Session {self.sid} is now shown under "second"\n')
            self.check_cli("list", out=f" main\n second\n   CLI の確認  #42 open  ended  [{self.sid}]\n")
            self.check_cli("project", *clear, out=f"Removed the project override of session {self.sid}\n")
            self.assertEqual(self.note.read_text(), self.body)
            self.check_cli("list", out=original)
        self.check_cli("project", "assign", self.sid, "main",
                       out=f'Session {self.sid} is already under "main" by its directory; no override is needed\n')
        self.assertEqual(self.note.read_text(), self.body)

    def test_edit_preserves_extensions_and_note(self):
        self.add_other()
        self.check_cli("project", "assign", self.sid, "second",
                       out=f'Session {self.sid} is now shown under "second"\n')
        data.update_project("second", str(self.home / "other"), "renamed")
        self.assertEqual(self.note.read_text(), self.body.replace("custom: keep\n", "custom: keep\nproject: renamed\n"))
        data.update_project("main", str(self.root), "first", ["src"], "demo", description="updated")
        config = json.loads(self.config.read_text())
        self.assertEqual(config["extension"], 42)
        first, second = config["projects"]
        self.assertEqual(second["name"], "renamed")
        self.assertEqual(first["description"], "updated")
        for key in ("worker", "orchestrator", "custom", "default_model"):
            self.assertEqual(first[key], self.original[key])

    def test_rejected_changes_leave_files_untouched(self):
        before = self.config.read_bytes()
        self.check_cli("project", "add", str(self.home / "other"), "--name", "main",
                       status=1, err='meme-workflow: a project named "main" already exists\n')
        self.check_cli("project", "assign", self.sid, "missing", status=1,
                       err=f'meme-workflow: unknown project "missing" (not in {self.config})\n')
        self.assertEqual(self.config.read_bytes(), before)
        self.assertEqual(self.note.read_text(), self.body)
        self.config.write_text("{")
        self.check_cli("project", "add", str(self.home / "other"), status=1,
                       err=f"meme-workflow: {self.config} cannot be read as JSON; fix it first\n")
        self.assertEqual(self.config.read_text(), "{")

    def test_adopt_dry_run_and_rename(self):
        plan = "2 -> work-2\n10 -> work-3\n"
        self.check_cli("adopt", "--dry", out=plan)
        mutations = self.home / "mutations"
        self.assertFalse(mutations.exists())
        self.check_cli("adopt", out=plan)
        self.assertEqual(mutations.read_text(), "rename-session -t =2 work-2\nrename-session -t =10 work-3\n")
