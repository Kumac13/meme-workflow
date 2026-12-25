"""Managed Claude parents, Worker panes and standalone Claude sessions."""
import os
import shlex
import shutil
import subprocess
import time
import uuid

from . import data, providers, wake, workers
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


START_GRACE = 30   # 打ち込んだ行をシェルが実行し始めるまで待つ秒数


def parent_line(parent_id, argv, resume=False) -> str:
    """親を起動するためにシェルへ打ち込む 1 行。

    環境変数は行の前置きで渡す。tmux の -e だと、その窓やセッションで後から開くシェルまでこの親に結び付く。
    """
    env = {"MEME_WORKFLOW_PARENT_ID": parent_id, **({} if resume else data.guide_env())}
    for key in ("MEME_WORKFLOW_CLAUDE_HOME", "MEME_WORKFLOW_STATE_DIR"):
        if os.getenv(key):
            env[key] = os.environ[key]
    return " ".join([key + "=" + shlex.quote(value) for key, value in env.items()]
                    + [shlex.quote(a) for a in argv])


def is_starting(parent) -> bool:
    """稼働中の一覧に無い親が、まだ起動の途中か。

    claude が終わってもシェルのペインは残るので、印だけでは決められない。
    """
    mark, _, rest = tmux("display-message", "-p", "-t", parent["pane"],
                         "#{@mw_parent}|#{@mw_parent_at}|#{pane_pid}").strip().partition("|")
    if mark != parent["id"]:
        return False
    if parent["pid"]:
        return data.pid_alive(parent["pid"])     # 一度登録された。プロセスが無ければ終わっている
    at, _, shell = rest.partition("|")
    if time.time() - float(at or time.time()) < START_GRACE:
        return True
    # シェルが入力待ちに戻っていれば、claude は起動に失敗したか、登録を見る前に終わっている
    return providers.output("ps", "-o", "tpgid=", "-p", shell) != shell


def refresh(db, parent, live):
    row = dict(parent, role="parent", provider="claude")
    registered = live.get(row["provider_id"])
    pane = row["pane"]
    if registered:
        row.update(state="busy" if registered.get("status") == "busy" else "idle",
                   pid=registered["pid"], pane=data._pane_id(registered.get("tmux")) or pane)
    elif pane and is_starting(row):
        row.update(state="starting")
    else:
        row.update(state="ended", pid=None, pane=None)
    if any(row[k] != parent[k] for k in ("state", "pane", "pid")):
        db.execute("UPDATE parents SET state=?,pane=?,pid=? WHERE id=? AND selected=?",
                   (row["state"], row["pane"], row["pid"], row["id"], row["selected"]))
    return row


def open_parent(db, name, context_id=None, new=False, provider=None, model=None, parent_id=None):
    from . import tui      # tui がこのファイルを import しているので、ここで読む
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
            # n と同じく利用者のシェルに打ち込む。シェルの claude 関数(認証や利用者の指示を足すもの)を通すため
            pane = tui.open_window(name, p["root"], parent_line(row["id"], argv, bool(old)))
            if not pane:
                raise Error("unavailable", "Could not open a tmux pane")
            tmux_ok("set-option", "-p", "-t", pane, "@mw_parent", row["id"])
            tmux_ok("set-option", "-p", "-t", pane, "@mw_parent_at", str(int(time.time())))
            row.update(pane=pane, state="starting")
        row.update(role="parent", provider="claude", project_id=pid,
                   context_id=context_id, selected=time.time_ns())
        db.execute("""INSERT INTO parents(id,project_id,provider_id,context_id,cwd,model,pane,pid,selected,state)
            VALUES(:id,:project_id,:provider_id,:context_id,:cwd,:model,:pane,:pid,:selected,:state)
            ON CONFLICT(id) DO UPDATE SET context_id=excluded.context_id, model=excluded.model,
              pane=excluded.pane, pid=excluded.pid, selected=excluded.selected,state=excluded.state""", row)
    if old:
        wake.ensure(sid)            # 閉じている間に動いていた担当の分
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
    if args.action == "handoff":
        from . import handoffs      # handoffs がこのファイルを import しているので、ここで読む
        return handoffs.handoff(db, args)
    if args.action == "list":
        project(db, args.project)
        return dict(sessions=list_sessions(db, args.project))
    for item in list_sessions(db):
        if item["id"] == args.id:
            return item
    raise Error("not_found", "Unknown session")


def dashboard(db, projects, rows):
    """Read pane ownership and unacknowledged counts without advancing a cursor."""
    from . import handoffs
    handoffs.name_rows(db, rows)
    live = data.load_live_sessions()
    by_pane, parents, counts = {}, {}, {}
    # 起動したサブエージェントか Worker が動いている会話
    delegating = {row.session_id for row in rows if any(not a.finished for a in row.subagents)}
    tags = {}
    for line in tmux("list-panes", "-a", "-F", "#{pane_id} #{@mw_dispatch}").splitlines():
        if len(line.split()) == 2:
            pane, dispatch = line.split()
            tags[pane] = dispatch
    for p in projects:
        entry = db.execute("SELECT id FROM projects WHERE root=?", (p.root,)).fetchone()
        if not entry:
            continue
        pid = entry["id"]
        counts[p.name] = db.execute("""SELECT count(*) FROM events e
            JOIN contexts c ON e.context_id=c.id WHERE c.project_id=? AND e.id>c.ack""",
                                    (pid,)).fetchone()[0]
        titles = {r["id"]: r["title"] for r in db.execute("SELECT id,title FROM contexts WHERE project_id=?", (pid,))}
        for item in managed(db, pid, live):
            item["project"] = p.name
            if item["role"] == "parent":
                parents[item["provider_id"]] = item
            else:
                item["title"] = item["title"] or titles.get(item["context_id"], "")     # 古い試行には題が無い
                if item["state"] in ("starting", "running", "stopping"):
                    delegating.add(item["parent_session"])
                if item["dispatch_id"] != tags.get(item["pane"]):
                    continue
            if item["pane"]:
                by_pane[item["pane"]] = item
    for row in rows:
        parent = parents.get(row.session_id)
        if parent and parent["pane"]:
            row.pane = parent["pane"]
            row.project = parent["project"]
            row.state = parent["state"]
        # 承認や質問の画面(waiting)は、ユーザの返事が要るので含めない
        row.waiting = (row.session_id in delegating
                       and live.get(row.session_id, {}).get("status") in wake.WAITING)
    return by_pane, parents, counts
