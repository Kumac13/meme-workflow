"""Snapshot contracts for original CLI errors, Note hook and unreadable data.

Run with either source tree on the import path. All records and session IDs
are synthetic and each test has a separate HOME without any CLI on PATH.
"""
import guard
import contextlib
import importlib.util
import io
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

from meme_workflow import cli, data


def load_hook():
    """hook を、main を呼ばずに読み込む。"""
    script = Path(data.__file__).resolve().parents[1] / "hooks/note-sync.py"
    spec = importlib.util.spec_from_file_location("test_hook", script)
    hook = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(hook)
    return hook


class Original(unittest.TestCase):
    sid = "abcde123"
    other = "abcde124"

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.home = Path(folder.name).resolve()
        self.root = self.home / "work"
        self.root.mkdir()
        env = patch.dict(os.environ, {
            "HOME": str(self.home), "PATH": str(self.home),
            "MEME_WORKFLOW_CLAUDE_HOME": str(self.home), "PYTHONUTF8": "1",
        }, clear=True)
        env.start()
        self.addCleanup(env.stop)
        data.normalize_dir.cache_clear()
        self.addCleanup(data.normalize_dir.cache_clear)

    def write(self, relative, contents):
        path = self.home / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        text = contents if isinstance(contents, str) else json.dumps(contents)
        path.write_text(text, encoding="utf-8")
        return path


class Notes(Original):
    def hook(self, payload):
        with patch.object(sys, "stdin", io.StringIO(payload)), \
                contextlib.redirect_stdout(io.StringIO()) as out, contextlib.redirect_stderr(io.StringIO()) as err:
            self.assertEqual(load_hook().main(), 0)
        self.assertEqual(err.getvalue(), "")
        return out.getvalue()

    def test_hook_treats_codex_like_claude(self):
        """雛形・記入の指示・渡し済みの印は、Claude Code と Codex で同じ。違うのは、ファイルを書く道具の名前だけ。"""
        work = self.home / "work"
        config = self.home / "projects.json"
        config.write_text(json.dumps({"projects": [dict(name="demo", root=str(work))]}))
        seen = {}
        for provider, sid in (("claude", self.sid), ("codex", self.sid[:14] + "7" + self.sid[15:])):
            with self.subTest(provider):
                note = data.note_path(sid)
                turn = dict(turn_id="t") if provider == "codex" else {}

                def prompt():
                    return self.hook(json.dumps(dict(turn, session_id=sid, cwd=str(work), hook_event_name="UserPromptSubmit",
                                                     prompt="hi")))

                def wrote(name=str(note)):
                    tool = dict(tool_name="apply_patch", tool_input=dict(command="*** Begin Patch\n*** Update File: %s\n" % name)) \
                        if provider == "codex" else dict(tool_name="Edit", tool_input=dict(file_path=name))
                    self.assertEqual(self.hook(json.dumps(dict(turn, session_id=sid, cwd=str(work), hook_event_name="PostToolUse",
                                                               **tool))), "")

                asked = []
                with patch.dict(os.environ, MEME_WORKFLOW_DISPATCH="d"):
                    self.assertEqual(prompt(), "")                  # 担当の中では何もしない
                self.assertFalse(note.exists())
                asked.append(prompt())
                self.assertIn("cwd: %s\n" % work, note.read_text())
                self.assertIn(str(note), asked[0])
                asked.append(prompt())                              # 記入されるまで毎回
                self.assertTrue(asked[1])
                body = note.read_text().replace("# 目的\n", "# 目的\n確認\n")
                note.write_text(body)
                wrote()
                self.assertEqual(prompt(), "")                      # 自分で書いた分は送り返さない
                note.write_text(body + "外から\n")
                wrote(str(self.home / "other.md"))
                asked.append(prompt())
                self.assertIn("外から", asked[2])
                self.assertEqual(prompt(), "")
                seen[provider] = [t.replace(sid, "ID") for t in asked]
        guide = (Path(data.__file__).parent / "parent_guide.md").read_text().strip()
        self.assertIn(guide, seen["claude"][0])                     # 親の指示は Claude Code のもの
        self.assertNotIn(guide, seen["codex"][0])
        self.assertIn("apply_patch で記入", seen["codex"][1])
        self.assertEqual([t.replace("apply_patch", "Edit") for t in seen["codex"][1:]], seen["claude"][1:])


class Discovery(Original):
    def test_pid_conditions(self):
        self.assertTrue(data.pid_alive(os.getpid()))
        self.assertFalse(data.pid_alive("bad"))
        with patch.object(os, "kill", side_effect=PermissionError):
            self.assertTrue(data.pid_alive(123))
        with patch.object(os, "kill", side_effect=ProcessLookupError):
            self.assertFalse(data.pid_alive(123))


class CliDispatch(Original):
    def test_usage_and_tmux_guard(self):
        for args in (["path","../bad"], ["project","assign","bad","name"],
                     ["project","clear"], ["project","add"], ["adopt","-x"], ["list","extra"]):
            with contextlib.redirect_stderr(io.StringIO()) as err:
                self.assertEqual(cli.main(args), 2)
                self.assertIn("Usage:", err.getvalue())
        with contextlib.redirect_stderr(io.StringIO()) as err:
            self.assertEqual(cli.main([]), 1)
            self.assertEqual(err.getvalue(), "meme-workflow: run this inside tmux\n")


class FailurePaths(Original):
    def test_bad_config_does_not_overwrite_original(self):
        path = data.projects_path()
        path.write_bytes(b"\xff")
        self.assertEqual(data.load_projects(), ([], ["projects.json: invalid JSON, ignored"]))
        with self.assertRaisesRegex(ValueError, "cannot be read"):
            data.update_project("main", str(self.root))
        self.assertEqual(path.read_bytes(), b"\xff")
        self.write("projects.json", {"projects": 1})
        for operation in (lambda: data.add_project(str(self.root)),
                          lambda: data.update_project("main", str(self.root))):
            with self.assertRaisesRegex(ValueError, 'no "projects" list'):
                operation()
        self.assertEqual(json.loads(path.read_text()), {"projects": 1})
        self.assertIn("cannot read", data.load_projects(self.root)[1][0])

    def test_unreadable_notes_and_transcripts(self):
        # A directory in the place of each file fails even as root.
        (self.home / "projects/repo/abcde123.jsonl").mkdir(parents=True)
        (self.home / "session-notes/abcde123.md").mkdir(parents=True)
        self.assertEqual(data.find_cwd(self.sid), "")
        self.assertEqual(data.rename_note_project("alpha", "beta"), 0)
        self.write("sessions/no-pane.json", dict(sessionId=self.other, pid=os.getpid()))
        row, = data.build_rows()
        self.assertEqual((row.session_id, row.pane), (self.other, ""))

    def test_path_fallbacks(self):
        self.assertEqual(data.complete_dir("~/absent/a"), ("~/absent/a", []))
        self.assertEqual(data.short_path("/outside"), "/outside")
        loop = self.home / "loop"
        loop.symlink_to(loop)
        self.assertEqual(data.normalize_dir("~/loop"), str(loop))

    def test_hook_default_and_read_only_digest_location(self):
        # Import without main, redirect the hook's own path before invoking it.
        hook = load_hook()
        hook.__file__ = str(self.home / "hooks/note-sync.py")
        del os.environ["MEME_WORKFLOW_CLAUDE_HOME"]
        self.write("session-notes/.state", "reserved")
        self.write("session-notes/abcde123.md", "unchanged")
        with patch.object(sys, "stdin", io.StringIO('{"session_id":"abcde123"}')), \
                contextlib.redirect_stdout(io.StringIO()) as stdout:
            self.assertEqual(hook.main(), 0)
        self.assertIn(str(self.home / "session-notes/abcde123.md"), stdout.getvalue())
        self.assertIn("unchanged", stdout.getvalue())
        self.assertEqual((self.home / "session-notes/.state").read_text(), "reserved")

    def test_cli_warning_and_write_errors(self):
        self.write("projects.json", {"projects": [None, {"name":"demo", "root":"~/work"}]})
        with contextlib.redirect_stdout(io.StringIO()) as out, contextlib.redirect_stderr(io.StringIO()) as err:
            self.assertEqual(cli.main(["list"]), 0)
        self.assertEqual(out.getvalue(), " demo\n")
        self.assertEqual(err.getvalue(), "meme-workflow: projects.json: entry 1 has no root, skipped\n")
        with patch.object(data, "assign_project", side_effect=OSError("read only")), \
                contextlib.redirect_stderr(io.StringIO()) as err:
            self.assertEqual(cli.main(["project", "assign", self.sid, "demo"]), 1)
        self.assertEqual(err.getvalue(), "meme-workflow: projects.json: entry 1 has no root, skipped\n"
                         "meme-workflow: cannot write the note (read only)\n")
