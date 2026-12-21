"""Managed Claude parents, Worker panes and standalone Claude sessions."""
import os
import shutil
import subprocess
import time
import uuid

from . import data, workers
from .store import Error, project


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


def open_window(group, cwd, command="", *, argv=(), env=None):
    name = data.tmux_session_name(group)
    if tmux_ok("has-session", "-t", "=" + name):
        args = ["new-window", "-d", "-t", "=" + name + ":"]
    else:
        args = ["new-session", "-d", "-s", name]
    if env:
        # new-session -e would also bind unrelated future shells to this parent.
        argv = ["/usr/bin/env", *(key + "=" + value for key, value in env.items()), *argv]
    pane = tmux(*args, "-c", cwd, "-P", "-F", "#{pane_id}", *argv).strip()
    if pane and command:
        tmux("send-keys", "-t", pane, "-l", command)
        tmux("send-keys", "-t", pane, "Enter")
    return pane


def refresh(db, parent, live):
    row = dict(parent, role="parent", provider="claude")
    registered = live.get(row["provider_id"])
    pane = row["pane"]
    if registered:
        row.update(state="busy" if registered.get("status") == "busy" else "idle",
                   pid=registered["pid"], pane=data._pane_id(registered.get("tmux")) or pane)
    elif pane and tmux("display-message", "-p", "-t", pane, "#{@mw_parent}").strip() == row["id"]:
        row.update(state="starting")
    else:
        row.update(state="ended", pid=None, pane=None)
    if any(row[k] != parent[k] for k in ("state", "pane", "pid")):
        db.execute("UPDATE parents SET state=?,pane=?,pid=? WHERE id=? AND selected=?",
                   (row["state"], row["pane"], row["pid"], row["id"], row["selected"]))
    return row


def open_parent(db, name, context_id=None, new=False, provider=None, model=None, parent_id=None):
    from .providers.claude import parent_argv

    with db:
        db.execute("BEGIN IMMEDIATE")
        p = project(db, name)
        pid = p["id"]
        config = p["orchestrator"]
        default = config.get("provider", "claude")
        if (provider or default) != "claude":
            raise Error("unavailable", "Open the orchestration skill in Codex Desktop and run project current")
        if context_id is not None and not db.execute(
                "SELECT 1 FROM contexts WHERE id=? AND project_id=?", (context_id, pid)).fetchone():
            raise ValueError("Context must belong to the selected project")
        old = None if new else db.execute("""SELECT * FROM parents WHERE project_id=?
                AND (? IS NULL OR id=?) ORDER BY selected DESC LIMIT 1""",
                                         (pid, parent_id, parent_id)).fetchone()
        if parent_id and not old:
            raise Error("not_found", "Unknown parent")
        if old:
            row = refresh(db, old, data.load_live_sessions())
            context_id = context_id or row["context_id"]
        else:
            row = dict(id=str(uuid.uuid4()), provider_id=str(uuid.uuid4()), cwd=p["root"],
                       model=config.get("model", "") if default == "claude" else "",
                       pane=None, pid=None, state="starting")
        sid = row["provider_id"]
        if not row["pane"]:
            if not shutil.which("claude"):
                raise Error("unavailable", "Claude Code executable not found")
            if row["cwd"] != p["root"] or not os.path.isdir(p["root"]):
                raise Error("unavailable", "Project root changed or missing. Check settings or use --new")
            row["model"] = model or row["model"]
            if not isinstance(row["model"], str) or row["model"].startswith("-"):
                raise ValueError("Invalid model")
            # Relative subdirs must not grant access outside the root through a link.
            cfg = data.Project(name, p["root"], [s for s in p["subdirs"] if s.startswith(("/", "~"))])
            argv = parent_argv(sid, row["model"], bool(old), data.outer_dirs(cfg))
            env = {"MEME_WORKFLOW_PARENT_ID": row["id"]}
            for key in ("MEME_WORKFLOW_CLAUDE_HOME", "MEME_WORKFLOW_STATE_DIR", "PATH"):
                if os.getenv(key):
                    env[key] = os.environ[key]
            pane = open_window(name, p["root"], argv=argv, env=env)
            if not pane:
                raise Error("unavailable", "Could not open a tmux pane")
            tmux_ok("set-option", "-p", "-t", pane, "@mw_parent", row["id"])
            row.update(pane=pane, state="starting")
        row.update(role="parent", provider="claude", project_id=pid,
                   context_id=context_id, selected=time.time_ns())
        db.execute("""INSERT INTO parents(id,project_id,provider_id,context_id,cwd,model,pane,pid,selected,state)
            VALUES(:id,:project_id,:provider_id,:context_id,:cwd,:model,:pane,:pid,:selected,:state)
            ON CONFLICT(id) DO UPDATE SET context_id=excluded.context_id, model=excluded.model,
              pane=excluded.pane, pid=excluded.pid, selected=excluded.selected,state=excluded.state""", row)
    note = data.ensure_note(sid, row["cwd"])
    if context_id:
        text = note.read_text(encoding="utf-8")
        updated = data.note_set_field(text, "context_id", context_id)
        if updated != text:
            note.write_text(updated, encoding="utf-8")
    return row


def managed(db, pid, live):
    parents = [refresh(db, p, live) for p in db.execute(
        "SELECT * FROM parents WHERE project_id=? ORDER BY selected DESC", (pid,)).fetchall()]
    return parents + [dict(w, role="worker") for w in workers.sessions(db, pid)]


def list_sessions(db, name=None):
    projects = data.load_projects()[0]
    live = data.load_live_sessions()
    result = []
    known = set()
    for p in projects:
        pid = project(db, p.name)["id"]
        for row in managed(db, pid, live):
            known.add(row.get("provider_id"))
            if not name or p.name == name:
                result.append(row)
    for row in data.build_rows():
        if row.session_id in known:
            continue
        p = next((p for p in projects if p.name == row.project), None) or data.match_project(row.cwd, projects)
        if not name or (p and p.name == name):
            result.append(dict(id=row.session_id, role="session", provider="claude",
                               provider_id=row.session_id, state=row.state, pane=row.pane, pid=row.pid,
                               cwd=row.cwd, project_id=project(db, p.name)["id"] if p else None))
    return result


def handle(db, args):
    if args.command == "parent":
        caller = os.getenv("MEME_WORKFLOW_PARENT_ID") if args.context and not args.new else None
        return open_parent(db, args.project, args.context, args.new, args.provider, args.model, caller)
    if args.action == "list":
        project(db, args.project)
        return dict(sessions=list_sessions(db, args.project))
    for item in list_sessions(db):
        if item["id"] == args.id:
            return item
    raise Error("not_found", "Unknown session")


def dashboard(db, projects, rows):
    """Read pane ownership and unacknowledged counts without advancing a cursor."""
    live = data.load_live_sessions()
    by_pane, parents, counts = {}, {}, {}
    tags = {}
    for line in tmux("list-panes", "-a", "-F", "#{pane_id} #{@mw_dispatch}").splitlines():
        if len(line.split()) == 2:
            pane, dispatch = line.split()
            tags[pane] = dispatch
    for p in projects:
        pid = project(db, p.name)["id"]
        counts[p.name] = db.execute("""SELECT count(*) FROM events e
            JOIN contexts c ON e.context_id=c.id WHERE c.project_id=? AND e.id>c.ack""",
                                    (pid,)).fetchone()[0]
        for item in managed(db, pid, live):
            item["project"] = p.name
            if item["role"] == "parent":
                parents[item["provider_id"]] = item
            elif item["dispatch_id"] != tags.get(item["pane"]):
                continue
            if item["pane"]:
                by_pane[item["pane"]] = item
    for row in rows:
        parent = parents.get(row.session_id)
        if parent and parent["pane"]:
            row.pane = parent["pane"]
            row.project = parent["project"]
            row.state = parent["state"]
    return by_pane, parents, counts
