"""終わるのに時間のかかる server を使う流れ(server_waits と server_swap)の共通部分。"""
import shutil
import sys

# slow は、SIGTERM を受けてから3秒かけて終わる。deaf は SIGTERM を無視し、other はすぐ終わる
SERVE = r'''
import os, signal, sys, time
from pathlib import Path
name = sys.argv[1]
def end(*_):
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    time.sleep(3 if name == "slow" else 0)
    sys.exit(0)
signal.signal(signal.SIGTERM, signal.SIG_IGN if name == "deaf" else end)
with open(Path.home() / (name + ".starts"), "a") as f:
    f.write("%d\n" % os.getpid())
while True:
    time.sleep(.05)
'''


class Servers:
    """alpha に登録して動かした server と、その行を選んだ一覧。"""

    def __init__(self, w, *names):
        self.w, self.project = w, "alpha"
        w.start(shutil.which("fish") or "/bin/bash")
        w.fixture()
        (w.home / "serve.py").write_text(SERVE)
        for name in names:
            w.cli("server", "add", name, "--project", "alpha", tail=(sys.executable, str(w.home / "serve.py"), name))
            w.cli("server", "start", "alpha/" + name)
            w.until(name + ": 動く", lambda: len(self.starts(name)) == 1)
        self.pane = {name: self.state(name)["pane"] for name in names}
        w.open("開く", list=("(servers)", "alpha/" + names[0]))
        w.reach("最初の server の行へ", "j", level="SESSIONS  (servers)")
        w.expect("右に出る", borrowed=self.pane[names[0]])

    def state(self, name):
        return next(s for s in self.w.cli("server", "list")["servers"] if s["name"] == name)

    def starts(self, name):
        """これまでに起動したプロセスの pid。シグナルを受けられるようになってから書かれる。"""
        path = self.w.home / (name + ".starts")
        return [int(pid) for pid in path.read_text().split()] if path.exists() else []

    def row(self, name):
        title = "%s/%s " % (self.project, name)
        return next((line for line in self.w.state(())["list"].splitlines() if title in line), "")

    def confirm(self, key, name):
        """x か R を押して、y で確定する。"""
        self.w.keys(key)
        self.w.expect(name + " で " + key, screen='%s server "%s/%s"? (y/n)' % (
            "Stop" if key == "x" else "Restart", self.project, name))
        self.w.keys("y")
