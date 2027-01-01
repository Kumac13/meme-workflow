"""Private, local journal shared by the TUI, CLI and runners."""
import os
import sqlite3
import uuid
from dataclasses import asdict
from pathlib import Path

from . import data


class Error(Exception):
    def __init__(self, code, message, retryable=False):
        super().__init__(message)
        self.code = code
        self.retryable = retryable


def state_dir():
    home = os.getenv("MEME_WORKFLOW_CLAUDE_HOME")
    default = Path(home) / "state" if home else Path("~/.local/state/meme-workflow")
    return Path(os.getenv("MEME_WORKFLOW_STATE_DIR") or default).expanduser().resolve()


SCHEMA = """
CREATE TABLE IF NOT EXISTS projects(
    id TEXT PRIMARY KEY, name TEXT NOT NULL, root TEXT UNIQUE NOT NULL);
CREATE TABLE IF NOT EXISTS contexts(
    id TEXT PRIMARY KEY, project_id TEXT NOT NULL REFERENCES projects,
    title TEXT NOT NULL, task INTEGER, ack INTEGER NOT NULL DEFAULT 0,
    created_at TEXT DEFAULT CURRENT_TIMESTAMP, updated_at TEXT DEFAULT CURRENT_TIMESTAMP);
CREATE TABLE IF NOT EXISTS entries(
    seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT UNIQUE NOT NULL,
    context_id TEXT NOT NULL REFERENCES contexts, author TEXT, speaker TEXT,
    kind TEXT NOT NULL, body TEXT NOT NULL, source TEXT, version TEXT,
    supersedes TEXT REFERENCES entries(id), created_at TEXT DEFAULT CURRENT_TIMESTAMP);
CREATE INDEX IF NOT EXISTS history ON entries(context_id,seq);
CREATE INDEX IF NOT EXISTS corrections ON entries(supersedes);
CREATE TABLE IF NOT EXISTS parents(
    id TEXT PRIMARY KEY, project_id TEXT NOT NULL REFERENCES projects,
    provider_id TEXT UNIQUE NOT NULL, context_id TEXT REFERENCES contexts,
    cwd TEXT NOT NULL, model TEXT, pane TEXT, pid INTEGER,
    selected INTEGER NOT NULL, state TEXT NOT NULL, provider TEXT);
CREATE TABLE IF NOT EXISTS events(
    id INTEGER PRIMARY KEY AUTOINCREMENT, context_id TEXT NOT NULL REFERENCES contexts,
    dispatch_id TEXT REFERENCES dispatches(id), kind TEXT NOT NULL, body TEXT NOT NULL,
    created_at TEXT DEFAULT CURRENT_TIMESTAMP);
CREATE INDEX IF NOT EXISTS inbox ON events(context_id,id);
"""


def connect():
    from . import conflicts, handoffs, servers, workers, worktrees
    folder = state_dir()
    folder.mkdir(mode=0o700, parents=True, exist_ok=True)
    path = folder / "workflow.db"
    if not path.exists():
        path.touch(mode=0o600)
    db = sqlite3.connect(path, isolation_level=None, timeout=10)
    db.row_factory = sqlite3.Row
    db.execute("PRAGMA foreign_keys=ON")
    version = db.execute("PRAGMA user_version").fetchone()[0]
    if version > 1:
        db.close()
        raise Error("unsupported", "State was written by a newer meme-workflow")
    if not version:
        db.executescript("BEGIN IMMEDIATE;\n" + SCHEMA + workers.SCHEMA +
                         "\nPRAGMA user_version=1; COMMIT;")
    db.execute(handoffs.SCHEMA)      # 前の版が作った DB にも、この表だけを足す
    workers.migrate(db)
    db.execute(workers.ROTATIONS)
    db.execute(servers.SCHEMA)
    for schema in (worktrees.SCHEMA, *conflicts.SCHEMAS):
        db.execute(schema)
    return db


def emit(db, context_id, dispatch_id, kind, body):
    db.execute("INSERT INTO events(context_id,dispatch_id,kind,body) VALUES(?,?,?,?)",
               (context_id, dispatch_id, kind, body[:300]))
    db.execute("UPDATE contexts SET updated_at=CURRENT_TIMESTAMP WHERE id=?", (context_id,))


def project(db, name):
    p = next((p for p in data.load_projects()[0] if p.name == name), None)
    if not p:
        raise Error("not_found", "Unknown project. Choose one with project list")
    row = db.execute("SELECT id,name FROM projects WHERE root=?", (p.root,)).fetchone()
    if not row or row["name"] != name:
        db.execute("""INSERT INTO projects(id,name,root) VALUES(?,?,?)
                      ON CONFLICT(root) DO UPDATE SET name=excluded.name""",
                   (str(uuid.uuid4()), name, p.root))
        row = db.execute("SELECT id FROM projects WHERE root=?", (p.root,)).fetchone()
    result = dict(asdict(p), id=row["id"])
    del result["servers"]               # server list で見る
    for role in ("orchestrator", "worker"):
        result[role] = {k: v for k, v in result[role].items()
                        if (k in ("provider", "model", "max_parallel") and type(v) in (str, int))
                        or (role == "worker" and k == "command_prefix")}
    return result


def project_by_id(db, id):
    row = db.execute("SELECT root FROM projects WHERE id=?", (id,)).fetchone()
    if row:
        for p in data.load_projects()[0]:
            if p.root == row["root"]:
                return project(db, p.name)
    raise Error("not_found", "Project is no longer configured")
