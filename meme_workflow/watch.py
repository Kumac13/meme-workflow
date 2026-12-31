"""裏で同時に1つだけ動く処理。衝突を調べ(conflicts.sweep)、使い終わった worktree を片付け、再開したセッションの分を戻す。
終わった会話が作ったシミュレータも消す(simulators)。

一覧のプロセスが受け持つ。一覧が無い間は wake が代わる。どちらも Keeper をスレッドで動かし、ロック(watch.lock)を取れた1つだけが働く。
始まった後でソースが変わったら、ロックを放して、新しいコードで始まったプロセスに譲る。
画面にもユーザにも出さない。モデルは呼ばない。残した理由と失敗は、状態の保存先の watch.log に書く。

セッションの終わりは、稼働中の一覧に2回続けて居ないことで決める。一覧、DB、Codex のロックのどれかが読めなければ、終わったと決めない。
"""
import fcntl
import json
import os
import sqlite3
import threading
import time
from contextlib import closing

from . import codex_threads, conflicts, data, simulators, store, workers, worktrees

EVERY = 30              # 調べる間隔(秒)
RETRY = 60              # 消せなかった worktree をやり直す間隔。続けて失敗すると、倍にしていく
RETRY_MAX = 3600
TRIES = 10              # wake が、一覧の代わりに残ってやり直す回数。残りは、次に動いたときに続ける
LOG_SIZE = 1 << 20


# ---------- セッションが終わっているか ----------

def live_sessions():
    """稼働中の Claude Code のセッションの ID → 作業フォルダの並び。1つでも読めないものがあれば None。"""
    folder, found = data.claude_home() / "sessions", {}
    try:
        names = os.listdir(folder)
    except OSError:
        return None
    for name in names:
        stem, extension = os.path.splitext(name)
        if extension != ".json":
            continue
        try:
            record = json.loads((folder / name).read_text(encoding="utf-8"))
            sid, pid = record["sessionId"], int(record["pid"])
        except FileNotFoundError:
            continue                    # いま閉じた
        except (OSError, ValueError, KeyError, TypeError):
            if stem.isdigit() and not data.pid_alive(stem):
                continue                # ファイルの名前は pid。プロセスが無ければ、書きかけで終わったもの
            return None
        if data.pid_alive(pid):
            found.setdefault(sid, []).append(str(record.get("cwd") or ""))
    return found


def is_codex(sid):
    """Codex の会話か。Codex の DB を読めなくて分からなければ None。"""
    if codex_threads.is_ours(sid):
        return True
    home = codex_threads.home()
    if not (home / codex_threads.STATE_DB).exists():
        return None if any(home.glob("state_*.sqlite")) else False      # 別の版の Codex の DB しか無い
    try:
        return bool(codex_threads.query(codex_threads.STATE_DB, "SELECT 1 FROM threads WHERE id=?", (sid,)))
    except (OSError, sqlite3.Error, ValueError):
        return None


class Sessions:
    """セッションが終わっているか。1つの Sessions の間は、同じときに読んだ一覧で答える。衝突の側も片付けの側も、これで決める。

    absent は、前の回に居なかったセッション。居なかったものは gone に残し、次の回の absent にする。
    """

    def __init__(self, absent=()):
        self.live = live_sessions()
        self.locks = ()                 # まだ調べていない
        self.absent, self.gone = absent, set()

    def ended(self, sid):
        """2回続けて居なければ True、動いていれば False、分からないか、居ないのが1回目なら None。"""
        state = self.closed(sid)
        if state:
            self.gone.add(sid)
            return True if sid in self.absent else None
        return state

    def closed(self, sid):
        """いま居なければ True、動いていれば False、分からなければ None。"""
        if sid in (self.live or ()):
            return False
        if not data.SESSION_ID_RE.match(sid):
            return None                 # 引き継ぎ先の ID が分かる前の、仮の値(worktrees.successor)
        codex = is_codex(sid)
        if codex is None:
            return None
        if codex:
            if self.owners() is None:
                return None
            return not codex_threads.locked(sid) or sid in self.locks[2]
        return True if self.live is not None and data.known_closed(sid) else None

    def owners(self):
        if self.locks == ():
            self.locks = codex_threads.lock_owners()
        return self.locks

    def vacant(self, top) -> bool:
        """作業フォルダか、最後に触った worktree が top の中にある、開いている会話が無いと確かめられたか。

        Codex Desktop の会話は、プロセスの作業フォルダには出ない。
        触った worktree は会話記録から取る。前の版の f / R で始めた会話は、引き継ぎ元の記録が無く、ほかでは分からない。
        """
        if self.live is None:
            return False
        places = [cwd for cwds in self.live.values() for cwd in cwds]
        touched = [data.load_transcript(sid).worktree for sid in self.live]
        try:
            ids = {name[:-len(".lock")] for name in os.listdir(codex_threads.home() / "thread-writer-locks") if name.endswith(".lock")}
        except FileNotFoundError:
            ids = set()                 # Codex を使っていない
        except OSError:
            return False
        if ids:
            if self.owners() is None:
                return False
            ids -= self.locks[2]
        if ids:
            try:
                threads = codex_threads.query(codex_threads.STATE_DB, "SELECT id,cwd,rollout_path FROM threads WHERE id IN (%s)" % (
                    ",".join("?" * len(ids))), ids)
            except (OSError, sqlite3.Error, ValueError):
                return False
            # 最初の発言の前の会話は、DB に無い。CLI のものは、プロセスの作業フォルダ(worktrees.opened)で分かる
            if ids - {t[0] for t in threads} - set(self.locks[4]):
                return False
            places += [str(cwd or "") for _, cwd, _ in threads]
            touched += [data.load_transcript(sid, path or "", codex_threads.rollout_line).worktree for sid, _, path in threads]
        places += [os.path.expanduser(path) for path in touched if path]
        top = worktrees.plain_name(top)
        return all(cwd and not worktrees.inside(worktrees.plain_name(os.path.realpath(cwd)), top) for cwd in places)


def finished(sids, top="") -> bool:
    """全部のセッションが終わり、top の中で開いている会話も無いかを、いま調べ直す。"""
    now = Sessions()
    return all(now.closed(sid) for sid in sids) and (not top or now.vacant(top))


# ---------- 裏の処理 ----------

def source_version():
    try:
        return data.source_version()
    except OSError:
        return None


class Keeper:
    def __init__(self):
        self.version = source_version()     # 始まったときのソース。読めなければ None
        self.outdated = False   # ソースが変わったので譲ったか。戻っても取り直さない
        self.mine = False       # このプロセスが受け持っているか
        self.busy = True        # まだ見届けるものがあるか(開いているセッションが使う worktree か、消し終えていない worktree)
        self.gone = set()       # 前の回に居なかったセッション
        self.failed = {}        # (worktree, 印) → (失敗した回数, 次にやり直す時刻)
        self.logged = {}        # 何について → 最後に書いた理由
        self.devices, self.listed = [], None        # 印のあるシミュレータと、一覧を取った時刻

    def run(self) -> None:
        while self.current():
            lock = acquire()
            if lock is None:
                time.sleep(EVERY)
                continue
            with lock:
                self.mine = True
                while self.current():
                    self.once()
                    time.sleep(EVERY)
                self.mine = False

    def current(self) -> bool:
        """始まったときのソースのままか。いま読めなければ、変わったとは決めない。"""
        now = source_version()
        self.outdated = self.outdated or bool(self.version and now and now != self.version)
        return not self.outdated

    def once(self) -> None:
        if not (store.state_dir() / "workflow.db").is_file():
            self.busy = False
            return
        try:
            with closing(store.connect()) as db:
                # 消す前に、衝突の側に worktree とブランチの対応を記録させる
                now = self.look()
                for name, job in (("conflicts", conflicts.sweep), ("clean", self.clean), ("simulators", self.simulators)):
                    try:
                        job(db, now)
                        self.note(name, "")
                    except Exception as e:          # 片方が失敗しても、もう片方と次の回は動かす
                        self.note(name, "%s: %s" % (type(e).__name__, e))
        except (OSError, sqlite3.Error, store.Error) as e:
            self.note("state", str(e))

    def look(self) -> Sessions:
        """この回の Sessions。前の回に居なかったセッションを引き継ぐ。"""
        now = Sessions(self.gone)
        self.gone = now.gone
        return now

    def note(self, about, reason) -> None:
        """理由が変わったときだけ、watch.log に書く。"""
        if self.logged.get(about, "") == reason:
            return
        self.logged[about] = reason
        path = store.state_dir() / "watch.log"
        try:
            big = path.exists() and path.stat().st_size > LOG_SIZE
            with os.fdopen(os.open(path, os.O_WRONLY | os.O_CREAT | (os.O_TRUNC if big else os.O_APPEND), 0o600), "w",
                           encoding="utf-8", errors="backslashreplace") as f:
                f.write("%s %s: %s\n" % (time.strftime("%Y-%m-%d %H:%M:%S"), about, " ".join(reason.split()) or "ok"))
        except OSError:
            pass

    def attempt(self, about, action, *args) -> bool:
        try:
            action(*args)
        except worktrees.FAILURES as e:
            self.note(about, str(e) or type(e).__name__)
            return False
        self.note(about, "")
        return True

    def tried(self, key) -> int:
        """いまは待つ番なら、これまでに失敗した回数。やってよければ 0。"""
        tries, at = self.failed.get(key, (0, 0))
        return tries if time.monotonic() < at else 0

    def retry(self, key, *action) -> int:
        """やってみて、失敗した回数を返す。できれば 0。"""
        tries = self.failed.pop(key, (0, 0))[0]
        if self.attempt(*action):
            return 0
        self.failed[key] = tries + 1, time.monotonic() + min(RETRY_MAX, RETRY * 2 ** min(tries, 10))
        return tries + 1

    def clean(self, db, now) -> None:
        waiting = False
        for row in worktrees.saves(db):
            self.attempt("recover " + row["path"], worktrees.recover, db, row)
        for row in worktrees.saves(db):
            users = worktrees.sessions(db, worktrees.history(db, row["path"], row["mark"]))
            if row["state"] == "removed" and any(now.closed(sid) is False for sid in users) and not self.tried(row["id"]):
                self.retry(row["id"], "restore " + row["path"], worktrees.restore, db, row)
        workers.reconcile(db)           # 途中で消えた担当を、終わったものにしてから見る
        for top in worktrees.targets(db):
            mark = worktrees.identity(top)
            users = worktrees.sessions(db, worktrees.history(db, top, mark)) if mark else set()
            if not users:
                continue
            key = top, mark
            if not all([now.ended(sid) for sid in users]):      # 途中でやめず、全員を gone に残す
                self.failed.pop(key, None)
                waiting = True
                continue
            tries = self.tried(key) or self.retry(key, "remove " + top, worktrees.remove, db, top, finished)
            waiting = waiting or 0 < tries < TRIES
        self.busy = waiting

    def simulators(self, db, now) -> None:
        """終わった会話が作ったシミュレータを消す。一覧は間隔を空けて取り、終わりは毎回調べる(2回続けて居ないことが要るため)。"""
        if not simulators.available():
            return
        if self.listed is None or time.monotonic() - self.listed >= simulators.LIST_EVERY:
            self.listed = time.monotonic()
            self.attempt("simulator list", self.list_devices)
        for device in list(self.devices):
            udid = device["udid"]
            if not simulators.due(db, device, now.ended, is_codex) or self.tried(("simulator", udid)):
                continue

            def still(fresh):
                return simulators.due(db, fresh, Sessions().closed, is_codex)
            if not self.retry(("simulator", udid), "simulator " + udid, simulators.remove, udid, still):
                self.devices.remove(device)         # 残っていれば、次の一覧でまた入る

    def list_devices(self) -> None:
        self.devices = simulators.devices()


def acquire():
    """同時に1つだけにするロック。ほかが受け持っていれば None。"""
    try:
        folder = store.state_dir()
        folder.mkdir(mode=0o700, parents=True, exist_ok=True)
        handle = open(folder / "watch.lock", "w")
    except OSError:
        return None
    try:
        fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
        return handle
    except OSError:
        handle.close()
        return None


def start() -> Keeper:
    keeper = Keeper()
    threading.Thread(target=keeper.run, daemon=True).start()
    return keeper


def linger(keeper) -> None:
    """一覧が無くて、このプロセスが受け持っている間は、見届けるものが無くなるか、ソースが変わって譲るまで終わらない。"""
    while keeper.mine and keeper.busy:
        time.sleep(1)
