"""裏で動かしておく server。登録は projects.json、動かす場所は tmux のペイン。

ペインは shells.SERVERS という tmux セッションに作り、@mw_server に登録の id を付ける。操作の対象は、いつもこの印で探す。
id は projects.json の登録に書いてあるので、Project の名前やフォルダを変えても、動いているものとの対応は切れない。
右に借りている間は、元の場所に置き場のペインが居るので、tmux のセッション名や窓の位置では決めない。
止まってもペインは残し(remain-on-exit)、同じペインで起動し直す。状態、終了コード、止まった時刻は tmux から読む。
「動かしておくもの」か「自分で止めたもの」かは、マシンを再起動しても要るので DB に置く。

1つの server の操作は、server ごとのロック(hold)で同時に1つだけにする。終わるのを待っている間は、そのロックのファイルに
STOPPING と書いておき、一覧と server list はそれを読む。待つ処理が途中で居なくなればロックも外れるので、stopping のまま残らない。
一覧からの操作は、`python -m meme_workflow.servers` を裏で動かして待つ。一覧を閉じても入れ替えても、最後まで進む。

同じ URL で確かめている間に、別の担当が server を止めたり起動し直したりすると、確かめる先が変わる。
確かめる人は `server check begin` で印(server_checks)を付け、`server check end` で外す。印のある間は、ほかの人の
stop / restart / remove(一覧の x / R も)を断る。起動ごとに変わる印(@mw_server_launch)を始めと終わりで比べ、
入れ替わったか分からなければ、確かめ直すよう返す。印は、担当が付けたものなら担当が終わったとき、ほかは期限で外れる。
"""
import hashlib
import json
import os
import shlex
import signal
import sqlite3
import subprocess
import sys
import time
import uuid
from collections import defaultdict
from contextlib import closing, contextmanager
from datetime import datetime, timezone
import fcntl

from . import data, shells, store
from .sessions import tmux, tmux_ok
from .store import Error

SCHEMA = "CREATE TABLE IF NOT EXISTS servers(id TEXT PRIMARY KEY, keep_running INTEGER NOT NULL)"
# 確かめている間の印。launch は始めたときの起動の印、dispatch は付けた担当(担当が終われば外れる)、expires は期限(UNIX 秒)
CHECKS = """CREATE TABLE IF NOT EXISTS server_checks(id TEXT PRIMARY KEY, server_id TEXT NOT NULL, holder TEXT NOT NULL,
    dispatch TEXT, launch TEXT NOT NULL, created REAL NOT NULL, expires REAL NOT NULL)"""
CHECK_MINUTES = 30
STOP_WAIT = 10.0      # 終了シグナルを送ってから、終わるのを待つ秒数。過ぎても動いていれば、起動し直さない
STOPPING = b"stopping"
SAID = "@mw_server_said"      # 裏で待った結果の知らせ。管理用の tmux セッションに、1行に1つの JSON で足していく


def register(groups):
    commands = groups.add_parser("server").add_subparsers(dest="action", required=True)
    add = commands.add_parser("add", help="register a server: add NAME --project PROJECT -- COMMAND...")
    add.add_argument("name")
    add.add_argument("--project", required=True)
    add.add_argument("--cwd", help="default: the main folder of the project")
    add.add_argument("--port", type=int, help="port number to show in the list")
    commands.add_parser("list")
    for action in ("stop", "restart", "logs", "remove"):
        commands.add_parser(action).add_argument("server", metavar="PROJECT/NAME")
    start = commands.add_parser("start")
    start.add_argument("server", metavar="PROJECT/NAME", nargs="?")
    start.add_argument("--all", action="store_true", help="start the stopped servers you did not stop yourself")
    commands.add_parser("autostart", help="start them when you log in to macOS").add_argument(
        "change", choices=("install", "remove"))
    checks = commands.add_parser("check", help="keep others from stopping or restarting a server while you check it").add_subparsers(
        dest="step", required=True)
    begin = checks.add_parser("begin")
    begin.add_argument("server", metavar="PROJECT/NAME")
    begin.add_argument("--holder", help="who is checking (default: the worker's title, or the calling session)")
    begin.add_argument("--minutes", type=float, default=CHECK_MINUTES, help="the mark ends by itself after this (default: 30)")
    checks.add_parser("end").add_argument("check_id")
    checks.add_parser("list")


# ---------- 状態 ----------

def server_panes() -> dict:
    """{@mw_server の値: ペインの状態}。tmux が動いていなければ空。読めなければ Error(無いものとして二重に起動しないため)。"""
    names = ("mw_server", "id", "pid", "dead", "status", "signal", "dead_at", "started_at", "stopped", "launch")
    fmt = "\t".join(("#{@mw_server}", "#{pane_id}", "#{pane_pid}", "#{pane_dead}", "#{pane_dead_status}",
                     "#{pane_dead_signal}", "#{pane_dead_time}", "#{@mw_server_at}", "#{@mw_server_stopped}",
                     "#{@mw_server_launch}"))
    try:
        out = subprocess.run(["tmux", "list-panes", "-a", "-F", fmt], capture_output=True, text=True,
                             errors="replace", timeout=5)
    except (OSError, subprocess.SubprocessError) as e:
        raise Error("unavailable", "Could not read tmux panes") from e
    if out.returncode:
        if any(s in out.stderr for s in ("no server running", "No such file", "Connection refused")):
            return {}
        raise Error("unavailable", "Could not read tmux panes: " + out.stderr.strip())
    rows = (dict(zip(names, line.split("\t"))) for line in out.stdout.splitlines())
    return {row["mw_server"]: row for row in rows if row["mw_server"]}


def exit_code(pane) -> int:
    """終了コード。シグナルで終わったものは、シェルと同じ 128 + 番号。"""
    if pane["status"]:
        return int(pane["status"])
    name = pane["signal"]
    try:
        return 128 + (int(name) if name.isdigit() else signal.Signals["SIG" + name.upper()].value)
    except KeyError:
        return 128


def own_exit(pane):
    """自分から終わったときの終了コード。止めたもの(@mw_server_stopped が 1)なら None。

    止めようとして、終わるのを見届けられなかったもの(late)は、送ったシグナルによる終わり方(143 か 0)でなければ、自分から落ちたとみなす。
    """
    code = exit_code(pane)
    asked = pane["stopped"]
    return None if asked and (asked != "late" or code in (0, 128 + signal.SIGTERM)) else code


def listing(db, projects=None) -> list:
    """登録した server を、登録順に、いまの状態を入れて返す。"""
    projects = data.load_projects()[0] if projects is None else projects
    found = [s for p in projects for s in p.servers]
    if not found:
        return []
    panes = server_panes()
    keep = {r["id"]: bool(r["keep_running"]) for r in db.execute("SELECT * FROM servers")}
    checks = active_checks(db)
    for server in found:
        server.keep_running = keep.get(server.id, False)
        server.checks = [c for c in checks if c["server_id"] == server.id]
        pane = panes.get(server.id)
        if pane:
            server.pane, server.pid = pane["id"], int(pane["pid"] or 0)      # 止まったペインの pid は空
            if pane["dead"] != "1":
                # 前の版が起動したものには印が無い。ペインと pid と起動した時刻で代える
                server.launch = pane.get("launch") or "%s:%s:%s" % (pane["id"], pane["pid"], pane["started_at"])
            if stopping(server):
                server.state = "stopping"
            elif pane["dead"] == "1":
                server.exit_code = own_exit(pane)
                server.since_ms = int(pane["dead_at"] or 0) * 1000
            else:
                server.state = "running"
                server.since_ms = int(pane["started_at"] or 0) * 1000
    return found


def shown(projects) -> list:
    """一覧に出す server。登録が無ければ DB も tmux も見ない。"""
    if not any(p.servers for p in projects):
        return []
    with closing(store.connect()) as db:
        return listing(db, projects)


def find(db, title):
    server = next((s for s in listing(db) if s.title == title), None)
    if server is None:
        raise Error("not_found", 'Unknown server "%s". Choose one with server list' % title)
    return server


def public(server) -> dict:
    since = datetime.fromtimestamp(server.since_ms / 1000, timezone.utc) if server.since_ms else None
    return dict(server=server.title, project=server.project, name=server.name, command=server.command,
                cwd=server.folder, port=server.port, state=server.state, exit_code=server.exit_code,
                since=since and since.strftime("%Y-%m-%d %H:%M:%S"), keep_running=server.keep_running,
                pane=server.pane or None, pid=server.pid or None if server.state != "stopped" else None,
                launch=server.launch or None, checks=[shown_check(c) for c in server.checks])


# ---------- 起動 ----------

@contextmanager
def lock():
    """projects.json の id の書き込みと、ペインを作る処理を、同時に1つだけにする。終わるのを待つ間は持たない。"""
    fd = os.open(store.state_dir(), os.O_RDONLY)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX)
        yield
    finally:
        os.close(fd)


def identify(server) -> str:
    """登録の id。手で書いた登録に無ければ、ここで付ける。"""
    if not server.id:
        try:
            server.id = data.identify_server(server.project, server.name)
        except ValueError as e:
            raise Error("invalid", str(e)) from e
    return server.id


def lock_path(server):
    return store.state_dir() / "servers" / (hashlib.sha256(server.id.encode()).hexdigest() + ".lock")


def take(fd) -> bool:
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return True
    except BlockingIOError:
        return False


def stopping(server) -> bool:
    """この server が終わるのを、どれかの処理が待っているか。"""
    try:
        fd = os.open(lock_path(server), os.O_RDWR)
    except FileNotFoundError:
        return False
    try:
        if not os.pread(fd, 1, 0):
            return False
        if take(fd):
            os.ftruncate(fd, 0)      # 待っていた処理が、途中で居なくなった
            return False
        return True
    finally:
        os.close(fd)


def reread(db, server):
    """同じ登録の、いまの内容と状態。待っている間に、Project の名前やフォルダが変わることがある。"""
    now = next((s for s in listing(db) if s.id == server.id), None)
    if now is None:
        raise Error("not_found", '"%s" is no longer registered' % server.title)
    return now


@contextmanager
def hold(db, title, wait=True):
    """この server の操作を、同時に1つだけにする。(server, ロックのファイル) を渡す。

    ほかの処理が終わるのを待っている間は、一緒に待つ。wait が偽なら待たずに Error。
    """
    with lock():
        server = find(db, title)
        identify(server)
    path = lock_path(server)
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    fd = os.open(path, os.O_RDWR | os.O_CREAT, 0o600)
    try:
        while not take(fd):
            if not wait and os.pread(fd, 1, 0):
                raise Error("stopping", '"%s" is already stopping' % title, True)
            time.sleep(0.05)
        os.ftruncate(fd, 0)
        yield reread(db, server), fd
    finally:
        os.close(fd)


def remember(db, server, keep) -> None:
    db.execute("INSERT OR REPLACE INTO servers VALUES(?,?)", (identify(server), int(keep)))


def shell_argv(shell, command) -> list:
    """普段の端末と同じく、利用者の設定を読んだシェルで command を動かす引数。"""
    name = os.path.basename(shell)
    if name == "fish":       # fish の '…' の中では、\\ と \' だけが特別な意味を持つ
        line = " ".join("'%s'" % a.replace("\\", "\\\\").replace("'", "\\'") for a in command)
    else:
        line = " ".join(shlex.quote(a) for a in command)
    return [shell, *(() if name in ("tcsh", "csh") else ("-l",)), "-i", "-c", line]


def make_pane(server) -> str:
    """server を動かすペインを作る。すぐ終わっても残り、キーが届かず、印が付いた状態にしてから返す。"""
    id = identify(server)
    where = ("new-window", "-d", "-t", "=%s:" % shells.SERVERS)
    if not tmux_ok("has-session", "-t", "=" + shells.SERVERS):
        where = ("new-session", "-d", "-s", shells.SERVERS, "-x", "200", "-y", "50")
    pane = tmux(*where, "-P", "-F", "#{pane_id}", "exec cat").strip()
    if not pane:
        raise Error("unavailable", "Could not open a tmux pane")
    # 終わったことを知らせる tmux の文は出さない。画面の一番下に出るので、ペインが低くなると、上にある短い出力が画面の外へ出てしまう
    tmux("set-option", "-p", "-t", pane, "remain-on-exit-format", "")
    if not all((tmux_ok("set-option", "-p", "-t", pane, "remain-on-exit", "on"),
                tmux_ok("select-pane", "-d", "-t", pane),                          # -d: キーを受け取らない
                tmux_ok("set-option", "-p", "-t", pane, "@mw_pane", "server"),
                tmux_ok("set-option", "-p", "-t", pane, "@mw_server", id))):
        tmux("kill-pane", "-t", pane)
        raise Error("unavailable", "Could not prepare a tmux pane")
    return pane


def leftover(pane) -> list:
    """前に止めたとき、待っても終わらなかったプロセス(terminate が書いておく)のうち、まだ動いているもの。"""
    saved = tmux("show-options", "-pqv", "-t", pane, "@mw_server_left").strip() if pane else ""
    if not saved:
        return []
    table = shells.processes()
    if not table:
        raise Error("unavailable", "Could not read the process list")
    return [int(pid) for pid, command in json.loads(saved).items() if int(pid) in table and table[int(pid)][2] == command]


def launch(db, server) -> None:
    with lock():
        respawn(db, server)


def respawn(db, server) -> None:
    if not os.path.isdir(server.folder):
        raise Error("invalid", 'Directory of "%s" not found: %s' % (server.title, server.folder))
    alive = leftover(server.pane)
    if alive:
        raise Error("busy", 'Processes of "%s" are still running (pid %s). Not started' % (
            server.title, ", ".join(map(str, alive))), True)
    new = not server.pane
    pane = server.pane or make_pane(server)
    shell = tmux("display-message", "-p", "-t", pane, "#{default-shell}").strip() or "/bin/sh"
    tmux("set-option", "-p", "-t", pane, "@mw_server_at", str(int(time.time())))
    tmux("set-option", "-p", "-t", pane, "@mw_server_launch", uuid.uuid4().hex)
    for name in ("@mw_server_stopped", "@mw_server_left"):
        tmux("set-option", "-pu", "-t", pane, name)
    # -k は、いま作ったペインだけに付ける。動いているものがあれば、tmux が断る
    if not tmux_ok("respawn-pane", *(("-k",) if new else ()), "-t", pane, "-c", server.folder,
                   *shell_argv(shell, server.command)):
        if new:
            tmux("kill-pane", "-t", pane)
        raise Error("launch_failed", 'Could not start "%s"' % server.title)
    remember(db, server, True)


def start(db, title, wait=True):
    with hold(db, title, wait) as (server, _):
        if server.state == "running":
            remember(db, server, True)
        else:
            launch(db, server)
        return reread(db, server)


def start_all(db) -> list:
    """「動かしておくもの」で止まっているものを、登録順に起動する。起動できないものがあっても、残りは起動する。"""
    started, failed = [], []
    for listed in listing(db):
        if listed.keep_running and listed.state != "running":
            try:
                with hold(db, listed.title) as (server, _):
                    if server.keep_running and server.state != "running":     # 待っている間に、止めたか、起動し直した
                        launch(db, server)
                        started.append(server.id)
            except Error as e:
                failed.append(str(e))
    if failed:
        raise Error("launch_failed", "; ".join(failed))
    return [s for s in listing(db) if s.id in started]


# ---------- 停止 ----------

def family(table, pid) -> set:
    """ペインのプロセスと、その子孫と、同じ端末で動いているもの。"""
    if pid not in table:
        return set()
    children = defaultdict(list)
    for child, (parent, _, _) in table.items():
        children[parent].append(child)
    found, queue = {pid}, [pid, *shells.others(table, pid)]
    while queue:
        one = queue.pop()
        found.add(one)
        queue += [c for c in children[one] if c not in found]
    return found


def terminate(server) -> None:
    """終了シグナルを送り、全部のプロセスが終わるのを待つ。終わらなければ Error。強制終了はしない。

    包んでいるシェルには、子がいる間は送らない。先に終わると端末が閉じて、server の後始末の出力が残らない。
    """
    # 「止めた」(1)と書くのは、終わるのを見届けた後。途中で失敗しても、居なくなっても、その後の終わり方を own_exit が見分けられる
    tmux("set-option", "-p", "-t", server.pane, "@mw_server_stopped", "late")
    end = time.monotonic() + STOP_WAIT
    seen, sent = set(), set()
    while True:
        table = shells.processes()
        late = time.monotonic() >= end
        if not table or (late and not seen):      # 負荷が高いと、ps が返らないことがある。期限までは読み直す
            if late:
                raise Error("unavailable", "Could not read the process list")
            time.sleep(0.1)
            continue
        now = family(table, server.pid)
        wrapped = server.pid in table and " -i -c " in table[server.pid][2]
        # 2回目からは、シェルが設定を読み終えてから始めたものにだけ送る。server が後始末のために始めたものは止めない
        targets = now if not seen else {p for p in now if table[p][0] == server.pid}
        if wrapped and len(now) > 1:
            targets = targets - {server.pid}
        for pid in targets - sent:
            try:
                os.kill(pid, signal.SIGTERM)
            except OSError:
                pass                    # もう終わったか、送れない。終わったかは下で確かめる
        sent |= targets
        seen |= now
        left = sorted(p for p in seen if p in table)
        if not left and tmux("display-message", "-p", "-t", server.pane, "#{pane_dead}").strip() != "0":
            tmux("set-option", "-p", "-t", server.pane, "@mw_server_stopped", "1")
            return
        if time.monotonic() >= end:
            # シェルだけが先に終わると、ペインは止まって見える。次に起動するときに確かめられるよう、残ったものを書いておく
            tmux("set-option", "-p", "-t", server.pane, "@mw_server_left", json.dumps({p: table[p][2] for p in left}))
            raise Error("timeout", '"%s" did not end within %d seconds (pid %s)' % (
                server.title, STOP_WAIT, ", ".join(map(str, left)) or server.pid), True)
        time.sleep(0.1)


DONE = dict(stop="Stopped", restart="Restarted")
FAILED = dict(stop="Not stopped", restart="Not restarted")


@contextmanager
def explained(action):
    """失敗の文の先頭に、行えなかったことを付ける。一覧の幅で後ろが切れても伝わる。重ねて頼んだもの(stopping)には付けない。"""
    try:
        yield
    except (Error, sqlite3.Error, OSError) as e:
        code = getattr(e, "code", "unavailable")
        if code == "stopping":
            raise
        raise Error(code, "%s: %s" % (FAILED[action], e), getattr(e, "retryable", False)) from e


def end(db, action, server, fd) -> None:
    """server を止める(stop)か、起動し直す(restart)。hold の中で呼ぶ。"""
    again = action == "restart"
    alive = server.state != "stopped"
    if alive:
        guard(db, server)
    if alive or not again:
        remember(db, server, again)      # 途中で居なくなっても、頼まれたことが残るよう、先に覚える
    if alive:
        os.pwrite(fd, STOPPING, 0)
        terminate(server)
    if again:
        launch(db, reread(db, server))
    os.ftruncate(fd, 0)


def stop(db, title):
    with explained("stop"), hold(db, title) as (server, fd):
        end(db, "stop", server, fd)
    return reread(db, server)


def restart(db, title):
    with explained("restart"), hold(db, title) as (server, fd):
        end(db, "restart", server, fd)
    return reread(db, server)


# ---------- 一覧からの停止と再起動 ----------

def request(db, action, title) -> str:
    """止める・起動し直すのを始めて、すぐ戻る。終わるのを待つ必要が無ければ、行った後の知らせを返す。

    待つ必要があれば、ロックごと裏の処理に渡して "" を返す。結果は、裏の処理が SAID に書く。
    """
    with explained(action), hold(db, title, wait=False) as (server, fd):
        if server.state == "stopped":
            end(db, action, server, fd)
            return '%s "%s"' % (DONE[action], server.title)
        guard(db, server)                   # 確かめている人がいれば、裏の処理を始める前に断る
        os.pwrite(fd, STOPPING, 0)
        subprocess.Popen([sys.executable, "-m", "meme_workflow.servers", action, server.id, str(fd)],
                         cwd=str(data.Path(__file__).resolve().parent.parent), start_new_session=True, pass_fds=(fd,),
                         stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        return ""


def background(action, id, fd) -> None:
    """裏の処理。request が渡したロックを持ったまま、終わるのを待つ。"""
    try:
        with explained(action):
            db = store.connect()
        with closing(db):
            with explained(action):
                server = next((s for s in listing(db) if s.id == id), None)
                if server is None:
                    raise Error("not_found", "The server is no longer registered")
                end(db, action, server, fd)
            said = [True, '%s "%s"' % (DONE[action], reread(db, server).title)]      # 待っている間に、名前が変わることがある
    except (Error, sqlite3.Error, OSError, ValueError) as e:
        said = [False, str(e)]
    finally:
        os.close(fd)
    tmux("set-option", "-a", "-t", "=%s:" % shells.MANAGER, SAID, json.dumps(said) + "\n")


def take_said() -> list:
    """裏の処理が書いた知らせ [うまくいったか, 文] の並び。読んだら消す。"""
    target = "=%s:" % shells.MANAGER
    out = tmux("show-options", "-qv", "-t", target, SAID, ";", "set-option", "-qu", "-t", target, SAID)
    return [json.loads(line) for line in out.splitlines() if line]


# ---------- 確かめている間 ----------

def active_checks(db) -> list:
    """いま効いている、確かめている間の印。期限の過ぎたものと、付けた担当が終わったものは除く。"""
    now = time.time()
    rows = [dict(r) for r in db.execute("SELECT * FROM server_checks ORDER BY created") if r["expires"] > now]
    owned = sorted({r["dispatch"] for r in rows if r["dispatch"]})
    if owned:
        from . import workers          # workers は store を通してこのファイルを読むので、ここで読む
        workers.reconcile(db)          # 異常終了した担当を、終わったものにしてから見る
        states = dict(db.execute("SELECT id, state FROM dispatches WHERE id IN (%s)" % ",".join("?" * len(owned)), owned))
        # 状態の分からない担当(DB に無いものを含む)は、終わったと決めず、期限まで残す
        rows = [r for r in rows if not r["dispatch"] or states.get(r["dispatch"], "unknown") in workers.ACTIVE]
    return rows


def at(seconds) -> str:
    """server list の since と同じく UTC。"""
    return datetime.fromtimestamp(seconds, timezone.utc).strftime("%Y-%m-%d %H:%M:%S")


def shown_check(check) -> dict:
    return dict(check_id=check["id"], holder=check["holder"], dispatch=check["dispatch"], since=at(check["created"]),
                until=at(check["expires"]))


def guard(db, server) -> None:
    """ほかの人が確かめている server なら、止める・起動し直す・登録を消すのを断る。自分(同じ担当)の印は数えない。"""
    mine = os.getenv("MEME_WORKFLOW_DISPATCH") or None
    others = [c for c in active_checks(db) if c["server_id"] == server.id and not (mine and c["dispatch"] == mine)]
    if others:
        raise Error("in_use", '"%s" is being checked by %s (until %s). Try again after server check end, or ask them' % (
            server.title, ", ".join(c["holder"] for c in others), max(at(c["expires"]) for c in others)), True)


def holder_of(db, dispatch) -> str:
    """確かめている人の名前。担当なら題、親や端末ならセッション。"""
    if dispatch:
        row = db.execute("SELECT title FROM dispatches WHERE id=?", (dispatch,)).fetchone()
        return "worker %s" % (row["title"] if row and row["title"] else dispatch)
    from .wake import caller
    session = caller()
    return "session %s" % session if session else "terminal (pid %d)" % os.getppid()


def check_begin(db, title, holder=None, minutes=CHECK_MINUTES) -> dict:
    """確かめ始める。動いていなければ Error。印と、いまの起動の印を返す。"""
    if not 0 < minutes <= 24 * 60:
        raise Error("invalid", "--minutes must be more than 0 and at most 1440")
    with hold(db, title) as (server, _):
        if server.state != "running" or not server.launch:
            raise Error("not_running", '"%s" is not running. Start it first with server start' % title)
        dispatch = os.getenv("MEME_WORKFLOW_DISPATCH") or None
        check = dict(id=uuid.uuid4().hex, server_id=server.id, holder=(holder or "").strip() or holder_of(db, dispatch),
                     dispatch=dispatch, launch=server.launch, created=time.time())
        check["expires"] = check["created"] + minutes * 60
        db.execute("INSERT INTO server_checks(id,server_id,holder,dispatch,launch,created,expires) VALUES(?,?,?,?,?,?,?)",
                   tuple(check[k] for k in ("id", "server_id", "holder", "dispatch", "launch", "created", "expires")))
        return dict(shown_check(check), server=public(reread(db, server)))


def check_end(db, check_id) -> dict:
    """確かめ終える。始めたときと同じ起動のままか(verdict)を返し、印を外す。

    same: 同じ起動のまま。changed: 止まったか、起動し直したか、入れ替わった。unknown: 確かめられない。
    same でなければ recheck が真。始めからやり直す。
    """
    row = db.execute("SELECT * FROM server_checks WHERE id=?", (check_id,)).fetchone()
    if row is None:
        raise Error("not_found", "Unknown check. It may have been ended already")
    title, now = None, None
    try:
        server = next((s for s in listing(db) if s.id == row["server_id"]), None)
    except Error as e:
        verdict, reason = "unknown", str(e)
    else:
        title = server and server.title
        now = server and server.launch or None
        if server is None:
            verdict, reason = "unknown", "The server is no longer registered"
        elif server.state != "running":
            verdict, reason = "changed", '"%s" is %s now' % (title, server.state)
        elif server.launch != row["launch"]:
            verdict, reason = "changed", '"%s" was restarted or replaced during the check' % title
        else:
            verdict, reason = "same", '"%s" kept running as the same launch' % title
    db.execute("DELETE FROM server_checks WHERE id=?", (check_id,))
    return dict(check_id=check_id, server=title, verdict=verdict, recheck=verdict != "same", reason=reason,
                expired=row["expires"] <= time.time(), launch_before=row["launch"], launch_now=now)


def check(db, args) -> dict:
    if args.step == "begin":
        return check_begin(db, args.server, args.holder, args.minutes)
    if args.step == "end":
        return check_end(db, args.check_id)
    titles = {s.id: s.title for p in data.load_projects()[0] for s in p.servers}
    return dict(checks=[dict(shown_check(c), server=titles.get(c["server_id"])) for c in active_checks(db)])


# ---------- 登録とログ ----------

def add(db, args):
    folder = str(data.Path(args.cwd).expanduser().resolve()) if args.cwd else ""
    store.project(db, args.project)          # 無い名前なら、ここで not_found
    data.add_server(args.project, args.name, args.run, folder, args.port)
    return find(db, "%s/%s" % (args.project, args.name))


def remove(db, title):
    with hold(db, title) as (server, _):
        if server.state == "running":
            raise Error("busy", '"%s" is running. Stop it first with server stop' % title)
        guard(db, server)
        with lock():
            data.remove_server(server.project, server.name)
        db.execute("DELETE FROM servers WHERE id=?", (server.id,))
        db.execute("DELETE FROM server_checks WHERE server_id=?", (server.id,))     # 期限の切れた印
        if server.pane:
            tmux("kill-pane", "-t", server.pane)
        lock_path(server).unlink()
        return dict(server=title, removed=True)


def logs(db, title) -> str:
    server = find(db, title)
    if not server.pane:
        raise Error("not_found", '"%s" has no output. It has not been started since tmux started' % title)
    text = tmux("capture-pane", "-p", "-J", "-S", "-", "-t", server.pane)
    return "\n".join(line.rstrip() for line in text.splitlines()).strip("\n") + "\n"


def handle(args):
    if args.action == "autostart":
        from . import autostart      # autostart がこのファイルを import しているので、ここで読む
        return autostart.handle(args)
    with closing(store.connect()) as db:
        if args.action == "add":
            return public(add(db, args))
        if args.action == "list":
            return dict(servers=[public(s) for s in listing(db)])
        if args.action == "check":
            return check(db, args)
        if args.action == "start" and args.all == bool(args.server):
            raise ValueError("Give PROJECT/NAME or --all")
        if args.action == "start" and args.all:
            return dict(servers=[public(s) for s in start_all(db)])
        result = dict(start=start, stop=stop, restart=restart, remove=remove, logs=logs)[args.action](db, args.server)
        return public(result) if isinstance(result, data.Server) else result


if __name__ == "__main__":
    background(sys.argv[1], sys.argv[2], int(sys.argv[3]))
