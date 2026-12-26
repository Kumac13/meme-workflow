"""担当が終わったことを、親の入力欄に1行だけ打ち込んで知らせる。

`python -m meme_workflow.wake <親のセッション ID>` を、親ごとに1つだけ裏で動かす(窓は作らない)。
モデルは呼ばない。伝えるものが無くなるか、親がいなくなるか、LIMIT を過ぎたら終わる。
打ち込めなかった分は、次の発言のときに hooks/note-sync.py が渡す。
親が Codex の会話なら、入力欄には打ち込まず、同じ1行を codex queue で会話の待ち行列に入れる。
"""
import fcntl
import os
import re
import sqlite3
import subprocess
import sys
import time
from contextlib import closing
from pathlib import Path

from . import codex_threads, data, notice, providers, store, workers

POLL = 1.5              # 確認の間隔(秒)
RECONCILE = 4           # runner が落ちていないかを確かめる間隔
QUEUE_RETRY = 5         # codex queue が失敗したときに、やり直すまでの間
GONE = 60               # 親がこの秒数見つからなければ終わる(再開の途中と、記録の書き換えの間は待つ)
LIMIT = 12 * 3600
SETTLE = 0.4            # 入力欄が空のままかを見直すまでの間
WAITING = ("idle", "shell")     # 発言を待っている状態。shell は、裏の Bash だけが残っているとき
SGR = re.compile(r"\x1b\[([0-9;:]*)m|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b\[[0-9;:?]*[A-Za-z]|\x1b[()][A-Z0-9]")


def tmux(*args):
    try:
        out = subprocess.run(["tmux", *args], capture_output=True, timeout=5)
    except (OSError, subprocess.SubprocessError):
        return None
    return out.stdout.decode("utf-8", "replace") if out.returncode == 0 else None


# ---------- 親のペイン ----------

def dimmed(params, dim):
    """SGR の列を読んだ後、薄字かどうか。"""
    codes = re.split("[;:]", params)
    while codes:
        code = codes.pop(0)
        if code in ("38", "48", "58"):          # 色の指定。続く数字は薄字の指定ではない
            kind = codes.pop(0) if codes else ""
            del codes[:{"5": 1, "2": 3}.get(kind, 0)]
        elif code == "2":
            dim = True
        elif code in ("", "0", "22"):
            dim = False
    return dim


def parse_box(output):
    """入力欄に書かれている文。空なら ""。いまの画面が入力欄だと言い切れなければ None。

    入力欄は、罫線・`❯` で始まる行(続きは字下げ)・罫線。薄字は案内なので数えない。
    """
    head, _, body = output.partition("\n")
    try:
        mode, dead, off, sync, x, y, width, height = (int(v or 0) for v in head.split("|"))
    except ValueError:
        return None
    if mode or dead or off or sync or width < 40 or height < 12:
        return None
    full, solid, dim = [], [], False
    for raw in body.split("\n"):
        shown, typed, at = "", "", 0
        for m in SGR.finditer(raw):
            part = raw[at:m.start()]
            shown, typed, at = shown + part, typed + ("" if dim else part), m.end()
            if m.group(1) is not None:
                dim = dimmed(m.group(1), dim)
        shown, typed = shown + raw[at:], typed + ("" if dim else raw[at:])
        full.append(shown.replace("\xa0", " "))
        solid.append(typed.replace("\xa0", " "))
    top = y
    while 0 < top < len(full) and full[top].startswith("  "):
        top -= 1
    if not 0 < top < len(full) or not (full[top] + " ").startswith("❯ ") or not full[top - 1].startswith("───"):
        return None
    end = top + 1
    while end < len(full) and (full[end].startswith("  ") or not full[end].strip()):
        end += 1
    if end <= y or end >= len(full) or not full[end].startswith("───"):
        return None
    text = "\n".join([solid[top][1:]] + solid[top + 1:end]).strip()
    if not text and (x, y) != (2, top):
        return None                 # 空白や改行だけが入力されている
    return text


def box(pane):
    output = tmux("display-message", "-p", "-t", pane,
                  "#{pane_in_mode}|#{pane_dead}|#{pane_input_off}|#{synchronize-panes}|"
                  "#{cursor_x}|#{cursor_y}|#{pane_width}|#{pane_height}",
                  ";", "capture-pane", "-p", "-e", "-t", pane)
    return None if output is None else parse_box(output)


def alive(session_id):
    """稼働中の親の記録。無ければ None。"""
    return data.load_live_sessions().get(session_id)


def locate(session_id):
    """親が発言を待っているなら (ペイン, promptedAt)。それ以外と、確かめられないときは None。

    記録にあるペインの端末で、そのプロセスが前面で動いていることまで確かめる(ペインの使い回しに打ち込まない)。
    """
    session = alive(session_id)
    if not session or session.get("status") not in WAITING or session.get("kind", "interactive") != "interactive":
        return None
    since = session.get("statusUpdatedAt")
    if isinstance(since, (int, float)) and 0 <= time.time() * 1000 - since < 1000:
        return None                 # 発言が終わった直後。続けて動き出すことがある
    pane = data._pane_id(session.get("tmux"))
    tty = (tmux("display-message", "-p", "-t", pane, "#{pane_tty}") or "").strip() if pane else ""
    process = providers.output("ps", "-o", "tty=,pgid=,tpgid=", "-p", str(session["pid"])).split()
    if len(process) != 3 or not tty or tty != "/dev/" + process[0] or process[1] != process[2]:
        return None
    return pane, str(session.get("promptedAt") or 0)


def number(text):
    """promptedAt の値。数値でなければ、どの値とも前後を比べられない NaN。"""
    try:
        return float(text)
    except ValueError:
        return float("nan")


def squeeze(text):
    return "".join((text or "").split())     # 折り返しの位置で空白が変わる


def mark(db, row, value, old):
    """notified を old から value に変える。ほかで伝わっていたり、状態が変わっていたりすれば False。"""
    return db.execute("UPDATE dispatches SET notified=? WHERE id=? AND state=? AND notified IS ?",
                      (value, row["id"], row["state"], old)).rowcount == 1


def deliver(db, row, session_id):
    """知らせを1つ、打ち込んで送る。安全だと言い切れなければ何もせず戻り、次の回にやり直す。"""
    at = locate(session_id)
    if not at:
        return
    pane, prompted = at
    text, typing = notice.message(row["title"], row["state"], row["id"]), row["notified"]
    if typing is None:
        if box(pane) != "":
            return
        time.sleep(SETTLE)
        if locate(session_id) != at or box(pane) != "":
            return
        typing = "typing:" + prompted
        if not mark(db, row, typing, None):
            return
        if tmux("send-keys", "-t", pane, "-l", "--", text) is None:
            mark(db, row, None, typing)
            return
        for _ in range(20):
            if squeeze(box(pane)) == squeeze(text):
                break
            time.sleep(0.1)
        time.sleep(0.2)             # 続けて届くと、Enter が貼り付けの中の改行として扱われる
    elif box(pane) == "":
        # 前に打ち込んだ文が無い。発言が進んでいれば送られている。それ以外は、消されたか、親が開き直されて
        # promptedAt が無くなった(0)ので、打ち込み直す
        mark(db, row, "sent" if number(prompted) > number(typing.partition(":")[2]) else None, typing)
        return
    # Enter の前に、宛先・状態・入力欄をもう一度確かめる。ユーザの文が混ざっていれば押さず、入力欄にも触らない
    if locate(session_id) != at or squeeze(box(pane)) != squeeze(text):
        return
    if not mark(db, row, typing, typing):
        tmux("send-keys", "-t", pane, "C-u")        # 打ち込んでいる間にほかで伝わった。自分の文だけなので消す
        return
    tmux("send-keys", "-t", pane, "Enter")
    for _ in range(50):
        if squeeze(text) not in squeeze(box(pane)):
            mark(db, row, "sent", typing)
            return
        time.sleep(0.1)


def enqueue(db, row, session_id):
    """知らせを1つ、Codex の会話の待ち行列に入れる。発言を待っていればすぐ始まり、作業中なら終わってから始まる。

    codex が無い、会話がまだ無いなどで入れられなければ偽。
    """
    time.sleep(SETTLE)              # 親が worker wait で待っていれば、先にそちらが読む
    if not mark(db, row, "sent", row["notified"]):
        return True                 # ほかで伝わった
    try:
        done = subprocess.run(["codex", "queue", "--thread", session_id, "--message",
                               notice.message(row["title"], row["state"], row["id"])],
                              stdin=subprocess.DEVNULL, capture_output=True, timeout=30).returncode == 0
    except (OSError, subprocess.SubprocessError):
        done = False
    if not done:
        mark(db, row, row["notified"], "sent")
    return done


# ---------- 待つ処理 ----------

def remaining(db, session_id):
    """まだ動いているか、伝えていない担当の Project。unknown は後で終わることがあるので、伝えた後も待つ。"""
    return [r[0] for r in db.execute("""SELECT DISTINCT w.project_id FROM dispatches d JOIN workers w ON w.id=d.worker_id
        WHERE d.parent_session=? AND (d.state IN ('starting','running','stopping','unknown')
              OR d.notified IS NULL OR d.notified LIKE 'typing:%')""", (session_id,))]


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
        checked = failed = float("-inf")
        while True:
            now = time.monotonic()
            try:
                projects = remaining(db, session_id)
                if not projects or now - started > LIMIT:
                    return
                claude = alive(session_id)
                codex = not claude and codex_threads.exists(session_id)
                if claude or (codex and failed < seen):      # 待ち行列に入れられない間は、親がいないのと同じに扱う
                    seen = now
                elif now - seen > GONE:
                    return
                if now - checked >= RECONCILE:
                    for project in projects:
                        workers.reconcile(db, project)
                    checked = time.monotonic()
                rows = db.execute(notice.SELECT, (session_id,)).fetchall()
                if rows and codex:
                    if now - failed >= QUEUE_RETRY:
                        failed = float("-inf") if enqueue(db, rows[0], session_id) else now
                elif rows:
                    # 打ち込みかけのものを先に片付ける。1回に1つだけ送り、文を混ぜない
                    deliver(db, next((r for r in rows if r["notified"]), rows[0]), session_id)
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
