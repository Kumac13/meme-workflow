"""管理画面が作った窓のシェルを、Claude Code が終わったところで片付ける。

起動の行の後ろに `; python shells.py <終了コード>` として付く(tui.open_window)。シェルがプロンプトに戻る前に動くので、
終わった後に利用者が使い始めた窓を閉じることがない。どの作業ディレクトリでも同じに動くよう、標準ライブラリだけで動かす。

ペインの @mw_pane に、作られ方と段階を書いておく。
  shell    前の版の s で開いたシェル。閉じない
  split    前の版で、利用者が管理画面の中で分けたペイン。閉じない
  starting claude を打ち込んだ。started <時刻> 一覧が起動を見届けた。closing x か R で閉じている
  failed   起動に失敗した。エラーを読めるように残す
  server   server を動かしている(servers.py)
  kept     Claude Code は終わったが、ほかのプロセスが動いているなどの理由で残した
"""
import array
import fcntl
import os
import re
import subprocess
import sys
import termios
import time

MANAGER = "meme-workflow"      # tui.MANAGER と同じ
SIDES = "meme-workflow-side"   # 出していない会話の、隣のペインを置いておく tmux セッション
SERVERS = "meme-workflow-server"   # server のペインを置いておく tmux セッション
SHELLS = ("fish", "bash", "zsh", "sh", "dash", "ksh", "tcsh", "csh")
LISTED = ("shell", "starting", "failed")      # 何も動いていなくても一覧に出すもの
EARLY = 5       # 起動を見届けてからこの秒数のうちに異常終了したら、起動の失敗として扱う
SETTLE = 3      # Claude Code の子プロセスが終わるのを待つ秒数


def tmux(*args) -> str:
    try:
        out = subprocess.run(("tmux",) + args, capture_output=True, text=True, errors="replace", timeout=5)
    except (OSError, subprocess.SubprocessError):
        return ""
    return out.stdout.strip() if out.returncode == 0 else ""


def processes() -> dict:
    """pid → (親の pid, 端末の番号, コマンド)。終わりかけのもの(`(名前)` と出る)は含めない。読めなければ空。"""
    try:
        # 端末の名前(tty)で読むと、端末が次々に作られている間、数秒かかることがある
        out = subprocess.run(["ps", "-axww", "-o", "pid=,ppid=,tdev=,command="],
                             capture_output=True, text=True, errors="replace", timeout=5).stdout
    except (OSError, subprocess.SubprocessError):
        return {}
    rows = (line.split(None, 3) for line in out.splitlines())
    return {int(r[0]): (int(r[1]), r[2], r[3]) for r in rows if len(r) == 4 and not re.fullmatch(r"\(.*\)|.*<defunct>", r[3])}


def others(table: dict, shell: int, me: int = 0) -> list:
    """シェルの子か、同じ端末で動いているプロセス。me とその子は数えない。

    Claude Code が macOS をスリープさせないために動かす caffeinate も数えない(強制終了すると、しばらく残る)。
    """
    tty = table[shell][1]
    return [pid for pid, (parent, terminal, command) in table.items()
            if pid not in (shell, me) and not re.fullmatch(r"caffeinate -i -t \d+", command) and (not me or parent != me)
            and (parent == shell or (terminal == tty and "?" not in tty))]


def is_idle(table: dict, shell: int) -> bool:
    """入力を待っているだけのシェルか。スクリプトを動かしているシェルは含めない。"""
    if shell not in table:
        return False
    name, *args = table[shell][2].split()
    return (os.path.basename(name).lstrip("-") in SHELLS
            and all(a in ("-l", "-i", "-il", "-li", "--login", "--interactive") for a in args)
            and not others(table, shell))


def typed_ahead() -> bool:
    """利用者が、もう次の行を打っているか。"""
    size = array.array("i", [0])
    try:
        fcntl.ioctl(0, termios.FIONREAD, size)
    except OSError:
        return True
    return size[0] > 0


def settled(shell: int) -> bool:
    """シェルのほかに何も動いていない状態になったか。"""
    end = time.time() + SETTLE
    while True:
        table = processes()
        if shell in table and not others(table, shell, os.getpid()):
            return not typed_ahead()
        if time.time() >= end:
            return False
        time.sleep(0.1)


def keep_clients(pane: str) -> bool:
    """閉じると tmux セッションごと消えるなら、それを映している端末を先に別のセッションへ移す。移せなければ偽。"""
    windows, panes, session = tmux("display-message", "-p", "-t", pane,
                                   "#{session_windows} #{window_panes} #{session_name}").split(" ", 2)
    if (windows, panes) != ("1", "1"):
        return True
    clients = tmux("list-clients", "-t", "=" + session, "-F", "#{client_name}").splitlines()
    names = [n for n in tmux("list-sessions", "-F", "#{session_name}").splitlines()
             if n not in (session, SIDES, SERVERS) and not n.startswith("mw-job-")]
    if clients and not names:
        return False
    for client in clients:
        tmux("switch-client", "-c", client, "-t", "=" + (MANAGER if MANAGER in names else names[0]))
    return True


def close_sides(pane: str) -> None:
    """この会話の隣に開いたペイン(tui.Side)を閉じる。"""
    for line in tmux("list-panes", "-a", "-F", "#{pane_id} #{@mw_owner}").splitlines():
        side, _, owner = line.partition(" ")
        if owner == pane:
            tmux("kill-pane", "-t", side)


def main(status: str, product: str = "Claude Code") -> None:
    pane = os.environ.get("TMUX_PANE", "")
    shell, _, tag = tmux("display-message", "-p", "-t", pane, "#{pane_pid} #{@mw_pane}").partition(" ")
    step, _, at = tag.partition(" ")
    if not pane or step not in ("starting", "started", "closing") or shell != str(os.getppid()):
        return
    if step == "starting" or (step == "started" and status != "0" and time.time() - int(at) < EARLY):
        tmux("set-option", "-p", "-t", pane, "@mw_pane", "failed")
        print("\nmeme-workflow: %s ended before its start was confirmed. "
              "This shell stays open so that you can read the output. Type exit to close it." % product)
        return
    if settled(int(shell)) and keep_clients(pane):
        close_sides(pane)
        tmux("kill-pane", "-t", pane)
    tmux("set-option", "-p", "-t", pane, "@mw_pane", "kept")


if __name__ == "__main__":
    try:
        main("".join(sys.argv[1:2]), *sys.argv[2:3])
    except KeyboardInterrupt:
        pass
