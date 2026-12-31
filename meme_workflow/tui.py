"""Project と、その中の Claude Code セッションを管理する画面。

管理用の tmux セッション(MANAGER)に2つのペインを左右に並べる。利用者が開けば、右の会話の隣に tig / vim / シェルのペインが加わる。
  左 : 一覧(LIST)と、選んだ Claude Code セッションの目的の md(NOTE)。このファイルの Screen が1つの画面に描く
  右 : 選んだセッションの本物のペイン。元の場所から swap-pane で借りてくる

一覧の第1階層は Project(projects.json)。セッションは cwd から Project に振り分ける。
tmux セッションは裏側の置き場所で、一覧には出ない。新しく作る窓は mw-<Project 名> に置く。
"""
from __future__ import annotations

import atexit
import copy
import curses
import fcntl
import functools
import hashlib
import json
import locale
import os
import re
import shlex
import shutil
import signal
import subprocess
import sys
import threading
import time
import uuid

import sqlite3
from contextlib import closing, contextmanager
from dataclasses import dataclass
from pathlib import Path

from . import checkouts, codex_threads, data, handoffs, reads, servers, sessions, shells, store, wake, watch, workers, worktrees
from .providers import codex

MANAGER = "meme-workflow"
# 管理用のセッションの作り(ペインの並びと置き場)の版。違う版で作られていたら作り直す。
# 一覧のコードを変えただけなら上げなくてよい(source_version で見分けて、一覧だけを入れ替える)
LAYOUT = "17"
SWITCH_KEYS = (("C-j", "F11"), ("C-k", "F12"))   # 隣の Project へ(次, 前)。(利用者が押すキー, 一覧へ届けるキー)
OLD_SWITCH_KEYS = ("C-n", "C-p")                  # 以前に割り当てていたキー。割り当てを外す
BACK_KEY = "C-q"       # 右のセッションの中から一覧へ戻るキー
KEY_TABLE = MANAGER    # 管理画面の中で、prefix の後のキーを引く tmux の表
OPEN_KEYS = ("t", "e", "s", "v")   # prefix の後に押して、会話の隣にペインを開くキー(tig, vim, シェルを下 / 横)
OPEN_SENT = "F10"      # 上のキーが押されたことを一覧へ届けるキー。何を頼まれたかは @mw_request に入る
NOTICE_MS = 4000       # notify の知らせを出しておく時間。キーを押すと、それより早く消える
SIDES = shells.SIDES   # 出していない会話の、隣のペインを置いておく tmux セッション
TICK_MS = 300          # キー入力が無いときに状態を見直す間隔
MOVED_MS = 40          # 選んでいる行を移した後、右のペインを切り替えるまでの間隔。続けて移っている間は切り替えない
WORK_MS = 10           # 裏の処理が終わるのを見に行く間隔
RELOAD_TICKS = 3       # 何回に1回、一覧を読み直すか
REPLACE_WAIT = 5.0     # 一覧を入れ替えるとき、前の一覧の終了を待つ秒数。過ぎても動いていれば、新しい一覧は起動しない
ROTATE_WAIT = 5.0      # R で元のセッションを閉じた後、終了を待つ秒数。過ぎても動いていれば、新しいセッションは起動しない

NEXT_KEY, PREV_KEY = curses.KEY_F0 + 11, curses.KEY_F0 + 12   # SWITCH_KEYS が一覧に届いたときの値
OPEN_KEY = curses.KEY_F0 + 10                                  # OPEN_SENT が一覧に届いたときの値

# いま操作している場所
PROJECTS, SESSIONS, PANE = 0, 1, 2
MODE = {PROJECTS: "PROJECTS", SESSIONS: "SESSIONS", PANE: "INPUT", "inside": "INPUT"}


def inside_help(prefix: str = "prefix", server: bool = False) -> tuple:
    """右の中にいるときの案内。server は、右に出しているのが server か。"""
    return ("keys do not reach the server" if server else "keys go to the session on the right", "%s: back to list" % BACK_KEY,
            "%s then t: tig, e: vim, s/v: shell" % prefix, "%s then q: close tig/vim/shell" % prefix,
            "%s then h/j/k/l: move, [: copy" % prefix, "C-j/C-k: next/prev project")


def help_parts(level, all_ended: bool, plain: bool, prefix: str = "prefix", server: bool = False) -> tuple:
    """その階層で使えるキーの案内。prefix は、利用者の tmux の prefix。server は、選んでいる行が server か。"""
    after = ("%s then t: tig, e: vim, s/v: shell" % prefix, "%s then h/j/k/l: move" % prefix)
    toggles = ("h: recent ended" if all_ended else "h: all ended",
               "a: hide other panes" if plain else "a: other panes")
    if level == PROJECTS:
        return ("j/k: move", "Enter: sessions", "i: input", "n: new session",
                "e: edit project", "N: new project") + after + toggles + (
            "q: leave", "J/K: scroll note", "C-j/C-k: next/prev project")
    if server:
        return ("j/k: move", "Enter/i: output", "x: stop", "r: start", "R: restart", "N: new project") + after + toggles + (
            "q: back to projects", "C-j/C-k: next/prev project")
    return ("j/k: move", "Enter/i: input", "n: new session", "x: close", "e: edit note",
            "r: resume", "f: fork", "R: rotate", "o: go there", "m: move project", "N: new project") + after + toggles + (
        "q: back to projects", "J/K: scroll note", "C-j/C-k: next/prev project")


# ---------- tmux ----------

def tmux(*args) -> str:
    found = reads.answer(args)
    if found is not None:
        return found
    try:
        out = subprocess.run(["tmux"] + list(args), capture_output=True, text=True, timeout=5)
    except (OSError, subprocess.SubprocessError):
        return ""
    return out.stdout if out.returncode == 0 else ""


def tmux_ok(*args) -> bool:
    reads.answer(args)
    try:
        return subprocess.run(["tmux"] + list(args), capture_output=True, timeout=5).returncode == 0
    except (OSError, subprocess.SubprocessError):
        return False


ALL_PANES = ("list-panes", "-a", "-F", data.PANE_FORMAT)


def raw_panes() -> list:
    return data.parse_panes(tmux(*ALL_PANES))


def switch_to(target: str) -> bool:
    """tmux セッション(=名前)かペイン(%id)へ画面を切り替える。"""
    return tmux_ok("switch-client", "-t", target)


def open_window(group: str, cwd: str, command: str = "", product: str = "") -> str:
    """Project の tmux セッション(mw-<Project 名>。無ければ作る)に、cwd で新しい窓を作る。

    command があれば、終わった後の片付け(shells.py)を付けて、その窓のシェルに打ち込む。新しいペインの ID を返す。
    product は、起動に失敗したときの文に出す製品の名前。空なら Claude Code。
    """
    name = data.tmux_session_name(group)
    pane, size = "", right_size()
    if tmux_ok("has-session", "-t", "=" + name):
        # 端末に映していないセッションの新しい窓は、default-size の大きさになる
        sized = ("set-option", "-t", "=" + name + ":", "default-size", "%dx%d" % size, ";") if size else ()
        pane = tmux(*sized, "new-window", "-d", "-t", "=" + name + ":", "-c", cwd, "-P", "-F", "#{pane_id}").strip()
    if not pane:     # 無いか、確かめた直後に最後の窓が閉じて消えた
        sized = ("-x", str(size[0]), "-y", str(size[1])) if size else ()
        pane = tmux("new-session", "-d", *sized, "-s", name, "-c", cwd, "-P", "-F", "#{pane_id}").strip()
    if pane:
        tmux("set-option", "-p", "-t", pane, "@mw_pane", "starting" if command else "shell")
    if pane and command:
        tmux("send-keys", "-t", pane, "-l", command + "; " + cleanup_command(pane) + (product and " " + shlex.quote(product)))
        tmux("send-keys", "-t", pane, "Enter")
    return pane


SIZE_FORMAT = "\t".join("#{%s}" % f for f in (
    "session_name", "session_attached", "window_panes", "window_width", "window_height", "pane_width", "pane_height"))


def frame_of(ui_row: str):
    """一覧のペインの SIZE_FORMAT から、右の枠の (幅, 高さ)。分からなければ None。隣のペインが並んでいても、その全体の大きさ。"""
    try:
        _, _, _, width, _, left, height = ui_row.split("\t")
        size = int(width) - int(left) - 1, int(height)
    except ValueError:
        return None
    return size if min(size) > 0 else None


def right_size():
    return frame_of(tmux("display-message", "-p", "-t", option("@mw_ui") or "%none", SIZE_FORMAT).rstrip("\n"))


def size_steps(pane_id: str, row: str, size) -> list:
    """meme-workflow が作った裏の窓にあるペインを、size にするコマンドの並び。もう同じか、対象でなければ空。row は SIZE_FORMAT。

    入れ替えで会話の大きさが変わると、Claude Code と Codex が画面を全部描き直す。
    端末に映している窓は変えない。resize-window は窓の大きさを固定するので、すぐ外す。端末に映せば、その大きさに合う。
    """
    session, attached, panes, *numbers = (row.split("\t") + [""] * 7)[:7]
    if (not size or attached != "0" or panes != "1" or session.startswith(JOB)
            or not (session.startswith("mw-") or session == shells.SERVERS)):
        return []
    window_width, window_height, width, height = map(int, numbers)
    if (width, height) == size:
        return []
    return [("resize-window", "-t", pane_id, "-x", str(size[0] + window_width - width), "-y", str(size[1] + window_height - height)),
            ("set-option", "-wu", "-t", pane_id, "window-size")]


def send(steps) -> bool:
    """続けて行うコマンドを、1回の起動で送る。途中で失敗すると、tmux は残りを行わない。"""
    return tmux_ok(*[arg for step in steps for arg in (";", *step)][1:])


def send_all(steps) -> None:
    """失敗しても残りを行うコマンドを、まとめて送る。途中で止まったら、1つずつ送り直す(どれも、重ねて行ってよいもの)。"""
    if steps and not send(steps):
        for step in steps:
            tmux(*step)


def cleanup_command(pane: str) -> str:
    """claude の後に続けて打ち込む、窓を片付けるコマンド。最後に claude の終了コードを渡す。"""
    shell = os.path.basename(tmux("display-message", "-p", "-t", pane, "#{default-shell}").strip())
    code = "$status" if shell in ("fish", "tcsh", "csh") else "$?"
    return " ".join(shlex.quote(a) for a in (sys.executable, "-I", os.path.abspath(shells.__file__))) + " " + code


def mark_pane(pane_id: str, old: str, new: str) -> None:
    """@mw_pane が old で始まるときだけ new にする。"""
    tmux("if-shell", "-F", "-t", pane_id, "#{m:%s*,#{@mw_pane}}" % old,
         "set-option -p -t %s @mw_pane '%s'" % (pane_id, new))


def idle_panes() -> dict:
    """一覧に出さなくてよい、何も動いていないシェルのペイン。ペイン ID → @mw_pane。"""
    found = {}
    for line in tmux("list-panes", "-a", "-F", "#{pane_id}\t#{pane_pid}\t#{pane_current_command}\t#{@mw_pane}").splitlines():
        pane_id, pid, command, tag = (line.split("\t") + [""] * 3)[:4]
        if pid and command.lstrip("-") in shells.SHELLS and tag not in shells.LISTED:      # 終わったペインの pid は空
            found[pane_id] = (int(pid), tag)
    table = shells.processes() if found else {}
    return {pane_id: tag for pane_id, (pid, tag) in found.items() if shells.is_idle(table, pid)}


def adopt() -> list:
    """番号だけの名前の tmux セッションを、ディレクトリから付けた名前に変える。(コマンド adopt 用。一覧からは使わない)"""
    done = []
    panes = [p for p in raw_panes() if p.session != MANAGER]
    for old, new in data.adopt_plan(panes, data.build_rows()):
        if tmux_ok("rename-session", "-t", "=" + old, new):
            done.append((old, new))
    return done


# ---------- 管理用のセッションと、右に借りてくるペイン ----------

def self_command(*args) -> str:
    return " ".join(shlex.quote(a) for a in (sys.executable, "-m", "meme_workflow") + args)


def option_read(name: str) -> tuple:
    return "show-options", "-qv", "-t", "=" + MANAGER + ":", name      # -q: 無い名前でも失敗にしない


def option(name: str) -> str:
    return tmux(*option_read(name)).strip()


def set_option(name: str, value: str) -> None:
    tmux("set-option", "-t", "=" + MANAGER + ":", name, value)


def source_version() -> str:
    """パッケージの *.py の内容から決まる値。動いている一覧のコードと、いまのソースを比べるのに使う。"""
    root = Path(__file__).resolve().parent
    digest = hashlib.sha256()
    for path in sorted(root.rglob("*.py")):
        body = path.read_bytes()
        digest.update(("%s %d\n" % (path.relative_to(root), len(body))).encode() + body)
    return digest.hexdigest()


@contextmanager
def manager_lock():
    """管理画面を作る・入れ替える処理を、同時に1つだけにする。"""
    fd = os.open(os.path.dirname(os.path.abspath(__file__)), os.O_RDONLY)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX)
        yield
    finally:
        os.close(fd)


def ui_process(pane_pid: int) -> int:
    """一覧のペインの中で動いている、一覧の Python の pid。無ければ 0。

    ペインの先頭のプロセスは、既定のシェルによって Python 自身のことも、その親のシェル(fish -c ...)のこともある。
    """
    try:
        out = subprocess.run(["ps", "-axww", "-o", "pid=,ppid=,command="],
                             capture_output=True, text=True, errors="replace", timeout=5).stdout
    except (OSError, subprocess.SubprocessError):
        return 0
    rows = [(int(f[0]), int(f[1]), f[2]) for f in (line.split(None, 2) for line in out.splitlines()) if len(f) == 3]
    level = [r for r in rows if r[0] == pane_pid]
    while level:
        for pid, _, command in level:
            if re.search(r"/python[0-9.]* -m meme_workflow ui\s*$", command, re.I) and " -c " not in command:
                return pid
        parents = {r[0] for r in level}
        level = [r for r in rows if r[1] in parents]
    return 0


def group_alive(pgid: int) -> bool:
    try:
        os.killpg(pgid, 0)
    except OSError:
        return False
    return True


def wait_until(check, seconds: float):
    """check が真になるまで待って、その値を返す。間に合わなければ最後の値を返す。"""
    end = time.time() + seconds
    while True:
        found = check()
        if found or time.time() >= end:
            return found
        time.sleep(0.05)


def stop_ui(pane_pid: int) -> None:
    """前の一覧を、後始末(slot.restore)をさせずに止め、終わるまで待つ。

    SIGTERM や respawn-pane -k の SIGHUP で止めると、前の一覧が終わり際に右のペインを元の場所へ戻し、
    新しい一覧の入れ替えとぶつかる。SIGKILL なら、借りたペインは右に出たままになり、新しい一覧が引き継げる。
    """
    pid = wait_until(lambda: ui_process(pane_pid), REPLACE_WAIT)     # 起動した直後は、まだシェルしかいない
    if not pid:
        raise store.Error("conflict", "Could not find the process of the list")
    try:
        group = os.getpgid(pid)
        os.kill(pid, signal.SIGKILL)
    except ProcessLookupError:
        return
    if not wait_until(lambda: not data.pid_alive(pid), REPLACE_WAIT):
        raise store.Error("unavailable", "The running list did not stop. Run meme-workflow again")
    # 前の一覧が出しかけていた tmux のコマンドも終わるのを待つ。Note のエディタが残っていれば、待ちきらずに進む
    wait_until(lambda: not group_alive(group), 1.0)


def own_command(start_command: str, name: str) -> bool:
    """ペインの起動コマンド(#{pane_start_command})が、`python -m meme_workflow <name>` か。"""
    try:
        # tmux may quote a single shell-command; the interpreter may belong to an older venv.
        argv = shlex.split(start_command)
        if len(argv) == 1:
            argv = shlex.split(argv[0])
    except ValueError:
        return False
    return (len(argv) == 4 and argv[1:] == ["-m", "meme_workflow", name]
            and os.path.isabs(argv[0]) and bool(re.fullmatch(r"python(?:3(?:[.]\d+)?)?", os.path.basename(argv[0]))))


def placeholder_pane() -> str:
    """置き場のペインの ID。無くなっているか、中身が別のプロセスに替わっていれば空。"""
    pane_id = option("@mw_placeholder")
    if pane_id not in {p.pane_id for p in raw_panes()}:
        return ""
    start = tmux("display-message", "-p", "-t", pane_id, "#{pane_start_command}").strip()
    return pane_id if own_command(start, "placeholder") else ""


def right_panes() -> list:
    """管理用のセッションに居る、一覧でも置き場でも隣のペインでもないペイン(右に出している会話)の ID。"""
    known = {option("@mw_ui"), placeholder_pane(), *side_panes()[1]}
    return [p.pane_id for p in raw_panes() if p.session == MANAGER and p.pane_id not in known]


def placeholder_session() -> str:
    """置き場のペインだけの tmux セッションを裏に作る。元の場所が無くなった会話の、戻り先になる。"""
    size = right_size() or (200, 50)
    return tmux("new-session", "-d", "-x", str(size[0]), "-y", str(size[1]), "-c", os.path.expanduser("~"),
                "-P", "-F", "#{pane_id}", self_command("placeholder")).strip()


def split_placeholder(ui: str) -> str:
    """一覧の右に、置き場のペインを作る。"""
    return tmux("split-window", "-h", "-d", "-l", "75%", "-t", ui,
                "-P", "-F", "#{pane_id}", self_command("placeholder")).strip()


def release_pane(pane_id: str) -> str:
    """ペインを裏の新しい tmux セッションへ移し、居た所に置き場を作る。プロセスは動いたまま。置き場の ID を返す。"""
    slot = placeholder_session()
    return slot if slot and tmux_ok("swap-pane", "-d", "-s", pane_id, "-t", slot) else ""


def restore_placeholder(ui: str) -> bool:
    """置き場のペインが無くなっているか、中身が替わっていたら作り直す。作れなければ False。

    中身が替わったペインは裏へ移し、その居た所に置き場を作る。
    右に会話が出ていれば動かさず、置き場をその会話の戻り先に作る。借りている間の、いつもの並びと同じになる。
    """
    alive = {p.pane_id for p in raw_panes()}
    if ui not in alive or placeholder_pane():
        return True
    if option("@mw_placeholder") in alive:
        slot = release_pane(option("@mw_placeholder"))
    else:
        slot = placeholder_session() if right_panes() else split_placeholder(ui)
    if slot:
        set_option("@mw_placeholder", slot)
    return bool(slot)


def release_panes() -> bool:
    """置き場が無いか替わっているときに、右に出ているペインを裏の tmux セッションへ移す。移せないものがあれば False。"""
    return all(release_pane(pane_id) for pane_id in right_panes())


def replace_ui(ui: str) -> None:
    """左の一覧だけを、いまのソースで起動し直す。端末・右のペイン・フォーカスは動かさない。

    置き場のペインが無くなっているか、中身が替わっていれば作り直す。一覧は起動したときの置き場を覚えているので、止めている間に行う。
    """
    details = tmux("display-message", "-p", "-t", ui,
                   "#{session_name} #{pane_id} #{pane_dead} #{pane_pid} #{pane_start_command}").strip().split(" ", 4)
    if len(details) != 5 or details[:2] != [MANAGER, ui]:
        raise store.Error("conflict", "Could not find the list pane in the manager")
    if not own_command(details[4], "ui"):
        raise store.Error("conflict", "Refusing to replace an unrecognized pane")
    source = source_version()      # 起動より先に求める。間にソースが変わったら、次の実行でもう一度入れ替わる
    if not tmux_ok("set-option", "-p", "-t", ui, "remain-on-exit", "on"):     # 止めてもペインを残す
        raise store.Error("unavailable", "Could not reload the manager")
    if details[2] != "1":
        stop_ui(int(details[3]))
    with reads.together("placeholder"):
        restored = restore_placeholder(ui)
    if not tmux_ok("respawn-pane", "-k", "-t", ui, "-c", os.path.expanduser("~"), self_command("ui")):
        raise store.Error("unavailable", "Could not reload the manager")
    set_option("@mw_source", source)
    if not restored:
        raise store.Error("unavailable", "Could not restore the right pane")


def reload_manager():
    """左の一覧を起動し直す。管理画面を表示していても、右にペインを借りていてもよい。"""
    with manager_lock(), reads.together("manager"):
        ui = option("@mw_ui")
        if not ui:
            raise store.Error("not_found", "No manager. Run meme-workflow inside tmux to open it.")
        if not re.fullmatch(r"%[0-9]+", ui) or option("@mw_layout") != LAYOUT:
            raise store.Error("busy", "The manager has another layout. Run meme-workflow inside tmux to rebuild it.")
        replace_ui(ui)
    return {"pane": ui, "message": "List reloaded."}


def ui_outdated(ui: str) -> bool:
    """一覧が落ちているか、いまのソースと違うコードで動いているか。記録の無い前の版は、違うものとして扱う。"""
    dead = tmux("display-message", "-p", "-t", ui, "#{pane_dead}").strip() == "1"
    return dead or option("@mw_source") != source_version()


def open_manager() -> bool:
    """管理用のセッションへ移る。動いている一覧がいまのソースと違うか、置き場が無いか替わっていれば、先に一覧だけをその場で入れ替える。"""
    with manager_lock(), reads.together("manager"):
        ready = prepare_manager()
    return switch_to("=" + MANAGER) and ready


def prepare_manager() -> bool:
    """管理用のセッションを、いまのソースの一覧が動いている状態にする。無ければ左右2つのペインを並べて作る。"""
    panes = raw_panes()
    alive, exists = {p.pane_id for p in panes}, any(p.session == MANAGER for p in panes)
    if exists and (
            option("@mw_ui") not in alive or option("@mw_layout") != LAYOUT):
        # 一覧のペインが無くなっているか、前の版で作られている。
        # 借りているペインを戻してから作り直す。
        # 映している端末があるセッションを消すと、その端末が tmux から切り離される。
        # 先に端末を別のセッションへ移してから消す
        Slot().restore()
        if option("@mw_placeholder") and not placeholder_pane() and not release_panes():
            sys.stderr.write("meme-workflow: Could not move the session on the right out of the manager\n")
            return False
        park = "=" + MANAGER + "-old"
        tmux("rename-session", "-t", "=" + MANAGER, MANAGER + "-old")
        others = [n for n in tmux("list-sessions", "-F", "#{session_name}").split("\n")
                  if n and n not in (MANAGER + "-old", SIDES, shells.SERVERS)]
        clients = [c for c in tmux("list-clients", "-t", park, "-F", "#{client_name}").split("\n") if c]
        if clients and not others:
            tmux("new-session", "-d", "-s", "home", "-c", os.path.expanduser("~"))
            others = ["home"]
        for client in clients:
            tmux("switch-client", "-c", client, "-t", "=" + others[0])
        tmux("kill-session", "-t", park)
        exists = False
    elif exists and (
            not placeholder_pane() or ui_outdated(option("@mw_ui"))):
        try:
            replace_ui(option("@mw_ui"))
        except store.Error as e:
            sys.stderr.write("meme-workflow: %s\n" % e)
            return False
    if not exists:
        source = source_version()
        ui = tmux("new-session", "-d", "-s", MANAGER, "-c", os.path.expanduser("~"),
                  "-P", "-F", "#{pane_id}", self_command("ui")).strip()
        if not ui:
            return False
        slot = split_placeholder(ui)
        send_all([*(("set-option", "-t", "=" + MANAGER + ":", name, value) for name, value in (
                      ("@mw_ui", ui), ("@mw_placeholder", slot), ("@mw_borrowed", ""), ("@mw_layout", LAYOUT), ("@mw_source", source))),
                  ("set-option", "-p", "-t", ui, "remain-on-exit", "on")])   # 一覧が落ちたらエラーを残し、次の実行で起動し直す
    return True


@dataclass
class Side:
    """会話の隣に開いたペイン。どの会話のものかは、ペインの @mw_owner(会話のペイン ID)に書いておく。"""
    session: str       # いま居る tmux セッション。出していれば MANAGER、裏なら SIDES
    owner: str
    kind: str          # tig / vim / shell
    flag: str          # 会話を分けた向き(split-window の -h / -v)
    talked: bool       # 持ち主のペインで Claude Code が動いているのを見た
    path: str


SIDE_PANES = ("list-panes", "-a", "-F",
              "#{pane_id}\t#{session_name}\t#{@mw_owner}\t#{@mw_side}\t#{@mw_flag}\t#{@mw_talked}\t#{pane_current_path}")


def side_panes():
    """(いまあるペインの ID の集合, {隣のペインの ID: Side})"""
    alive, sides = set(), {}
    for line in tmux(*SIDE_PANES).splitlines():
        pane_id, session, owner, kind, flag, talked, path = (line.split("\t", 6) + [""] * 6)[:7]
        alive.add(pane_id)
        if owner:
            sides[pane_id] = Side(session, owner, kind, flag, bool(talked), path)
    return alive, sides


def mark_side(pane_id: str, owner: str, kind: str, flag: str, title: str) -> None:
    # 枠では # が書式の始まりになるので、重ねて文字として出す
    for name, value in (("@mw_owner", owner), ("@mw_side", kind), ("@mw_flag", flag),
                        ("@mw_title", title.replace("#", "##"))):
        tmux("set-option", "-p", "-t", pane_id, name, value)


def put_away(pane_id: str) -> None:
    """隣のペインを裏の置き場へ移す。プロセスは動いたまま。"""
    if tmux_ok("has-session", "-t", "=" + SIDES) and tmux_ok("break-pane", "-d", "-s", pane_id, "-t", "=%s:" % SIDES):
        return
    # 置き場が無いか、確かめた直後に最後のペインが終わって消えた。空のペインで作り、移したら消す
    size = tmux("display-message", "-p", "-t", "=%s:" % MANAGER, "#{window_width} #{window_height}").split() or ["200", "50"]
    empty = tmux("new-session", "-d", "-s", SIDES, "-x", size[0], "-y", size[1], "-P", "-F", "#{pane_id}", "exec cat").strip()
    tmux("break-pane", "-d", "-s", pane_id, "-t", "=%s:" % SIDES)
    if empty:
        tmux("kill-pane", "-t", empty)


RIGHT = threading.RLock()      # 右のペインを動かしている間、持つ。終了の処理は、裏の切り替えが済むのを待ってから戻す


def exclusive(method):
    @functools.wraps(method)
    def run(*args):
        with RIGHT:
            return method(*args)
    return run


class Slot:
    """右の枠。選んだセッションの本物のペインを、置き場のペインと入れ替えて借りる。

    会話の隣に開いたペインは、その会話を借りている間だけ右に並べ、返すときに裏(SIDES)へ移す。
    """

    arriving = ()      # 直前に読んだときに要った、出すペインの大きさを枠に合わせるコマンド
    entered = False    # 直前の show が、出したペインへ利用者も移した
    moved = False      # 右のペインを置き直した。一覧の幅を決め直す必要がある

    def __init__(self):
        self.placeholder = option("@mw_placeholder")
        self.ui = option("@mw_ui")
        self.borrowed = option("@mw_borrowed")

    def ready(self) -> bool:
        if not self.placeholder:
            self.__init__()
        return bool(self.placeholder)

    @exclusive
    def restore(self) -> None:
        """借りているペインを元の場所へ戻す。"""
        reads.forget()
        if not self.ready():
            return
        if option("@mw_ui") != self.ui:
            return      # 管理用のセッションが作り直された。新しいほうの状態には触らない
        self.hide_sides()
        panes = {p.pane_id: p for p in raw_panes()}
        slot = panes.get(self.placeholder)
        if slot is not None and slot.session != MANAGER:
            steps, here = [], panes.get(self.borrowed)
            if here is not None and (here.width, here.height) != (slot.width, slot.height):     # 借りている間に、枠の大きさが変わった
                row = tmux("display-message", "-p", "-t", self.placeholder, SIZE_FORMAT).rstrip("\n")
                steps = size_steps(self.placeholder, row, (here.width, here.height))
            if self.borrowed in panes and send([*steps, ("swap-pane", "-d", "-s", self.borrowed, "-t", self.placeholder)]):
                pass
            elif self.ui in panes:
                # 借りていたペインが無くなっていた。置き場だけを一覧の右隣へ戻す。幅は apply_layout が決め直す
                tmux("move-pane", "-d", "-h", "-s", self.placeholder, "-t", self.ui)
                self.moved = True
        self.borrowed = ""
        set_option("@mw_borrowed", "")

    def take_over(self) -> None:
        """前の一覧が右に出していたペインを、動かさずに引き継ぐ。出していなければ、残っている入れ替えを戻す。

        前の一覧は入れ替えの途中で止められて、@mw_borrowed が実際と違うことがある。ペインの居場所で決める。
        """
        if not self.ready():
            return
        panes = raw_panes()
        away = any(p.pane_id == self.placeholder and p.session != MANAGER for p in panes)
        sides = side_panes()[1]
        right = [p.pane_id for p in panes
                 if p.session == MANAGER and p.pane_id not in (self.ui, self.placeholder) and p.pane_id not in sides]
        if not away or not right:
            self.restore()
        elif self.borrowed not in right:
            self.borrowed = right[0]
            set_option("@mw_borrowed", self.borrowed)
        if self.borrowed:
            self.show_sides()           # 前の一覧が、並べている途中で止められた分

    def show(self, pane_id: str, enter: bool = False) -> None:
        """pane_id のペインを右に出す。空文字なら何も借りない。enter なら、入れ替えと同じ送信で中へも入る(入れたかは focus で分かる)。"""
        self.entered = False
        if not self.ready() or pane_id == self.borrowed:
            return
        if self.swap(pane_id, enter):
            return
        self.restore()
        if pane_id and send([*self.arriving, ("swap-pane", "-d", "-s", pane_id, "-t", self.placeholder)]):
            self.borrowed = pane_id
            set_option("@mw_borrowed", pane_id)
            self.show_sides()

    def swap(self, pane_id: str, enter: bool = False) -> bool:
        """隣のペインが関わらない入れ替えを、1回の読み取りと1回の送信で行う。

        行えなければ偽を返す。そのとき borrowed は実際の配置に合っていて、続きは show が1つずつ行う。
        """
        homes, sizes, ui, beside = {}, {}, "", False
        fmt = "#{pane_id}\t#{session_name}\t#{@mw_owner}\t#{@mw_ui}\t" + SIZE_FORMAT
        for line in tmux("list-panes", "-a", "-F", fmt).splitlines():
            pane, session, owner, manager_ui, size = (line.split("\t", 4) + [""] * 4)[:5]
            beside = beside or bool(owner) and (session == MANAGER or owner == pane_id)
            homes[pane], sizes[pane] = session, size
            if session == MANAGER:
                ui = manager_ui
        frame = frame_of(sizes.get(self.ui, ""))
        self.arriving = size_steps(pane_id, sizes.get(pane_id, ""), frame)
        if beside:
            return False
        if ui != self.ui or self.placeholder not in homes:
            return False
        away = homes[self.placeholder] != MANAGER
        if away and homes.get(self.borrowed) != MANAGER:
            self.take_over()        # 借りたペインが終わったか、前の送信の結果を読めなかった
            return self.borrowed == pane_id
        if pane_id and homes.get(pane_id, MANAGER) == MANAGER:
            return False
        steps = [*size_steps(self.placeholder, sizes[self.placeholder], frame),
                 ("swap-pane", "-d", "-s", self.borrowed, "-t", self.placeholder)] if away else []
        # 途中で失敗すると、tmux は残りを行わない。どこで止まっても記録が合うよう、入れ替えるたびに書く
        steps.append(("set-option", "-t", "=" + MANAGER + ":", "@mw_borrowed", ""))
        if pane_id:
            steps += [*self.arriving, ("swap-pane", "-d", "-s", pane_id, "-t", self.placeholder),
                      ("set-option", "-t", "=" + MANAGER + ":", "@mw_borrowed", pane_id)]
        if enter:
            steps.append(("select-pane", "-t", pane_id))
        if send(steps):
            self.borrowed, self.entered = pane_id, enter
            return True
        self.take_over()            # どこまで進んだかは、ペインの居場所で決める
        return self.borrowed == pane_id

    def hide_sides(self) -> None:
        """右に並んでいる隣のペインを裏へ移す。戻すときのために、並びと配置を会話のペインに書いておく。"""
        alive, sides = side_panes()
        shown = [k for k, s in sides.items() if s.session == MANAGER]
        if not shown:
            return
        if self.borrowed in alive:
            layout = tmux("display-message", "-p", "-t", self.ui, "#{window_layout}").strip()     # 一覧が落ちていれば空
            tmux("set-option", "-p", "-t", self.borrowed, "@mw_layout", ",".join(self.order()) + "|" + layout)
        for pane_id in shown:
            if sides[pane_id].owner in alive:
                put_away(pane_id)
            else:
                tmux("kill-pane", "-t", pane_id)      # 会話が終わっている
        self.moved = True

    def order(self) -> list:
        """右に並んでいるペインの ID を、tmux の中の並びの順に。"""
        return [p for p in tmux("list-panes", "-t", self.borrowed, "-F", "#{pane_id}").split() if p != self.ui]

    def show_sides(self) -> None:
        """借りた会話の隣のペインを裏から戻し、前と同じ配置に並べる。"""
        sides = side_panes()[1]
        hidden = {k: s for k, s in sides.items() if s.owner == self.borrowed and s.session != MANAGER}
        if not hidden:
            return
        saved, _, layout = tmux("display-message", "-p", "-t", self.borrowed, "#{@mw_layout}").strip().partition("|")
        order = saved.split(",")
        at = order.index(self.borrowed) if self.borrowed in order else 0
        before = [p for p in order[:at] if p in hidden]
        after = [p for p in order[at:] if p in hidden]
        after += [p for p in hidden if p not in before + after]
        # 並びの順が前と同じなら、配置の文字列をそのまま当てられる。新しいペインは会話のすぐ隣に入るので、後ろのものから入れる
        for pane_id in before:
            tmux("join-pane", "-d", "-b", hidden[pane_id].flag or "-h", "-s", pane_id, "-t", self.borrowed)
        for pane_id in reversed(after):
            tmux("join-pane", "-d", hidden[pane_id].flag or "-h", "-s", pane_id, "-t", self.borrowed)
        if layout and self.order() == order:
            tmux("select-layout", "-t", self.ui, layout)
        self.moved = True

    def open_side(self, kind: str, flag: str, folder: str, title: str, command=()) -> str:
        """借りている会話の隣にペインを開いて、その中へ入る。command が無ければシェル。flag が空なら、会話の形から向きを決める。"""
        if not flag:
            size = tmux("display-message", "-p", "-t", self.borrowed, "#{pane_width} #{pane_height}").split()
            flag = "-v" if len(size) == 2 and int(size[1]) * 1.5 > int(size[0]) else "-h"
        pane_id = tmux("split-window", flag, "-t", self.borrowed, "-c", folder, "-P", "-F", "#{pane_id}", *command).strip()
        if pane_id:
            mark_side(pane_id, self.borrowed, kind, flag, title)
        return pane_id

    def focus(self) -> bool:
        entered, self.entered = self.entered, False
        return bool(self.borrowed) and (entered or tmux_ok("select-pane", "-t", self.borrowed))

    def focused(self, again: bool = True) -> bool:
        """利用者がいま右にいるか。会話の隣のペインにいるときも含む。again が偽なら、いままとめて読んだ答えを使う。"""
        if not self.borrowed:
            return False
        where = ("display-message", "-p", "-t", "=" + MANAGER + ":", "#{pane_id} #{@mw_owner}")
        if again:
            reads.forget(where)
        active = tmux(*where).split()
        return self.borrowed in active

    def leave_placeholder(self) -> None:
        """何も借りていないのに利用者が置き場にいたら、一覧へ戻す。

        swap-pane で置き場を右に戻しても、フォーカスは右に残る。置き場はキーを受け取っても何もしない。
        """
        if not self.ready() or self.borrowed:
            return
        where = ("display-message", "-p", "-t", "=" + MANAGER + ":", "#{pane_id}")
        reads.forget(where)
        if tmux(*where).strip() == self.placeholder:
            tmux("select-pane", "-t", self.ui)


def apply_layout(ui: str, last=None):
    """ウィンドウの幅に合わせて、左のペインの幅を決め直す。幅が変わったときだけ動かす。"""
    out = tmux("display-message", "-p", "-t", "=" + MANAGER + ":", "#{window_width}").strip()
    try:
        width = int(out)
    except ValueError:
        return last
    if width != last and ui:
        tmux("resize-pane", "-t", ui, "-x", str(data.list_width(width)))
    return width


def setup_window(ui: str) -> list:
    """各ペインの上の枠に名前を出し、右から一覧へ戻るキー(BACK_KEY)を割り当てるコマンドの並び。

    キーは管理用のセッションの中でだけ一覧へ移り、ほかのセッションではそのまま届く。
    """
    steps = []
    step = lambda *args: steps.append(args)
    target = "=" + MANAGER + ":"
    # 一覧と隣のペインは、ペインに付けた名前を出す。ペイン ID で見分けると、枠の書式では % が時刻の書式になって比べられない
    step("set-option", "-p", "-t", ui, "@mw_title", "LIST / NOTE")
    step("set-option", "-pu", "-t", ui, "@mw_editing")          # 前の一覧が、エディタを開いたまま終わった分
    # 一覧がコピーモードに入ると、抜けるまでキーが一覧に届かない。ホイールやドラッグで入っても、すぐ抜ける
    step("set-hook", "-p", "-t", ui, "pane-mode-changed",
         "if-shell -F -t %s '#{pane_in_mode}' 'send-keys -X -t %s cancel'" % (ui, ui))
    fmt = " #{?#{@mw_title},#{@mw_title},SESSION   C-j/C-k: next/prev project   back to list: %s} " % BACK_KEY
    step("set-option", "-w", "-t", target, "pane-border-status", "top")
    step("set-option", "-w", "-t", target, "pane-border-format", fmt)
    step("bind-key", "-n", BACK_KEY, "if-shell", "-F", "#{==:#{session_name},%s}" % MANAGER,
         "select-pane -t %s" % ui, "send-keys %s" % BACK_KEY)
    # 隣の Project へ。どのペインにいても一覧のプログラムへ届け、そこで切り替える
    # C-j は端末の中では Enter と同じ文字になるので、一覧へは別のキーに置き換えて届ける
    for key in OLD_SWITCH_KEYS:
        step("unbind-key", "-n", key)
    for key, sent in SWITCH_KEYS:
        step("bind-key", "-n", key, "if-shell", "-F", "#{==:#{session_name},%s}" % MANAGER,
             "send-keys -t %s %s" % (ui, sent), "send-keys %s" % key)
    return steps


def bind_prefix(ui: str, last=None, first=()):
    """管理画面の中で、利用者の prefix の後に効くキーを、決めたものだけにする。外では prefix t で tig を開く。

    管理用のセッションは prefix を持たず、利用者の prefix のキーを root の表で受けて、専用の表(KEY_TABLE)へ移る。
    いまの状態を返す。last(前に返したもの)と同じなら何もしない。利用者が ~/.tmux.conf を読み直して変わっていれば、入れ直す。
    first は、先に行うコマンドの並び。
    """
    def state():
        prefixes = [tmux("show-options", "-gv", name).strip() for name in ("prefix", "prefix2")]
        keys = [line for line in tmux("list-keys").splitlines()
                if re.search(r"-T %s\b|^bind-key\s+(-r\s+)?-T prefix\s+t\s" % KEY_TABLE, line)]
        return [p for p in prefixes if p not in ("", "None")], keys
    now = state()
    if now == last or not now[0]:
        send_all(first)
        return last
    unwrap_old_keys()
    steps = [*first]
    step = lambda *args: steps.append(args)
    for key in OPEN_KEYS:
        # 一覧のペインで Note のエディタを開いている間は、一覧へのキーがエディタに届いてしまうので送らない
        step("bind-key", "-T", KEY_TABLE, key, "if-shell", "-F", "-t", ui, "#{@mw_editing}",
             "display-message -d %d 'Editing a note in the list pane. Close the editor first'" % NOTICE_MS,
             "set-option -aF -t '=%s:' @mw_request ' %s:#{pane_id}' ; send-keys -t %s %s" % (MANAGER, key, ui, OPEN_SENT))
    for key, side in (("h", "-L"), ("j", "-D"), ("k", "-U"), ("l", "-R")):
        step("bind-key", "-T", KEY_TABLE, key, "select-pane", side)
    step("bind-key", "-T", KEY_TABLE, "q", "if-shell", "-F", "#{@mw_owner}", "kill-pane")
    step("bind-key", "-T", KEY_TABLE, "[", "if-shell", "-F", "#{!=:#{pane_id},%s}" % ui, "copy-mode")
    # 割り当ての無いキーは root の表に落ちて、ペインに届く。すべて受けて捨てる
    # マウスの移動も Any に来る(名前では割り当てられない)。捨てたうえで、次のキーまで待つ。mouse_x は境界の上で空になる
    step("bind-key", "-T", KEY_TABLE, "Any", "if-shell", "-F", "#{mouse_pane}", "switch-client -T %s" % KEY_TABLE, "")
    for key in ("WheelUpPane", "WheelDownPane"):
        step("bind-key", "-T", KEY_TABLE, key, "switch-client", "-T", KEY_TABLE)
    for line in now[1]:                       # 利用者が prefix を変えた後の、前のキー
        m = re.match(r"bind-key\s+(?:-r\s+)?-T root\s+(\S+)\s", line)
        if m and m[1] not in now[0]:
            step("unbind-key", "-n", m[1])
    for key in now[0]:
        step("bind-key", "-n", key, "if-shell", "-F", "#{==:#{session_name},%s}" % MANAGER,
             "switch-client -T %s" % KEY_TABLE, "send-keys %s" % key)
    for name in ("prefix", "prefix2"):
        step("set-option", "-t", "=" + MANAGER + ":", name, "None")
    split = 'split-window %%s -c "#{pane_current_path}" %s status' % shlex.quote(shutil.which("tig") or "tig")
    step("bind-key", "-T", "prefix", "t", "if-shell",
         "git -C #{q:pane_current_path} rev-parse --show-toplevel >/dev/null 2>&1",
         'if-shell -F "#{e|>:#{e|*:#{pane_height},3},#{e|*:#{pane_width},2}}" { %s } { %s }' % (split % "-v", split % "-h"),
         'display-message "Not a git repository"')
    send_all(steps)
    with reads.together("bound"):
        return state()


def unwrap_old_keys() -> None:
    """試用した前の版は、prefix の表の t / e / s / v を包み、元の割り当てを @mw_key_<キー> に残した。元へ戻す。"""
    for key in OPEN_KEYS:
        saved = tmux("show-options", "-gqv", "@mw_key_" + key).strip()
        if saved:
            repeat, command = json.loads(saved)
            if command:
                # コマンドの並びを文字のまま渡せる形。if-shell は、中の #{...} を展開しない
                tmux("if-shell", "-F", "1", "bind-key %s -T prefix %s { %s }" % ("-r" if repeat else "", key, command))
            else:
                tmux("unbind-key", "-T", "prefix", key)
            tmux("set-option", "-gu", "@mw_key_" + key)


def notify(text: str) -> None:
    """管理画面を映している端末の、一番下の行に知らせを出す。右を見ている利用者の目に入るように。"""
    for client in tmux("list-clients", "-t", "=" + MANAGER, "-F", "#{client_name}").splitlines():
        tmux("display-message", "-d", str(NOTICE_MS), "-c", client, "-l", text)     # -l: # や % も文字のまま出す


def take_requests() -> list:
    """押された OPEN_KEYS と、そのとき居たペイン。読んだら消す。"""
    requests = [tuple(r.split(":", 1)) for r in option("@mw_request").split() if ":" in r]
    if requests:
        tmux("set-option", "-u", "-t", "=" + MANAGER + ":", "@mw_request")
    return requests


def manager_visible() -> bool:
    """管理用のセッションが、いずれかの端末に映っているか。"""
    out = tmux("display-message", "-p", "-t", "=" + MANAGER + ":", "#{session_attached}").strip()
    return out not in ("", "0")


def list_panes(slot=None) -> list:
    """管理用のセッションを除き、借りているペインを元の場所にあるものとして並べたペインの一覧。"""
    if slot is None or not slot.ready():
        return data.home_view(raw_panes(), MANAGER)
    return data.home_view(raw_panes(), MANAGER, slot.borrowed, slot.placeholder)


# ---------- Claude Code のセッション ----------

def resume_command(session_id: str, project=None, cwd: str = "") -> str:
    """終了したセッションを再開するコマンド。Project の範囲のうち cwd の外にあるディレクトリを --add-dir で渡す。"""
    return ("claude --resume " + shlex.quote(session_id)
            + "".join(" " + shlex.quote(a) for a in data.guide_args()) + data.add_dir_args(project, cwd))


def is_claude_process(pid: int) -> bool:
    """pid が使い回されて別のプロセスになっていないかを確かめる。"""
    if not pid:
        return False
    try:
        out = subprocess.run(["ps", "-o", "comm=", "-p", str(pid)],
                             capture_output=True, text=True, timeout=5)
    except (OSError, subprocess.SubprocessError):
        return False
    return os.path.basename(out.stdout.strip()) == "claude"


def starts_codex(project) -> bool:
    """Project の親の製品の設定(orchestrator の provider)が Codex か。"""
    return project is not None and project.orchestrator.get("provider") == "codex"


def default_product(project) -> str:
    """n の問いで、Enter で選ばれるもの。"""
    return "codex" if starts_codex(project) else "claude"


def codex_default(project) -> str:
    """Project で新しく始める Codex の会話のモデル。指定が無ければ空。"""
    return str(project.orchestrator.get("model") or "") if starts_codex(project) else ""


def codex_command(project, cwd: str = "", thread_id: str = "", prompt: str = "", model: str = "") -> str:
    """Project で Codex CLI を起動するコマンド。thread_id があれば、その会話を再開する。prompt は最初の発言として渡す。

    新しい会話のモデルは orchestrator の model。default_model は Claude Code のものなので使わない。
    共有のデーモンがまだ持っている会話は、-c を付けると読むだけになるので、何も付けずにデーモンにつなぐ。
    """
    if thread_id and codex_threads.shared(thread_id):
        return shlex.join(["codex", "resume", thread_id])
    model = model or ("" if thread_id else codex_default(project))
    name, *options = codex.parent_argv(thread_id, model)
    return shlex.join([name, *([prompt] if prompt else []), *options])


def unnamed(row) -> bool:
    """ID の先頭しか分からない、始まったばかりの Codex の会話か。"""
    return row.provider == "codex" and len(row.session_id) < 36


def codex_process(pane_id: str) -> int:
    """ペインの前面で動いている Codex CLI の pid。1つに決まらなければ 0。"""
    tty = tmux("display-message", "-p", "-t", pane_id, "#{pane_tty}").strip() if pane_id else ""
    if not tty.startswith("/dev/"):
        return 0
    try:
        out = subprocess.run(["ps", "-t", tty[len("/dev/"):], "-o", "pid=,pgid=,tpgid=,comm="],
                             capture_output=True, text=True, timeout=5)
    except (OSError, subprocess.SubprocessError):
        return 0
    rows = [line.split(None, 3) for line in out.stdout.splitlines()]
    found = [int(r[0]) for r in rows if len(r) == 4 and r[1] == r[2] and os.path.basename(r[3].strip()) == "codex"]
    return found[0] if len(found) == 1 else 0


def open_desktop(thread_id: str) -> bool:
    """Codex Desktop で、その会話を開く。"""
    try:
        return subprocess.run(["open", "codex://threads/" + thread_id], capture_output=True, timeout=5).returncode == 0
    except (OSError, subprocess.SubprocessError):
        return False


def close_session(row) -> bool:
    """セッションのプロセスに終了シグナルを送る。"""
    if row.provider == "codex":
        row.pid = codex_process(row.pane) if row.pane else codex_threads.owner(row.session_id)
        if not row.pid:
            return False
    elif not is_claude_process(row.pid):
        return False
    if row.pane:
        mark_pane(row.pane, "started", "closing")
    try:
        os.kill(row.pid, signal.SIGTERM)
    except OSError:
        return False
    return True


def wait_exit(pids, seconds: float = 2.0) -> None:
    """終了シグナルを送った Claude Code が後始末を終えるのを少し待つ。"""
    end = time.time() + seconds
    while time.time() < end and any(data.pid_alive(p) for p in pids):
        time.sleep(0.1)


def end_session(row, *seconds) -> bool:
    """セッションを閉じ、後始末を終えるのを待つ(秒数は wait_exit)。閉じられなければ偽。"""
    if not close_session(row):
        return False
    wait_exit([row.pid], *seconds)
    return True


def edit_note(stdscr, row) -> None:
    path = data.ensure_note(row.session_id, row.cwd)
    editor = shlex.split(os.environ.get("EDITOR") or "vim")
    curses.def_prog_mode()
    curses.endwin()
    try:
        subprocess.call(editor + [str(path)])
    finally:
        curses.reset_prog_mode()
        stdscr.clear()
        stdscr.refresh()


# ---------- 左のペイン: 一覧(LIST)と md(NOTE) ----------

# 新しい Project の入力欄の項目。(名前, 空のときに出す案内)
ADD_FIELDS = (("", "Folder path"),
              ("Name", "Defaults to the folder name"),
              ("Description", "Optional"),
              ("Model", "Optional, used by n"))
F_PATH, F_NAME, F_DESC, F_MODEL = range(len(ADD_FIELDS))
# 値の並びではその後ろに、Project に含めるディレクトリを1行に1つずつ並べる。最後の行はいつも空(そこに打つと、また下に空の行が足される)
F_DIRS = len(ADD_FIELDS)


def field_order(values) -> list:
    """入力欄を画面に並べる順(項目の番号)。名前 → メインフォルダ → サブフォルダ → 説明 → モデル。"""
    return [F_NAME, F_PATH, *range(F_DIRS, len(values)), F_DESC, F_MODEL]


NO_NOTE = "No note yet. Press e to create and edit it."
NO_SESSIONS = "No sessions here. Press n to start Claude Code or Codex."


JOB = "mw-job-"         # Worker を動かす tmux セッションの名前の先頭(workers.launch が付ける)


def arrange(rows, panes, projects, keep=None, all_ended=False, plain=False, settle=None):
    """一覧の行を組み立てる。(行の並び, 残した rows, dashboard の結果, Worker のペイン ID の集合, エラー) を返す。
    settle は、見つけた Codex の会話の行を、Project に振り分ける前に渡す関数。

    Worker のペインと会話は、担当の行としてだけ出す。普通のセッションやペインとしては出さない。
    """
    sides = side_panes()[1]        # 会話の隣に開いたペイン。行にしない
    everywhere, everyone = panes, rows
    panes = [p for p in panes if p.pane_id not in sides]
    rows = [r for r in rows if r.pane not in sides]
    managed, parents, unread, delegating, talks, past, titles, error = {}, {}, {}, set(), set(), {}, {}, ""
    try:
        if (store.state_dir() / "workflow.db").is_file():
            with closing(store.connect()) as db:
                talks = {r[0] for r in db.execute("SELECT provider_id FROM workers WHERE provider_id IS NOT NULL")}
                managed, parents, unread, delegating = sessions.dashboard(db, projects, rows)
                past, titles = sessions.launchers(db, projects), handoffs.titles(db)
    except (OSError, sqlite3.Error, store.Error) as exc:
        error = str(exc)
    try:
        served = servers.shown(projects)
    except (OSError, sqlite3.Error, store.Error) as exc:
        served, error = [], error or str(exc)
    opened = {r.session_id for r in everyone if r.state != "ended"} | {sid for sid, v in parents.items() if v.get("pane")}
    tasks = {}
    launched = [(k, v) for k, v in managed.items() if v["role"] == "worker"]
    for pane_id, v in sorted(launched, key=lambda e: e[1].get("created_at") or ""):
        # 終わったもの(成功・失敗・取り消し・中断)は all_ended のときだけ出す。状態の分からないものと返事待ちは含めない
        finished = v["state"] not in workers.ACTIVE + ("waiting_input",)
        if finished and not all_ended:
            continue
        tasks[pane_id] = data.Task(" ".join((v.get("title") or "").split()) or v["id"][:8], v["state"], finished,
                                   v["project"], v.get("parent_session") or "")
    jobs = {k for k, _ in launched} | {p.pane_id for p in panes if p.session.startswith(JOB)}
    rows = [r for r in rows if r.pane in tasks or not (r.pane in jobs or r.session_id in talks)]
    keep = dict(keep or {}, **{k: v["project"] for k, v in managed.items()})
    panes = [p for p in panes if p.pane_id not in jobs]
    live = {key for r in rows if r.state != "ended" for key in (r.pane, r.session_id)}
    # 隣のペインと Worker のペインも渡し、そこにある会話を、ペインの無い会話と取り違えないようにする
    found, ids, gone = codex_threads.load([p for p in everywhere if p.pane_id not in live], delegating,
                                          {r.session_id for r in rows if r.has_note}, all_ended)
    # 閉じた親への質問は、ほかの終わった担当と同じに扱う。DB の状態は変えないので、親を開き直せばまた返事待ちで出る
    for pane_id, task in list(tasks.items()):
        if task.state != "waiting_input" or not task.parent or task.parent in opened:
            continue
        if task.parent in gone or not codex_threads.is_ours(task.parent, ids) and data.known_closed(task.parent):
            if all_ended:
                task.state, task.finished = "succeeded", True
            else:
                del tasks[pane_id]
    rows = [r for r in rows if r.pane in tasks or r.pane not in jobs]
    found = [r for r in found if r.pane not in sides and r.pane not in jobs and r.session_id not in talks]
    for row in found:
        if not row.purpose:
            row.name = titles.get(row.session_id) or row.name
    rows = data.add_codex(rows, found, lambda sid: codex_threads.is_ours(sid, ids))
    if settle is not None:
        settle(found)
    for row in found:
        if row.pane in managed:        # 親として開いた会話は、cwd に関わらず、開いた Project に出す
            row.project = managed[row.pane]["project"]
        if row.desktop and data.is_placeless(row.cwd, projects):
            row.launched = past.get(row.session_id, "")
    items = data.build_items(panes, rows, projects, keep, all_ended, plain, tasks, served)
    return items, rows, (managed, parents, unread), jobs, error


def put(win, y, x, text, attr=0):
    h, w = win.getmaxyx()
    if y < 0 or y >= h or x >= w:
        return
    try:
        win.addstr(y, x, data.clip(text, w - x - 1), attr)
    except curses.error:
        pass


# 一覧を入れ替えても引き継ぐもの(Screen の属性の名前)。@mw_view に JSON で置く
KEPT = ("ws", "level", "back_level", "inner", "homes", "pending", "all_ended", "plain")
# 一覧の読み取り(Screen.gather)の答えのうち、そのまま画面に入れるもの(Screen の属性の名前)
GATHERED = ("rows", "projects", "homes", "pending", "codex_started", "started", "managed", "parents", "unread", "jobs", "groups")


class Reading(threading.Thread):
    """見直しに使う読み取りを、裏で1回行う。画面の写し seen だけを変え、画面と右のペインには触らない。"""

    gate = threading.Lock()        # 一覧の読み取りを、同時に1つだけにする

    def __init__(self, seen, full: bool):
        super().__init__(daemon=True)
        self.seen, self.full, self.turn = seen, full, seen.turn
        self.name = "reload" if full else "tick"
        self.answers, self.found, self.error = {}, None, ""

    def run(self):
        try:
            self.answers = reads.fetch(self.name)      # 知らせを見た後に一覧を読むので、知らせと行の状態が合う
            if self.full:
                with self.gate, reads.together("list"):
                    if raw_panes():                    # この画面のペインがあるので、空なら tmux を読めていない
                        self.found = self.seen.gather()
        except Exception as exc:                       # 前の一覧を出したまま、次の見直しで読み直す
            self.error = str(exc) or type(exc).__name__


def identity(item):
    """操作の途中で key が変わっても(ペインの会話が終わったときなど)、同じ行と分かるもの。"""
    return item and (item.row.session_id if item.row is not None else item.key)


class Work(threading.Thread):
    """入力のスレッドを止めないよう、裏で行う処理。終わったら、入力のスレッドが done に答えを渡す(Screen.collect)。"""

    def __init__(self, action, done):
        super().__init__(daemon=True)
        self.action, self.done, self.result, self.error = action, done, None, ""
        self.start()

    def run(self):
        try:
            self.result = self.action()
        except Exception as exc:
            self.error = str(exc) or type(exc).__name__


class Screen:
    """上に Project とその中のセッションの一覧(LIST)、下に選んだセッションの md(NOTE)。

    操作している場所(level)は3つあり、同じキーが場所ごとの意味を持つ。
      PROJECTS : Project の一覧。Enter で中へ、q で離れる
      SESSIONS : 1つの Project の中のセッション。Enter で右へ、q で戻る
      PANE     : 右の本物のセッション。利用者はそのペインの中にいる

    右に出すペインと NOTE に出す md は、どちらも current() の行から決まる。
    """

    def __init__(self, stdscr):
        self.scr = stdscr
        self.slot = Slot()
        self.projects = []     # projects.json の Project
        self.warned = []       # 直前に読んだときの projects.json の警告
        self.groups = []       # (Project の行, 中の行の並び)
        self.rows = []
        self.managed, self.parents, self.unread = {}, {}, {}
        self.jobs = set()      # Worker のペイン ID。一覧から選ばず、右にも出さない
        self.level = PROJECTS
        self.ws = None         # 選んでいる Project の名前
        self.inner = {}        # Project の名前 → その中で選んでいる行の key
        self.homes = {}        # この画面で作ったペインの ID → Project の名前。Claude Code が無くても一覧に出す
        self.all_ended = False # 終了済みをすべて出す(偽なら Project ごとに直近の数件)
        self.plain = False     # Claude Code の無いペインも出す
        self.starter = None    # n で起動するものを選んでいる間の Project の行
        self.picker = None     # ディレクトリを選んでいる間の (場所の名前, [(表示名, パス)], 選んだパスを受け取る関数)
        self.chooser = None    # vim で開くファイルを選んでいる間の [題, 名前の並び, 選んだ番号を受け取る関数, 選んでいる番号]
        self.side_of = ""      # 隣のペインを開こうとしている会話のペイン
        self.asked_inside = False      # chooser を出したとき、利用者は右にいた
        self.over = set()      # 直前に見たとき、Claude Code が終わっていたペイン
        self.bound = None      # 直前に見た、prefix とその後のキーの割り当て
        self.prefix = "prefix"
        self.mover = None      # セッションを移す先を選んでいる間の (行の key, Row, その時点の Project の並び)
        self.modeler = None    # f / R でモデルを選んでいる間の ("fork" / "rotate", Row, Project の名前, Project)
        self.started = set()   # Claude Code が動いているのを見たペイン
        self.codex_started = set()     # そのうち、Codex の会話の行があったペイン
        self.pending = {}      # f / R で作ったペインの ID → Project の名前。cwd だけではその Project に入らないもの
        self.adder = None      # 新しい Project を足している間の [段階("path" / "name"), 打ち込んだ文, 決まったパス]
        self.top = 0
        self.note_top = 0     # NOTE の何行目から出しているか
        self.note_h = 1        # NOTE の行数(直前に描いたとき)
        self.note_ident = None # NOTE に出している対象。変わったら先頭から出し直す
        self.message = ""
        self.confirm = None    # 閉じる・止める・起動し直す確認中の対象
        self.restarting = False        # server の確認が、止める(x)ではなく起動し直す(R)のもの
        self.ticks = 0
        self.turn = 0          # キー入力と読み直しの回数。裏で読んでいる間に変わったら、その答えは古い
        self.reading = None    # 裏で始めた読み取り(Reading)。答えを使うまで持つ
        self.due = False       # 次の読み取りで、間隔を待たずに一覧を読む
        self.work = None       # 右のペインか一覧を扱う裏の処理(Work)。同時に1つだけで、動いている間、slot はこの処理のもの
        self.task = None       # 閉じる・移す・server の操作(Work)。右のペインには触らないので、work と並んで動ける
        self.op = None         # 操作が済んで一覧に出るまでの、その行(identity)
        self.entering = False  # 操作が済んだら、右の中へ入る(R と、片付けた worktree を戻してからの起動)
        self.next = None       # 操作の終わった後、work が空いたら行うこと
        self.later = []        # 次の裏の処理で行う、tmux への書き込み
        self.heard = []        # まだ出していない、server の知らせ
        self.held = []         # 裏の処理が済むまで待たせているキー。[キー, 効くはずの行(aim)]。先頭より後ろは、前のキーが済むまで行が決まらず空
        self.awaited = False   # h / a で出す行を変え、新しい一覧がまだ出ていない
        self.moved = False     # 選んでいる行を移した後、まだ右を切り替えていない
        self.window_size = None
        self.inside = False    # 利用者が右のペインの中にいる
        self.back_level = SESSIONS
        self.labelled = False
        self.loading = False   # 起動の途中で、まだ一覧を読んでいない
        self.fresh = False     # take_over が一覧を読んだばかり
        self.saved = ""        # 直前に @mw_view へ書いた内容

    # --- 一覧の入れ替え ---

    def view(self) -> str:
        return json.dumps({name: getattr(self, name) for name in KEPT})

    def recall(self) -> bool:
        """前の一覧が書いたものを読み込む。無いか、読めなければ偽。"""
        try:
            view = json.loads(option("@mw_view"))
            inner = {name: tuple(key) for name, key in view["inner"].items()}
            if not isinstance(view["ws"], (str, type(None))) or any(
                    type(view[name]) is not type(getattr(self, name)) for name in KEPT if name != "ws"):
                return False
        except (ValueError, KeyError, TypeError, AttributeError):
            return False
        for name in KEPT:
            setattr(self, name, view[name])
        self.inner = inner
        self.saved = self.view()
        return True

    def take_over(self) -> None:
        """前の一覧の続きから始める。右に出しているペインと利用者の居場所は、いまの画面に合わせる。"""
        self.slot.take_over()
        known = self.recall()
        if self.slot.ready():
            self.label(self.slot.ui)      # 画面が出た時点で C-q などが効くよう、描く前に割り当てる
        self.loading = True
        self.draw()                       # 一覧を読む前に画面を出す。ここから押したキーは、run が読むまで端末に残る
        with reads.together("list"):
            self.reload()
        self.fresh = True
        inside = self.slot.focused()
        borrowed = self.slot.borrowed
        self.leave_workers()
        if borrowed in self.jobs:
            # 前の版が Worker のペインを出していた。元の場所へ戻し、右に居た利用者は一覧へ移す
            if inside or not known:
                self.select_parent_of(borrowed)
                self.level = SESSIONS
            self.slot.restore()
            self.slot.leave_placeholder()
            inside = self.fresh = False
        elif borrowed and (inside or not known) and self.target_pane() != borrowed:
            self.select_borrowed()
        elif borrowed and not known:
            self.level = SESSIONS
        if inside:
            self.level, self.inside = PANE, True
        elif self.level == PANE:
            self.level = self.back_level
        if self.level == SESSIONS and self.current() is None:
            self.level = PROJECTS             # 担当の行だけの Project には、選べる行が無い

    def leave_workers(self) -> None:
        """前の版が覚えていた選択から、Worker の行を外す。親の行に移り、親が居なければ既定の行に任せる。"""
        here = self.ws
        for name, key in list(self.inner.items()):
            if key[0] != "pane" or key[1] not in self.jobs:
                continue
            del self.inner[name]
            if name == here:
                self.select_parent_of(key[1])
            else:
                group, row = self.parent_row(key[1])
                if group == name:
                    self.inner[name] = row

    def parent_row(self, pane_id: str):
        """Worker を起動した親の行の (Project の名前, key)。一覧に居なければ (None, None)。"""
        parent = self.managed.get(pane_id, {}).get("parent_session")
        return next(((g.group, c.key) for g, children in self.groups for c in children
                     if parent and c.kind == "session" and c.row.session_id == parent), (None, None))

    def select_parent_of(self, pane_id: str) -> None:
        """Worker の親の行を選ぶ。親が居なければ、Worker の Project の既定の行にする。"""
        group, key = self.parent_row(pane_id)
        if group is not None:
            self.ws, self.inner[group] = group, key
        elif self.group(self.managed.get(pane_id, {}).get("project"))[0] is not None:
            self.ws = self.managed[pane_id]["project"]
            self.inner.pop(self.ws, None)

    def pane_row(self, pane_id: str, name=None):
        """ペインに居る行の (Project の名前, key)。会話が2つ以上居れば、ID が最小のもの。無ければ (None, None)。

        name を渡すと、その Project の中だけで探す。
        """
        found = [(c.row.session_id if c.row is not None else "", g.group, c.key) for g, children in self.groups
                 for c in children if name in (None, g.group) and c.selectable
                 and c.pane is not None and c.pane.pane_id == pane_id]
        return min(found)[1:] if found else (None, None)

    def select_borrowed(self) -> None:
        """右に出しているペインの行を選ぶ。一覧に出ないペインなら、出るようにする。"""
        pane_id = self.slot.borrowed
        group, key = self.pane_row(pane_id)
        if group is None:
            pane = next((p for p in list_panes(self.slot) if p.pane_id == pane_id), None)
            if pane is None:
                return
            # 一覧から作った窓なら、置いてある tmux セッションの名前で Project が分かる。ほかは作業ディレクトリで決める
            home = next((p for p in self.projects if data.tmux_session_name(p.name) == pane.session), None)
            home = home or data.match_project(pane.path, self.projects)
            group, key = home.name if home is not None else data.OTHER, ("pane", pane_id)
            self.homes[pane_id] = group
        self.ws, self.level = group, SESSIONS
        self.inner[group] = key
        self.reload()

    # --- データ ---

    def reload(self):
        self.turn += 1
        with Reading.gate:
            found = self.snapshot().gather()
        self.accept(found)

    def refresh(self) -> None:
        """一覧の読み直しを裏に頼む。答えは tick が画面に入れる。続けて新しい一覧を使うなら、reload で待つ。"""
        self.turn += 1
        self.due = True

    def read_ahead(self) -> None:
        """見直しの読み取りを裏で始める。動いているか、使える答えが残っていれば始めない。"""
        if self.work is not None:
            return             # 右のペインを動かしている間に読むと、借りているペインの居場所を取り違える
        if self.reading is None or not self.reading.is_alive() and self.reading.turn != self.turn:
            self.reading = Reading(self.snapshot(), self.due or self.ticks + 1 >= RELOAD_TICKS)
            self.reading.start()

    # --- 裏の処理 ---

    def begin(self, action, done) -> None:
        """右のペインか一覧を扱う処理を、裏で始める。action は画面の写しを受け取り、画面には触らない。"""
        seen = self.snapshot()
        seen.slot, seen.due, seen.heard = self.slot, False, []
        self.work = Work(lambda: action(seen), lambda result: (self.merge(seen), done(result)))

    def merge(self, seen) -> None:
        for name in ("window_size", "labelled", "bound", "prefix", "homes"):
            setattr(self, name, getattr(seen, name))
        self.heard += seen.heard
        if seen.due:
            self.refresh()

    def collect(self) -> None:
        """終わった裏の処理の答えを、画面に入れる。"""
        for name in ("work", "task"):
            work = getattr(self, name)
            if work is None or work.is_alive():
                continue
            setattr(self, name, None)
            if work.error:
                self.message = work.error
                self.due = True
                if name == "task" or self.task is None and self.next is None:
                    self.op, self.entering = None, False
            else:
                work.done(work.result)
        if self.next is not None and self.work is None:
            following, self.next = self.next, None
            following()

    def perform(self, row, action, done, entering: bool = False) -> None:
        """行 row(identity)への操作 action を裏で行う。済んだら、work の空いたところで done(答え) を呼ぶ。"""
        self.op, self.entering = row, entering
        self.task = Work(action, lambda result: setattr(self, "next", lambda: done(result)))

    def renew(self, done, action=lambda seen: None) -> None:
        """操作の後の一覧を裏で読み、画面に入れてから done(action の答え, その間に行を移していないか) を呼ぶ。

        action は、読む前に行う右のペインの操作。
        """
        self.turn += 1
        here = self.choice()

        def read(seen):
            result = action(seen)
            with Reading.gate, reads.together("list"):
                return result, seen.gather() if raw_panes() else None

        def show(answer):
            result, found = answer
            self.op, still = None, here == self.choice()
            if found is None:
                self.due = True
            else:
                self.accept(found)
                if (found.all_ended, found.plain) == (self.all_ended, self.plain):     # その間に h / a を押していれば、読み直す
                    self.due = self.awaited = False
            done(result, still)
        self.begin(read, show)

    def choice(self) -> tuple:
        """利用者がいま居る所。"""
        return self.ws, self.level, self.inner.get(self.ws)

    def tell(self, text: str) -> None:
        """操作の結果を知らせる。その間に始めた問いの文は消さず、済んでから出す。"""
        if self.asking():
            self.heard.append((True, text))
        else:
            self.message = text

    def place(self) -> tuple:
        """選んでいる行。Project の行なら、その名前だけ。"""
        return self.ws, identity(self.current()) if self.level != PROJECTS else None

    def light(self, ch) -> bool:
        """裏の処理の途中でも、すぐ行えるキーか。画面の中だけで済み、右のペインにも、ほかのプログラムにも触らないもの。"""
        if ch in (OPEN_KEY, NEXT_KEY, PREV_KEY):
            return False
        enter = ch in ("\n", "\r") or ch == curses.KEY_ENTER
        if self.chooser is not None:
            return ch in ("j", "k", curses.KEY_DOWN, curses.KEY_UP)
        if self.adder is not None:
            return not (enter and self.adder["field"] == len(self.adder["values"]) - 1)
        if self.starter is not None or self.picker is not None or self.mover is not None or self.modeler is not None:
            return ch == "\x1b"
        if self.confirm is not None:
            return ch != "y"
        if ch in ("j", "k", "g", "G", "J", "K", "\x04", "\x15", "h", "a", "n", "N", curses.KEY_DOWN, curses.KEY_UP):
            return True
        level = self.back_level if self.level == PANE else self.level
        if level == PROJECTS:
            return enter or ch == "e"
        item = self.current()
        if ch in ("q", "\x1b"):
            return True
        return (ch in ("x", "m") and item is not None and identity(item) != self.op
                and (item.pane is not None or item.row is None or item.row.provider != "codex"))

    def blocked(self, ch) -> bool:
        """裏の処理が済むまで、待たせるキーか。"""
        if self.awaited and ch not in ("h", "a", "J", "K"):
            return True        # h / a の直後。新しい一覧の上で動かす
        if self.entering and ch not in ("j", "k", "g", "G", "J", "K", "h", "a", curses.KEY_DOWN, curses.KEY_UP):
            return True        # 問いや入力欄を開いた後に右へ移ると、続きの文字が右のセッションに入る
        if self.light(ch):
            return False
        if self.work is not None or self.next is not None:
            return True
        if self.op is None:
            return False
        # 操作は1つずつ。操作している行へのキーも、結果が一覧に出てから扱う
        item = self.current()
        return (self.confirm is not None or self.mover is not None or self.modeler is not None or self.adder is not None
                or ch in ("r", "R") or identity(item) == self.op)

    def aim(self, ch):
        """待たせるキーが効くはずの行。行が変わっても効く先の変わらないキーなら None。"""
        if self.awaited or self.asking() and self.confirm is None or ch in (OPEN_KEY, NEXT_KEY, PREV_KEY):
            return None
        return self.place()

    def key(self):
        """次に扱うキー。無ければ None。待たせたキーがあれば、後から来たキーも、押した順に待たせる。"""
        if self.held and not self.blocked(self.held[0][0]):
            ch, place = self.held.pop(0)
            if place is None or place == self.place():
                return ch
            self.held, self.message = [k for k in self.held if k[0] == OPEN_KEY], "Cancelled"
            return None               # 待っている間に、選んでいる行か、その中の会話が変わった
        ch = self.scr.get_wch()       # 文字は str、矢印などは int で返る
        if ch == curses.KEY_RESIZE:
            return None               # 大きさが変わった知らせ。キー入力ではないので、描き直すだけにする
        if self.held or self.blocked(ch):
            self.held.append([ch, *([] if self.held else [self.aim(ch)])])
            return None
        return ch

    def snapshot(self):
        """読み取りに渡す、この画面の写し。"""
        seen = copy.copy(self)
        seen.slot = copy.copy(self.slot)
        seen.homes, seen.pending, seen.codex_started = dict(self.homes), dict(self.pending), set(self.codex_started)
        return seen

    def gather(self):
        """一覧を読み、写し(snapshot)に入れて返す。裏のスレッドでも動くので、読むだけにする。tmux や Note への書き込みは accept で行う。"""
        self.joined = []
        self.rows = data.build_rows(self.all_ended)
        self.projects, self.warnings = data.load_projects()
        panes = list_panes(self.slot)
        alive = {p.pane_id for p in panes}
        self.homes = {k: v for k, v in self.homes.items() if k in alive}
        self.pending = {k: v for k, v in self.pending.items() if k in alive}
        self.keep_projects(self.rows)
        self.live = {r.pane for r in self.rows if r.state != "ended" and r.pane in alive}
        # Codex は、題から会話が分からなくなっても(名前を変えた、/new の直後など)、前面で動いている間は終わっていない
        self.codex_started &= {p.pane_id for p in panes if p.command == "codex"}
        self.started = self.live | self.codex_started
        self.sides = side_panes()
        self.hidden = self.hidden_panes() - self.live
        panes = [p for p in panes if p.pane_id not in self.hidden]
        items, self.rows, (self.managed, self.parents, self.unread), self.jobs, self.error = arrange(
            self.rows, panes, self.projects, self.homes, self.all_ended, self.plain, self.keep_projects)
        self.talking = {r.pane for r in self.rows if r.provider == "codex" and r.pane}
        self.groups = data.group_items(items)
        return self

    def accept(self, found) -> None:
        """読んだ一覧(gather の答え)を画面に入れる。"""
        self.loading = False
        shown = self.current()
        target = shown.row.session_id if shown is not None and shown.row is not None else ""
        if found.warnings != self.warned:
            self.warned = found.warnings
            if self.warned:
                self.message = self.warned[0]
        for pane_id in (found.live - self.started) | (found.talking - found.codex_started):
            self.later.append(functools.partial(mark_pane, pane_id, "starting", "started %d" % time.time()))
        for name in GATHERED:
            setattr(self, name, getattr(found, name))
        for row in found.joined:
            try:
                row.project = data.assign_project(row.session_id, row.project, self.projects, row.cwd) or ""
            except (OSError, ValueError):
                row.project = ""
        self.close_sides(*found.sides)
        self.codex_started |= found.talking
        self.started |= found.talking
        if found.error:
            self.message = found.error
        names = [g[0].group for g in self.groups]
        if self.ws not in names:
            self.ws = names[0] if names else None
            self.level = PROJECTS
        self.keep_shown(shown)
        now = self.current()
        if self.confirm is not None and (now is None or now.key != self.confirm
                                         or target != (now.row.session_id if now.row is not None else "")):
            self.confirm, self.message = None, "Cancelled"      # 待っている間に、選んでいる行か、その中の会話が変わった

    def keep_shown(self, shown) -> None:
        """並びや key が変わっても、右に出していたペインの行を選んだままにする。

        行を選んでいない Project で、ほかのセッションが増えたときは、右に出していた行のまま。
        同じペインの会話が増減して、選んでいた行の key が消えたか、行が終了済みになったときは、そのペインに残っている会話。
        元の会話があればその行、無ければ ID が最小の行にする。残っていなければ何もせず、既定の行に任せる。
        """
        now = self.current()
        if shown is None or shown.pane is None or shown.group != self.ws:
            return
        if now is not None and (now.key == shown.key and now.pane is not None
                                or now.key != shown.key and now.key == self.inner.get(self.ws)):
            return
        if any(c.key == shown.key and c.pane is not None for c in self.group()[1]):
            self.inner[self.ws] = shown.key
            return
        talk = shown.row.session_id if shown.row is not None else ""
        # 会話ごとに Project が違うことがある。PROJECTS にいる間は、選んでいる Project を動かさない
        left = [(c.row.session_id != talk, c.row.session_id, g.group, c.key) for g, children in self.groups
                for c in children if c.kind == "session" and c.pane is not None and c.pane.pane_id == shown.pane.pane_id
                and (self.level != PROJECTS or g.group == self.ws)]
        if left:
            self.ws, key = min(left)[2:]
            self.inner[self.ws] = key

    def close_sides(self, alive, sides) -> None:
        """終わった会話の、隣のペインを閉じる。

        会話のペインが無くなったか、ペインは残っていても、その中の Claude Code が続けて2回見当たらないとき。
        """
        over = {s.owner for s in sides.values() if s.talked and s.owner not in self.started}
        for pane_id, side in sides.items():
            if side.owner not in alive or side.owner in over & self.over:
                self.later.append(functools.partial(tmux, "kill-pane", "-t", pane_id))
            elif side.owner in self.started and not side.talked:
                self.later.append(functools.partial(tmux, "set-option", "-p", "-t", pane_id, "@mw_talked", "1"))
        self.over = over

    def hidden_panes(self) -> set:
        """一覧に出さないペイン。何も動いていないシェルのうち、利用者がいま中にいるものと、s で開いたものを除く。"""
        idle = idle_panes() if self.plain or self.homes else {}
        # 印の無い homes のペインは、前の版が作った。s で開いたものかもしれないので出しておく
        idle = {k for k, tag in idle.items() if tag or k not in self.homes}
        return idle - {self.slot.borrowed} if idle and self.slot.focused() else idle

    def keep_projects(self, rows) -> None:
        """f / R で作ったペインで Claude Code か Codex が起動したら、そのセッションを元と同じ Project の下に出す。

        元のセッションが Note の `project:` でその Project に入っていたとき、新しいセッションは cwd だけでは
        同じ Project に入らない。起動したセッションの Note に `project:` を書いて(accept)、同じ Project に入れる。
        """
        for row in rows:
            name = self.pending.get(row.pane) if row.state != "ended" and row.pane and not unnamed(row) else None
            if name is None:
                continue
            del self.pending[row.pane]
            if not row.project and name in {p.name for p in self.projects}:
                row.project = name
                self.joined.append(row)

    def group(self, name=None):
        name = self.ws if name is None else name
        for ws, children in self.groups:
            if ws.group == name:
                return ws, children
        return None, []

    def current(self, name=None):
        """Project の中で選んでいる行。右のペインと NOTE はこの行のものを出す。

        その Project で選んだ行(inner)があればそれ。PROJECTS の階層にいるときも同じ。
        無ければ、最初の Claude Code のセッション、それも無ければ最初の行。
        """
        name = self.ws if name is None else name
        _, children = self.group(name)
        key = self.inner.get(name)
        for c in children:
            if c.key == key and c.selectable:
                return c
        return data.default_child(children)

    def target_pane(self, name=None) -> str:
        """右に出すペイン。current() の行のペイン。ペインに居ない行(終了済みなど)なら空。"""
        item = self.current(name)
        return item.pane.pane_id if item is not None and item.pane is not None else ""

    def select_pane(self, group: str, pane_id: str) -> None:
        """作ったばかりのペインを、その Project のペインとして一覧に出し、選んでいる行にする。"""
        self.homes[pane_id] = group
        self.inner[group] = ("pane", pane_id)
        self.reload()
        self.inner[group] = self.pane_row(pane_id, group)[1] or ("pane", pane_id)

    def lines(self) -> list:
        """一覧に並ぶ選べる行を、上から順に。(Project 名, 行の key)。Project の行は key が None。"""
        out = []
        for g, children in self.groups:
            out.append((g.group, None))
            out += [(g.group, c.key) for c in children if c.selectable]
        return out

    def move(self, delta: int):
        """j / k / g / G: Project の行もセッションの行も区別せず、一覧の行を動く。

        Project の行に来たら PROJECTS、セッションの行に来たら SESSIONS になる。
        """
        lines = self.lines()
        if not lines:
            return
        cur = self.current()
        here = (self.ws, None if self.level == PROJECTS or cur is None else cur.key)
        i = lines.index(here) if here in lines else 0
        j = max(0, min(len(lines) - 1, i + delta))
        self.ws, key = lines[j]
        if key is None:
            self.level = PROJECTS
        else:
            self.level = SESSIONS
            self.inner[self.ws] = key
        if lines[j] != here:
            self.moved = True
        if j == i:
            self.message = "No more rows"

    def switch_project(self, delta: int) -> None:
        """C-j / C-k: 操作している場所(階層)を保ったまま、隣の Project へ移る。

        移った先では、前に選んでいた行に関わらず、稼働中のセッションの一番上を選ぶ。無ければ終了済みの一番上。
        右の中にいるときは、移った先でも右の中にいる。居場所の確認と、入れ替えに要る読み取りは、1回でまとめて行う。
        移った先に右へ出せるペインが無いとき(終了済みだけの Project など)は、一覧へ戻って
        その Project の SESSIONS に居る。
        """
        with reads.together("switch", keep=True):
            self.change_project(delta, self.slot.focused(False))

    def change_project(self, delta: int, inside: bool) -> None:
        names = [g[0].group for g in self.groups]
        if not names:
            return
        if self.ws in names:
            self.ws = names[(names.index(self.ws) + delta) % len(names)]
        else:
            self.ws = names[0]
        first = data.default_child(self.group()[1])
        if first is None:
            self.inner.pop(self.ws, None)
        else:
            self.inner[self.ws] = first.key     # 入れておかないと、reload で並びが変わったときに別の行へ移る
        target = self.target_pane()
        if target:
            if inside:
                self.enter_pane(target)
            elif self.level == PANE:
                self.slot.show(target)
            else:
                self.moved = True
        elif inside or self.level == PANE:
            self.slot.show("")
            self.slot.leave_placeholder()
            self.level, self.inside = SESSIONS, False
            self.message = "No pane to show in %s" % self.ws
        else:
            self.moved = True
        if self.level == SESSIONS and self.current() is None:
            self.message = "Nothing in %s" % self.ws

    def enter_pane(self, pane_id: str) -> None:
        """pane_id のペインを右に出して、その中へ入る。"""
        self.slot.show(pane_id, True)
        if not self.inside and self.level != PANE:
            self.back_level = self.level       # 右から戻ったときに居る階層
        if self.slot.focus():
            self.level, self.inside = PANE, True
        else:
            self.message = "Could not open the session"

    def label(self, ui: str) -> None:
        """枠の名前とキーの割り当てを、1度だけ行う。"""
        if not self.labelled:
            self.bind(ui, setup_window(ui))
            self.labelled = True

    def bind(self, ui: str, first=()) -> None:
        self.bound = bind_prefix(ui, self.bound, first)
        self.prefix = self.bound[0][0] if self.bound else self.prefix

    def tick(self):
        """キー入力が途切れたときに行う。右のペインの入れ替えと、利用者の居場所の確認。

        読み取りを裏で始め、終わっていれば答えを使う。その間にキー入力があれば、答えを捨てて読み直す。
        """
        done = self.reading
        if done is None or done.is_alive() or done.turn != self.turn:
            self.read_ahead()
            return
        self.reading = None
        if done.error:
            self.message = done.error
        if done.full:
            if done.found is None:
                self.due = self.awaited = False
            self.ticks = 0 if done.found is not None else RELOAD_TICKS - 1      # 一覧を読めなければ、次も一覧を読む
        else:
            self.ticks += 1
        self.begin(lambda seen: seen.look(done), lambda seen: self.looked(seen, done.found))

    def look(self, reading):
        """tick の、tmux を使う部分。裏のスレッドで、画面の写しに対して行う。右のペインは動かす。"""
        with RIGHT, reads.together(reading.name, reading.answers):
            if threading.main_thread().is_alive():      # 終了の処理が右を戻した後は、動かさない
                self.look_right(reading.full)
        return self

    def look_right(self, full: bool) -> None:
        ui = self.slot.ui if self.slot.ready() else ""
        if ui:
            self.label(ui)
            self.fit(ui)
        self.adopt_strays(ui)
        visible = manager_visible()
        if not visible or self.slot.borrowed != self.target_pane():
            reads.forget()            # 右のペインを動かす前に、いまの居場所を読み直す
            visible = manager_visible()
        if not visible:
            self.slot.restore()       # 見ていない間は、借りたペインを元の場所に置いておく
        else:
            self.show_current()
        self.inside = self.slot.focused()
        if full:
            if ui:
                self.bind(ui)                      # 利用者が ~/.tmux.conf を読み直すと変わる
            if not self.asking():
                self.heard = servers.take_said()

    def looked(self, seen, found) -> None:
        """look の答えを画面に入れる。その間にキー入力があれば、居場所は次に見直し、一覧は読み直す。"""
        if seen.turn != self.turn or seen.due:
            self.due = self.due or found is not None
            return
        if seen.inside:
            if not self.inside and self.level != PANE:
                self.back_level = self.level       # prefix h/j/k/l やマウスで右へ入った
            self.level = PANE
        elif self.inside:
            # 右から一覧へ戻ってきた
            self.level = self.back_level
        self.inside = seen.inside
        if found is None:
            return
        # 読んだ後に、一覧に出さないペインの中へ利用者が入っていれば、読み直す
        if seen.inside and self.slot.borrowed in found.hidden:
            self.refresh()
        else:
            self.accept(found)                     # 知らせと行の状態を合わせる
            self.due = self.awaited = False

    def follow(self) -> None:
        """短い待ちが過ぎたときに、裏で行う。溜めた書き込みと、行を移した後の右のペインの入れ替えと、選んでいる行などの記録。

        ほかの見直しは次の tick に任せる。動いている間に移った行は、済んだ後に、最後の行だけを出す。
        記録は、入れ替えのときは突然止められるので、キーが途切れるたびに書く。
        """
        moved, self.moved = self.moved, False
        later, self.later = self.later, []
        view, saved = self.view(), self.saved
        self.saved = view
        if moved:
            self.turn += 1             # 裏で読んでいる一覧は、入れ替える前のもの

        def act(seen):
            for write in later:
                write()
            if moved:
                seen.move_right()
            if view != saved:
                set_option("@mw_view", view)
        self.begin(act, lambda _: None)

    def move_right(self) -> None:
        """居場所の確認と、入れ替えに要る読み取りを、入れ替えの直前に1回でまとめて行う。"""
        with RIGHT:
            if threading.main_thread().is_alive():      # 終了の処理が右を戻した後は、動かさない
                with reads.together("follow", keep=True):
                    self.show_moved()

    def show_moved(self) -> None:
        if self.confirm is not None or not manager_visible():
            return
        ui = self.slot.ui if self.slot.ready() else ""
        if ui and self.slot.moved:
            self.fit(ui)                           # 隣のペインの配置を覚える前に、一覧の幅を戻しておく
        self.adopt_strays(ui)                      # 入れ替えた後だと、分けたペインが移った先の会話のものになる
        self.show_current()

    def fit(self, ui: str) -> None:
        if self.slot.moved:
            self.slot.moved, self.window_size = False, None    # 置き場を置き直したので、幅を決め直す
        self.window_size = apply_layout(ui, self.window_size)

    def show_current(self) -> None:
        """選んでいる行のペインを右に出す。閉じる確認の途中は変えない。"""
        if self.confirm is None:
            self.slot.show(self.target_pane())
        self.slot.leave_placeholder()

    def adopt_strays(self, ui: str) -> None:
        """管理画面の中で、tmux のコマンドやメニューで分けたペインを、右に出している会話の隣のシェルにする。

        会話の側に無いもの(一覧を分けたものなど)は、会話の隣へ移す。
        別の会話や、この画面が作った窓のペインが紛れていたときは、借りているペインの元の場所(置き場のペインの隣)へ移す。
        """
        slot = self.slot
        if not ui or not slot.borrowed:
            return
        # 隣のペインを先に調べる。後だと、間に閉じたものが、よそのペインに見える
        known = {ui, slot.placeholder, slot.borrowed, *side_panes()[1]}
        panes = raw_panes()
        if sum(p.session == MANAGER for p in panes) <= 2:
            return
        strays = [p for p in panes if p.session == MANAGER and p.pane_id not in known]
        if not strays:
            return
        reads.forget()
        active = tmux("display-message", "-p", "-t", "=" + MANAGER + ":", "#{pane_id}").strip()
        right = tmux("display-message", "-p", "-t", slot.borrowed, "#{window_index} #{pane_left}").split()
        for pane in strays:
            window, left, made = (tmux("display-message", "-p", "-t", pane.pane_id,
                                       "#{window_index} #{pane_left} #{@mw_pane}").split(None, 2) + [""] * 3)[:3]
            if made or pane.pane_id in self.started:
                tmux("move-pane", "-d", "-h", "-s", pane.pane_id, "-t", slot.placeholder)
                self.homes[pane.pane_id] = self.ws
                continue
            if [window] != right[:1] or int(left) < int(right[1]):
                tmux("join-pane", "-d", "-h", "-s", pane.pane_id, "-t", slot.borrowed)
                if pane.pane_id == active:
                    tmux("select-pane", "-t", pane.pane_id)
            mark_side(pane.pane_id, slot.borrowed, "shell", "-h",
                      checkouts.title("shell", pane.path, checkouts.find(pane.path)))
        self.window_size = None            # ペインが動いたので、大きさを決め直す
        self.refresh()

    # --- 会話の隣のペイン ---

    def handle_requests(self) -> None:
        """OPEN_KEYS が押された。選んでいる会話の隣に、tig / vim / シェルを開く。"""
        requests = take_requests()
        asked = "Waiting for y or n" + (" to close" if self.confirm and self.confirm[0] != "server" else "")
        for state, doing in ((self.confirm, asked), (self.starter, "Choosing what to start"),
                             (self.picker, "Choosing a folder for a new session"),
                             (self.mover, "Choosing where to move a session"), (self.modeler, "Choosing a model"),
                             (self.adder, "Editing a project")):
            if state is not None:          # 画面の知らせの行は、その途中の問いに使っている
                notify("%s. Press %s first" % (doing, "n" if state is self.confirm else "Esc"))
                return
        for key, origin in requests:
            if key in OPEN_KEYS:
                if self.chooser is not None:
                    self.chooser = None    # 選ぶのをやめ、押したキーの動きをする
                    self.answered()
                self.message = ""
                self.start_side(key, origin)

    def refuse(self, reason: str) -> None:
        """開けなかった理由を、左の下に出す。利用者が右にいるなら、そちらでも目に入るように知らせる。"""
        self.message = reason
        if self.slot.focused():
            notify(reason)

    def start_side(self, key: str, origin: str) -> None:
        """開くフォルダを決める。origin はキーを押したペイン。"""
        item, target = self.current(), self.target_pane()
        if target:
            self.slot.show(target)
        if not target or self.slot.borrowed != target:
            self.refuse("No running session to open a pane beside")
            return
        self.side_of = target
        pressed = side_panes()[1].get(origin)
        if pressed is not None and pressed.kind == "shell":
            self.side_at(key, pressed.path)
        elif item.row is not None:
            self.side_at(key, checkouts.latest(item.row.session_id) or item.row.cwd)
        else:
            self.side_at(key, item.pane.path)

    def side_at(self, key: str, folder: str) -> None:
        """フォルダが決まった後。vim は、変更中のファイルが2つ以上あれば選ばせる。"""
        if not os.path.isdir(folder):
            self.refuse("Directory not found: %s" % data.short_path(folder))
            return
        checkout = checkouts.find(folder)
        if key in ("s", "v"):
            self.show_side("shell", "-v" if key == "s" else "-h", folder, checkout)
        elif checkout is None:
            self.refuse("Not a git repository")
        elif key == "t":
            self.show_side("tig", "", folder, checkout, "status")
        else:
            files = checkouts.changed_files(checkout.top)
            if files is None:
                self.refuse("Could not read the changed files")
            elif not files:
                self.refuse("No changed files in %s" % os.path.basename(checkout.top))
            elif len(files) == 1:
                self.edit_side(folder, checkout, files[0])
            else:
                self.ask("Open in vim   %s" % os.path.basename(checkout.top), files,
                         lambda at: self.edit_side(folder, checkout, files[at]))

    def edit_side(self, folder: str, checkout, name: str) -> None:
        self.show_side("vim", "", folder, checkout, "--", os.path.join(checkout.top, name))

    def show_side(self, kind: str, flag: str, folder: str, checkout, *args) -> None:
        if self.slot.borrowed != self.side_of:       # 選んでいる間に会話が終わった
            self.refuse("The session has ended")
            return
        command = ()
        if kind != "shell":
            program = shutil.which(kind)
            if not program:
                self.refuse("%s is not installed" % kind)
                return
            command = (program, *args)
        if not self.slot.open_side(kind, flag, folder, checkouts.title(kind, folder, checkout), command):
            self.refuse("Could not open a pane. The window may be too small")
            return
        if not self.inside and self.level != PANE:
            self.back_level = self.level
        self.level, self.inside = PANE, True

    def ask(self, title: str, names: list, done) -> None:
        """左の画面の上から names を出して選ばせる。右にいる利用者は一覧へ移す。選んだら done(番号) を呼ぶ。"""
        self.chooser = [title, names, done, 0]
        self.asked_inside = self.slot.focused()
        if self.asked_inside:
            tmux("select-pane", "-t", self.slot.ui)
            self.level, self.inside = self.back_level, False

    def answered(self) -> None:
        """選び終わったか、やめた。右にいたなら、会話の中へ戻す。"""
        if self.asked_inside and self.slot.borrowed:
            self.enter_pane(self.slot.borrowed)
        self.asked_inside = False

    def handle_chooser(self, ch) -> None:
        """vim で開くファイルを選んでいる間のキー。"""
        _, names, done, at = self.chooser
        number = "123456789".find(ch) if isinstance(ch, str) else -1
        if ch in ("\x1b", "q", NEXT_KEY, PREV_KEY):
            self.chooser, self.message = None, "Cancelled"
            self.answered()
        elif ch in ("\n", "\r") or ch == curses.KEY_ENTER or 0 <= number < len(names):
            self.chooser, self.message = None, ""
            self.answered()
            done(number if number >= 0 else at)
        else:
            step = {"j": 1, curses.KEY_DOWN: 1, "k": -1, curses.KEY_UP: -1, "g": -len(names), "G": len(names)}.get(ch, 0)
            self.chooser[3] = max(0, min(len(names) - 1, at + step))

    def draw_chooser(self, height, width) -> None:
        title, names, _, at = self.chooser
        put(self.scr, 0, 1, data.pad("%s   %d/%d" % (title, at + 1, len(names)), width), curses.A_REVERSE | curses.A_BOLD)
        room = height - 4
        top = max(0, at - room + 1)
        for y, name in enumerate(names[top:top + room]):
            number = "[%d] " % (top + y + 1) if top + y < 9 else "    "
            shown = number + data.tail("".join(c if c.isprintable() else "?" for c in name), width - len(number))
            put(self.scr, 2 + y, 1, data.pad(shown, width), curses.A_REVERSE if top + y == at else 0)
        put(self.scr, height - 1, 1, "j/k: move  Enter/1-9: open  Esc: cancel", curses.A_BOLD)

    # --- 描画 ---

    def state_attr(self, row):
        if row is None:
            return curses.A_DIM
        if row.state == "busy":
            return curses.color_pair(1)
        if row.shown_state == "waiting":
            return curses.color_pair(4)
        if row.state == "idle":
            return curses.color_pair(2)
        return curses.A_DIM

    def draw(self):
        scr = self.scr
        scr.erase()
        h, w = scr.getmaxyx()
        if h < 10 or w < 24:
            put(scr, 0, 0, "Window too small")
            scr.refresh()
            return
        if self.adder is not None:
            self.draw_adder(h, w - 2)
            scr.refresh()
            return
        if self.chooser is not None:
            self.draw_chooser(h, w - 2)
            scr.refresh()
            return
        width = w - 1
        current = self.current()
        on_server = current is not None and current.kind == "server"
        if self.starter is not None:
            help_lines = data.pack(["Start:"] + data.product_parts(default_product(self.starter.project)) + ["Esc: cancel"], width - 1)
        elif self.picker is not None:
            help_lines = data.pack(["Dir:"] + data.picker_parts(self.picker[1]) + ["Esc: cancel"], width - 1)
        elif self.mover is not None:
            help_lines = data.pack(["Move to:"] + data.move_parts(self.mover[2]) + ["Esc: cancel"], width - 1)
        elif self.modeler is not None:
            models = data.model_parts(self.modeler[3], self.modeler[4])
            help_lines = data.pack(["Model:"] + models + ["Esc: cancel"], width - 1)
        elif self.inside or self.level == PANE:
            help_lines = data.pack(inside_help(self.prefix, on_server), width - 1)
        else:
            help_lines = data.pack(help_parts(self.level, self.all_ended, self.plain, self.prefix, on_server), width - 1)
        foot = len(help_lines) + 2
        body_h = max(1, h - foot)                  # 上から LIST、区切り線、NOTE
        list_h, note_h = data.split_heights(body_h)
        note_h = max(0, min(note_h, body_h - list_h - 1))
        lines = []
        sel_line = 0
        for g, children in self.groups:
            mine = g.group == self.ws
            if mine and self.level == PROJECTS:
                sel_line = len(lines)
            lines.append(("project", g, mine, children))
            for c in children:
                if mine and self.level != PROJECTS and current is not None and c.key == current.key:
                    sel_line = len(lines)
                lines.append(("child", c, mine, None))
        if sel_line < self.top:
            self.top = sel_line
        if sel_line >= self.top + list_h:
            self.top = sel_line - list_h + 1
        for y, (kind, item, mine, children) in enumerate(lines[self.top:self.top + list_h]):
            away = self.level != PROJECTS and not mine    # いま操作していない Project
            if kind == "project":
                chosen = mine and self.level == PROJECTS
                if chosen:
                    put(scr, y, 0, " " * width, curses.A_REVERSE)
                attr = curses.A_REVERSE | curses.A_BOLD if chosen else (
                    curses.A_DIM if away else curses.A_BOLD)
                right, row = data.project_summary(children)
                count = self.unread.get(item.group, 0)
                if count:
                    right = ("%d unread " % count) + right
                rw = data.text_width(right)
                put(scr, y, 1, data.clip(item.group, max(1, width - 2 - (rw + 2 if rw else 0))), attr)
                if right:
                    put(scr, y, width - rw, right,
                        curses.A_REVERSE if chosen else self.state_attr(row))
                continue
            indent = data.indent_of(item)
            room = max(0, width - indent - 12)                       # 題名に 12 桁は残す
            if item.kind == "sub":
                room = max(0, width - indent - data.text_width(item.tree))     # 題を切ってでも、状態は全部出す
            left, full = data.item_parts(item, room=room)
            managed = self.management(item)
            replaced = item.kind == "sub"                            # 右端が、セッションの稼働ではない
            if managed:
                left = "Parent " + left
                if managed["state"] == "starting":
                    full, replaced = "starting", True
            left = item.tree + left
            here = mine and current is not None and item.key == current.key
            chosen = here and self.level == SESSIONS
            held = here and self.level == PANE
            if chosen:
                put(scr, y, 0, " " * width, curses.A_REVERSE)
            # 動いているセッション・担当・Parent は、どの階層にいても薄くしない
            if item.kind == "sub":
                dim = item.sub.finished
            elif item.row is not None:
                dim = item.row.state == "ended"
            else:
                dim = not managed and (away or self.level == PANE)
            attr = curses.A_REVERSE if chosen else (curses.A_BOLD if held else (curses.A_DIM if dim else 0))
            right = data.clip(full, room)
            rw = data.text_width(right)
            put(scr, y, indent, data.clip(left, max(1, width - indent - (rw + 2 if rw else 0))), attr)
            if right:
                work = item.sub or item.server
                state = self.state_attr(item.row) if work is None else (
                    curses.color_pair(1) if work.state == "running" else curses.A_DIM)
                put(scr, y, width - rw, right, curses.A_REVERSE if chosen else state)
            if right and right == full and not replaced and data.context_warning(item.row):
                # キャッシュ切れ・肥大化のセッションは、コンテキスト量だけを警告色で描き直す
                x = width - rw
                for text, kind in data.right_segments(item.row, room=room):
                    if kind == "context":
                        put(scr, y, x, text, curses.color_pair(3) | curses.A_BOLD
                            | (curses.A_REVERSE if chosen else 0))
                    x += data.text_width(text) + 2
        if not self.groups and not self.loading:
            put(scr, 0, 1, "No projects", curses.A_DIM)
        if list_h < body_h:
            self.draw_note(list_h, width, note_h, current)

        # 下: 知らせ、いま操作している場所、その場所でのキー
        ws, _ = self.group()
        y0 = h - foot
        label = " %s " % MODE["inside" if self.inside else self.level]
        if self.message:
            put(scr, y0, 1, self.message, curses.A_BOLD)
        put(scr, y0 + 1, 0, label, curses.A_REVERSE | curses.A_BOLD)
        where = ws.group if ws is not None and self.level != PROJECTS else ""
        if self.starter is not None:
            where = self.starter.group
        elif self.picker is not None:
            where = self.picker[0]
        elif self.modeler is not None:
            where = "%s  >  %s" % (self.modeler[2], self.modeler[0])
        elif self.level == PANE and current is not None:
            where += "  >  " + data.item_parts(current)[0]
        put(scr, y0 + 1, len(label), " " + where)
        choosing = any(state is not None for state in (self.starter, self.picker, self.mover, self.modeler))
        for i, line in enumerate(help_lines):
            put(scr, y0 + 2 + i, 1, line, curses.A_BOLD if choosing else curses.A_DIM)
        scr.refresh()

    def draw_note(self, y, width, height, item):
        """y 行目に区切り線、その下の height 行に、item の Claude Code セッションの md を描く。

        出すのは item のセッションの md だけ。item が Claude Code の無いペインなら、
        同じ Project の別のセッションの md は出さない。
        """
        if self.level == PROJECTS:
            # Project の階層では、選んでいる Project の設定を出す(セッションの md は出さない)
            ws, children = self.group()
            ident = (self.ws, "project")
            if ident != self.note_ident:
                self.note_ident, self.note_top = ident, 0
            self.note_h = max(1, height)
            lines = []
            if ws is not None:
                for line in data.project_lines(ws.project, children, width=width - 2):
                    lines.extend(data.wrap(line, max(4, width - 2)))
            self.note_top = max(0, min(self.note_top, len(lines) - height))
            position = data.scroll_position(self.note_top, height, len(lines))
            put(self.scr, y, 0, data.note_rule(width, position=position, title="PROJECT"))
            for i, line in enumerate(lines[self.note_top:self.note_top + height]):
                put(self.scr, y + 1 + i, 1, line, curses.A_BOLD if line.startswith("#") else 0)
            return
        row = item.row if item is not None else None
        ident = (self.ws, item.key if item is not None else None,
                 row.session_id if row is not None else "")
        if ident != self.note_ident:
            self.note_ident, self.note_top = ident, 0
        self.note_h = max(1, height)
        task = status = ""
        unknown = row.project_warning if row is not None else ""   # Note の project: が登録に無い名前
        text_w = max(4, width - 2)
        lines, plain = [], False
        if item is None:
            if self.ws is not None and not self.loading:
                lines = data.wrap(NO_SESSIONS, text_w)
        elif row is None:
            lines = ["No Claude Code session"]
        elif not row.has_note:
            lines = [NO_NOTE] if data.text_width(NO_NOTE) <= text_w else [
                "No note yet.", "Press e to create and edit it."]
        else:
            task, status = row.task, row.status
            lines, plain = data.wrap(data.note_body(row.note_text), text_w), True
        self.note_top = max(0, min(self.note_top, len(lines) - height))
        position = data.scroll_position(self.note_top, height, len(lines))
        put(self.scr, y, 0, data.note_rule(width, task, status, position, unknown,
                                           context=data.context_label(row),
                                           worktree=row.worktree if row is not None else ""))
        for i, line in enumerate(lines[self.note_top:self.note_top + height]):
            if not plain:
                attr = curses.A_DIM
            else:
                attr = curses.A_BOLD if line.startswith("#") else 0
            put(self.scr, y + 1 + i, 1, line, attr)

    def draw_adder(self, height, width) -> None:
        """入力中は一覧や選択中の別プロジェクトの設定を隠す。"""
        field, values = self.adder["field"], self.adder["values"]
        title = "Edit project" if self.adder["edit"] is not None else "Create project"
        put(self.scr, 0, 1, data.pad(title, width), curses.A_REVERSE | curses.A_BOLD)

        rows = []
        def entry(i, label, hint):
            active = i == field
            room = max(1, width - data.text_width(label) - 1)
            text = data.tail(values[i], room) if values[i] else hint
            if active:
                text = (text + "_") if values[i] else ("_ " + hint)
            attr = curses.A_REVERSE | curses.A_BOLD if active else (0 if values[i] else curses.A_DIM)
            rows.append((i, data.pad(label + text, width), attr))

        for i in field_order(values):
            if i == F_PATH:
                rows.append((None, "", 0))
                rows.append((None, "Primary folder (one required)", curses.A_BOLD))
                entry(i, "  ", ADD_FIELDS[i][1])
                rows.append((None, "", 0))
                rows.append((None, "Additional folders (optional)", curses.A_BOLD))
                rows.append((None, "One per row, absolute or from Primary", curses.A_DIM))
            elif i < F_DIRS:
                name, hint = ADD_FIELDS[i]
                entry(i, data.pad(name, 13), hint)
            elif i < len(values) - 1:
                entry(i, " %2d  " % (i - F_DIRS + 1), "Clear to remove")
            else:
                entry(i, "  + ", "Add folder")
                rows.append((None, "", 0))

        # 多数のサブフォルダや小さい端末でも入力中の行を表示する。
        start = 2 if height >= 18 else 1
        hints = ["Enter on the blank folder row: save",
                 "Up/Down: move  Tab: complete  C-u: clear",
                 "Enter: %s  Esc: cancel" % ("save" if field == len(values) - 1 else "next")]
        if height < 15:
            hints = [hints[-1]]
        end = height - len(hints) - 1
        focus = next(i for i, row in enumerate(rows) if row[0] == field)
        top = max(0, focus - (end - start) + 1)
        for y, (_, text, attr) in enumerate(rows[top:top + end - start], start):
            put(self.scr, y, 1, text, attr)
        put(self.scr, end, 1, self.message, curses.A_BOLD)
        for y, text in enumerate(hints, end + 1):
            put(self.scr, y, 1, text, curses.A_BOLD if y == end + 1 else 0)

    def scroll_note(self, ch) -> None:
        """J / K で1行、C-d / C-u で半分ずつ、NOTE だけを送る。下の端は描くときに止める。"""
        half = max(1, self.note_h // 2)
        delta = {"J": 1, "K": -1, "\x04": half, "\x15": -half}[ch]
        self.note_top = max(0, self.note_top + delta)

    # --- 新しく作る ---

    def start(self, ws) -> None:
        """n: Project ws で新しく起動するもの(Claude Code か Codex)を選ばせる。"""
        if ws is None:
            self.message = "No project selected"
        elif ws.group == data.SERVERS:
            self.message = "Select a project to start Claude Code or Codex"
        else:
            self.starter = ws

    def handle_starter(self, ch) -> None:
        """起動するものを選んでいる間のキー。番号で決める。Enter で Project の既定。Esc で取り消す。ほかのキーは受けない。"""
        ws = self.starter
        if ch == "\x1b":
            self.starter = None
            self.message = "Cancelled"
            return
        name = data.pick_product(default_product(ws.project), "\n" if ch == curses.KEY_ENTER else ch)
        if not name:
            return
        self.starter = None
        if name == "codex" and not shutil.which("codex"):
            self.message = "Codex CLI executable not found"
            return
        self.message = ""
        self.start_product(ws, name)

    def start_product(self, ws, name: str) -> None:
        """Project ws で新しい窓を作り、claude か codex を起動する。

        root の下の subdirs があれば、先にディレクトリを選ばせる。

        コマンドは起動する場所が決まってから作る(Project の範囲のうち、その場所の外を --add-dir で渡すため)。
        """
        dirs = data.project_dirs(ws.project)

        def launch(cwd):
            if name == "codex":
                self.launch(ws.group, cwd, codex_command(ws.project, cwd), "Codex")
            else:
                self.launch(ws.group, cwd, data.claude_command(ws.project, cwd))
        if len(dirs) == 1:
            launch(dirs[0][1])
        else:
            self.picker = (ws.group, dirs, launch)

    def handle_picker(self, ch) -> None:
        """ディレクトリを選んでいる間のキー。1〜9 で決める。Esc で取り消す。ほかのキーは受けない。"""
        _, dirs, done = self.picker
        if ch == "\x1b":
            self.picker = None
            self.message = "Cancelled"
            return
        cwd = data.pick_dir(dirs, ch)
        if cwd:
            self.picker = None
            self.message = ""
            done(cwd)

    def launch(self, group: str, cwd: str, command: str, product: str = "") -> str:
        """Project の tmux セッション(mw-<Project 名>)に cwd で窓を作り、選んでいる行をその窓にして、右に出して中へ入る。

        選んでいる行ごと移すので、NOTE に元からあったセッションの md が残らない。
        その窓で claude が起動すると、同じ行がそのセッションになり、NOTE もその md になる。
        作ったペインの ID を返す。作れなかったら空。
        """
        if not os.path.isdir(cwd):
            self.message = "Directory not found: %s" % data.short_path(cwd)
            return ""
        pane = open_window(group, cwd, command, *filter(None, [product]))
        if not pane:
            self.message = "Could not open a tmux window"
            return ""
        self.ws = group
        self.select_pane(group, pane)
        self.enter_pane(pane)
        return pane

    def bring_back(self, row, cwd: str, then) -> None:
        """cwd が片付けた worktree の中なら、裏で変更ごと戻す。済んだら then を呼ぶ。戻せなければ、理由を出して終わる。"""
        if not cwd or os.path.isdir(cwd) or not (store.state_dir() / "workflow.db").is_file():
            then()
            return

        def action():
            try:
                with closing(store.connect()) as db:
                    worktrees.bring_back(db, cwd)
            except (store.Error, sqlite3.Error, OSError) as exc:
                return str(exc)
            return ""

        def done(error):
            self.op, self.entering = None, False
            if error:
                self.tell(error)
            else:
                then()
        self.perform(row, action, done, True)

    # --- 作業途中の分岐(f: fork)と文脈の入れ替え(R: rotate) ---

    def start_handoff(self, item, mode: str) -> None:
        """f / R: 選んでいるセッションの Note を引き継ぐ新しいセッションを起動する。先にモデルを選ばせる。

        fork は元のセッションを残す(稼働中でも終了済みでもよい)。rotate は稼働中のセッションを閉じてから起動する。
        """
        row = item.row
        if row is None:
            self.message = "Not a Claude Code session"
        elif mode == "rotate" and row.state == "ended":
            self.message = "Session has ended. Press r to resume it, or f to fork from its note"
        elif row.provider == "codex" and not shutil.which("codex"):
            self.message = "Codex CLI executable not found"
        elif mode == "rotate" and not self.closable(row, item.pane):
            pass
        else:
            codex_models = (codex_default(item.project), codex_threads.models()) if row.provider == "codex" else None
            self.modeler = (mode, row, item.group, item.project, codex_models)
            title = data.clip(row.title, 40)
            # 幅が狭いと後ろが切れるので、何をするかを先に、題名を後ろに書く
            if mode == "rotate":
                self.message = 'Rotate%s = close it, start fresh from its note: "%s"' % (
                    " (busy)" if row.state == "busy" else "", title)
            else:
                self.message = 'Fork = new session from its note: "%s"' % title

    def closable(self, row, pane) -> bool:
        """x / R で終わらせられるか。できなければ、理由を知らせの行に出す。

        ペインの無い Codex の会話のうち、Desktop と共有のデーモンが開いているものは、1つのプロセスがほかの会話も持っている。
        """
        if row.provider != "codex" or pane is not None or codex_threads.owner(row.session_id):
            return True
        self.message = "Not a Codex CLI session" if row.desktop else "This session is not in a tmux pane"
        return False

    def handle_modeler(self, ch) -> None:
        """モデルを選んでいる間のキー。1 か Enter で Project の既定、2〜4 で指定。Esc で取り消す。ほかのキーは受けない。"""
        mode, row, group, project, codex_models = self.modeler
        if ch == "\x1b":
            self.modeler = None
            self.message = "Cancelled"
            return
        if ch == curses.KEY_ENTER:
            ch = "\n"
        found, model = data.pick_model(project, ch, codex_models)
        if found:
            self.modeler = None
            self.message = ""
            self.handoff(mode, row, group, project, model)

    def handoff(self, mode: str, row, group: str, project, model: str) -> None:
        """モデルが決まった後。元のセッションと同じ Project・同じ cwd で、引き継ぎの文を付けて、同じ製品を起動する。

        subdirs のある Project でも、ディレクトリは選ばせない(元のセッションの cwd を使う)。
        rotate は、先に元のセッションを閉じる(Note は残る)。閉じられなければ起動しない。
        """
        self.bring_back(row.session_id, row.cwd, lambda: self.hand_over(mode, row, group, project, model))

    def hand_over(self, mode: str, row, group: str, project, model: str) -> None:
        cwd, sid = data.handoff_cwd(row, project), str(uuid.uuid4())
        if not os.path.isdir(cwd):
            self.message = "Directory not found: %s" % data.short_path(cwd)
            return
        tracked = (store.state_dir() / "workflow.db").is_file()     # DB が無ければ、担当の worktree も無い
        if row.provider == "codex":
            command = codex_command(project, cwd, model=model, prompt=data.handoff_prompt(
                row, mode, codex_threads.transcript_path(row.session_id)))
            if mode == "rotate" and row.state == "busy" and codex_threads.shared(row.session_id):
                # 画面を閉じても、共有のデーモンの中で作業が続く。2つ同時に動かさない
                self.message = 'Codex keeps working on "%s" after closing. Not rotated' % data.clip(row.title, 30)
                return
        else:
            command = data.claude_command(project, cwd, model=model, prompt=data.handoff_prompt(row, mode),
                                          session_id=sid if tracked else "")
        def start():
            pane = self.launch(group, cwd, command, *(["Codex"] if row.provider == "codex" else []))
            if not pane:
                return
            if tracked:
                try:
                    with closing(store.connect()) as db:
                        handoffs.follow(db, row.session_id, sid, cwd, pane, row.provider == "codex")
                except (store.Error, sqlite3.Error, OSError) as exc:
                    self.message = "Could not record the handoff: %s" % exc
            home = data.match_project(cwd, self.projects)
            if group != data.OTHER and (home.name if home is not None else data.OTHER) != group:
                self.pending[pane] = group      # cwd だけでは同じ Project に入らない。起動したら Note の project: に書く
            if not self.message:
                self.message = ('Rotated "%s"' if mode == "rotate" else 'Forked "%s"') % data.clip(row.title, 40)

        def closed(ok):
            self.op, self.entering = None, False
            if not ok:
                self.tell('Could not close "%s". Not rotated' % data.clip(row.title, 40))
            elif data.pid_alive(row.pid):
                # 終了シグナルは届いたが、まだ終わっていない。2つ同時に動かさないよう、新しいセッションは起動しない
                self.tell('Still closing "%s". Not rotated. Press f on it once it has ended' % data.clip(row.title, 30))
            else:
                self.message = ""
                start()
        if mode == "rotate":
            self.perform(row.session_id, lambda: end_session(row, ROTATE_WAIT), closed, True)
        else:
            start()

    # --- 新しい Project を足す ---

    def start_add(self, item) -> None:
        """N: 新しい Project を足す。パスの欄から始め、名前にはそのディレクトリ名を入れておく。

        (other) の行を選んでいるときは、その行の作業ディレクトリを最初から入れておく。
        """
        text = "~/"
        if item is not None and item.group == data.OTHER:
            cwd = item.row.cwd if item.row is not None else (item.pane.path if item.pane is not None else "")
            if cwd and data.normalize_dir(cwd) != data.normalize_dir("~"):
                text = data.short_path(cwd)
        # field: 打っている項目(ADD_FIELDS の番号)。named: NAME を利用者が打ったか(打つまではディレクトリ名を入れる)
        # edit: 設定を直している Project の名前(新しく足すときは None)
        self.adder = {"field": F_PATH, "values": [text, "", "", "", ""], "named": False, "edit": None}   # 最後は空の DIR
        self.fill_name()

    def start_edit(self, ws) -> None:
        """PROJECTS の e: 選んでいる Project の設定(パス・名前・説明・subdirs・default_model)を同じ入力欄で直す。"""
        project = ws.project if ws is not None else None
        if project is None:
            self.message = "%s has no settings. Press N to add a project" % (ws.group if ws is not None else data.OTHER)
            return
        values = [data.short_path(project.root), project.name, project.description,
                  project.default_model] + list(project.subdirs) + [""]
        self.adder = {"field": F_NAME, "values": values, "named": True, "edit": project.name}

    def fill_name(self) -> None:
        """NAME を利用者が打っていない間は、PATH のディレクトリ名を NAME に入れておく。"""
        adder = self.adder
        if adder["named"]:
            return
        full = data.input_path(adder["values"][F_PATH])
        adder["values"][F_NAME] = os.path.basename(data.normalize_dir(full)) if full and os.path.isdir(full) else ""

    def set_add_value(self, text: str) -> None:
        adder = self.adder
        adder["values"][adder["field"]] = text
        if adder["field"] == F_NAME:
            adder["named"] = True            # 打ち始めたら、ディレクトリ名で上書きしない(空のまま足せばディレクトリ名になる)
        if adder["values"][-1].strip():
            adder["values"].append("")       # 最後の DIR に打ったら、次の DIR を打てる空の行を下に足す
        self.fill_name()

    def handle_adder(self, ch) -> None:
        """Project を足している間のキー。文字は打っている項目に入る。

        Enter で次の項目へ(最後の空の DIR の行では保存)。上下で項目を移る。Esc で取り消す。
        空の DIR の行より下にある説明とモデルへは、下で移る。モデルの次は、保存できる空の DIR の行に戻る。
        """
        adder = self.adder
        field = adder["field"]
        text = adder["values"][field]
        last = len(adder["values"]) - 1       # 最後の空の DIR の行
        order = field_order(adder["values"])
        at = order.index(field)
        self.message = ""
        if ch == "\x1b":
            self.adder = None
            self.message = "Cancelled"
        elif ch in ("\n", "\r") or ch == curses.KEY_ENTER:
            if field == last:
                self.submit_add()
            else:
                adder["field"] = order[at + 1] if at + 1 < len(order) else last
        elif ch == curses.KEY_DOWN:
            adder["field"] = order[min(len(order) - 1, at + 1)]
        elif ch == curses.KEY_UP:
            adder["field"] = order[max(0, at - 1)]
        elif ch in ("\x7f", "\x08") or ch == curses.KEY_BACKSPACE:
            self.set_add_value(text[:-1])
        elif ch == "\x15":
            self.set_add_value("")
        elif ch == "\t":
            if field == F_PATH:
                done, names = data.complete_dir(text)
            elif field >= F_DIRS:
                root = data.input_path(adder["values"][F_PATH])
                if not root or not os.path.isdir(root):
                    self.message = "Set the Primary folder first"
                    return
                done, names = data.complete_subdir(text, data.normalize_dir(root))
            else:
                return
            self.set_add_value(done)
            if len(names) > 1:
                self.message = "  ".join(names[:8]) + ("  …" if len(names) > 8 else "")
            elif not names:
                self.message = "No matching directory"
        elif isinstance(ch, str) and ch.isprintable():
            self.set_add_value(text + ch)

    def submit_add(self) -> None:
        """最後の項目で Enter: 項目を確かめて projects.json に足す(直しているときは書き換える)。

        書けないときは、直す項目へ移る。
        """
        adder = self.adder
        path, name, desc, model = adder["values"][:F_DIRS]
        rows = adder["values"][F_DIRS:]
        old = adder["edit"]
        full = data.input_path(path)
        if not full or not os.path.isdir(full):
            adder["field"] = F_PATH
            self.message = "Not a directory: %s" % (path.strip() or "(empty)")
            return
        root = data.normalize_dir(full)
        taken = next((p for p in self.projects if p.root == root and p.name != old), None)
        if taken is not None:
            adder["field"] = F_PATH
            self.message = 'Already registered as "%s"' % taken.name
            return
        subdirs = data.parse_subdirs(",".join(rows))       # 空の行は落ちる。1行に , で並べて書いてあっても分ける
        missing = [s for s in subdirs if not os.path.isdir(data.resolve_subdir(root, s))]
        if missing:
            adder["field"] = next((F_DIRS + i for i, r in enumerate(rows) if missing[0] in data.parse_subdirs(r)),
                                  F_DIRS)
            self.message = "Not a directory: %s" % missing[0]
            return
        try:
            if old is None:
                project = data.add_project(full, name, subdirs=subdirs, default_model=model, description=desc)
            else:
                project = data.update_project(old, full, name, subdirs, model, description=desc)
        except ValueError as e:
            adder["field"] = F_NAME
            self.message = "Could not %s: %s" % ("add" if old is None else "save", e)
            return
        except OSError as e:
            self.message = "Could not write projects.json (%s)" % (e.strerror or e)
            return
        self.adder = None
        if old is not None and old != project.name:
            # 名前を変えた。この画面が名前で覚えているもの(作った窓の所属、選んでいた行)を付け替える
            self.homes = {k: (project.name if v == old else v) for k, v in self.homes.items()}
            if old in self.inner:
                self.inner[project.name] = self.inner.pop(old)

        def done(_, still):
            if still:
                self.ws, self.level = project.name, PROJECTS
            self.tell('%s project "%s" (%s)' % ("Added" if old is None else "Saved", project.name, data.short_path(project.root)))
        self.renew(done)

    # --- セッションを別の Project へ移す ---

    def start_move(self, item) -> None:
        """m: 選んでいるセッションを移す先を選ばせる。変えるのは表示上の所属(Note の project:)だけ。"""
        if item.row is None:
            self.message = "Not a Claude Code session"
        elif not self.projects:
            self.message = "No projects. Press N to add one"
        else:
            self.mover = (item.key, item.row, list(self.projects))

    def handle_mover(self, ch) -> None:
        """移す先を選んでいる間のキー。番号で決める。0 で上書きを外す。Esc で取り消す。ほかのキーは受けない。"""
        key, row, projects = self.mover
        if ch == "\x1b":
            self.mover = None
            self.message = "Cancelled"
            return
        found, name = data.pick_move(projects, ch)
        if not found:
            return
        self.mover = None
        here = self.choice()

        def action():
            try:
                return data.assign_project(row.session_id, name, projects, "" if row.launched else row.cwd), ""
            except (OSError, ValueError) as e:
                return None, "Could not move: %s" % e

        def moved(answer):
            written, error = answer
            if error:
                self.op = None
                self.tell(error)
                return
            stayed = here == self.choice()

            def done(_, still):
                group = next((g.group for g, children in self.groups if any(c.key == key for c in children)), self.ws)
                if stayed and still:       # 移した行を選んだままにする(その行が入った Project へ付いていく)。その間に行を移していれば、動かさない
                    self.ws, self.inner[group] = group, key
                if written:
                    self.tell('Moved to "%s"' % written)
                elif name:
                    self.tell('Already in "%s" by its directory. Override removed' % name)
                else:
                    self.tell("Override removed. Now in %s" % group)
            self.renew(done)
        self.perform(row.session_id, action, moved)

    # --- キー ---

    def handle_confirm(self, ch, item):
        target, self.confirm = self.confirm, None
        if ch != "y" or item is None or target != item.key:
            self.message = "Cancelled"
        elif item.kind == "server":
            action = "restart" if self.restarting else "stop"
            self.operate(lambda db, title: servers.request(db, action, title), item)
        elif item.row is None:
            self.op = identity(item)

            def close(seen):
                with RIGHT:
                    seen.slot.restore()
                    return tmux_ok("kill-pane", "-t", item.pane.pane_id)
            self.renew(lambda ok, _: self.tell("Closed the pane" if ok else "Could not close the pane"), close)
        else:
            self.perform(identity(item), lambda: end_session(item.row), lambda ok: self.renew(
                lambda *_: self.tell(('Closed "%s"' if ok else 'Could not close "%s"') % item.row.title)))

    def operate(self, action, item) -> None:
        """server を起動する・止める・起動し直す。action は知らせを返す。できなければ理由を出す。

        終わるのを待つものは裏で進み、知らせは後から announce が出す。
        """
        def run():
            try:
                with closing(store.connect()) as db:
                    return action(db, item.server.title)
            except (store.Error, sqlite3.Error, OSError) as exc:
                return str(exc)
        self.perform(identity(item), run, lambda text: self.renew(lambda *_: self.tell(text)))

    def asking(self) -> bool:
        """知らせの行を、問いや入力の案内に使っているか。"""
        return any(state is not None for state in (self.confirm, self.starter, self.picker, self.mover, self.modeler, self.adder, self.chooser))

    def announce(self) -> None:
        """server を止め終わったか、止められなかった知らせなどを出す。問いの途中なら、済むまで待つ。"""
        if not self.heard or self.asking():
            return
        heard, self.heard = self.heard, []
        failed = [text for ok, text in heard if not ok]
        self.message = "; ".join(failed or [text for _, text in heard])
        if failed and self.inside:                 # 右にいる利用者の目にも入るように
            self.later.append(functools.partial(notify, self.message))

    def leave(self, target: str = "") -> None:
        """借りているペインを戻してから、管理用のセッションを離れる。"""
        def go(seen):
            with RIGHT:
                seen.slot.restore()
                return switch_to(target) if target else tmux_ok("switch-client", "-l")
        self.begin(go, lambda ok: None if ok else self.tell("Could not switch"))

    def management(self, item):
        """親として開いたセッションの記録。それ以外の行では None。"""
        if item is not None and item.kind != "sub":
            if item.pane and item.pane.pane_id in self.managed:
                return self.managed[item.pane.pane_id]
            if item.row:
                return self.parents.get(item.row.session_id)
        return None

    def parent(self, ws, item):
        if not ws or not ws.project:
            self.message = "Press N to register a project"
            return
        current = self.management(item) if self.level == SESSIONS else None
        parent_id = current["id"] if current else None
        try:
            with closing(store.connect()) as db:
                result = sessions.open_parent(db, ws.group, parent_id=parent_id)
        except (store.Error, sqlite3.Error, OSError, ValueError) as exc:
            self.message = str(exc)
            return
        self.select_pane(ws.group, result["pane"])
        self.enter_pane(result["pane"])

    def key_projects(self, ch, ws, children):
        """Project の一覧でのキー。"""
        if ch in ("q", "\x1b"):
            self.leave()
        elif ws is None:
            pass
        elif ch == "i":
            target = self.target_pane()
            if target:
                self.enter_pane(target)
            else:
                self.message = "Nothing to open"
        elif ch in ("\n", "\r") or ch == curses.KEY_ENTER:
            if data.default_child(children) is not None:
                self.level = SESSIONS
            else:
                self.message = "No sessions in %s. Press n to start Claude Code or Codex" % ws.group
        elif ch == "e":
            self.start_edit(ws)
        elif ch in ("x", "o", "r", "m", "f", "R"):
            self.message = "Press Enter to open the project, then %s on a session" % ch

    def key_server(self, ch, item):
        """server の行でのキー。"""
        server = item.server
        if ch in ("\n", "\r", "i") or ch == curses.KEY_ENTER:
            if item.pane is None:
                self.message = "Server is stopped. Press r to start"
            else:
                self.enter_pane(item.pane.pane_id)
        elif ch == "x" and server.state == "stopped" and not server.keep_running:     # 落ちたものは「自分で止めたもの」にできる
            self.message = "Server has already stopped"
        elif ch in ("x", "r", "R") and server.state == "stopping":
            self.message = '"%s" is already stopping' % data.clip(server.title, 40)
        elif ch in ("x", "R"):
            self.confirm, self.restarting = item.key, ch == "R"
            self.message = '%s server "%s"? (y/n)' % ("Restart" if self.restarting else "Stop", data.clip(server.title, 40))
        elif ch == "r":
            if server.state == "running":
                self.message = "Only stopped servers can be started"
            else:
                self.operate(lambda db, title: 'Started "%s"' % servers.start(db, title, wait=False).title, item)
        elif ch in ("e", "f", "m", "o"):
            self.message = "Not available on a server"

    def key_session(self, ch, item):
        """1つの Project の中の行でのキー。"""
        if item.kind == "server":
            self.key_server(ch, item)
            return
        row = item.row
        pane = item.pane
        if (row is not None and row.provider == "codex" and (ch in ("\n", "\r", "i") or ch == curses.KEY_ENTER)
                and codex_threads.in_desktop(row.session_id)):
            # アプリが持っている間は、CLI で開いても読むだけになる
            if not open_desktop(row.session_id):
                self.message = "Could not open the session"
            return
        # 共有のデーモンは、画面を閉じた後も会話を開いたままにする。外の端末に画面があるかは分からないので、開き直せるようにする
        adrift = (ch == "r" and row is not None and row.provider == "codex" and pane is None and row.state != "ended"
                  and codex_threads.shared(row.session_id))
        if self.management(item) and ch == "r" and row and (row.state == "ended" or adrift):
            self.parent(self.group()[0], item)
            return
        if row is None:
            # Claude Code の動いていないペイン(シェルやサーバー)
            if ch in ("\n", "\r", "i") or ch == curses.KEY_ENTER:
                self.enter_pane(pane.pane_id)
            elif ch == "x":
                self.confirm = item.key
                self.message = 'Close pane "%s"? (y/n)' % data.clip(data.item_parts(item)[0], 40)
            elif ch == "o":
                self.leave(pane.pane_id)
            elif ch in ("e", "r", "m", "f", "R"):
                self.message = "Not a Claude Code session"
        elif unnamed(row) and ch in ("e", "m", "f", "R"):
            self.message = "The ID of this session is not known yet"      # Note の名前が決まらない
        elif ch in ("\n", "\r", "i") or ch == curses.KEY_ENTER:
            if row.state == "ended":
                self.message = "Session has ended. Press r to resume"
            elif pane is None and row.desktop:
                if not open_desktop(row.session_id):
                    self.message = "Could not open the session"
            elif pane is None:
                self.message = "This session is not in a tmux pane"
            else:
                self.enter_pane(pane.pane_id)
        elif ch == "x":
            if row.state == "ended":
                self.message = "Session has already ended"
            elif self.closable(row, pane):
                self.confirm = item.key
                self.message = 'Close %s session "%s"%s? (y/n)' % (
                    "Codex" if row.provider == "codex" else "Claude Code",
                    data.clip(row.title, 40), " (busy)" if row.state == "busy" else "")
        elif ch == "e":
            tmux("set-option", "-p", "-t", self.slot.ui, "@mw_editing", "1")
            try:
                edit_note(self.scr, row)
            finally:
                tmux("set-option", "-pu", "-t", self.slot.ui, "@mw_editing")
            self.refresh()
        elif ch == "m":
            self.start_move(item)
        elif ch == "f":
            self.start_handoff(item, "fork")
        elif ch == "R":
            self.start_handoff(item, "rotate")
        elif ch == "o":
            if pane is None:
                self.message = "This session is not in a tmux pane"
            else:
                self.leave(pane.pane_id)
        elif ch == "r":
            if row.state != "ended" and not adrift:
                self.message = "Only ended sessions can be resumed"
            else:
                self.bring_back(identity(item), row.cwd, lambda: self.resume(item))

    def resume(self, item) -> None:
        """r: 終了したセッションを、元の作業ディレクトリで、同じ Project の窓として再開する。"""
        row = item.row
        if not row.cwd or not os.path.isdir(row.cwd):
            self.message = "Could not find the directory of this session"
        elif row.provider == "codex":
            self.launch(item.group, row.cwd, codex_command(item.project, row.cwd, row.session_id), "Codex")
        else:
            self.launch(item.group, row.cwd, resume_command(row.session_id, item.project, row.cwd))
            wake.ensure(row.session_id)     # 閉じている間に動いていた担当の分

    def run(self):
        if not self.fresh:
            self.reload()
        self.fresh = False
        if self.slot.ready():
            self.label(self.slot.ui)      # 画面が出た時点で C-q などが効くよう、描く前に割り当てる
        while True:
            if self.held and len(self.held[0]) == 1:
                self.held[0].append(self.aim(self.held[0][0]))     # 前のキーが済んだ。裏の処理の答えで行が変わる前に決める
            self.collect()
            self.announce()
            self.draw()
            changed = self.moved or self.later or self.view() != self.saved
            if self.due:
                self.read_ahead()
            busy = self.work is not None or self.next is not None
            self.scr.timeout(WORK_MS if busy else MOVED_MS if changed or self.reading is not None or self.task is not None
                             else TICK_MS)
            try:
                ch = self.key()
            except curses.error:
                if busy:
                    pass              # 済むのを待つ間も、キーを受け取って描く
                elif changed:
                    self.follow()
                else:
                    self.tick()
                continue
            if ch is None:
                continue
            self.turn += 1
            if ch == OPEN_KEY:
                self.handle_requests()
                continue
            if self.chooser is not None:
                self.handle_chooser(ch)
                if ch not in (NEXT_KEY, PREV_KEY):       # 隣の Project へ移るキーは、選ぶのをやめて、下でいつもどおり動く
                    continue
            if self.starter is not None:
                self.handle_starter(ch)
                continue
            if self.picker is not None:
                self.handle_picker(ch)
                continue
            if self.mover is not None:
                self.handle_mover(ch)
                continue
            if self.modeler is not None:
                self.handle_modeler(ch)
                continue
            if self.adder is not None:
                self.handle_adder(ch)
                continue
            ws, children = self.group()
            item = self.current()
            self.message = ""
            if ch in (NEXT_KEY, PREV_KEY):
                if self.confirm is None:
                    self.switch_project(1 if ch == NEXT_KEY else -1)
                    continue
            if self.level == PANE:
                # 一覧のペインでキーを押した = 右から一覧へ戻ってきている
                self.level, self.inside = self.back_level, False
            if self.confirm is not None:
                self.handle_confirm(ch, item)
            elif ch in ("j", curses.KEY_DOWN):
                self.move(1)
            elif ch in ("k", curses.KEY_UP):
                self.move(-1)
            elif ch == "g":
                self.move(-10 ** 6)
            elif ch == "G":
                self.move(10 ** 6)
            elif ch in ("J", "K", "\x04", "\x15"):
                self.scroll_note(ch)
            elif ch == "h":
                self.all_ended = not self.all_ended
                self.message = "Showing all ended sessions" if self.all_ended else (
                    "Showing the %d most recent ended sessions per project" % data.RECENT_ENDED)
                self.awaited = True
                self.refresh()
            elif ch == "a":
                self.plain = not self.plain
                self.message = "Showing panes without Claude Code" if self.plain else (
                    "Hiding panes without Claude Code")
                self.awaited = True
                self.refresh()
            elif ch == "p":
                self.parent(ws, item)
            elif ch == "n":
                self.start(ws)
            elif ch == "N":
                self.start_add(item)
            elif self.level == PROJECTS:
                self.key_projects(ch, ws, children)
            elif ch in ("q", "\x1b"):
                self.level = PROJECTS
            elif item is None:
                self.message = "Nothing in %s" % self.ws
            else:
                self.key_session(ch, item)


class Canvas:
    """curses の画面に被せ、描く内容が変わったら、差分ではなく全部の行を書き直す。

    curses が覚えている画面は、実際の画面とずれることがある(全角文字の消し残しと、tmux がペインの大きさを
    変えたときの行の移動)。差分だけを書くと、ずれた行が残る。
    """

    def __init__(self, window):
        self.window = window
        self.lines, self.shown = [], None      # いま描いている内容と、端末へ出した内容

    def __getattr__(self, name):
        return getattr(self.window, name)

    def erase(self):
        self.lines = []
        self.window.erase()

    def addstr(self, *args):
        self.lines.append(args)
        self.window.addstr(*args)

    def refresh(self):
        if self.lines != self.shown:
            self.shown = self.lines
            self.window.redrawwin()
        self.window.refresh()

    def get_wch(self):
        ch = self.window.get_wch()
        if ch == curses.KEY_RESIZE:
            self.shown = None      # 元の大きさに戻っていても、tmux が行を動かしている
        return ch


def _main(stdscr):
    curses.curs_set(0)
    curses.use_default_colors()
    curses.init_pair(1, curses.COLOR_GREEN, -1)
    curses.init_pair(2, curses.COLOR_YELLOW, -1)
    curses.init_pair(3, curses.COLOR_RED, -1)      # キャッシュ切れ・肥大化のコンテキスト量
    curses.init_pair(4, curses.COLOR_CYAN, -1)     # 担当を待っている親
    stdscr.timeout(TICK_MS)
    with reads.together("start"):
        screen = Screen(Canvas(stdscr))
        screen.take_over()
    atexit.register(screen.slot.restore)
    for sig in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(sig, lambda *_: sys.exit(0))
    sys.setswitchinterval(0.001)       # 裏で一覧を読んでいる間も、入力のスレッドがすぐ動けるようにする(既定は 5 ミリ秒)
    watch.start()
    screen.run()


# 起動したときに使う読み取り。どれも前の回が無いので、ここで決めておく。失敗すると後ろが読めないので、失敗しうるものは後に置く
PREFIX_STATE = (("show-options", "-gv", "prefix"), ("show-options", "-gv", "prefix2"), ("list-keys",))
reads.expect("start", (ALL_PANES, SIDE_PANES, *PREFIX_STATE, *(("show-options", "-gqv", "@mw_key_" + key) for key in OPEN_KEYS),
                       *map(option_read, ("@mw_placeholder", "@mw_ui", "@mw_borrowed", "@mw_view"))))
reads.expect("bound", PREFIX_STATE)
reads.expect("list", (ALL_PANES, SIDE_PANES, sessions.TAGS, servers.PANES))
reads.expect("manager", (ALL_PANES, *map(option_read, ("@mw_ui", "@mw_layout", "@mw_placeholder", "@mw_source"))))
reads.expect("placeholder", (ALL_PANES, option_read("@mw_placeholder")))


def main():
    """左のペインの中身(一覧と md)。管理用のセッションの左のペインで動く。"""
    locale.setlocale(locale.LC_ALL, "")
    os.environ.setdefault("ESCDELAY", "25")
    curses.wrapper(_main)


# ---------- 右の置き場 ----------

def placeholder():
    """何も選んでいないときに右に居るペイン。借りている間は、借りたペインの元の場所に居る。"""
    sys.stdout.write("\n  meme-workflow\n\n  The pane that belongs here is shown in the meme-workflow session,\n"
                     "  or no session is selected.\n")
    sys.stdout.flush()
    while True:
        time.sleep(3600)
