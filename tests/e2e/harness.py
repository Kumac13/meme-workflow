"""e2e の1本が使う、使い捨ての環境。

1本ごとに、一時フォルダ・HOME・tmux サーバー(ソケット)・状態の置き場を分ける。利用者の設定、履歴、
~/.claude、動いている tmux には触らない。会話を始める操作はしない。会話の行は、登録の記録と cat のペインで作る。
"""
import errno
import fcntl
import json
import os
from pathlib import Path
import re
import shutil
import signal
import struct
import subprocess
import sys
import tempfile
import termios
import threading
import time
import uuid

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "tests"))
import guard  # noqa: E402,F401  本物の claude / codex を起動できなくする

MANAGER = "meme-workflow"
LIMIT = 12          # 1つの確認を待つ上限(秒)。過ぎたら失敗
STEP = 0.05         # 見直す間隔(秒)
COLS, ROWS = 200, 60
MARK = "=====e2e====="       # 1回の tmux でまとめて読むときの区切り

ENTER, ESC, TAB, DOWN, UP = "\r", "\x1b", "\t", "\x1b[B", "\x1b[A"


def ctrl(letter):
    return chr(ord(letter) & 0x1f)


# 利用者のシェルと同じく、ペインの bash に打ち込まれた行はここの関数を通る
PROFILE = r'''
unset HISTFILE
PS1='$ '
PATH="$E2E_PATH"
meme-workflow() { "$E2E_PYTHON" -m meme_workflow "$@"; }
'''
# 上と同じことをする fish の設定
FISH = r'''
set -g fish_greeting
set -gx PATH (string split : $E2E_PATH)
function fish_prompt; echo '$ '; end
function meme-workflow; $E2E_PYTHON -m meme_workflow $argv; end
'''
EDITOR = 'echo EDITOR-OPEN\nread -r line\necho EDITED >> "$1"\n'


class Failure(Exception):
    pass


class Stopped(BaseException):
    """INT / TERM を受けた。"""


def on_signal(number, _):
    raise Stopped(number)


def processes():
    """pid → (親の pid, 起動時刻, コマンド)"""
    out = subprocess.run(["/bin/ps", "-axww", "-o", "pid=,ppid=,lstart=,command="],
                         capture_output=True, text=True, errors="replace").stdout
    rows = (line.split(None, 7) for line in out.splitlines())
    return {int(r[0]): (int(r[1]), " ".join(r[2:7]), r[7]) for r in rows if len(r) == 8}


def alive(pid):
    try:
        os.kill(pid, 0)
    except OSError as e:
        return e.errno == errno.EPERM
    return True


class World:
    def __init__(self, name, verbose=False):
        self.name, self.verbose, self.passed = name, verbose, 0
        self.parent = os.getppid()
        self.client = self.master = None
        self.label = "(準備)"
        self.ui = self.placeholder = ""
        self.seen = ""          # 最後に見たとき、右に借りていたペイン
        self.said = None
        self.source = ROOT
        self.home = Path(tempfile.mkdtemp(prefix="mw-e2e-%s." % name, dir="/tmp")).resolve()
        self.socket = str(self.home / "socket")
        self.config = self.home / "config"
        self.real_tmux = shutil.which("tmux")
        if not self.real_tmux:
            raise Failure("tmux がない")

    # ---------- 準備 ----------

    def start(self, shell="/bin/bash", nested=False):
        """HOME の中身と tmux サーバーを用意し、本物の端末(pty)でつなぐ。

        nested なら、別の tmux サーバーの中からつなぐ。打ったキーは、外側の tmux を通って届く。
        """
        self.outer = str(self.home / "outer") if nested else ""
        (self.home / ".config/fish").mkdir(parents=True)
        (self.home / ".config/fish/config.fish").write_text(FISH)
        # 新しい HOME の fish は、最初の起動で補完を裏で作り、その間は本当にコマンドが動いている。置き場があれば作らない
        (self.home / ".cache/fish/generated_completions").mkdir(parents=True)
        for folder in ("bin", "config/sessions", "config/session-notes"):
            (self.home / folder).mkdir(parents=True)
        (self.home / "bin/tmux").symlink_to(self.real_tmux)
        (self.home / ".bash_profile").write_text(PROFILE)
        (self.home / "editor.sh").write_text(EDITOR)
        path = "%s/bin:/usr/bin:/bin" % self.home
        self.env = dict(
            HOME=str(self.home), PATH=path, E2E_PATH=path, E2E_PYTHON=sys.executable, SHELL=shell,
            LANG="en_US.UTF-8", TERM="xterm-256color", BASH_SILENCE_DEPRECATION_WARNING="1", TMPDIR=str(self.home), HISTFILE="/dev/null",
            PYTHONPATH=str(self.source), EDITOR="sh %s/editor.sh" % self.home,
            MEME_WORKFLOW_CLAUDE_HOME=str(self.config))
        self.tmux("new-session", "-d", "-s", "start", "-x", str(COLS), "-y", str(ROWS))
        self.tmux("set-option", "-s", "escape-time", "0")
        self.server = int(self.tmux("display-message", "-p", "#{pid}"))
        self.attach()
        # 試しているのが、このチェックアウトのコードであることを確かめる
        found = self.python("import meme_workflow; print(meme_workflow.__file__)")
        self.until("このチェックアウトのコードを動かしている",
                   lambda: Path(found).resolve() == (self.source / "meme_workflow/__init__.py").resolve(), found)

    def attach(self):
        self.master, slave = os.openpty()
        self.resize(COLS, ROWS)

        def terminal():
            os.setsid()
            fcntl.ioctl(slave, termios.TIOCSCTTY, 0)

        command = [self.real_tmux, "-S", self.socket, "attach-session", "-t", "start"]
        if self.outer:
            command = [self.real_tmux, "-S", self.outer, "-f", "/dev/null", "new-session", "exec " + " ".join(command),
                       ";", "set-option", "-g", "prefix", "None", ";", "set-option", "-g", "status", "off",
                       ";", "set-option", "-g", "mouse", "on", ";", "set-option", "-s", "escape-time", "0"]
        self.client = subprocess.Popen(command,
                                       env=self.env, cwd=self.home, stdin=slave, stdout=slave, stderr=slave, preexec_fn=terminal)
        os.close(slave)
        threading.Thread(target=self.drain, args=(self.master,), daemon=True).start()
        self.until("端末がつながる", lambda: self.on() == "start")

    @staticmethod
    def drain(fd):
        try:
            while os.read(fd, 65536):
                pass
        except OSError:
            pass

    def resize(self, cols, rows):
        fcntl.ioctl(self.master, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))
        if self.client:
            os.kill(self.client.pid, signal.SIGWINCH)

    def note_file(self, sid):
        return self.config / "session-notes" / (sid + ".md")

    def session(self, name, cwd, mark, status="idle"):
        """名前 name の tmux セッションに cat のペインを1つ置き、会話として登録する。(セッション ID, ペイン, pid)"""
        pane, pid = self.tmux("new-session", "-d", "-s", name, "-x", str(COLS), "-y", str(ROWS), "-c", str(cwd), "-P", "-F",
                              "#{pane_id} #{pane_pid}", "/bin/bash", "-c", "echo %s; exec /bin/cat -v" % mark).split()
        sid = str(uuid.uuid4())
        (self.config / "sessions" / (sid + ".json")).write_text(json.dumps(dict(
            pid=int(pid), sessionId=sid, cwd=str(cwd), tmux="x:@0." + pane, name=name, status=status, statusUpdatedAt=1)))
        return sid, pane, int(pid)

    def fixture(self):
        """Project 2つ(alpha はサブフォルダと既定のモデルあり)、動いているセッション2つ、終了済み2つ。"""
        self.a, self.b = self.home / "repo-a", self.home / "repo-b"
        for folder in (self.a / "sub1", self.a / "sub2", self.b):
            folder.mkdir(parents=True)
        self.projects = self.config / "projects.json"
        self.projects.write_text(json.dumps(dict(version=1, projects=[
            dict(name="alpha", root=str(self.a), subdirs=["sub1", "sub2"], default_model="fable"),
            dict(name="beta", root=str(self.b))])))
        self.sid_a, self.pane_a, self.pid_a = self.session("aa", self.a, "P-ONE")
        self.plain = self.tmux("split-window", "-h", "-d", "-t", "=aa:", "-c", str(self.a), "-P", "-F", "#{pane_id}",
                               "echo P-TWO; exec /bin/cat -v")
        self.sid_b, self.pane_b, self.pid_b = self.session("bb", self.b, "P-BB", "busy")
        self.sid_e, self.sid_o = str(uuid.uuid4()), str(uuid.uuid4())
        self.note_file(self.sid_a).write_text("---\ntask: 1067\nstatus: 実装\n---\n\n# 目的\n目的A\nNOTE-BODY-A\n"
                                              + "".join("ROW-%02d\n" % i for i in range(80)))
        self.note_file(self.sid_e).write_text("---\ncwd: %s/sub1\n---\n# 目的\n終了した目的\nNOTE-BODY-E\n" % self.a)
        self.note_file(self.sid_o).write_text("# 目的\n場所不明の目的\nNOTE-BODY-O\n")

    def tig(self):
        """偽の tig。受け取った引数と作業フォルダを出し、q で終わる。"""
        path = self.home / "bin/tig"
        path.write_text('#!/bin/bash\necho "TIG $* in $(pwd -P)"\nwhile read -rsn1 key; do [ "$key" = q ] && exit; done\n')
        path.chmod(0o755)

    def git(self, folder, *args):
        out = subprocess.run(["git", "-C", str(folder), "-c", "user.name=t", "-c", "user.email=t@example.com", *args],
                             env=self.env, capture_output=True, text=True, timeout=10)
        if out.returncode:
            raise Failure("git %s: %s" % (" ".join(args), out.stderr))
        return out.stdout.strip()

    def repository(self, folder):
        """folder を、commit が1つある main の checkout にする。"""
        self.git(folder, "init", "-q", "-b", "main")
        (folder / "a.txt").write_text("a\n")
        self.git(folder, "add", ".")
        self.git(folder, "commit", "-qm", "first")

    # ---------- 操作 ----------

    def tmux(self, *args, check=True):
        # cwd も渡す。run-shell は呼んだ側の作業ディレクトリで動き、Python はそこにあるパッケージを先に読む
        out = subprocess.run([self.real_tmux, "-S", self.socket, "-f", "/dev/null", *args], env=self.env, cwd=self.home,
                             capture_output=True, text=True, errors="replace", timeout=10)
        if check and out.returncode:
            raise Failure("tmux %s: %s" % (" ".join(args), out.stderr.strip()))
        return out.stdout.rstrip("\n")

    def inside_env(self):
        """tmux の中で実行したのと同じ環境。TMUX があれば、tmux はほかのソケットを見に行かない。"""
        return dict(self.env, TMUX="%s,%d,0" % (self.socket, self.server))

    def python(self, code, *args):
        out = subprocess.run([sys.executable, "-c", code, *map(str, args)], env=self.inside_env(), cwd=self.home,
                             capture_output=True, text=True, timeout=10)
        if out.returncode:
            raise Failure(out.stderr)
        return out.stdout.strip()

    def cli(self, *args, body="", tail=(), **env):
        """meme-workflow を実行して、--json の data を返す。tail は -- の後に渡すもの。"""
        out = subprocess.run([sys.executable, "-m", "meme_workflow", *args, "--json", *(("--", *tail) if tail else ())], env=dict(self.inside_env(), **env),
                             cwd=self.home, input=body, capture_output=True, text=True, timeout=30)
        if out.returncode:
            raise Failure("meme-workflow %s: %s%s" % (" ".join(args), out.stdout, out.stderr))
        return json.loads(out.stdout)["data"]

    def keys(self, *keys):
        """端末から打つ。tmux のキーの割り当ても、実際の操作と同じに通る。"""
        for key in keys:
            os.write(self.master, key.encode())

    def prefix(self, key):
        """tmux の prefix(この環境では Ctrl-b)の後に key を打つ。"""
        self.keys(ctrl("b"), key)

    def open(self, label, **expected):
        """端末のシェルから meme-workflow を実行する。"""
        self.keys("meme-workflow", ENTER)
        self.until(label, lambda: self.on() == MANAGER and self.option("@mw_ui"))
        self.locate()
        self.expect(label, **expected)

    def run(self, *args):
        """管理画面を表示したまま、tmux の `:` から打つのと同じように実行する。終わるまで戻らない。"""
        self.said = self.home / "said"          # 失敗したときに出す
        self.tmux("run-shell", "-t", "=%s:" % MANAGER, "'%s' -m meme_workflow %s > '%s' 2>&1" % (
            sys.executable, " ".join(args), self.said), check=False)
        self.locate()

    def locate(self):
        self.ui, self.placeholder = self.option("@mw_ui"), self.option("@mw_placeholder")

    # ---------- いまの状態 ----------

    def option(self, name):
        return self.tmux("show-options", "-v", "-t", "=%s:" % MANAGER, name, check=False)

    def info(self, target, field):
        return self.tmux("display-message", "-p", "-t", target, "#{%s}" % field, check=False)

    def on(self):
        """端末が映している tmux セッション。"""
        return self.tmux("list-clients", "-F", "#{client_session}", check=False)

    def panes(self, session=MANAGER):
        return self.tmux("list-panes", "-s", "-t", "=" + session, "-F", "#{pane_id}", check=False).split()

    def sessions(self):
        return set(self.tmux("list-sessions", "-F", "#{session_name}").split())

    def sides(self):
        """会話の隣に開いたペイン。ID → (tmux セッション, 名前)"""
        rows = (line.split("\t") for line in self.tmux(
            "list-panes", "-a", "-F", "#{pane_id}\t#{session_name}\t#{@mw_owner}\t#{@mw_title}").splitlines())
        return {pane: (session, title) for pane, session, owner, title in rows if owner}

    def homes(self):
        return dict(line.split(" ", 1) for line in
                    self.tmux("list-panes", "-a", "-F", "#{pane_id} #{session_name}").splitlines())

    def capture(self, pane, *options):
        return self.tmux("capture-pane", "-p", *options, "-t", pane, check=False) if pane else ""

    def notices(self):
        """端末の一番下の行に出した知らせ(tmux の記録)。"""
        return "\n".join(line for line in self.tmux("show-messages", check=False).splitlines() if " message: " in line)

    def state(self):
        """画面と tmux の状態。tmux は1回だけ起動する(右に出すペインが替わったときだけ、もう1回)。"""
        parts = self.tmux(
            "list-panes", "-a", "-F", "\t".join("#{%s}" % f for f in (
                "pane_id", "session_name", "window_active", "pane_active", "pane_width", "@mw_borrowed", "@mw_owner", "@mw_title")),
            ";", "display-message", "-p", MARK, ";", "list-clients", "-F", "#{client_session}", ";", "display-message", "-p", MARK,
            ";", "capture-pane", "-p", "-t", self.ui or "%none", ";", "display-message", "-p", MARK,
            ";", "capture-pane", "-p", "-t", self.seen or "%none", check=False).split(MARK + "\n")
        rows, client, shown, right = (parts + [None] * 3)[:4]      # 無いペインがあれば、そこから後は出ない
        rows = [row.split("\t") for row in rows.splitlines()]
        mine = [row for row in rows if row[1] == MANAGER]
        borrowed = mine[0][5] if mine else ""
        if right is None or borrowed != self.seen:
            self.seen, right = borrowed, self.capture(borrowed)
        shown = (shown or "").rstrip("\n")
        lines = shown.split("\n")
        at = next((i for i, line in enumerate(lines) if re.match("─ (NOTE|PROJECT)", line)), len(lines))
        mode = [line for line in lines if re.match(" (PROJECTS|SESSIONS|INPUT) ", line + " ")]
        return dict(screen=shown, list="\n".join(lines[:at]), note="\n".join(lines[at:]), rule="".join(lines[at:at + 1]),
                    level=mode[-1].strip() if mode else "", borrowed=borrowed, right=right,
                    inside=next((row[0] for row in mine if row[2] == row[3] == "1"), "") not in (self.ui, self.placeholder),
                    on=(client or "").rstrip("\n"), panes=len(mine), named=sum(bool(row[6] and row[7]) for row in mine),
                    width=next((int(row[4]) for row in rows if row[0] == self.ui), 0), homes={row[0]: row[1] for row in rows})

    # ---------- 確認 ----------

    def until(self, label, check, detail=None):
        """check が真になるまで、短い間隔で待つ。"""
        self.label = label
        end = time.monotonic() + LIMIT
        while True:
            if os.getppid() != self.parent:
                raise Stopped(signal.SIGHUP)        # 動かしていた側が居なくなった
            value = check()
            if value:
                break
            if time.monotonic() >= end:
                raise Failure("値: %r" % (value if detail is None else detail,))
            time.sleep(STEP)
        self.passed += 1
        if self.verbose:
            print("  ok  " + label, flush=True)
        return value

    def stays(self, label, check, seconds=1):
        """check がずっと真であることを確かめる。「起きないこと」は待っても現れないので、短い固定の時間だけ見張る。"""
        self.label = label
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            if not check():
                raise Failure("途中で変わった")
            time.sleep(STEP)
        self.passed += 1
        if self.verbose:
            print("  ok  " + label, flush=True)

    def expect(self, label, **expected):
        """画面と状態が、全部同時に期待どおりになるまで待つ。

        文字列を含む: screen / list / note / rule / right(先頭に no_ を付けると、含まない)
        等しい: level / borrowed / inside / on / panes / width。homes は {ペイン: tmux セッション}
        """
        def wrong():
            now, bad = self.state(), []
            for key, want in expected.items():
                absent = key.startswith("no_")
                have = now[key[3:] if absent else key]
                if key in ("level", "borrowed", "inside", "on", "panes", "width"):
                    good = have == want
                elif key == "homes":
                    have = {pane: have.get(pane) for pane in want}
                    good = have == want
                else:
                    good = all((text in have) != absent for text in ([want] if isinstance(want, str) else want))
                if not good:
                    bad.append("%s: 期待 %r / 実際 %r" % (key, want, have))
            return now, bad

        last = []

        def check():
            now, last[:] = wrong()
            if not last and expected.get("panes", 0) > 2:       # 隣のペインは、できた後に印と名前が付く
                last.extend(["印の付いた隣のペイン: %d" % now["named"]] if now["named"] != expected["panes"] - 2 else [])
            return not last
        try:
            self.until(label, check)
        except Failure:
            raise Failure("\n".join(last)) from None

    def pictures(self):
        """失敗したときに出す、全部のペインの画面。"""
        out = []
        listed = self.tmux("list-panes", "-a", "-F", "#{pane_id} #{session_name}:#{window_index}.#{pane_index} "
                           "#{pane_width}x#{pane_height} #{pane_current_command}", check=False)
        for line in listed.splitlines():
            out += ["--- " + line, re.sub(r"\n\s*\n+", "\n", self.capture(line.split()[0]))]
        if self.said:
            out += ["--- 最後に実行した meme-workflow の出力", self.said.read_text() if self.said.exists() else ""]
        return "\n".join(out)

    # ---------- 片付け ----------

    def close(self):
        """自分が作ったプロセス・tmux サーバー・一時フォルダを消す。"""
        for number in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
            signal.signal(number, signal.SIG_IGN)
        server = getattr(self, "server", None)
        known = processes()
        own = {server} if server in known and self.socket in known[server][2] else set()
        grown = True
        while grown:
            more = {pid for pid, row in known.items() if row[0] in own} - own
            own |= more
            grown = bool(more)
        if os.path.exists(self.socket):
            subprocess.run([self.real_tmux, "-S", self.socket, "kill-server"], capture_output=True, timeout=10)
        if getattr(self, "outer", ""):
            subprocess.run([self.real_tmux, "-S", self.outer, "kill-server"], capture_output=True, timeout=10)
        if self.client:
            self.client.terminate()
            self.client.wait()
        if self.master is not None:
            os.close(self.master)

        def left():
            now = processes()
            return [pid for pid in own if pid in now and now[pid][1:] == known[pid][1:]]
        end = time.monotonic() + 1.5
        while left() and time.monotonic() < end:
            time.sleep(STEP)
        for pid in left():
            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        for _ in range(20):
            shutil.rmtree(self.home, ignore_errors=True)
            if not self.home.exists():
                break
            time.sleep(STEP)
