"""担当が終わったことを、親の会話に知らせる。

`python -m meme_workflow.wake <親のセッション ID>` を、親ごとに1つだけ裏で動かす(窓は作らない)。
モデルは呼ばない。伝えるものが無くなるか、親がいなくなるか、LIMIT を過ぎたら終わる。
知らせは、Claude Code が会話ごとに開いている socket に、別の会話からのメッセージとして送る。親の入力欄には何も書かない。
socket は受領を返さない。親が読むと UserPromptSubmit の hook(hooks/note-sync.py)が動き、伝えたことを記録する。
送れなかった分は、次の発言のときに同じ hook が渡す。
親が Codex の会話なら、`codex queue` で送る。Codex は受け取ったものを DB に置き、発言を待っている会話に次の発言として渡す。
作業中の会話には送らない(区切りで読めないので、`worker wait` で自分で待っている親に、後から同じ知らせが届く)。
"""
import fcntl
import json
import os
import socket
import sqlite3
import subprocess
import sys
import time
from contextlib import closing
from pathlib import Path

from . import codex_threads, data, notice, store, workers

POLL = 1.5              # 確認の間隔(秒)
RECONCILE = 4           # runner が落ちていないかを確かめる間隔
GONE = 60               # 親がこの秒数見つからなければ終わる(再開の途中と、記録の書き換えの間は待つ)
LIMIT = 12 * 3600
SETTLE = 0.4            # 送る前に置く間。続けて終わった担当を1通にまとめ、worker wait で待つ親には先に読ませる
ACCEPT = 20             # 送った後、会話記録に受付の印が出るのを待つ秒数。同じ文は約5秒以内に送り直すと消える
WAITING = ("idle", "shell")     # 発言を待っている状態。shell は、裏の Bash だけが残っているとき


# ---------- 送る ----------

def is_codex(session_id):
    return codex_threads.is_ours(session_id) or codex_threads.exists(session_id)


def record(session_id):
    """会話記録のパス。"""
    return codex_threads.transcript_path(session_id) if is_codex(session_id) else data.transcript_path(session_id)


def address(session_id):
    """稼働中の親の socket。会話を開き直すと変わるので、送る直前に引く。会話が無ければ None、socket が無ければ ""。

    Codex の会話では、発言を待っていれば notice.QUEUE、作業中なら ""。
    """
    if is_codex(session_id):
        state = codex_threads.turn_state(session_id)
        return notice.QUEUE if state == "idle" else "" if state else None
    session = data.load_live_sessions().get(session_id)
    if not session:
        return None
    path = session.get("messagingSocketPath")
    return path if isinstance(path, str) and session.get("kind", "interactive") == "interactive" else ""


def mark(db, row, value):
    """notified を、読んだときの値から value に変える。ほかで伝わっていたり、状態が変わっていたりすれば False。"""
    return db.execute("UPDATE dispatches SET notified=? WHERE id=? AND state=? AND notified IS ?",
                      (value, row["id"], row["state"], row["notified"])).rowcount == 1


def transcript_size(session_id):
    try:
        return os.path.getsize(record(session_id))
    except OSError:
        return 0                    # 最初の発言の前は、会話記録が無い


def accepted(session_id, dispatch, start):
    """会話記録の start バイト目より後に、この知らせの受付(queue-operation の enqueue。Codex では発言)があるか。"""
    marks = (b'"role":"user"',) if is_codex(session_id) else (b'"queue-operation"', b'"enqueue"')
    try:
        with open(record(session_id), "rb") as f:
            f.seek(start)
            return any(dispatch.encode() in line and all(mark in line for mark in marks) for line in f)
    except OSError:
        return False


def send(db, session_id):
    """伝えていない知らせを、1通にまとめて送る。つながらなければ何も変えずに戻り、次の回にやり直す。"""
    path = address(session_id)
    if not path:
        return
    if path == notice.QUEUE:
        send_codex(db, session_id)
        return
    with socket.socket(socket.AF_UNIX) as peer:
        peer.settimeout(5)
        try:
            peer.connect(path)
        except OSError:
            return                  # 会話が閉じている
        start, lines = transcript_size(session_id), []
        for row in db.execute(notice.SELECT, (session_id,)).fetchall():
            told = notice.parse(row["notified"])
            # 送る前に印を付ける。途中で落ちても、二重には送らない
            if told.untold and told.sent < notice.SENDS and mark(db, row, notice.posted(told.sent + 1, start, path)):
                lines.append(notice.message(row["title"], row["state"], row["id"]))
        if not lines:
            return
        try:
            peer.sendall(json.dumps({"type": "user", "message": {
                "role": "user", "content": notice.envelope(lines)}}).encode() + b"\n")
            peer.shutdown(socket.SHUT_WR)
            peer.recv(1)            # 受け取った側が閉じるまで待つ
        except OSError:
            pass                    # 届いたかどうかは、受付の印で分かる


def send_codex(db, session_id):
    """Codex の会話に、1通にまとめて渡す。渡せれば、会話が閉じても Codex が持っているので、送り直さない。"""
    posted = []
    for row in db.execute(notice.SELECT, (session_id,)).fetchall():
        told = notice.parse(row["notified"])
        value = notice.posted(told.sent + 1, transcript_size(session_id), notice.QUEUE)
        if told.untold and told.sent < notice.SENDS and mark(db, row, value):
            posted.append((dict(row, notified=value), told.sent + 1))
    if not posted:
        return
    text = "\n".join(notice.message(row["title"], row["state"], row["id"]) for row, _ in posted)
    try:
        done = subprocess.run(["codex", "queue", "--thread", session_id, "--message", text], stdin=subprocess.DEVNULL,
                              capture_output=True, timeout=30, env=dict(os.environ, CODEX_HOME=str(codex_threads.home())))
        sent = done.returncode == 0
    except (OSError, subprocess.SubprocessError):
        sent = False                # queue の無い版か、codex が見つからない。続けば hook が渡す
    for row, count in posted:
        mark(db, row, "sent" if sent else notice.lost(count))


def follow(db, session_id, path, since):
    """送ったものの行方を確かめる。失われたものは、送り直せるように戻す。送るものがあれば真。

    since は、受付の印を待ち始めた時刻(notified の値ごと)。
    """
    ready = False
    for row in db.execute(notice.SELECT, (session_id,)).fetchall():
        told = notice.parse(row["notified"])
        if told.untold:
            ready = ready or told.sent < notice.SENDS
        elif told.path != path:
            mark(db, row, notice.lost(told.sent))       # 読まれる前に会話が閉じると、受付の後でも失われる
        elif not told.accepted:
            if accepted(session_id, row["id"], told.start):
                mark(db, row, notice.queued(told.sent, path))
            elif time.monotonic() - since.setdefault((row["id"], row["notified"]), time.monotonic()) > ACCEPT:
                mark(db, row, notice.lost(told.sent))
    return ready


# ---------- 待つ処理 ----------

def remaining(db, session_id):
    """まだ動いているか、伝えていない担当の Project。unknown は後で終わることがあるので、伝えた後も待つ。"""
    return [r[0] for r in db.execute("""SELECT DISTINCT w.project_id FROM dispatches d JOIN workers w ON w.id=d.worker_id
        WHERE d.parent_session=? AND (d.state IN ('starting','running','stopping','unknown')
              OR (""" + notice.UNREAD + " AND d.notified IS NOT ?))", (session_id, notice.lost(notice.SENDS)))]


def acquire(session_id, seconds=10):
    """親ごとに1つだけ動かすためのロック。終わりかけている前の1つを待つ間だけ粘る。"""
    folder = store.state_dir() / "wake"
    folder.mkdir(mode=0o700, parents=True, exist_ok=True)
    handle = open(folder / (session_id + ".lock"), "w")
    until = time.monotonic() + seconds
    while True:
        try:
            fcntl.flock(handle, fcntl.LOCK_EX | fcntl.LOCK_NB)
            return handle
        except OSError:
            if time.monotonic() >= until:
                handle.close()
                return None
            time.sleep(0.2)


def watch(session_id):
    lock = acquire(session_id)
    if not lock:
        return
    with lock, closing(store.connect()) as db:
        started = seen = time.monotonic()
        checked, since = float("-inf"), {}
        while True:
            now = time.monotonic()
            try:
                projects = remaining(db, session_id)
                if not projects or now - started > LIMIT:
                    return
                path = address(session_id)
                if path is not None:
                    seen = now
                elif now - seen > GONE:
                    follow(db, session_id, None, since)     # 閉じた会話に残っていた分は、開き直した後に伝える
                    return
                if now - checked >= RECONCILE:
                    for project in projects:
                        workers.reconcile(db, project)
                    checked = time.monotonic()
                if path and follow(db, session_id, path, since):
                    time.sleep(SETTLE)
                    send(db, session_id)
            except sqlite3.OperationalError:
                pass                # ほかの処理が書き込み中。次の回にやり直す
            time.sleep(POLL)


def ensure(session_id):
    """この親に伝えるものがあれば、待つ処理を裏で起動する。すでに動いていれば、起動した側がすぐ終わる。"""
    if not session_id or not (store.state_dir() / "workflow.db").exists():
        return
    try:
        with closing(store.connect()) as db:
            if not remaining(db, session_id):
                return
        subprocess.Popen([sys.executable, "-m", "meme_workflow.wake", session_id],
                         cwd=str(Path(__file__).resolve().parent.parent), start_new_session=True,
                         stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    except (OSError, sqlite3.Error, store.Error):
        pass                        # 知らせは hook が渡す。担当の起動や再開は止めない


def caller(explicit=None):
    """このコマンドを呼んだ親のセッション ID。Claude Code は Bash に CLAUDE_CODE_SESSION_ID を渡す。

    Codex は、実行するコマンドに CODEX_SESSION_ID(根元の会話)と CODEX_THREAD_ID(いまの会話)を渡す。
    """
    names = ("CLAUDE_CODE_SESSION_ID", "CODEX_SESSION_ID", "CODEX_THREAD_ID")
    value = explicit or next(filter(None, map(os.environ.get, names)), None)
    if value and not data.SESSION_ID_RE.match(value):
        if explicit:
            raise store.Error("invalid", "Invalid parent session ID")
        return None
    return value


if __name__ == "__main__":
    watch(sys.argv[1])
