"""Managed Claude and Codex parents, Worker panes and standalone Claude sessions."""
import os
import shlex
import shutil
import subprocess
import time
import uuid

from . import codex_threads, data, providers, reads, wake, workers
from .shells import SHELLS
from .store import Error, project


def tmux(*args) -> str:
    found = reads.answer(args)
    if found is not None:
        return found
    try:
        out = subprocess.run(["tmux"] + list(args), capture_output=True, text=True, timeout=5)
    except (OSError, subprocess.SubprocessError):
        return ""
    return out.stdout if out.returncode == 0 else ""


def tmux_ok(*args) -> bool:
    reads.answer(args)
    try:
        return subprocess.run(["tmux"] + list(args), capture_output=True, timeout=5).returncode == 0
    except (OSError, subprocess.SubprocessError):
        return False


TAGS = ("list-panes", "-a", "-F", "#{pane_id} #{@mw_dispatch}")
START_GRACE = 30   # 打ち込んだ行をシェルが実行し始めるまで待つ秒数


def parent_line(parent_id, argv, resume=False) -> str:
    """親を起動するためにシェルへ打ち込む 1 行。

    環境変数は行の前置きで渡す。tmux の -e だと、その窓やセッションで後から開くシェルまでこの親に結び付く。
    Codex には親としての指示を引数で渡さないので、渡したという印も付けない。
    """
    env = {"MEME_WORKFLOW_PARENT_ID": parent_id, **({} if resume or argv[0] == "codex" else data.guide_env())}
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


def refresh_codex(db, parent):
    """Codex の親の、いまの状態。ペインの題から読む。

    会話の ID は Codex が決めるので、題に出るまで provider_id には親の id を入れておき、返す値では None にする。
    中で会話を切り替えたときは、いま出ている会話に付いていく。
    """
    row = dict(parent, role="parent")
    mark, _, rest = (tmux("display-message", "-p", "-t", row["pane"], "#{@mw_parent}|#{pane_current_command}|#{pane_title}")
                     if row["pane"] else "").rstrip("\n").partition("|")
    command, _, title = rest.partition("|")
    found = codex_threads.read_title(title)
    running = command.lstrip("-") not in SHELLS
    thread = ""
    if mark == row["id"] and found and running:
        thread = row["provider_id"] if row["provider_id"].startswith(found[0]) else codex_threads.full_id(found[0])
    if thread:
        row.update(state="busy" if found[1] == "busy" else "idle", provider_id=thread)
    elif mark == row["id"] and (running or not (found and found[1])) and is_starting(row):
        row.update(state="starting")
    else:                       # 終わった Codex の題は、シェルに戻った後も残る
        row.update(state="ended", pane=None)
    if thread and thread != parent["provider_id"]:      # 会話の ID が分かった。Claude Code の親と同じ Note を用意する
        try:
            data.note_context(thread, row["context_id"], row["cwd"])
        except (OSError, ValueError):
            pass                # 次の発言のときに hook が作る
    if any(row[k] != parent[k] for k in ("state", "pane", "provider_id")):
        db.execute("UPDATE OR IGNORE parents SET state=?,pane=?,provider_id=? WHERE id=? AND selected=?",
                   (row["state"], row["pane"], row["provider_id"], row["id"], row["selected"]))
    return dict(row, provider_id=None) if row["provider_id"] == row["id"] else row


def refresh(db, parent, live):
    if parent["provider"] == "codex":
        return refresh_codex(db, parent)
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

    with db:
        db.execute("BEGIN IMMEDIATE")
        p = project(db, name)
        pid = p["id"]
        config = p["orchestrator"]
        default = config.get("provider", "claude")
        if context_id is not None and not db.execute(
                "SELECT 1 FROM contexts WHERE id=? AND project_id=?", (context_id, pid)).fetchone():
            raise ValueError("Context must belong to the selected project")
        caller = db.execute("SELECT coalesce(provider,'claude') FROM parents WHERE id=?", (parent_id,)).fetchone()
        if caller and provider and caller[0] != provider:
            parent_id = None            # 別の製品を指定して呼んだ。呼んだ親ではなく、その製品の親を開く
        # 選んだ親を開くときは、その親の製品のまま。それ以外は、使う製品の親だけから選ぶ
        wanted = provider or (None if parent_id else default)
        old = None if new else db.execute("""SELECT * FROM parents WHERE project_id=?
                AND (? IS NULL OR id=?) AND (? IS NULL OR coalesce(provider,'claude')=?) ORDER BY selected DESC LIMIT 1""",
                                         (pid, parent_id, parent_id, wanted, wanted)).fetchone()
        if parent_id and not old:
            raise Error("not_found", "Unknown parent")
        name_of = (old["provider"] or "claude") if old else wanted or default
        if name_of not in providers.ADAPTERS:
            raise Error("invalid", "Invalid provider")
        if old:
            row = refresh(db, old, data.load_live_sessions())
            context_id = context_id or row["context_id"]
        else:
            row = dict(id=str(uuid.uuid4()), provider_id=str(uuid.uuid4()) if name_of == "claude" else None, cwd=p["root"],
                       model=config.get("model", "") if default == name_of else "",
                       pane=None, pid=None, state="starting")
        if not row["pane"]:
            if not shutil.which(name_of):
                raise Error("unavailable", ("Codex CLI" if name_of == "codex" else "Claude Code") + " executable not found")
            if row["cwd"] != p["root"] or not os.path.isdir(p["root"]):
                raise Error("unavailable", "Project root changed or missing. Check settings or use --new")
            row["model"] = model or row["model"]
            if not isinstance(row["model"], str) or row["model"].startswith("-"):
                raise ValueError("Invalid model")
            # Relative subdirs must not grant access outside the root through a link.
            cfg = data.Project(name, p["root"], [s for s in p["subdirs"] if s.startswith(("/", "~"))])
            product = []
            if name_of == "codex":
                product = ["Codex"]
                if row["provider_id"] and not codex_threads.exists(row["provider_id"]):
                    row["provider_id"] = None       # 一度も発言していない会話は再開できない。新しく始める
                argv = providers.codex.parent_argv(row["provider_id"], row["model"])
            else:
                argv = providers.claude.parent_argv(row["provider_id"], row["model"], bool(old), data.outer_dirs(cfg))
            # n と同じく利用者のシェルに打ち込む。シェルの claude 関数(認証や利用者の指示を足すもの)を通すため
            pane = tui.open_window(name, p["root"], parent_line(row["id"], argv, bool(old)), *product)
            if not pane:
                raise Error("unavailable", "Could not open a tmux pane")
            tmux_ok("set-option", "-p", "-t", pane, "@mw_parent", row["id"])
            tmux_ok("set-option", "-p", "-t", pane, "@mw_parent_at", str(int(time.time())))
            row.update(pane=pane, state="starting")
        row.update(role="parent", provider=name_of, project_id=pid,
                   context_id=context_id, selected=time.time_ns())
        db.execute("""INSERT INTO parents(id,project_id,provider_id,context_id,cwd,model,pane,pid,selected,state,provider)
            VALUES(:id,:project_id,:provider_id,:context_id,:cwd,:model,:pane,:pid,:selected,:state,:provider)
            ON CONFLICT(id) DO UPDATE SET context_id=excluded.context_id, model=excluded.model,
              pane=excluded.pane, pid=excluded.pid, selected=excluded.selected,state=excluded.state,
              provider_id=excluded.provider_id""", dict(row, provider_id=row["provider_id"] or row["id"]))
    sid = row["provider_id"]
    if not sid:
        return row                  # Codex の会話の ID はまだ決まっていない。分かったときに refresh_codex が Note を作る
    if old and name_of != "codex":
        wake.ensure(sid)            # 閉じている間に動いていた担当の分
    data.note_context(sid, context_id, row["cwd"])
    return row


def managed(db, pid, live):
    parents = [refresh(db, p, live) for p in db.execute(
        "SELECT * FROM parents WHERE project_id=? ORDER BY selected DESC", (pid,)).fetchall()]
    return parents + [dict(w, role="worker") for w in workers.sessions(db, pid)]


def conversations():
    """Claude Code と Codex の会話の行。一覧の表示に要るもの(担当など)は付けない。"""
    from . import tui      # tui がこのファイルを import しているので、ここで読む
    rows = data.build_rows()
    found, ids, _ = codex_threads.load(tui.list_panes(tui.Slot()), noted={r.session_id for r in rows if r.has_note})
    return data.add_codex(rows, found, lambda sid: codex_threads.is_ours(sid, ids))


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
    past = launchers(db, projects)
    for row in conversations():
        if row.session_id in known:
            continue
        if row.desktop and data.is_placeless(row.cwd, projects):
            row.launched = past.get(row.session_id, "")
        p = (next((p for p in projects if p.name == row.project), None)
             or next((p for p in projects if p.name == row.launched), None) or data.match_project(row.cwd, projects))
        if not name or (p and p.name == name):
            pid = codex_threads.owner(row.session_id) if row.provider == "codex" and row.state != "ended" else row.pid
            result.append(dict(id=row.session_id, role="session", provider=row.provider,
                               provider_id=row.session_id, state=row.state, pane=row.pane, pid=pid,
                               cwd=row.cwd, project_id=project(db, p.name)["id"] if p else None))
    return result


def handle(db, args):
    if args.command == "parent":
        if workers.delegated():
            raise Error("forbidden", "Workers cannot open a parent")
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


def launchers(db, projects) -> dict:
    """担当を起動したことのある会話の ID → 最後に起動した担当のある Project の名前。Claude Code の会話も含む。"""
    names, found = {p.root: p.name for p in projects}, {}
    for sid, root in db.execute("""SELECT d.parent_session,p.root FROM dispatches d
            JOIN workers w ON d.worker_id=w.id JOIN projects p ON w.project_id=p.id
            WHERE d.parent_session IS NOT NULL ORDER BY d.rowid"""):
        if root in names:
            found[sid] = names[root]
    return found


def dashboard(db, projects, rows):
    """Read pane ownership and unacknowledged counts without advancing a cursor."""
    from . import handoffs
    handoffs.name_rows(db, rows)
    live = data.load_live_sessions()
    by_pane, parents, counts = {}, {}, {}
    # 起動したサブエージェントか Worker が動いている会話
    delegating = {row.session_id for row in rows if any(not a.finished for a in row.subagents)}
    tags = {}
    for line in tmux(*TAGS).splitlines():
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
        # rows にある Codex の会話は、Note だけの行。稼働は codex_threads.load が作る行で分かる
        if parent and parent["pane"] and parent["provider"] != "codex":
            row.pane = parent["pane"]
            row.project = parent["project"]
            row.state = parent["state"]
        # 承認や質問の画面(waiting)は、ユーザの返事が要るので含めない
        row.waiting = (row.session_id in delegating
                       and live.get(row.session_id, {}).get("status") in wake.WAITING)
    return by_pane, parents, counts, delegating
