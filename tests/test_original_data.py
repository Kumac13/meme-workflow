"""Snapshot contracts for original CLI errors, Note hook and unreadable data.

Run with either source tree on the import path. All records and session IDs
are synthetic and each test has a separate HOME without any CLI on PATH.
"""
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

from meme_workflow import data


def load_hook():
    """hook を、main を呼ばずに読み込む。"""
    script = Path(data.__file__).resolve().parents[1] / "hooks/note-sync.py"
    spec = importlib.util.spec_from_file_location("test_hook", script)
    hook = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(hook)
    return hook


class Original(unittest.TestCase):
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


class FailurePaths(Original):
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
