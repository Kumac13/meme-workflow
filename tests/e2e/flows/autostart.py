"""ログイン時の自動起動(server autostart)。tmux が無く、環境変数がほとんど無い状態から、動かしておくものだけが起動する
launchd には登録しない。LaunchAgent に書いたコマンドを、launchd と同じ最小の環境で動かす。
"""
import plistlib
import shutil
import subprocess


def run(w):
    shell = shutil.which("fish") or "/bin/bash"
    w.start(shell)
    w.fixture()
    gone = w.home / "gone"
    gone.mkdir()
    for name, *options in (("gone", "--cwd", str(gone)), ("api",), ("web",), ("mine",), ("never",)):
        w.cli("server", "add", name, "--project", "alpha", *options, tail=("sh", "-c", "echo SERVING; exec sleep 300"))
    for name in ("gone", "api", "web", "mine"):
        w.cli("server", "start", "alpha/" + name)
    w.cli("server", "stop", "alpha/mine")
    w.tmux("kill-session", "-t", "=meme-workflow-server")
    gone.rmdir()
    placed = w.cli("server", "autostart", "install")
    with open(placed["path"], "rb") as f:
        agent = plistlib.load(f)
    w.until("利用者の既定のシェルから動かす", lambda: agent["ProgramArguments"][0] == shell, agent)

    # 再起動した直後と同じく、動いていない tmux(別のソケット)から始める
    where = dict(TMUX="", TMUX_TMPDIR=str(w.home))
    env = {k: w.env[k] for k in ("HOME", "SHELL", "TMPDIR", "E2E_PATH", "E2E_PYTHON", "MEME_WORKFLOW_CLAUDE_HOME")}
    env.update(PATH="/usr/bin:/bin:/usr/sbin:/sbin", XPC_SERVICE_NAME=agent["Label"], **where)

    def login():
        with open(agent["StandardErrorPath"], "a") as log:
            subprocess.run(agent["ProgramArguments"], env=env, cwd=agent["WorkingDirectory"], stdin=subprocess.DEVNULL,
                           stdout=subprocess.DEVNULL, stderr=log, start_new_session=True, timeout=30)
        return {s["server"]: (s["state"], s["pid"]) for s in w.cli("server", "list", **where)["servers"]}

    def tmux(*args):
        return subprocess.run([w.real_tmux, *args], env=dict(w.env, **where), capture_output=True, text=True, timeout=10).stdout

    try:
        first = login()
        w.until("動かしておくものだけが起動し、1つ失敗しても残りは起動する", lambda: {k: v[0] for k, v in first.items()} == {
            "alpha/gone": "stopped", "alpha/api": "running", "alpha/web": "running",
            "alpha/mine": "stopped", "alpha/never": "stopped"}, first)
        w.until("失敗の理由が記録に残る", lambda: 'failed: Directory of "alpha/gone" not found' in open(placed["log"]).read())
        w.until("後で開く会話に、利用者の PATH が渡り、launchd の job の名前は渡らない", lambda: (
            "PATH=" + w.env["PATH"] in tmux("show-environment", "-g", "PATH")
            and tmux("show-environment", "-g", "XPC_SERVICE_NAME").strip() == "XPC_SERVICE_NAME=0"))
        second = login()
        w.until("もう一度動いても、二つは起動しない", lambda: second == first, second)
    finally:
        tmux("kill-server")
    w.cli("server", "autostart", "remove")
    w.until("解除すると、LaunchAgent が消える", lambda: not list((w.home / "Library/LaunchAgents").iterdir()))
