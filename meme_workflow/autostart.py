"""ログインしたとき、「動かしておくもの」の server を1回だけ起動する(macOS の LaunchAgent)。

server autostart install は設定ファイルを置くだけで、次のログインから効く。落ちたものを見張ったり、起動し直したりはしない。
launchd の環境には PATH などが無い。ここで始まった tmux サーバーの環境は、後で開く会話にも渡るので、
普段の端末と同じく、利用者の設定を読んだシェルから動かす。
"""
import os
import plistlib
import sqlite3
import sys
import time
from contextlib import closing
from pathlib import Path

from . import servers, skills_cli, store
from .sessions import tmux
from .store import Error

LABEL = "meme-workflow.server-autostart"


def agent():
    """LaunchAgent の中身。"""
    shell = tmux("start-server", ";", "show-options", "-gv", "default-shell").strip() or os.getenv("SHELL") or "/bin/sh"
    return dict(
        Label=LABEL,
        ProgramArguments=servers.shell_argv(shell, [sys.executable, "-m", "meme_workflow.autostart"]),
        WorkingDirectory=str(Path(__file__).resolve().parent.parent),
        RunAtLoad=True,
        ProcessType="Interactive",       # 無いと、ここから始まった tmux と会話の優先度が、ずっと下がる
        AbandonProcessGroup=True,        # シェルの設定が裏で始めたものを、この処理と一緒に終わらせない
        StandardErrorPath=str(log_path()))


def log_path():
    return store.state_dir() / "autostart.log"


def handle(args):
    if sys.platform != "darwin":
        raise Error("unsupported", "server autostart needs macOS")
    path = Path.home() / "Library/LaunchAgents" / (LABEL + ".plist")
    if args.change == "remove":
        if not path.exists():
            raise Error("not_found", "server autostart is not installed")
        path.unlink()
        return dict(path=str(path), removed=True)
    path.parent.mkdir(parents=True, exist_ok=True)
    store.state_dir().mkdir(mode=0o700, parents=True, exist_ok=True)
    skills_cli.replace(path, plistlib.dumps(agent()))
    return dict(path=str(path), log=str(log_path()))


def login() -> int:
    """ログイン時に launchd から動く。結果を1行、標準エラー出力(autostart.log)に書く。起動コマンドは書かない。"""
    os.environ["XPC_SERVICE_NAME"] = "0"        # 端末から始めた tmux と同じ値。launchd の job の名前を、会話に渡さない
    code = 0
    try:
        with closing(store.connect()) as db:
            said = "started: " + (", ".join(s.title for s in servers.start_all(db)) or "none")
    except (Error, sqlite3.Error, OSError, ValueError) as e:
        said, code = "failed: %s" % e, 1
    print(time.strftime("%Y-%m-%d %H:%M:%S"), said, file=sys.stderr)
    return code


if __name__ == "__main__":
    sys.exit(login())
