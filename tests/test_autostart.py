"""ログイン時の自動起動の、LaunchAgent の中身と記録。シェルを通して動かす流れは tests/e2e/flows/autostart.py。"""
import guard
import contextlib
import io
import os
import plistlib
import sys
from unittest.mock import patch

from meme_workflow import autostart, servers

from test_servers import Base


class Autostart(Base):
    def setUp(self):
        super().setUp()
        self.replace(sys, "platform", new="darwin")
        self.path = self.home / "Library/LaunchAgents/meme-workflow.server-autostart.plist"

    def test_install_and_remove(self):
        tmux = self.replace(autostart, "tmux", return_value="/opt/bin/fish\n")
        for _ in range(2):                                  # もう一度行うと、いまの内容で置き直す
            self.assertEqual(self.cli("autostart", "install"), dict(
                path=str(self.path), log=str(self.home / "state/autostart.log")))
        agent = plistlib.loads(self.path.read_bytes())
        self.assertEqual(agent["ProgramArguments"],
                         ["/opt/bin/fish", "-l", "-i", "-c", "'%s' '-m' 'meme_workflow.autostart'" % sys.executable])
        self.assertEqual((agent["RunAtLoad"], agent["ProcessType"], agent["StandardErrorPath"]),
                         (True, "Interactive", str(self.home / "state/autostart.log")))
        for key in ("KeepAlive", "StartInterval", "WatchPaths", "EnvironmentVariables"):
            self.assertNotIn(key, agent)
        tmux.return_value = ""                              # tmux から読めなければ、ログインシェル
        with patch.dict(os.environ, SHELL="/bin/zsh"):
            self.cli("autostart", "install")
        self.assertEqual(plistlib.loads(self.path.read_bytes())["ProgramArguments"][0], "/bin/zsh")
        self.assertEqual([p.name for p in self.path.parent.iterdir()], [self.path.name])
        self.assertEqual(self.cli("autostart", "remove"), dict(path=str(self.path), removed=True))
        self.assertFalse(self.path.exists())
        self.assertEqual(self.cli("autostart", "remove", status=1)["code"], "not_found")

    def test_only_on_macos(self):
        self.replace(sys, "platform", new="linux")
        self.assertEqual(self.cli("autostart", "install", status=1)["code"], "unsupported")
        self.assertFalse(self.path.exists())

    def test_login_starts_what_should_be_running_and_says_so(self):
        self.cli("add", "api", "--project", "one", "--", "env", "KEY=secret", "node")
        self.add("web", "two")
        self.add("never", "two")

        def launch(db, server):
            if server.title == broken:
                raise servers.Error("launch_failed", 'Could not start "%s"' % server.title)
            servers.remember(db, server, True)
            self.pane(server.title, "%" + str(len(self.panes)))
        self.replace(servers, "launch", side_effect=launch)

        def login():
            said = io.StringIO()
            with contextlib.redirect_stderr(said), patch.dict(os.environ, XPC_SERVICE_NAME="job"):
                code = autostart.login()
                self.assertEqual(os.environ["XPC_SERVICE_NAME"], "0")
            line = said.getvalue()
            self.assertRegex(line, r"\A\d{4}-\d\d-\d\d \d\d:\d\d:\d\d [^\n]+\n\Z")
            return code, line[20:-1]

        broken = ""
        self.assertEqual(login(), (0, "started: none"))      # 登録しただけのものは起動しない
        for title in ("one/api", "two/web"):
            self.cli("start", title)
        self.panes.clear()                                   # マシンを再起動した
        self.assertEqual(login(), (0, "started: one/api, two/web"))
        self.assertEqual(login(), (0, "started: none"))      # 動いていれば、二つは起動しない
        self.panes.clear()
        broken = "one/api"
        self.assertEqual(login(), (1, 'failed: Could not start "one/api"'))
        states = {s["server"]: s["state"] for s in self.cli("list")["servers"]}
        self.assertEqual(states, {"one/api": "stopped", "two/web": "running", "two/never": "stopped"})
