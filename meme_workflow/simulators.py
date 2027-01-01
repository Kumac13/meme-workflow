"""作業用の iOS シミュレータ。作った会話の印を台の名前に入れて作り、その会話が終わった台だけを消す。

消すのは watch.Keeper。印の無い台、読めない印の台、所有者を確かめられない台には触らない。
"""
import json
import os
import re
import shutil
import sqlite3
import subprocess
import time
from datetime import datetime, timezone

from . import codex_threads, workers, worktrees
from .store import Error

LIST_EVERY = 300                # 台の一覧を取り直す間隔(秒)
CODEX_GRACE = 48 * 3600         # Codex Desktop は、開いたままの会話のロックも手放す。最後に使ってから、これだけ待つ
OWNERS = (("dispatch", "MEME_WORKFLOW_DISPATCH"), ("claude", "CLAUDE_CODE_SESSION_ID"), ("codex", "CODEX_SESSION_ID"))
_ID = r"[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}"
_MARK = re.compile(r"(.*\S) \[mw:(dispatch|claude|codex):(%s)\]" % _ID)


# ---------- 印 ----------

def owner():
    """いまの所有者の (種類, ID)。"""
    for kind, name in OWNERS:
        value = os.environ.get(name)
        if value:
            if not re.fullmatch(_ID, value):
                raise Error("invalid", "%s is not a full ID, so the simulator could not be cleaned up later" % name)
            return kind, value
    raise Error("invalid", "No owner: none of %s is set. Run this from a session or a worker; "
                "a simulator without an owner would never be cleaned up" % ", ".join(name for _, name in OWNERS))


def marked(name, kind, id) -> str:
    name = name.strip()
    if not name or name.startswith("-") or "[mw:" in name or not name.isprintable():
        raise Error("invalid", "Choose a plain simulator name")
    return "%s [mw:%s:%s]" % (name, kind, id)


def read_mark(name):
    """(元の名前, 種類, ID)。厳密に合わなければ None。"""
    found = _MARK.fullmatch(name) if isinstance(name, str) else None
    return found.groups() if found and "[mw:" not in found.group(1) else None


# ---------- simctl ----------

def simctl(*args, timeout) -> str:
    try:
        done = subprocess.run(["xcrun", "simctl", *args], stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=timeout)
    except subprocess.TimeoutExpired:
        raise Error("unavailable", "simctl %s did not finish in %d seconds" % (args[0], timeout)) from None
    if done.returncode:
        raise Error("unavailable", "simctl %s failed: %s" % (args[0], done.stderr.strip() or done.returncode))
    return done.stdout


def available() -> bool:
    """シミュレータを使っている環境か。Xcode の無い Mac で xcrun を呼ぶと導入の画面が出るので、フォルダで見る。"""
    return shutil.which("xcrun") is not None and os.path.isdir(os.path.expanduser("~/Library/Developer/CoreSimulator/Devices"))


def devices() -> list:
    """印のある台。"""
    found = json.loads(simctl("list", "devices", "-j", timeout=30))["devices"]
    return [d for group in found.values() for d in group if read_mark(d.get("name")) and d.get("udid")]


def register(groups):
    actions = groups.add_parser("simulator").add_subparsers(dest="action", required=True)
    p = actions.add_parser("create", help="create a simulator that is deleted after this session ends; prints its UDID")
    p.add_argument("name")
    p.add_argument("device_type")
    p.add_argument("runtime", nargs="?")
    p = actions.add_parser("clone", help="clone a simulator; the clone is deleted after this session ends; prints its UDID")
    p.add_argument("source")
    p.add_argument("name")


def handle(args) -> str:
    name = marked(args.name, *owner())
    if args.action == "create":
        return simctl("create", name, args.device_type, *([args.runtime] if args.runtime else []), timeout=120)
    return simctl("clone", args.source, name, timeout=600)


# ---------- 消してよいか ----------

def users(db, kind, id) -> set:
    """終わりを待つ会話。所有者の会話(dispatch なら親)と、その引き継ぎ先。見つからなければ空。"""
    if kind == "dispatch":
        row = db.execute("SELECT parent_session FROM dispatches WHERE id=?", (id,)).fetchone()
        id = row["parent_session"] if row else None
    return worktrees.sessions(db, [{"parent_session": id}]) if id else set()


def working(db, kind, id, sids) -> bool:
    """所有者の会話から出した担当か、台を作った担当が動いているか。"""
    active, marks = workers.ACTIVE, ",".join("?" * len(sids))
    return bool(db.execute("""SELECT 1 FROM dispatches WHERE state IN (%s) AND (parent_session IN (%s)
                              OR worker_id=(SELECT worker_id FROM dispatches WHERE id=?))""" % (",".join("?" * len(active)), marks),
                           (*active, *sids, id if kind == "dispatch" else "")).fetchone())


def last_used(device) -> float:
    """台を最後に使った時刻。記録が無ければ、台のフォルダの作成時刻。"""
    if device.get("lastUsedAt"):
        return datetime.strptime(device["lastUsedAt"], "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=timezone.utc).timestamp()
    return os.stat(os.path.dirname(device["dataPath"])).st_birthtime


def rested(device, sids) -> bool:
    """Codex の会話と台の両方が、最後に使われてから CODEX_GRACE たったか。時刻を読めなければ偽。"""
    try:
        times = [last_used(device)]
        for sid in sids:
            times.append(float(codex_threads.query(codex_threads.STATE_DB, "SELECT updated_at FROM threads WHERE id=?", (sid,))[0][0]))
        return time.time() - max(times) >= CODEX_GRACE
    except (OSError, sqlite3.Error, ValueError, TypeError, KeyError, IndexError, AttributeError):
        return False


def due(db, device, ended, is_codex) -> bool:
    """消してよいか。ended は、会話が終わったと確かめられたときだけ True を返す。"""
    _, kind, id = read_mark(device["name"])
    sids = users(db, kind, id)
    if not sids or not all([ended(sid) is True for sid in sids]) or working(db, kind, id, sids):    # 途中でやめず、全員を調べる
        return False
    codex = {sid for sid in sids if is_codex(sid) is not False} | ({id} if kind == "codex" else set())
    return not codex or rested(device, codex)


def remove(udid, still) -> None:
    """いまの状態を読み直し、still(台) が真のときだけ消す。"""
    device = next((d for d in devices() if d["udid"] == udid), None)
    if device is None or not still(device):
        return
    if device.get("state") != "Shutdown":
        simctl("shutdown", udid, timeout=60)
        if not still(device):
            return
    simctl("delete", udid, timeout=120)
