"""tests/guard の拒否が、子プロセス、ログインシェル、tmux を通しても効いている。無害な代役だけを使う。"""
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

import guard


class Guard(unittest.TestCase):
    def test_real_cli_cannot_start(self):
        for path in (*guard.real(), *guard.OUTSIDE):
            self.assertTrue(guard.denied(path), path)
        temp, outside = tempfile.TemporaryDirectory(), tempfile.TemporaryDirectory(dir="/var/tmp")     # /var/tmp は代役の置き場に入らない
        self.addCleanup(temp.cleanup)
        self.addCleanup(outside.cleanup)
        home, tmux = Path(temp.name).resolve(), shutil.which("tmux")
        stand_in, blocked = home / "claude", Path(outside.name).resolve() / "claude"
        for path in (stand_in, blocked):
            path.write_text("#!/bin/sh\necho RAN\n")
            path.chmod(0o755)

        def run(*command):
            return subprocess.run(command, env=dict(HOME=str(home), PATH="/usr/bin:/bin", TERM="xterm"),
                                  capture_output=True, text=True, timeout=20).stdout
        ways = [("/bin/sh", "-c"), ("/bin/zsh", "-l", "-c")] + [(fish, "-l", "-c") for fish in [shutil.which("fish")] if fish]
        for path, ran in ((stand_in, True), (blocked, False)):
            line, out = "%s; echo END" % path, home / "out"
            said = {way: run(*way, line) for way in ways}
            if tmux:
                server = (tmux, "-S", str(home / "socket"), "-f", "/dev/null")
                self.addCleanup(run, *server, "kill-server")
                run(*server, "new-session", "-d", "{ %s; } >%s 2>&1; '%s' wait-for -S done" % (line, out, tmux))
                run(*server, "wait-for", "done")
                said["tmux"] = out.read_text()
            for way, text in said.items():
                self.assertEqual(("RAN" in text, "END" in text), (ran, True), (way, text))


if __name__ == "__main__":
    unittest.main()
