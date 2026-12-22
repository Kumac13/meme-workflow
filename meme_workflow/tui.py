"""Project と、その中の Claude Code セッションを管理する画面。

管理用の tmux セッション(MANAGER)に2つのペインを左右に並べる。
  左 : 一覧(LIST)と、選んだ Claude Code セッションの目的の md(NOTE)。このファイルの Screen が1つの画面に描く
  右 : 選んだセッションの本物のペイン。元の場所から swap-pane で借りてくる

一覧の第1階層は Project(projects.json)。セッションは cwd から Project に振り分ける。
tmux セッションは裏側の置き場所で、一覧には出ない。新しく作る窓は mw-<Project 名> に置く。
"""
from __future__ import annotations

import atexit
import curses
import locale
import os
import re
import shlex
import signal
import subprocess
import sys
import time

import sqlite3
from contextlib import closing

from . import data, sessions, store

MANAGER = "meme-workflow"
LAYOUT = "16"   # 管理用のセッションの作りの版。違う版で作られていたら作り直す(一覧のプログラムも新しくなる)
SWITCH_KEYS = (("C-j", "F11"), ("C-k", "F12"))   # 隣の Project へ(次, 前)。(利用者が押すキー, 一覧へ届けるキー)
OLD_SWITCH_KEYS = ("C-n", "C-p")                  # 以前に割り当てていたキー。割り当てを外す
BACK_KEY = "C-q"       # 右のセッションの中から一覧へ戻るキー
TICK_MS = 300          # キー入力が無いときに状態を見直す間隔
RELOAD_TICKS = 3       # 何回に1回、一覧を読み直すか
ROTATE_WAIT = 5.0      # R で元のセッションを閉じた後、終了を待つ秒数。過ぎても動いていれば、新しいセッションは起動しない

NEXT_KEY, PREV_KEY = curses.KEY_F0 + 11, curses.KEY_F0 + 12   # SWITCH_KEYS が一覧に届いたときの値

# いま操作している場所
PROJECTS, SESSIONS, PANE = 0, 1, 2
MODE = {PROJECTS: "PROJECTS", SESSIONS: "SESSIONS", PANE: "INPUT", "inside": "INPUT"}
INSIDE_HELP = ("keys go to the session on the right", "%s: back to list" % BACK_KEY,
               "C-j/C-k: next/prev project")


def help_parts(level, all_ended: bool, plain: bool) -> tuple:
    """その階層で使えるキーの案内。"""
    toggles = ("h: recent ended" if all_ended else "h: all ended",
               "a: hide other panes" if plain else "a: other panes")
    if level == PROJECTS:
        return ("j/k: move", "Enter: sessions", "i: input", "n: new claude", "s: shell",
                "e: edit project", "N: new project") + toggles + (
            "q: leave", "J/K: scroll note", "C-j/C-k: next/prev project")
    return ("j/k: move", "Enter/i: input", "n: new claude", "s: shell", "x: close", "e: edit note",
            "r: resume", "f: fork", "R: rotate", "o: go there", "m: move project", "N: new project") + toggles + (
        "q: back to projects", "J/K: scroll note", "C-j/C-k: next/prev project")


# ---------- tmux ----------

def tmux(*args) -> str:
    try:
        out = subprocess.run(["tmux"] + list(args), capture_output=True, text=True, timeout=5)
    except (OSError, subprocess.SubprocessError):
        return ""
    return out.stdout if out.returncode == 0 else ""


def tmux_ok(*args) -> bool:
    try:
        return subprocess.run(["tmux"] + list(args), capture_output=True, timeout=5).returncode == 0
    except (OSError, subprocess.SubprocessError):
        return False


def raw_panes() -> list:
    return data.parse_panes(tmux("list-panes", "-a", "-F", data.PANE_FORMAT))


def switch_to(target: str) -> bool:
    """tmux セッション(=名前)かペイン(%id)へ画面を切り替える。"""
    return tmux_ok("switch-client", "-t", target)


def open_window(group: str, cwd: str, command: str = "") -> str:
    """Project の tmux セッション(mw-<Project 名>。無ければ作る)に、cwd で新しい窓を作る。

    command があれば、その窓のシェルに打ち込む。新しいペインの ID を返す。
    """
    name = data.tmux_session_name(group)
    if tmux_ok("has-session", "-t", "=" + name):
        pane = tmux("new-window", "-d", "-t", "=" + name + ":", "-c", cwd, "-P", "-F", "#{pane_id}").strip()
    else:
        pane = tmux("new-session", "-d", "-s", name, "-c", cwd, "-P", "-F", "#{pane_id}").strip()
    if pane and command:
        tmux("send-keys", "-t", pane, "-l", command)
        tmux("send-keys", "-t", pane, "Enter")
    return pane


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


def option(name: str) -> str:
    return tmux("show-options", "-v", "-t", "=" + MANAGER + ":", name).strip()


def set_option(name: str, value: str) -> None:
    tmux("set-option", "-t", "=" + MANAGER + ":", name, value)


def reload_manager():
    """Refresh the detached list only. Never recreate or kill a session here."""
    ui = option("@mw_ui")
    if not ui:
        raise store.Error("not_found", "No manager. Run meme-workflow inside tmux to open it.")
    if (not re.fullmatch(r"%[0-9]+", ui) or option("@mw_layout") != LAYOUT
            or option("@mw_borrowed")):
        raise store.Error("busy", "Check the manager and leave it with Ctrl-q then q before reload.")
    details = tmux("display-message", "-p", "-t", ui,
                   "#{session_name} #{session_attached} #{pane_id} #{pane_start_command}").strip()
    expected = f"{MANAGER} 0 {ui} "
    if not details.startswith(expected):
        raise store.Error("busy", "Only a detached manager can reload. Leave the manager first.")
    # tmux may quote a single shell-command; the interpreter may belong to an older venv.
    argv = shlex.split(details[len(expected):])
    if len(argv) == 1:
        argv = shlex.split(argv[0])
    if (len(argv) != 4 or argv[1:] != ["-m", "meme_workflow", "ui"]
            or not os.path.isabs(argv[0]) or not re.fullmatch(r"python(?:3(?:[.]\d+)?)?", os.path.basename(argv[0]))):
        raise store.Error("conflict", "Refusing to replace an unrecognized pane")
    if not tmux_ok("respawn-pane", "-k", "-t", ui, "-c", os.path.expanduser("~"), self_command("ui")):
        raise store.Error("unavailable", "Could not reload the manager")
    return {"pane": ui, "message": "List reloaded. Run meme-workflow to reopen it."}


def open_manager() -> bool:
    """管理用のセッションへ移る。無ければ左右2つのペインを並べて作る。"""
    alive = {p.pane_id for p in raw_panes()}
    if tmux_ok("has-session", "-t", "=" + MANAGER) and (
            option("@mw_ui") not in alive or option("@mw_layout") != LAYOUT):
        # 一覧のペインが無くなっているか、前の版で作られている。
        # 借りているペインを戻してから作り直す。
        # 映している端末があるセッションを消すと、その端末が tmux から切り離される。
        # 先に端末を別のセッションへ移してから消す
        Slot().restore()
        park = "=" + MANAGER + "-old"
        tmux("rename-session", "-t", "=" + MANAGER, MANAGER + "-old")
        others = [n for n in tmux("list-sessions", "-F", "#{session_name}").split("\n")
                  if n and n != MANAGER + "-old"]
        clients = [c for c in tmux("list-clients", "-t", park, "-F", "#{client_name}").split("\n") if c]
        if clients and not others:
            tmux("new-session", "-d", "-s", "home", "-c", os.path.expanduser("~"))
            others = ["home"]
        for client in clients:
            tmux("switch-client", "-c", client, "-t", "=" + others[0])
        tmux("kill-session", "-t", park)
    if not tmux_ok("has-session", "-t", "=" + MANAGER):
        ui = tmux("new-session", "-d", "-s", MANAGER, "-c", os.path.expanduser("~"),
                  "-P", "-F", "#{pane_id}", self_command("ui")).strip()
        if not ui:
            return False
        slot = tmux("split-window", "-h", "-d", "-l", "75%", "-t", ui,
                    "-P", "-F", "#{pane_id}", self_command("placeholder")).strip()
        set_option("@mw_ui", ui)
        set_option("@mw_placeholder", slot)
        set_option("@mw_borrowed", "")
        set_option("@mw_layout", LAYOUT)
    return switch_to("=" + MANAGER)


class Slot:
    """右の枠。選んだセッションの本物のペインを、置き場のペインと入れ替えて借りる。"""

    moved = False      # 置き場を一覧の右へ置き直した。幅を決め直す必要がある

    def __init__(self):
        self.placeholder = option("@mw_placeholder")
        self.ui = option("@mw_ui")
        self.borrowed = option("@mw_borrowed")

    def ready(self) -> bool:
        if not self.placeholder:
            self.__init__()
        return bool(self.placeholder)

    def restore(self) -> None:
        """借りているペインを元の場所へ戻す。"""
        if not self.ready():
            return
        if option("@mw_ui") != self.ui:
            return      # 管理用のセッションが作り直された。新しいほうの状態には触らない
        panes = {p.pane_id: p for p in raw_panes()}
        slot = panes.get(self.placeholder)
        if slot is not None and slot.session != MANAGER:
            if self.borrowed in panes:
                tmux("swap-pane", "-d", "-s", self.borrowed, "-t", self.placeholder)
            elif self.ui in panes:
                # 借りていたペインが無くなっていた。置き場だけを一覧の右隣へ戻す。幅は apply_layout が決め直す
                tmux("move-pane", "-d", "-h", "-s", self.placeholder, "-t", self.ui)
                self.moved = True
        self.borrowed = ""
        set_option("@mw_borrowed", "")

    def show(self, pane_id: str) -> None:
        """pane_id のペインを右に出す。空文字なら何も借りない。"""
        if not self.ready() or pane_id == self.borrowed:
            return
        self.restore()
        if pane_id and tmux_ok("swap-pane", "-d", "-s", pane_id, "-t", self.placeholder):
            self.borrowed = pane_id
            set_option("@mw_borrowed", pane_id)

    def focus(self) -> bool:
        return bool(self.borrowed) and tmux_ok("select-pane", "-t", self.borrowed)

    def focused(self) -> bool:
        """利用者がいま右のペインにいるか。"""
        if not self.borrowed:
            return False
        return tmux("display-message", "-p", "-t", self.borrowed, "#{pane_active}").strip() == "1"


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


def setup_window(ui: str) -> None:
    """各ペインの上の枠に名前を出し、右から一覧へ戻るキー(BACK_KEY)を割り当てる。

    キーは管理用のセッションの中でだけ一覧へ移り、ほかのセッションではそのまま届く。
    """
    target = "=" + MANAGER + ":"
    # ペインの位置は入れ替えても変わらない: 0 が左(一覧と md)、それ以外が右
    fmt = (" #{?#{==:#{pane_index},0},LIST / NOTE,"
           "SESSION   C-j/C-k: next/prev project   back to list: %s} " % BACK_KEY)
    tmux("set-option", "-w", "-t", target, "pane-border-status", "top")
    tmux("set-option", "-w", "-t", target, "pane-border-format", fmt)
    tmux("bind-key", "-n", BACK_KEY, "if-shell", "-F", "#{==:#{session_name},%s}" % MANAGER,
         "select-pane -t %s" % ui, "send-keys %s" % BACK_KEY)
    # 隣の Project へ。どのペインにいても一覧のプログラムへ届け、そこで切り替える
    # C-j は端末の中では Enter と同じ文字になるので、一覧へは別のキーに置き換えて届ける
    for key in OLD_SWITCH_KEYS:
        tmux("unbind-key", "-n", key)
    for key, sent in SWITCH_KEYS:
        tmux("bind-key", "-n", key, "if-shell", "-F", "#{==:#{session_name},%s}" % MANAGER,
             "send-keys -t %s %s" % (ui, sent), "send-keys %s" % key)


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
    return "claude --resume " + shlex.quote(session_id) + data.add_dir_args(project, cwd)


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


def close_session(row) -> bool:
    """セッションのプロセスに終了シグナルを送る。"""
    if not is_claude_process(row.pid):
        return False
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
ADD_FIELDS = (("", "フォルダのパス"),
              ("名前", "メインフォルダ名"),
              ("説明", "任意"),
              ("モデル", "任意・n で起動する Claude 用"))
F_PATH, F_NAME, F_DESC, F_MODEL = range(len(ADD_FIELDS))
# その下に、Project に含めるディレクトリを1行に1つずつ並べる。最後の行はいつも空(そこに打つと、また下に空の行が足される)
F_DIRS = len(ADD_FIELDS)

NO_NOTE = "No note yet. Press e to create and edit it."
NO_SESSIONS = "No sessions here. Press n to start Claude Code."


def put(win, y, x, text, attr=0):
    h, w = win.getmaxyx()
    if y < 0 or y >= h or x >= w:
        return
    try:
        win.addstr(y, x, data.clip(text, w - x - 1), attr)
    except curses.error:
        pass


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
        self.level = PROJECTS
        self.ws = None         # 選んでいる Project の名前
        self.inner = {}        # Project の名前 → その中で選んでいる行の key
        self.homes = {}        # この画面で作ったペインの ID → Project の名前。Claude Code が無くても一覧に出す
        self.all_ended = False # 終了済みをすべて出す(偽なら Project ごとに直近の数件)
        self.plain = False     # Claude Code の無いペインも出す
        self.picker = None     # ディレクトリを選んでいる間の (Project の名前, [(表示名, パス)], claude を起動するか, Project)
        self.mover = None      # セッションを移す先を選んでいる間の (行の key, Row, その時点の Project の並び)
        self.modeler = None    # f / R でモデルを選んでいる間の ("fork" / "rotate", Row, Project の名前, Project)
        self.pending = {}      # f / R で作ったペインの ID → Project の名前。cwd だけではその Project に入らないもの
        self.adder = None      # 新しい Project を足している間の [段階("path" / "name"), 打ち込んだ文, 決まったパス]
        self.top = 0
        self.note_top = 0     # NOTE の何行目から出しているか
        self.note_h = 1        # NOTE の行数(直前に描いたとき)
        self.note_ident = None # NOTE に出している対象。変わったら先頭から出し直す
        self.message = ""
        self.confirm = None    # 閉じる確認中の対象
        self.ticks = 0
        self.window_size = None
        self.inside = False    # 利用者が右のペインの中にいる
        self.back_level = SESSIONS
        self.labelled = False

    # --- データ ---

    def reload(self):
        self.rows = data.build_rows()
        self.projects, warnings = data.load_projects()
        if warnings != self.warned:
            self.warned = warnings
            if warnings:
                self.message = warnings[0]
        panes = list_panes(self.slot)
        alive = {p.pane_id for p in panes}
        self.homes = {k: v for k, v in self.homes.items() if k in alive}
        self.pending = {k: v for k, v in self.pending.items() if k in alive}
        self.keep_projects()
        self.managed, self.parents, self.unread = {}, {}, {}
        try:
            if (store.state_dir() / "workflow.db").is_file():
                with closing(store.connect()) as db:
                    self.managed, self.parents, self.unread = sessions.dashboard(db, self.projects, self.rows)
        except (OSError, sqlite3.Error, store.Error) as exc:
            self.message = str(exc)
        keep = self.homes | {k: v["project"] for k, v in self.managed.items()}
        self.groups = data.group_items(data.build_items(
            panes, self.rows, self.projects, keep, self.all_ended, self.plain))
        names = [g[0].group for g in self.groups]
        if self.ws not in names:
            self.ws = names[0] if names else None
            self.level = PROJECTS

    def keep_projects(self) -> None:
        """f / R で作ったペインで Claude Code が起動したら、そのセッションを元と同じ Project の下に出す。

        元のセッションが Note の `project:` でその Project に入っていたとき、新しいセッションは cwd だけでは
        同じ Project に入らない。起動したセッションの Note に `project:` を書いて、同じ Project に入れる。
        """
        for row in self.rows:
            name = self.pending.get(row.pane) if row.state != "ended" and row.pane else None
            if name is None:
                continue
            del self.pending[row.pane]
            if row.project:
                continue
            try:
                row.project = data.assign_project(row.session_id, name, self.projects, row.cwd) or ""
            except (OSError, ValueError):
                pass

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
        if j == i:
            self.message = "No more rows"

    def switch_project(self, delta: int) -> None:
        """C-j / C-k: 操作している場所(階層)を保ったまま、隣の Project へ移る。

        右の中にいるときは、移った先でも右の中にいる。
        移った先に右へ出せるペインが無いとき(終了済みだけの Project など)は、一覧へ戻って
        その Project の SESSIONS に居る。
        """
        inside = self.slot.focused()
        names = [g[0].group for g in self.groups]
        if not names:
            return
        if self.ws in names:
            self.ws = names[(names.index(self.ws) + delta) % len(names)]
        else:
            self.ws = names[0]
        target = self.target_pane()
        if target:
            if inside:
                self.enter_pane(target)
            elif self.level == PANE:
                self.slot.show(target)
        elif inside or self.level == PANE:
            self.slot.show("")
            if self.slot.ui:
                tmux("select-pane", "-t", self.slot.ui)
            self.level, self.inside = SESSIONS, False
            self.message = "No pane to show in %s" % self.ws
        if self.level == SESSIONS and self.current() is None:
            self.message = "Nothing in %s" % self.ws

    def enter_pane(self, pane_id: str) -> None:
        """pane_id のペインを右に出して、その中へ入る。"""
        self.slot.show(pane_id)
        if self.managed.get(pane_id, {}).get("role") == "worker":
            self.message = "View only. Use worker send from the parent."
            return
        if not self.inside and self.level != PANE:
            self.back_level = self.level       # 右から戻ったときに居る階層
        if self.slot.focus():
            self.level, self.inside = PANE, True
        else:
            self.message = "Could not open the session"

    def tick(self):
        """キー入力が途切れたときに行う。右のペインの入れ替えと、利用者の居場所の確認。"""
        self.ticks += 1
        ui = self.slot.ui if self.slot.ready() else ""
        if ui:
            if not self.labelled:
                setup_window(ui)
                self.labelled = True
            if self.slot.moved:
                self.slot.moved, self.window_size = False, None    # 置き場を置き直したので、幅を決め直す
            self.window_size = apply_layout(ui, self.window_size)
        self.adopt_strays(ui)
        if not manager_visible():
            self.slot.restore()       # 見ていない間は、借りたペインを元の場所に置いておく
        elif self.confirm is None:
            self.slot.show(self.target_pane())
        inside = self.slot.focused()
        if inside:
            self.level = PANE
        elif self.inside:
            # 右から一覧へ戻ってきた
            self.level = self.back_level
        self.inside = inside
        if self.ticks % RELOAD_TICKS == 0:
            self.reload()

    def adopt_strays(self, ui: str) -> None:
        """管理画面の中で利用者が分けて作ったペインを、右に出しているセッションと同じ Project のペインにする。

        管理画面のペインは左(一覧と md)と右の2つだけ。それ以外は、借りているペインの元の場所
        (置き場のペインの隣)へ移し、一覧にその Project のペインとして出す。
        利用者がそのペインにいたなら、選んでいる行をそのペインにして、右に出して中に入ったままにする。
        """
        slot = self.slot
        if not ui or not slot.borrowed:
            return
        known = {ui, slot.placeholder, slot.borrowed}
        strays = [p.pane_id for p in raw_panes() if p.session == MANAGER and p.pane_id not in known]
        if not strays:
            return
        active = tmux("display-message", "-p", "-t", "=" + MANAGER + ":", "#{pane_id}").strip()
        for pane_id in strays:
            tmux("move-pane", "-d", "-h", "-s", pane_id, "-t", slot.placeholder)
            self.homes[pane_id] = self.ws
        self.window_size = None            # ペインが抜けたので、大きさを決め直す
        if active in strays:
            self.select_pane(self.ws, active)
            self.enter_pane(active)
        else:
            self.reload()

    # --- 描画 ---

    def state_attr(self, row):
        if row is None:
            return curses.A_DIM
        if row.state == "busy":
            return curses.color_pair(1)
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
        width = w - 1
        if self.picker is not None:
            help_lines = data.pack(["Dir:"] + data.picker_parts(self.picker[1]) + ["Esc: cancel"], width - 1)
        elif self.mover is not None:
            help_lines = data.pack(["Move to:"] + data.move_parts(self.mover[2]) + ["Esc: cancel"], width - 1)
        elif self.modeler is not None:
            help_lines = data.pack(["Model:"] + data.model_parts(self.modeler[3]) + ["Esc: cancel"], width - 1)
        elif self.inside or self.level == PANE:
            help_lines = data.pack(INSIDE_HELP, width - 1)
        elif self.level == SESSIONS and (self.management(self.current()) or {}).get("role") == "worker":
            help_lines = data.pack(("j/k: move", "p: parent", "q: back to projects",
                                    "J/K: scroll", "C-j/C-k: next/prev project"), width - 1)
        else:
            help_lines = data.pack(help_parts(self.level, self.all_ended, self.plain), width - 1)
        foot = len(help_lines) + 2
        body_h = max(1, h - foot)                  # 上から LIST、区切り線、NOTE
        list_h, note_h = data.split_heights(body_h)
        note_h = max(0, min(note_h, body_h - list_h - 1))
        current = self.current()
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
                        curses.A_REVERSE if chosen else (curses.A_DIM if away else self.state_attr(row)))
                continue
            indent = 5 if item.kind == "sub" else 3
            room = max(0, width - indent - 12)                       # 題名に 12 桁は残す
            left, full = data.item_parts(item, room=room)
            managed = self.management(item)
            replaced = False                                         # 右端を Worker / Parent の状態に差し替えた
            if managed:
                if managed["role"] == "worker":
                    left = "Worker " + managed["provider"] + " " + managed["id"][:8]
                    full, replaced = managed["state"], True
                else:
                    left = "Parent " + left
                    if managed["state"] == "starting":
                        full, replaced = "starting", True
            here = mine and current is not None and item.key == current.key
            chosen = here and self.level == SESSIONS
            held = here and self.level == PANE
            if chosen:
                put(scr, y, 0, " " * width, curses.A_REVERSE)
            dim = (away or item.kind == "sub" or self.level == PANE
                   or (item.row is not None and item.row.state == "ended"))
            attr = curses.A_REVERSE if chosen else (curses.A_BOLD if held else (curses.A_DIM if dim else 0))
            right = data.clip(full, room)
            rw = data.text_width(right)
            put(scr, y, indent, data.clip(left, max(1, width - indent - (rw + 2 if rw else 0))), attr)
            if right:
                put(scr, y, width - rw, right,
                    curses.A_REVERSE if chosen else (curses.A_DIM if away else self.state_attr(item.row)))
            if right and right == full and not replaced and data.context_warning(item.row):
                # キャッシュ切れ・肥大化のセッションは、コンテキスト量だけを警告色で描き直す
                x = width - rw
                for text, kind in data.right_segments(item.row, room=room):
                    if kind == "context":
                        put(scr, y, x, text, curses.color_pair(3) | curses.A_BOLD
                            | (curses.A_REVERSE if chosen else 0))
                    x += data.text_width(text) + 2
        if not self.groups:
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
        if self.picker is not None:
            where = self.picker[0]
        elif self.modeler is not None:
            where = "%s  >  %s" % (self.modeler[2], self.modeler[0])
        elif self.level == PANE and current is not None:
            where += "  >  " + data.item_parts(current)[0]
        put(scr, y0 + 1, len(label), " " + where)
        choosing = self.picker is not None or self.mover is not None or self.modeler is not None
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
        managed = self.management(item)
        worker = managed and managed["role"] == "worker"
        if worker:
            lines = data.wrap("View only. Use worker send or worker stop from the parent.", text_w)
            for key in ("id", "dispatch_id", "context_id", "cwd"):
                lines.extend(data.wrap(key + ": " + managed[key], text_w))
        elif item is None:
            if self.ws is not None:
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
                                           title="WORKER" if worker else "NOTE",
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
        title = "プロジェクトを編集" if self.adder["edit"] is not None else "プロジェクトを作成"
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

        rows.append((None, "メインフォルダ（必須・1つ）", curses.A_BOLD))
        entry(F_PATH, "  ", ADD_FIELDS[F_PATH][1])
        rows.append((None, "", 0))
        for i in range(F_NAME, F_DIRS):
            name, hint = ADD_FIELDS[i]
            entry(i, data.pad(name, 8), hint)
        rows.append((None, "", 0))
        rows.append((None, "サブフォルダ（任意・複数）", curses.A_BOLD))
        rows.append((None, "1行に1件。相対パスはメインが起点", curses.A_DIM))
        for i in range(F_DIRS, len(values)):
            if i == len(values) - 1:
                entry(i, " ＋ ", "フォルダを追加")
            else:
                entry(i, " %2d  " % (i - F_DIRS + 1), "空欄で削除")

        # 多数のサブフォルダや小さい端末でも入力中の行を表示する。
        start = 2 if height >= 18 else 1
        hints = ["上下で移動   Tab 補完   Ctrl-u 消去", "Enter 次へ   Esc 取消"]
        if field == len(values) - 1:
            hints[-1] = "Enter 保存   Esc 取消"
        hints.insert(0, "最後の空行で Enter を押すと保存")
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

    def start(self, ws, claude: bool) -> None:
        """Project ws で新しい窓を作る。root の下の subdirs があれば、先にディレクトリを選ばせる。

        claude が真なら、窓のシェルに claude のコマンドを打ち込む。偽ならシェルだけ。
        コマンドは起動する場所が決まってから作る(Project の範囲のうち、その場所の外を --add-dir で渡すため)。
        """
        if ws is None:
            self.message = "No project selected"
            return
        dirs = data.project_dirs(ws.project)
        if len(dirs) == 1:
            self.launch(ws.group, dirs[0][1], data.claude_command(ws.project, dirs[0][1]) if claude else "")
        else:
            self.picker = (ws.group, dirs, claude, ws.project)

    def handle_picker(self, ch) -> None:
        """ディレクトリを選んでいる間のキー。1〜9 で決める。Esc で取り消す。ほかのキーは受けない。"""
        group, dirs, claude, project = self.picker
        if ch == "\x1b":
            self.picker = None
            self.message = "Cancelled"
            return
        cwd = data.pick_dir(dirs, ch)
        if cwd:
            self.picker = None
            self.message = ""
            self.launch(group, cwd, data.claude_command(project, cwd) if claude else "")

    def launch(self, group: str, cwd: str, command: str) -> str:
        """Project の tmux セッション(mw-<Project 名>)に cwd で窓を作り、選んでいる行をその窓にして、右に出して中へ入る。

        選んでいる行ごと移すので、NOTE に元からあったセッションの md が残らない。
        その窓で claude が起動すると、同じ行がそのセッションになり、NOTE もその md になる。
        作ったペインの ID を返す。作れなかったら空。
        """
        if not os.path.isdir(cwd):
            self.message = "Directory not found: %s" % data.short_path(cwd)
            return ""
        pane = open_window(group, cwd, command)
        if not pane:
            self.message = "Could not open a tmux window"
            return ""
        self.ws = group
        self.select_pane(group, pane)
        self.enter_pane(pane)
        return pane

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
        else:
            self.modeler = (mode, row, item.group, item.project)
            title = data.clip(row.title, 40)
            # 幅が狭いと後ろが切れるので、何をするかを先に、題名を後ろに書く
            if mode == "rotate":
                self.message = 'Rotate%s = close it, start fresh from its note: "%s"' % (
                    " (busy)" if row.state == "busy" else "", title)
            else:
                self.message = 'Fork = new session from its note: "%s"' % title

    def handle_modeler(self, ch) -> None:
        """モデルを選んでいる間のキー。1 か Enter で Project の既定、2〜4 で指定。Esc で取り消す。ほかのキーは受けない。"""
        mode, row, group, project = self.modeler
        if ch == "\x1b":
            self.modeler = None
            self.message = "Cancelled"
            return
        if ch == curses.KEY_ENTER:
            ch = "\n"
        found, model = data.pick_model(project, ch)
        if found:
            self.modeler = None
            self.message = ""
            self.handoff(mode, row, group, project, model)

    def handoff(self, mode: str, row, group: str, project, model: str) -> None:
        """モデルが決まった後。元のセッションと同じ Project・同じ cwd で、引き継ぎの文を付けて claude を起動する。

        subdirs のある Project でも、ディレクトリは選ばせない(元のセッションの cwd を使う)。
        rotate は、先に元のセッションを閉じる(Note は残る)。閉じられなければ起動しない。
        """
        cwd = data.handoff_cwd(row, project)
        if not os.path.isdir(cwd):
            self.message = "Directory not found: %s" % data.short_path(cwd)
            return
        command = data.claude_command(project, cwd, model=model, prompt=data.handoff_prompt(row, mode))
        if mode == "rotate":
            if not close_session(row):
                self.message = 'Could not close "%s". Not rotated' % data.clip(row.title, 40)
                return
            wait_exit([row.pid], ROTATE_WAIT)
            if data.pid_alive(row.pid):
                # 終了シグナルは届いたが、まだ終わっていない。2つ同時に動かさないよう、新しいセッションは起動しない
                self.message = 'Still closing "%s". Not rotated. Press f on it once it has ended' % (
                    data.clip(row.title, 30))
                return
        pane = self.launch(group, cwd, command)
        if not pane:
            return
        home = data.match_project(cwd, self.projects)
        if group != data.OTHER and (home.name if home is not None else data.OTHER) != group:
            self.pending[pane] = group      # cwd だけでは同じ Project に入らない。起動したら Note の project: に書く
        if not self.message:
            self.message = ('Rotated "%s"' if mode == "rotate" else 'Forked "%s"') % data.clip(row.title, 40)

    # --- 新しい Project を足す ---

    def start_add(self, item) -> None:
        """N: 新しい Project を足す。先にパス、次に名前を打ち込ませる。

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
            self.message = "%s has no settings. Press N to add a project" % data.OTHER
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

        Enter で次の項目へ(最後の空の DIR の行では足す)。上下で項目を移る。Esc で取り消す。
        """
        adder = self.adder
        field = adder["field"]
        text = adder["values"][field]
        last = len(adder["values"]) - 1
        self.message = ""
        if ch == "\x1b":
            self.adder = None
            self.message = "Cancelled"
        elif ch in ("\n", "\r") or ch == curses.KEY_ENTER:
            if field < last:
                adder["field"] = field + 1
            else:
                self.submit_add()
        elif ch == curses.KEY_DOWN:
            adder["field"] = min(last, field + 1)
        elif ch == curses.KEY_UP:
            adder["field"] = max(0, field - 1)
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
                    self.message = "先にメインフォルダを指定してください"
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
        self.reload()
        self.ws, self.level = project.name, PROJECTS
        self.message = '%s project "%s" (%s)' % ("Added" if old is None else "Saved", project.name,
                                                 data.short_path(project.root))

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
        try:
            written = data.assign_project(row.session_id, name, projects, row.cwd)
        except (OSError, ValueError) as e:
            self.message = "Could not move: %s" % e
            return
        self.reload()
        # 移した行を選んだままにする(その行が入った Project へ付いていく)
        for g, children in self.groups:
            if any(c.key == key for c in children):
                self.ws = g.group
                self.inner[g.group] = key
                break
        if written:
            self.message = 'Moved to "%s"' % written
        elif name:
            self.message = 'Already in "%s" by its directory. Override removed' % name
        else:
            self.message = "Override removed. Now in %s" % self.ws

    # --- キー ---

    def handle_confirm(self, ch, item):
        target, self.confirm = self.confirm, None
        if ch != "y" or item is None or target != item.key:
            self.message = "Cancelled"
        elif item.row is None:
            self.slot.restore()
            ok = tmux_ok("kill-pane", "-t", item.pane.pane_id)
            self.message = "Closed the pane" if ok else "Could not close the pane"
            self.reload()
        else:
            ok = close_session(item.row)
            self.message = ('Closed "%s"' if ok else 'Could not close "%s"') % item.row.title
            if ok:
                wait_exit([item.row.pid])
            self.reload()

    def leave(self, target: str = "") -> None:
        """借りているペインを戻してから、管理用のセッションを離れる。"""
        self.slot.restore()
        ok = switch_to(target) if target else tmux_ok("switch-client", "-l")
        if not ok:
            self.message = "Could not switch"

    def management(self, item):
        if item is not None:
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
        parent_id = current["id"] if current and current["role"] == "parent" else None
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
                self.message = "No sessions in %s. Press n to start Claude Code" % ws.group
        elif ch == "e":
            self.start_edit(ws)
        elif ch in ("x", "o", "r", "m", "f", "R"):
            self.message = "Press Enter to open the project, then %s on a session" % ch

    def key_session(self, ch, item):
        """1つの Project の中の行でのキー。"""
        row = item.row
        pane = item.pane
        managed = self.management(item)
        if managed and managed["role"] == "worker":
            self.message = "View only. Use worker send or worker stop from the parent."
            return
        if managed and ch == "r" and row and row.state == "ended":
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
        elif ch in ("\n", "\r", "i") or ch == curses.KEY_ENTER:
            if row.state == "ended":
                self.message = "Session has ended. Press r to resume"
            elif pane is None:
                self.message = "This session is not in a tmux pane"
            else:
                self.enter_pane(pane.pane_id)
        elif ch == "x":
            if row.state == "ended":
                self.message = "Session has already ended"
            else:
                self.confirm = item.key
                self.message = 'Close Claude Code session "%s"%s? (y/n)' % (
                    data.clip(row.title, 40), " (busy)" if row.state == "busy" else "")
        elif ch == "e":
            edit_note(self.scr, row)
            self.reload()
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
            if row.state != "ended":
                self.message = "Only ended sessions can be resumed"
            elif not row.cwd or not os.path.isdir(row.cwd):
                self.message = "Could not find the directory of this session"
            else:
                # 元の作業ディレクトリで、同じ Project の窓として再開する
                self.launch(item.group, row.cwd, resume_command(row.session_id, item.project, row.cwd))

    def run(self):
        self.reload()
        while True:
            self.draw()
            try:
                ch = self.scr.get_wch()   # 文字は str、矢印などは int で返る
            except curses.error:
                self.tick()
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
                self.reload()
            elif ch == "a":
                self.plain = not self.plain
                self.message = "Showing panes without Claude Code" if self.plain else (
                    "Hiding panes without Claude Code")
                self.reload()
            elif ch == "p":
                self.parent(ws, item)
            elif ch == "n":
                self.start(ws, True)
            elif ch == "s":
                self.start(ws, False)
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


def _main(stdscr):
    curses.curs_set(0)
    curses.use_default_colors()
    curses.init_pair(1, curses.COLOR_GREEN, -1)
    curses.init_pair(2, curses.COLOR_YELLOW, -1)
    curses.init_pair(3, curses.COLOR_RED, -1)      # キャッシュ切れ・肥大化のコンテキスト量
    stdscr.timeout(TICK_MS)
    screen = Screen(stdscr)
    screen.slot.restore()                 # 前回の入れ替えが残っていれば戻す
    atexit.register(screen.slot.restore)
    for sig in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(sig, lambda *_: sys.exit(0))
    screen.run()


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
