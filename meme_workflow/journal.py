"""Project selection, immutable history and inbox cursors."""
import os
import sys
from uuid import uuid4

from . import data, handoffs
from .store import Error, project, project_by_id


KINDS = ("question", "feedback", "decision", "summary", "verification", "observation", "hypothesis")


def register(groups):
    def commands(name):
        return groups.add_parser(name).add_subparsers(dest="action", required=True)

    projects = commands("project")
    projects.add_parser("list")
    projects.add_parser("show").add_argument("name")
    projects.add_parser("current")
    sessions = commands("session")
    sessions.add_parser("list").add_argument("--project", required=True)
    sessions.add_parser("show").add_argument("id")
    handoffs.register(sessions)
    parent = commands("parent").add_parser("open")
    parent.add_argument("--project", required=True)
    parent.add_argument("--context")
    parent.add_argument("--new", action="store_true")
    parent.add_argument("--provider", choices=("claude", "codex"))
    parent.add_argument("--model")
    contexts = commands("context")
    contexts.add_parser("list").add_argument("--project", required=True)
    create = contexts.add_parser("create")
    create.add_argument("--project", required=True)
    create.add_argument("--title", required=True)
    create.add_argument("--task", type=int)
    contexts.add_parser("show").add_argument("id")
    history = contexts.add_parser("history")
    history.add_argument("id")
    history.add_argument("--limit", type=int, default=100)
    history.add_argument("--after", type=int, default=0)
    append = contexts.add_parser("append")
    append.add_argument("id")
    append.add_argument("--kind", choices=KINDS, required=True)
    body = append.add_mutually_exclusive_group(required=True)
    body.add_argument("--stdin", action="store_true")
    body.add_argument("--text", help="the entry itself, instead of standard input")
    for key in ("source", "supersedes", "version", "speaker"):
        append.add_argument("--" + key)
    events = groups.add_parser("events")
    events.add_argument("action", nargs="?", choices=["ack"])
    events.add_argument("--context", required=True)
    events.add_argument("--through", type=int)
    events.add_argument("--after", type=int)


def projects(db, args):
    if args.action == "list":
        items, warnings = data.load_projects()
        return dict(projects=[project(db, p.name) for p in items], warnings=warnings)
    if args.action == "show":
        return dict(project(db, args.name), reason="name")
    parent = os.getenv("MEME_WORKFLOW_PARENT_ID")
    if parent:
        row = db.execute("SELECT * FROM parents WHERE id=?", (parent,)).fetchone()
        if not row:
            raise Error("not_found", "Parent not registered here. Choose a project with project list")
        return dict(project_by_id(db, row["project_id"]), reason="parent",
                    parent_id=parent, context_id=row["context_id"])
    match = data.match_project(os.getcwd(), data.load_projects()[0])
    if not match:
        raise Error("not_found", "No matching project. Choose one with project list")
    return dict(project(db, match.name), reason="cwd")


def context(db, cid):
    row = db.execute("SELECT * FROM contexts WHERE id=?", (cid,)).fetchone()
    if not row:
        raise Error("not_found", "Unknown context")
    return dict(row, context_id=cid)


def contexts(db, args):
    if args.action in ("create", "list"):
        pid = project(db, args.project)["id"]
        if args.action == "list":
            return dict(contexts=[dict(r) for r in db.execute(
                "SELECT * FROM contexts WHERE project_id=? ORDER BY updated_at DESC,rowid DESC", (pid,))])
        if not args.title.strip() or (args.task is not None and args.task < 1):
            raise ValueError("Provide a title and, optionally, a positive task number")
        cid = str(uuid4())
        db.execute("INSERT INTO contexts(id,project_id,title,task) VALUES(?,?,?,?)",
                   (cid, pid, args.title, args.task))
        return context(db, cid)

    cid = args.id
    info = context(db, cid)
    if args.action == "history":
        if args.after < 0 or args.limit < 1:
            raise ValueError("Expected after >= 0 and limit > 0")
        return dict(entries=[dict(r) for r in db.execute(
            "SELECT * FROM entries WHERE context_id=? AND seq>? ORDER BY seq LIMIT ?",
            (cid, args.after, args.limit))])
    if args.action == "show":
        return overview(db, info)

    body = args.text if args.text is not None else sys.stdin.buffer.read().decode()
    if not body.strip():
        raise ValueError("Empty body")
    if args.supersedes is not None and not db.execute(
            "SELECT 1 FROM entries WHERE context_id=? AND id=?", (cid, args.supersedes)).fetchone():
        raise ValueError("Correction must refer to an entry in the same context")
    source = args.source
    if args.speaker == "parent" and not source:
        from . import wake
        source = wake.caller()          # 親が自分で確かめた記録
    eid = str(uuid4())
    with db:
        db.execute("BEGIN IMMEDIATE")
        seq = db.execute("""INSERT INTO entries
            (id,context_id,author,speaker,kind,body,source,version,supersedes)
            VALUES(?,?,'ai',?,?,?,?,?,?)""", (eid, cid, args.speaker or "ai", args.kind,
                                               body, source, args.version, args.supersedes)).lastrowid
        db.execute("UPDATE contexts SET updated_at=CURRENT_TIMESTAMP WHERE id=?", (cid,))
    return dict(id=eid, entry_id=eid, seq=seq, context_id=cid)


def overview(db, info):
    """Reserve space for each kind before filling the remaining budget with recent changes."""
    cid = info["id"]
    rows = db.execute("""SELECT seq,id,kind FROM entries e WHERE context_id=?
        AND NOT EXISTS(SELECT 1 FROM entries c WHERE c.supersedes=e.id)
        ORDER BY seq DESC""", (cid,)).fetchall()
    latest = {}
    for row in rows:
        latest.setdefault(row["kind"], row["seq"])
    base = latest.get("summary", 0)
    entries, budget = [], 4000
    for r in sorted(rows, key=lambda r: (KINDS.index(r["kind"])
                                        if latest[r["kind"]] == r["seq"] else len(KINDS))):
        if not budget:
            break
        item = dict(db.execute("SELECT * FROM entries WHERE seq=?", (r["seq"],)).fetchone())
        limit = min(budget, 1000 if item["kind"] == "summary" else 500)
        item["truncated_chars"] = max(0, len(item["body"]) - limit)
        item["body"] = item["body"][:limit]
        budget -= len(item["body"])
        entries.append(item)
    included = {e["seq"] for e in entries}
    skipped = [r["seq"] for r in rows if r["seq"] not in included]
    artifacts = db.execute("""SELECT a.* FROM artifacts a JOIN dispatches d ON a.dispatch_id=d.id
                              WHERE d.context_id=? ORDER BY a.rowid DESC LIMIT 10""", (cid,))
    return dict(info, entries=sorted(entries, key=lambda e: e["seq"]), summary_seq=base,
                latest_seq=rows[0]["seq"] if rows else 0,
                after_summary=[e["id"] for e in entries if e["seq"] > base],
                omitted_range=[skipped[-1], skipped[0]] if skipped else [],
                omitted_count=len(skipped), artifacts=[dict(a) for a in artifacts])


def events(db, args):
    cid = args.context
    ack = context(db, cid)["ack"]
    if args.action == "ack":
        if args.through is None or args.through < 0 or args.after is not None:
            raise ValueError("events ack requires --through N only")
        with db:
            db.execute("BEGIN IMMEDIATE")
            db.execute("""UPDATE contexts SET ack=max(ack,coalesce(
                (SELECT max(id) FROM events WHERE context_id=? AND id<=?),0)) WHERE id=?""",
                       (cid, args.through, cid))
            return dict(ack=context(db, cid)["ack"])
    after = ack if args.after is None else args.after
    if after < 0 or args.through is not None:
        raise ValueError("Use --after N to read or events ack --through N to acknowledge")
    rows = db.execute("SELECT * FROM events WHERE context_id=? AND id>? ORDER BY id", (cid, after))
    return dict(ack=ack, events=[dict(r) for r in rows])
