"""Original text CLI contracts and Project editing, without touching any real server."""
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

from meme_workflow import data


class Compatibility(unittest.TestCase):
    sid = "11111111-2222-3333-4444-555555555555"

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name).resolve()
        env = patch.dict(os.environ, {
            "HOME": str(self.home), "PATH": str(self.home),
            "PYTHONPATH": str(Path(data.__file__).resolve().parents[1]),
            "MEME_WORKFLOW_CLAUDE_HOME": str(self.home), "PYTHONUTF8": "1",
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
        result = subprocess.run([sys.executable, "-m", "meme_workflow", *args],
                                cwd=self.home, capture_output=True, encoding="utf-8", timeout=10)
        self.assertEqual((result.returncode, result.stdout, result.stderr), (status, out, err))

    def add_other(self):
        self.check_cli("project", "add", "--name=second", str(self.home / "other"),
                       out=f'Added project "second" (~/other) to {self.config}\n')

    def test_text_list_path_and_project_assignment(self):
        self.check_cli("path", self.sid, out=f"{self.note}\n")
        self.add_other()
        original = f" main\n   [src] CLI の確認  #42 open  ended  [{self.sid}]\n second\n (servers)\n"
        self.check_cli("list", out=original)
        for clear in (("clear", self.sid), ("assign", self.sid, "--clear")):
            self.check_cli("project", "assign", self.sid, "second",
                           out=f'Session {self.sid} is now shown under "second"\n')
            self.check_cli("list", out=f" main\n second\n   CLI の確認  #42 open  ended  [{self.sid}]\n (servers)\n")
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

    def test_completions(self):
        (self.root / "stage").mkdir()
        (self.root / "state").mkdir()
        (self.root / ".hidden").mkdir()
        (self.root / "start.txt").touch()
        self.assertEqual(data.complete_dir("~"), ("~/", []))
        self.assertEqual(data.complete_dir("wor"), ("~/work/", ["work"]))
        self.assertEqual(data.complete_dir("~/work/st"), ("~/work/sta", ["stage", "state"]))
        self.assertEqual(data.complete_dir("~/work/."), ("~/work/.hidden/", [".hidden"]))
        self.assertEqual(data.complete_dir("~/work/")[1], ["src", "stage", "state"])
        for text, expected in [("src,  stag", ("src,  stage/", ["stage"])),
                               ("src, ~/ex", ("src, ~/extra tools/", ["extra tools"])),
                               ("src, missing", ("src, missing", []))]:
            self.assertEqual(data.complete_subdir(text, str(self.root)), expected)
        self.assertEqual(data.parse_subdirs("src/, ,src, ~/extra tools/"), ["src", "~/extra tools"])

    def test_project_resolution_and_launch(self):
        projects, warnings = data.load_projects()
        self.assertEqual(warnings, [])
        main, = projects
        child = data.Project("child", str(self.root / "src"))
        projects.append(child)
        self.assertEqual(data.match_project(str(self.root / "src" / "nested"), projects), child)
        self.assertEqual(data.match_project(str(self.external / "bin"), projects), main)
        self.assertIsNone(data.match_project(str(self.home / "work-copy"), projects))
        dirs = data.project_dirs(main)
        self.assertEqual(dirs, [(". (root)", str(self.root)), ("src", str(self.root / "src"))])
        self.assertEqual(data.pick_dir(dirs, "2"), str(self.root / "src"))
        self.assertEqual(data.pick_dir(dirs, "3"), "")
        self.assertEqual(shlex.split(data.claude_command(main, str(self.root / "src"))),
                         ["MEME_WORKFLOW_GUIDE=" + data.guide_env()["MEME_WORKFLOW_GUIDE"], "claude", *data.guide_args(),
                          "--model", "demo", "--add-dir", str(self.external)])
        self.assertEqual(shlex.split(data.add_dir_args(main, str(self.external))), ["--add-dir", str(self.root)])
