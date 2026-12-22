"""Black-box workers, no credentials, no contact with the user's server."""
import concurrent.futures
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
import unittest
import uuid

from meme_workflow import workers, providers

ROOT = Path(__file__).resolve().parents[1]
FAKE = r'''
import json, os, subprocess, sys, time
from pathlib import Path
if "--version" in sys.argv:
    print("test")
    exit()
if "--help" in sys.argv:
    if sys.argv[1] == "exec":
        print("  resume  Resume a previous session by id")
        print("--model --json --sandbox read-only workspace-write --config --ignore-user-config --ignore-rules")
    else:
        print("--print --output-format stream-json --verbose --permission-mode --model --tools --strict-mcp-config --disallowedTools --restricted dontAsk acceptEdits --resume")
    exit()
prompt = sys.stdin.read()
home = Path.home()
did = os.environ["MEME_WORKFLOW_DISPATCH"]
(home / did).write_text(json.dumps([sys.argv, prompt, os.getcwd(), os.environ["MEME_WORKFLOW_TOKEN"]]))
def emit(**kw):
    print(json.dumps(kw), flush=True)
if prompt == "gated":
    for _ in range(100):
        if (home / "release").exists():
            break
        time.sleep(.05)
if prompt == "slow":
    time.sleep(15)
if prompt == "broken":
    print("{")
    exit()
if prompt in ("authentication", "quota"):
    print(prompt, file=sys.stderr)
    exit(1)
if prompt in ("report", "ask"):
    subprocess.run([sys.executable, "-m", "meme_workflow", prompt, "--file", "-"],
                   input=b"explicit", stdout=subprocess.DEVNULL, check=True)
text = {"empty":"", "question":'{"question":"which?"}',
        "artifact":'{"result":"done","artifacts":[{"ref":"file","version":"v1"}]}'}.get(prompt, "ok")
sid = "other" if prompt == "other" else "conversation"
if sys.argv[1] == "exec":
    if prompt != "no-id":
        emit(type="thread.started", thread_id=sid)
    emit(type="item.completed", item={"type":"agent_message","text":text})
    emit(type="turn.completed")
else:
    emit(type="result", result=text, is_error=False, **({} if prompt == "no-id" else {"session_id":sid}))
'''


class Safety(unittest.TestCase):
    def test_links_and_unavailable(self):
        with tempfile.TemporaryDirectory() as home:
            root = Path(home) / "root"
            root.mkdir()
            (root / "escape").symlink_to(home)
            for d in (home, root / "escape"):
                with self.assertRaises(workers.Error):
                    workers.check_directory({"root": str(root), "subdirs": ["escape"]}, d)
        from unittest.mock import patch
        with patch.object(providers, "output", return_value="--model --resume"):
            self.assertFalse(providers.probe("claude")["modes"])
            self.assertFalse(providers.probe("codex")["modes"])
            self.assertFalse(providers.probe("codex")["resume"])


@unittest.skipUnless(shutil.which("tmux"), "requires tmux")
class WorkerCLI(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name).resolve()
        self.root = self.home / "test project"
        self.root.mkdir()
        (self.root / ".git").mkdir()
        (self.root / "nested").mkdir()
        name = "mw-test-" + uuid.uuid4().hex
        self.env = {"HOME": str(self.home), "PATH": str(self.home) + ":" + os.defpath,
                    "MEME_WORKFLOW_CLAUDE_HOME": str(self.home), "PYTHONPATH": str(ROOT),
                    "LANG": "en_US.UTF-8", "SHELL": "/bin/sh"}
        wrapper = self.home / "tmux"
        wrapper.write_text('#!/bin/sh\nexec "%s" -L %s -f /dev/null "$@"\n' % (shutil.which("tmux"), name))
        wrapper.chmod(0o700)
        for provider in ("claude", "codex"):
            path = self.home / provider
            path.write_text("#!" + sys.executable + "\n" + FAKE)
            path.chmod(0o700)
        self.addCleanup(subprocess.run, [str(wrapper), "kill-server"], capture_output=True, env=self.env)
        (self.home / "projects.json").write_text(json.dumps({"version": 1, "projects": [
            {"name": "sample", "root": str(self.root), "worker": {"provider":"claude","model":"opus"}}]}))
        self.cid = self.cli("context", "create", "--project", "sample", "--title", "CLI behavior")["context_id"]

    def cli(self, *args, prompt="", error=None, extra=None):
        p = subprocess.run([sys.executable, "-m", "meme_workflow", *args, "--json"],
                           env=dict(self.env, **(extra or {})), cwd=self.root, input=prompt,
                           capture_output=True, text=True, timeout=20)
        self.assertTrue(p.stdout, p.stderr)
        obj = json.loads(p.stdout)
        if error:
            self.assertNotEqual(p.returncode, 0)
            self.assertEqual(obj["error"]["code"], error, obj)
        else:
            self.assertEqual(p.returncode, 0, (p.stdout,p.stderr))
            return obj["data"]

    def test_work_is_not_given_to_fable_or_astra(self):
        def start(key, model=None, error=None):
            extra = ["--model", model] if model else []
            return self.cli("worker", "start", "--context", self.cid, "--cwd", str(self.root),
                            "--provider", "claude", "--prompt-file", "-", "--request-id", key, *extra,
                            prompt="ok", error=error)
        for model in ("fable", "claude-fable-5-2", "Astra"):
            start("banned-" + model, model, error="invalid")
        # Project の設定に書いてあっても起動しない。指定が無ければ Claude の Worker は opus
        config = {"name": "sample", "root": str(self.root), "worker": {"provider": "claude", "model": "fable"}}
        (self.home / "projects.json").write_text(json.dumps({"version": 1, "projects": [config]}))
        start("banned-setting", error="invalid")
        del config["worker"]["model"]
        (self.home / "projects.json").write_text(json.dumps({"version": 1, "projects": [config]}))
        self.assertEqual(start("default")["model"], "opus")

    def start(self, key, prompt, provider="claude", mode="read-only", cwd=None, error=None):
        return self.cli("worker", "start", "--context", self.cid, "--cwd", str(cwd or self.root),
                        "--provider", provider, "--mode", mode, "--prompt-file", "-", "--request-id", key,
                        prompt=prompt, error=error)

    def send(self, row, key, prompt, error=None):
        return self.cli("worker", "send", row["worker_id"], "--prompt-file", "-", "--request-id", key,
                        prompt=prompt, error=error)

    def wait(self, row, state="succeeded"):
        did = row["dispatch_id"]
        status = self.cli("worker", "wait", did, "--timeout", "8")
        self.assertEqual(status["state"], state, status)
        return self.cli("worker", "result", did)

    def test_round_trip(self):
        self.cli("context", "append", self.cid, "--kind", "question", "--source", "chat:1",
                 "--stdin", prompt="Which CLI?")
        prompt = "日本語\n'\" # $(touch unexpected)\n"
        for p in ("claude", "codex"):
            row = self.start(p+"-01", prompt, p)
            result = self.wait(row)
            self.assertNotIn(prompt, str(result))
            argv, body, cwd, token = json.loads((self.home / row["dispatch_id"]).read_text())
            self.assertEqual(body, prompt)
            self.assertEqual(cwd, str(self.root))
            self.assertNotIn(prompt, argv)
            self.assertFalse((self.root / "unexpected").exists())
            self.assertIn("read-only" if p == "codex" else "--restricted", argv)
            self.assertEqual("opus" in argv, p == "claude")
            self.cli("events", "--context", self.cid, "--after", "0")
            follow = self.send(row, p+"-02", "artifact")
            self.assertEqual(self.wait(follow)["artifacts"], [{"ref":"file","version":"v1"}])
            self.assertIn("conversation", json.loads((self.home / follow["dispatch_id"]).read_text())[0])
            self.assertEqual(self.wait(row)["result"], "ok")
            self.cli("report", "--file", "-", prompt="late", error="forbidden",
                     extra={"MEME_WORKFLOW_TOKEN":token,"MEME_WORKFLOW_DISPATCH":row["dispatch_id"]})
            self.assertEqual(self.wait(self.send(row,p+"-03","other"),"failed")["error"], "resume_failed")

    def test_failures_and_report(self):
        for value, reason in [("broken","invalid_output"),("authentication","authentication"),
                              ("quota","limit"),("empty","missing_result")]:
            self.assertEqual(self.wait(self.start(value,value),"failed")["error"], reason)
        self.assertEqual(self.wait(self.start("r","report"))["result"], "explicit")
        self.assertEqual(self.wait(self.start("q","ask"),"waiting_input")["question"], "explicit")
        row = self.start("q2","question","codex")
        self.assertEqual(self.wait(row,"waiting_input")["question"], "which?")
        self.wait(self.send(row,"answer","confirmed"))

    def test_missing_provider_id(self):
        for name in ("claude", "codex"):
            row = self.start(name, "no-id", name)
            self.assertEqual(self.wait(row, "failed")["error"], "missing_provider_id")
            self.send(row, name + "-next", "follow up", error="resume_failed")

    def started(self, prompt):
        row = self.start(prompt, prompt)
        for _ in range(100):
            if (self.home / row["dispatch_id"]).exists():
                return row
            time.sleep(.05)
        self.fail("Fake provider did not start")

    def test_tmux_loss(self):
        row = self.started("slow")
        subprocess.run([str(self.home/"tmux"), "kill-server"], check=True, env=self.env)
        self.assertIn(self.wait(row, "interrupted")["error"], ("runner_lost", "interrupted"))

    def test_unknown_cannot_finish_successfully(self):
        row = self.started("gated")
        with sqlite3.connect(self.home/"state"/"workflow.db", isolation_level=None) as db:
            db.execute("UPDATE dispatches SET pane='%99999' WHERE id=?", (row["dispatch_id"],))
        self.assertEqual(self.cli("worker", "result", row["dispatch_id"])["state"], "unknown")
        (self.home / "release").touch()
        self.wait(row, "interrupted")

    def test_races(self):
        with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
            a, b = pool.map(lambda k:self.start(k,"slow",mode="edit"), ["same","same"])
        self.assertEqual(a["dispatch_id"], b["dispatch_id"])
        self.start("same","other",error="conflict")
        self.start("edit","slow",mode="edit",cwd=self.root/"nested",error="conflict")
        self.send(a,"more","details",error="busy")
        self.assertTrue(self.cli("worker","wait",a["dispatch_id"],"--timeout","0")["timed_out"])
        second = self.start("two","slow")
        self.start("three","slow",error="busy")
        with sqlite3.connect(self.home/"state"/"workflow.db", isolation_level=None) as db:
            db.execute("UPDATE dispatches SET pid=? WHERE id=?", (os.getpid(),a["dispatch_id"]))
            self.cli("worker","stop",a["dispatch_id"],error="unknown")
            db.execute("UPDATE dispatches SET pid=? WHERE id=?", (b["pid"] or
                       int(subprocess.check_output([str(self.home/"tmux"),"display-message","-p","-t",
                           "mw-job-"+a["dispatch_id"]+":","#{pane_pid}"],env=self.env)), a["dispatch_id"]))
        for row in (a,second):
            self.cli("worker","stop",row["dispatch_id"])
            self.wait(row,"cancelled")
