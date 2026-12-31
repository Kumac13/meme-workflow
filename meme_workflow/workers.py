"""Durable dispatch queue. Only the runner signals its own live child process."""
import hashlib
import json
import math
import os
import re
import secrets
import shlex
import shutil
import subprocess
import sys
import time
import uuid
from pathlib import Path

from . import data, notice, providers, store, view
from .store import Error

SCHEMA = """
CREATE TABLE IF NOT EXISTS workers(
    id TEXT PRIMARY KEY, context_id TEXT NOT NULL REFERENCES contexts,
    project_id TEXT NOT NULL REFERENCES projects, cwd TEXT NOT NULL,
    provider TEXT NOT NULL, provider_id TEXT, model TEXT, mode TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS dispatches(
    id TEXT PRIMARY KEY, worker_id TEXT NOT NULL REFERENCES workers,
    context_id TEXT NOT NULL REFERENCES contexts, request_id TEXT NOT NULL,
    digest TEXT NOT NULL, prompt TEXT NOT NULL, history_seq INTEGER NOT NULL,
    checkout TEXT, state TEXT NOT NULL, pane TEXT, pid INTEGER, child_pid INTEGER, token_hash TEXT,
    report TEXT, question TEXT, result TEXT, error TEXT, exit_code INTEGER,
    created_at TEXT DEFAULT CURRENT_TIMESTAMP, updated_at TEXT DEFAULT CURRENT_TIMESTAMP,
    parent_session TEXT, notified TEXT, title TEXT,
    UNIQUE(context_id,request_id));
CREATE INDEX IF NOT EXISTS attempts ON dispatches(worker_id);
CREATE INDEX IF NOT EXISTS pending ON dispatches(state);
CREATE TABLE IF NOT EXISTS artifacts(
    dispatch_id TEXT NOT NULL REFERENCES dispatches, ref TEXT NOT NULL, version TEXT);
"""
ACTIVE = ("starting", "running", "stopping", "unknown")
# 作業は fable や astra にさせない(親のためのモデル)。名前にこれを含むモデルの Worker は起動しない
PARENT_ONLY_MODELS = ("fable", "astra")
# モデルの指定が無いときに Worker に使うモデル。CLI の既定に任せると、fable や astra で動くことがある
DEFAULT_MODELS = {"claude": "opus", "codex": "gpt-6.2-sol"}
# 1つの親が同時に動かせる担当の数。projects.json の一番上の階層の worker.max_parallel で変えられる
MAX_PARALLEL = 5
# 失敗したときに、親が次に何をすればよいか
HINTS = {
    "authentication": "担当の CLI が認証できなかった。ふだん認証用のコマンドを前に付けて起動しているなら、projects.json の "
                      "worker.command_prefix に同じものを書く作業を、製品のサブエージェントに渡す"
                      "(例: {\"claude\": [\"wrapper\", \"--\"]})。付けていないなら、"
                      "その CLI のログインが切れている。直した後、新しい request-id で worker start する。",
    "limit": "利用上限に達している。回復を待つか、許された別の model / provider で新しく worker start する。",
    "resume_failed": "前の会話を再開できない。worker result で前の結果を読み、要点を添えて新しく worker start する。",
    "launch_failed": "担当の CLI を起動できなかった。meme-workflow doctor を見て、projects.json の worker.command_prefix は"
                     "製品のサブエージェントに確かめさせる。Task の担当なら、meme-gtd の MCP の登録も確かめる。",
    "runner_lost": "担当を動かすプロセスが途中で消えた。変更が途中で残っていないかを担当に確かめさせてから、同じ依頼を出し直す。",
}
JOIN = """SELECT d.*, w.project_id,w.cwd,w.provider,w.provider_id,w.mode,w.model,c.task
          FROM dispatches d JOIN workers w ON w.id=d.worker_id JOIN contexts c ON c.id=d.context_id """


def register(subparsers):
    subparsers.add_parser("doctor")
    for action in ("report", "ask"):
        subparsers.add_parser(action).add_argument("--file", required=True)
    commands = subparsers.add_parser("worker").add_subparsers(dest="action", required=True)
    commands.add_parser("list").add_argument("--context", required=True)
    p = commands.add_parser("update", help="leave instructions for an active dispatch without launching a worker")
    p.add_argument("dispatch_id")
    p.add_argument("--request-id", required=True)
    p.add_argument("--parent-session")
    p.add_argument("--report-when")
    p.add_argument("--prompt", required=True)
    commands.add_parser("inbox").add_argument("--ack", type=int, metavar="ID")
    for action in ("start", "send"):
        p = commands.add_parser(action)
        p.add_argument("--request-id", required=True)
        p.add_argument("--task-next", type=int, metavar="NUMBER",
                       help="Task number for a linked edit")
        p.add_argument("--task-report", metavar="ENTRY_ID",
                       help="fresh verification entry of next for --task-next")
        add_text(p, "--prompt-file", "--prompt", "instructions")
        p.add_argument("--report-when", help="when the parent should report to the user")
        p.add_argument("--title", help="short name of this piece of work (default: first line of the prompt)")
        if action == "send":
            p.add_argument("worker_id")
        else:
            p.add_argument("--context", required=True)
            p.add_argument("--cwd", required=True)
            p.add_argument("--model")
            p.add_argument("--provider", choices=providers.ADAPTERS)
            p.add_argument("--mode", choices=["read-only", "inspect", "edit", "task"], default="read-only",
                           help="task: read and update meme-gtd Tasks, with no other MCP server")
        p.add_argument("--parent-session", help="session to tell about the result (default: the calling Claude Code or Codex session)")
    for action in ("stop", "wait", "result"):
        p = commands.add_parser(action)
        p.add_argument("dispatch_id", **(dict(nargs="+", help="with several IDs, returns when any of them ends") if action == "wait" else {}))
        if action == "wait":
            p.add_argument("--timeout", type=float, required=True)
        if action != "stop":
            p.add_argument("--parent-session")


def add_text(parser, file_option, option, what):
    """文を、ファイル(- は標準入力)か、引数そのもので受け取る。

    Codex の rules は heredoc を含むコマンドに一致せず、毎回承認になる。引数で渡せば一致する。
    """
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument(file_option, help="%s; - reads standard input" % what)
    group.add_argument(option, metavar="TEXT", help="%s, given directly" % what)


def migrate(db):
    """表と列を足すだけにして user_version は変えない(動いている古い版の一覧と runner も、同じ DB を使い続けられる)。"""
    db.execute("""CREATE TABLE IF NOT EXISTS worker_updates(
        id INTEGER PRIMARY KEY, dispatch_id TEXT NOT NULL REFERENCES dispatches,
        request_id TEXT NOT NULL, prompt TEXT NOT NULL, report_when TEXT, acknowledged_at TEXT,
        UNIQUE(dispatch_id, request_id))""")

    def missing():
        # parents.provider が NULL の行は、前の版が書いた Claude Code の親。handoffs.thread が NULL の行は Claude Code
        return [(table, c) for table, columns in (("dispatches", ("parent_session", "notified", "title", "worktree", "report_when")),
                                                  ("parents", ("provider",)), ("handoffs", ("thread",)))
                for have in [{r["name"] for r in db.execute("PRAGMA table_info(%s)" % table)}]
                for c in columns if c not in have]

    if missing():
        with db:
            db.execute("BEGIN IMMEDIATE")
            for added in missing():
                db.execute("ALTER TABLE %s ADD COLUMN %s TEXT" % added)


def received(db, row, parent):
    """親が自分で結果を読んだ。もう知らせない。"""
    if parent and row["parent_session"] == parent and row["state"] in notice.WORDS:
        db.execute("""UPDATE dispatches SET notified='read' WHERE id=? AND state=? AND """ + notice.UNREAD,
                   (row["id"], row["state"]))


def conflicts_for(db, parent):
    """Codex の親が待っている間に見つかった衝突の知らせ。Claude Code の親には wake が送る。"""
    from . import wake
    found = notice.take_conflicts(db, parent) if parent and wake.is_codex(parent) else []
    return {"conflicts": found} if found else {}


def headline(title, prompt):
    """この回の作業を表す題。指定が無ければ、依頼の最初の意味のある行から作る。作れなければ None。"""
    lines = [] if not title else [view.line_of(title)]
    for line in view.clean(prompt).split("\n"):
        line = re.sub(r"^(?:[#>]+\s*|[-*・]\s+)*", "", line.replace("**", "").strip())
        line = re.sub(r"^目的\s*(?:[:\uff1a]\s*|$)", "", line)
        if not line.startswith("```") and line != "依頼" and any(c.isalnum() for c in line):
            lines.append(view.line_of(line))
            break
    return next((data.clip(line, 80) for line in lines if line), None)


def attempt(db, dispatch):
    row = db.execute(JOIN + "WHERE d.id=?", (dispatch,)).fetchone()
    if not row:
        raise Error("not_found", "Unknown dispatch")
    return row


def public(row):
    value = dict(dispatch_id=row["id"], **{key: row[key] for key in (
        "worker_id", "context_id", "provider", "provider_id", "state", "mode", "cwd",
        "model", "history_seq", "pane", "pid", "error", "parent_session", "title", "report_when", "created_at", "updated_at")})
    if row["error"] in HINTS:
        value["hint"] = HINTS[row["error"]]
    return value


def sessions(db, project_id):
    reconcile(db, project_id)
    return [dict(public(r), id=r["worker_id"], role="worker") for r in db.execute(
        JOIN + """WHERE w.project_id=? AND d.rowid=(
                  SELECT MAX(rowid) FROM dispatches WHERE worker_id=w.id)""", (project_id,))]


def transition(db, row, state, error=None):
    # 状態が変われば、親にはあらためて伝える
    db.execute("""UPDATE dispatches SET state=?,error=?,notified=NULL,updated_at=CURRENT_TIMESTAMP
                  WHERE id=?""", (state, error, row["id"]))
    store.emit(db, row["context_id"], row["id"], state, error or state)


def identity(row):
    """A missing runner is distinct from an unverifiable tmux connection."""
    if row["pid"] is None:
        return "starting"
    if row["pid"] <= 1 or not row["pane"]:
        return "unknown"
    try:
        os.kill(row["pid"], 0)
    except ProcessLookupError:
        # A SIGKILLed runner may leave an active editor. Keep its reservation.
        if row["child_pid"]:
            try:
                os.kill(row["child_pid"], 0)
            except ProcessLookupError:
                return "interrupted"
            except (OSError, OverflowError):
                pass
            return "unknown"
        return "interrupted"
    except (OSError, OverflowError):
        return "unknown"
    output = providers.output("tmux", "display-message", "-p", "-t", row["pane"],
                              "#{pane_id} #{pane_pid} #{pane_start_command}")
    parts = output.split()
    if parts[:2] == [row["pane"], str(row["pid"])] and row["id"] in output and "meme_workflow.runner" in output:
        return "running"
    return "unknown"


def reconcile(db, project_id=None):
    rows = db.execute(JOIN + """WHERE d.state IN (?,?,?,?)
                          AND (? IS NULL OR w.project_id=?)""", (*ACTIVE, project_id, project_id)).fetchall()
    for row in rows:
        state = identity(row)
        if state == "starting":
            stale = db.execute("SELECT strftime('%s','now')-strftime('%s',?)>30",
                (row["created_at"],)).fetchone()[0]
            if not stale:
                continue
            state = "interrupted"
        if row["state"] == state or (row["state"] == "stopping" and state != "interrupted"):
            continue
        with db:
            db.execute("BEGIN IMMEDIATE")
            fresh = attempt(db, row["id"])
            if (fresh["state"], fresh["pid"]) == (row["state"], row["pid"]):
                transition(db, fresh, state, "runner_lost" if state == "interrupted" else None)


def stop(db, dispatch):
    with db:
        db.execute("BEGIN IMMEDIATE")
        row = attempt(db, dispatch)
        if row["state"] in ("starting", "running", "unknown"):
            if identity(row) not in ("starting", "running"):
                raise Error("unknown", "Cannot verify the runner and pane")
            transition(db, row, "stopping")
        return public(attempt(db, dispatch))


def read_body(path, text=None):
    if text is None:
        try:
            raw = sys.stdin.buffer.read() if path == "-" else Path(path).read_bytes()
            text = raw.decode("utf-8")
        except (OSError, UnicodeError) as e:
            raise Error("invalid", "Could not read UTF-8 input") from e
    if not text.strip():
        raise Error("invalid", "Empty input")
    return text


def active_dispatch(db):
    dispatch = os.getenv("MEME_WORKFLOW_DISPATCH")
    token = os.getenv("MEME_WORKFLOW_TOKEN", "")
    row = db.execute("SELECT state, token_hash FROM dispatches WHERE id=?", (dispatch,)).fetchone()
    if (not row or row["state"] != "running" or not token or
            not secrets.compare_digest(row["token_hash"] or "", hashlib.sha256(token.encode()).hexdigest())):
        raise Error("forbidden", "Requires the active runner's credentials")
    return dispatch


def update(db, args, parent):
    if delegated():
        raise Error("forbidden", "Only the parent can update a dispatch")
    prompt = read_body(None, args.prompt)
    if not args.request_id.strip() or (args.report_when is not None and not args.report_when.strip()):
        raise Error("invalid", "Empty request ID or reporting condition")
    with db:
        db.execute("BEGIN IMMEDIATE")
        row = attempt(db, args.dispatch_id)
        if row["parent_session"] != parent:
            raise Error("forbidden", "Different parent session")
        key = (row["id"], args.request_id)
        old = db.execute("SELECT * FROM worker_updates WHERE dispatch_id=? AND request_id=?", key).fetchone()
        if old:
            if (old["prompt"], old["report_when"]) != (prompt, args.report_when):
                raise Error("conflict", "Request ID already used with different input")
            number = old["id"]
        else:
            if row["state"] not in ("starting", "running", "unknown"):
                raise Error("conflict", "Dispatch is no longer active. Read worker result " + row["id"])
            number = db.execute("""INSERT INTO worker_updates(dispatch_id,request_id,prompt,report_when)
                                   VALUES(?,?,?,?)""", (*key, prompt, args.report_when)).lastrowid
            if args.report_when is not None:
                db.execute("UPDATE dispatches SET report_when=? WHERE id=?", (args.report_when, row["id"]))
        return dict(public(attempt(db, row["id"])), update_id=number,
                    acknowledged=bool(old and old["acknowledged_at"]))


def unread(db, dispatch):
    return [dict(r) for r in db.execute("""SELECT id,prompt FROM worker_updates
            WHERE dispatch_id=? AND acknowledged_at IS NULL ORDER BY id""", (dispatch,))]


def inbox(db, ack):
    with db:
        db.execute("BEGIN IMMEDIATE")
        dispatch = active_dispatch(db)
        if ack is not None:
            if not db.execute("""UPDATE worker_updates SET acknowledged_at=coalesce(acknowledged_at,CURRENT_TIMESTAMP)
                                 WHERE dispatch_id=? AND id=?""", (dispatch, ack)).rowcount:
                raise Error("not_found", "Unknown update")
        return dict(dispatch_id=dispatch, acknowledged=ack, unread=unread(db, dispatch))


def report(db, args):
    body = read_body(args.file)
    with db:
        db.execute("BEGIN IMMEDIATE")
        dispatch = active_dispatch(db)
        field = "report" if args.command == "report" else "question"
        db.execute(f"UPDATE dispatches SET {field}=? WHERE id=?", (body, dispatch))
        return {"dispatch_id": dispatch, "recorded": True}


def check_directory(project, path):
    cwd = Path(path).expanduser().resolve()
    root = Path(project["root"]).resolve()
    roots = [root]
    for value in project.get("subdirs", []):
        sub = Path(value).expanduser()
        resolved = (root / sub).resolve()
        if sub.is_absolute() or resolved.is_relative_to(root):
            roots.append(resolved)
    if not cwd.is_dir() or not any(cwd.is_relative_to(base) for base in roots):
        raise Error("invalid", "Working directory outside project or missing")
    checkout = next((p for p in (cwd, *cwd.parents) if (p / ".git").exists()),
                    next(p for p in roots if cwd.is_relative_to(p)))
    return str(cwd), str(checkout)


def check_editable(checkout):
    """ファイルを変える担当は、git の本体の checkout では動かさない。git 管理外のフォルダは対象にしない。"""
    if not (Path(checkout) / ".git").exists() or data.main_checkout(checkout):
        return
    here = shlex.quote(str(checkout))
    raise Error("invalid", "Edit workers do not run in the main checkout (%s). Create a worktree and pass it to --cwd: "
                "git -C %s worktree add -b NAME .claude/worktrees/NAME" % (checkout, here))


def context_project(db, context):
    row = db.execute("SELECT project_id FROM contexts WHERE id=?", (context,)).fetchone()
    if not row:
        raise Error("not_found", "Unknown context")
    return store.project_by_id(db, row["project_id"])


def command_prefix(project, name):
    """担当の CLI の前に付けるコマンド。シェルの関数を通らない担当に、認証などのラッパーを付けるための設定。"""
    settings = (project.get("worker") or {}).get("command_prefix")
    value = settings.get(name, []) if isinstance(settings, dict) else [] if settings is None else None
    if not isinstance(value, list) or not all(isinstance(v, str) and v for v in value):
        raise Error("invalid", 'worker.command_prefix must look like {"claude": ["wrapper", "--"]}')
    if value and not shutil.which(os.path.expanduser(value[0])):
        raise Error("unavailable", "worker.command_prefix not found: " + value[0])
    return [os.path.expanduser(value[0])] + value[1:] if value else []


def delegated():
    session, thread = os.getenv("CODEX_SESSION_ID"), os.getenv("CODEX_THREAD_ID")
    return bool(os.getenv("MEME_WORKFLOW_DISPATCH") or (session and thread and session != thread))


def check_task_report(db, context, task, entry_id, parent_session=None):
    """Check a recorded Task readback by the parent or a Task worker, not live MCP state. Called under the reservation lock."""
    def read(row):
        try:
            value = json.loads(row["body"])
        except ValueError:
            return {}
        return value if isinstance(value, dict) else {}

    # 親の記録には、Task の再読のほかに動作確認の結果なども入る
    reports = (row for row in db.execute("""SELECT e.*, EXISTS(SELECT 1 FROM entries correction
                            WHERE correction.supersedes=e.id) AS corrected
                            FROM entries e WHERE context_id=? AND speaker IN ('parent','task-worker','task-child')
                            ORDER BY seq DESC""", (context,)) if row["speaker"] != "parent" or "phase" in read(row))
    latest = next(reports, None)
    if not latest or latest["id"] != entry_id or latest["corrected"]:
        raise Error("conflict", "Expected the latest Task report in this context")
    if latest["speaker"] == "parent" and (not parent_session or latest["source"] != parent_session):
        raise Error("conflict", "A parent's Task report must have the calling session as its source")

    report = read(latest)
    if (latest["kind"] != "verification" or not (latest["source"] or "").strip()
            or report.get("contextId") != context or type(report.get("id")) is not int or report["id"] != task
            or report.get("phase") != "start" or report.get("confirmed") is not True
            or report.get("before") not in ("inbox", "open", "next", "waiting", "scheduled", "someday")
            or report.get("after") != "next"):
        raise Error("invalid", "Expected a verification of next for this Task and context")
    for row in reports:
        previous = read(row)
        if (not row["corrected"] and previous.get("id") == task
                and previous.get("after") in ("done", "canceled")):
            raise Error("conflict", "Task already ended in this context")
    if db.execute("""SELECT 1 FROM dispatches d JOIN workers w ON w.id=d.worker_id
                     WHERE d.context_id=? AND w.mode='edit' AND d.history_seq>=? LIMIT 1""",
                  (context, latest["seq"])).fetchone():
        raise Error("conflict", "Read the Task again and record next before each edit")


def reserve(db, args, prompt, parent_session=None):
    if delegated():
        raise Error("forbidden", "Nested workers are not supported")
    if not args.request_id.strip():
        raise Error("invalid", "Empty request ID")
    worker_id = getattr(args, "worker_id", None)
    if worker_id is not None:
        worker = db.execute("SELECT * FROM workers WHERE id=?", (worker_id,)).fetchone()
        if not worker:
            raise Error("not_found", "Unknown worker")
        context = worker["context_id"]
        name, model, mode, path = (worker[k] for k in ("provider", "model", "mode", "cwd"))
    else:
        context = args.context
        name, model, mode, path = args.provider, args.model, args.mode, args.cwd

    condition = getattr(args, "report_when", None)
    if condition is not None and not condition.strip():
        raise Error("invalid", "Empty reporting condition")

    def digest_of(model):
        key = [worker_id, prompt, name, model, mode, os.path.abspath(os.path.expanduser(path))]
        if args.task_next is not None:
            key.append(args.task_next)
        if args.task_report is not None:
            key.append(args.task_report)
        if condition is not None:
            key.append({"report_when": condition})
        return hashlib.sha256(json.dumps(key).encode()).hexdigest()

    digest = digest_of(model)
    # モデルの無かった担当には、続きを頼んだときにモデルが決まる。その前の依頼の出し直しも、同じ入力とみなす
    same = {digest, digest_of(None)} if worker_id is not None else {digest}

    def existing():
        row = db.execute(JOIN + "WHERE d.context_id=? AND d.request_id=?",
                         (context, args.request_id)).fetchone()
        if row and row["digest"] not in same:
            raise Error("conflict", "Request ID already used with different input")
        return row

    previous = existing()
    if previous:
        return previous, False
    project = context_project(db, context)
    task = db.execute("SELECT task FROM contexts WHERE id=?", (context,)).fetchone()[0]
    if args.task_next is not None and (mode != "edit" or args.task_next != task):
        raise Error("conflict", "--task-next must match the edit context's Task")
    if args.task_report is not None and args.task_next is None:
        raise Error("invalid", "--task-report requires --task-next")
    if mode == "edit" and task is not None and not args.task_report:
        raise Error("invalid", "Read the Task to verify next, then pass --task-next NUMBER --task-report ENTRY_ID")
    from . import worktrees         # 消してある worktree なら、変更ごと戻してから使う
    worktrees.bring_back(db, path)
    cwd, checkout = check_directory(project, path)
    if mode == "edit":
        check_editable(checkout)
    settings = project.get("worker") or {}
    parent = (project.get("orchestrator") or {}).get("provider", "claude")
    default = settings.get("provider", parent)
    if not worker_id:
        name = name or default
    # 続きは、担当のモデルのまま。モデルを決めずに始めた前の版の担当には、ここで決める
    model = model or (settings.get("model") if name == default else None) or DEFAULT_MODELS.get(name)
    if isinstance(model, str) and any(word in model.lower() for word in PARENT_ONLY_MODELS):
        raise Error("invalid", "Workers do not run on fable or astra. Choose another model")
    limit = settings.get("max_parallel", MAX_PARALLEL)
    if not isinstance(name, str) or name not in providers.ADAPTERS or type(limit) is not int or limit < 1:
        raise Error("invalid", "Invalid provider or max_parallel")
    if model is not None and (not isinstance(model, str) or model.startswith("-")):
        raise Error("invalid", "Invalid model")
    info = providers.probe(name)
    if not info["path"] or not shutil.which("tmux"):
        raise Error("unavailable", "Install tmux and " + name)
    command_prefix(project, name)
    if mode not in providers.ADAPTERS[name].REQUIRED:
        raise Error("unsupported", "%s does not support --mode %s. Choose from: %s" % (
            name, mode, ", ".join(providers.ADAPTERS[name].REQUIRED)))
    if mode == "task" and not providers.ADAPTERS[name].task_server(cwd):
        raise Error("unavailable", "Task workers need the meme-gtd MCP server registered in " + name)
    if mode not in info["modes"] or (worker_id and not info["resume"]):
        raise Error("unsupported", "CLI does not advertise required execution or permission flags")
    reconcile(db)
    # 片付け(worktrees.remove)と互いに守る。予約を書くまで、この worktree のロックを持つ。DB はロックの後に使う
    with worktrees.checkout_lock(checkout), db:
        if not Path(cwd).is_dir():
            raise Error("busy", "The worktree was removed while starting. Try again", True)
        worktree = worktrees.identity(checkout)
        db.execute("BEGIN IMMEDIATE")
        previous = existing()
        if previous:
            return previous, False
        if args.task_report:
            check_task_report(db, context, task, args.task_report, parent_session)
        active = db.execute(JOIN + "WHERE d.state IN (?,?,?,?)", ACTIVE).fetchall()
        if worker_id:
            for current in active:
                if current["worker_id"] == worker_id:
                    raise Error("busy", "Worker is running. For additional instructions use worker update "
                                + current["id"] + " --request-id KEY --prompt TEXT")
            if condition is None:
                last = db.execute("""SELECT report_when,parent_session FROM dispatches
                                     WHERE worker_id=? ORDER BY rowid DESC LIMIT 1""", (worker_id,)).fetchone()
                if last and last["parent_session"] == parent_session:
                    condition = last["report_when"]
            if not db.execute("SELECT provider_id FROM workers WHERE id=?", (worker_id,)).fetchone()[0]:
                raise Error("resume_failed", "Missing conversation ID. See worker list and worker result for handoff")
        if mode == "edit" and any(r["mode"] == "edit" and r["checkout"] == checkout for r in active):
            raise Error("conflict", "Checkout already has an editor", True)
        # 親が分からない起動は、どの親の数にも入れられないので止めない
        if parent_session and sum(r["parent_session"] == parent_session for r in active) >= limit:
            raise Error("busy", "Parent session parallel limit reached", True)
        if not worker_id:
            worker_id = str(uuid.uuid4())
            db.execute("""INSERT INTO workers(id,context_id,project_id,cwd,provider,mode,model)
                          VALUES (?,?,?,?,?,?,?)""", (worker_id, context, project["id"], cwd, name, mode, model))
        else:
            db.execute("UPDATE workers SET model=? WHERE id=? AND model IS NULL", (model, worker_id))
        dispatch = str(uuid.uuid4())
        db.execute("""INSERT INTO dispatches(id,worker_id,context_id,request_id,digest,prompt,
                      checkout,parent_session,title,worktree,report_when,state,history_seq) VALUES(?,?,?,?,?,?,?,?,?,?,?,'starting',
                      (SELECT coalesce(max(seq),0) FROM entries WHERE context_id=?))""",
                   (dispatch, worker_id, context, args.request_id, digest, prompt, checkout, parent_session,
                    headline(args.title, prompt), worktree, condition, context))
        store.emit(db, context, dispatch, "starting", "starting")
        return attempt(db, dispatch), True


def launch(db, row):
    # Run from the installed package's parent, never import from the target checkout.
    dispatch = row["id"]
    base = str(Path(__file__).resolve().parent.parent)
    # Retire only the same worker's dead, unborrowed panes on follow-up.
    for old in db.execute("SELECT id,pane FROM dispatches WHERE worker_id=? AND pane IS NOT NULL",
                          (row["worker_id"],)):
        tag = providers.output("tmux", "display-message", "-p", "-t", old["pane"],
                               "#{@mw_dispatch} #{pane_dead} #{session_name}")
        if tag == "{0} 1 mw-job-{0}".format(old["id"]):
            providers.output("tmux", "kill-pane", "-t", old["pane"])
    args = ["tmux", "new-session", "-d", "-s", "mw-job-" + dispatch, "-c", base,
            "-e", "MEME_WORKFLOW_STATE_DIR=" + str(store.state_dir())]
    for key in ("HOME", "PATH", "MEME_WORKFLOW_CLAUDE_HOME", "CODEX_HOME", "CLAUDE_CONFIG_DIR"):
        if key in os.environ:
            args.extend(["-e", key + "=" + os.environ[key]])
    try:
        subprocess.run(args + [sys.executable, "-m", "meme_workflow.runner", dispatch],
                       capture_output=True, timeout=8, check=True)
    except (OSError, subprocess.SubprocessError):
        with db:
            db.execute("BEGIN IMMEDIATE")
            fresh = attempt(db, dispatch)
            if not fresh["pid"] and fresh["state"] in ACTIVE:
                transition(db, fresh, "failed", "tmux_launch_failed")
        return public(attempt(db, dispatch))
    return public(row)


def handle(args):
    from . import wake              # wake がこのファイルを import しているので、ここで読む
    db = store.connect()
    if args.command == "doctor":
        from . import skills_cli
        reconcile(db)
        return {"state_dir": str(store.state_dir()), "skills": skills_cli.status(),
                "tmux": {"path": shutil.which("tmux"), "version": providers.output("tmux", "-V")},
                "providers": {k: providers.probe(k) for k in providers.ADAPTERS},
                "unknown": [r[0] for r in db.execute("SELECT id FROM dispatches WHERE state='unknown'")]}
    if args.command in ("report", "ask"):
        return report(db, args)
    if args.action == "update":
        return update(db, args, wake.caller(args.parent_session))
    if args.action == "inbox":
        return inbox(db, args.ack)
    if args.action in ("start", "send"):
        parent = wake.caller(args.parent_session)
        row, new = reserve(db, args, read_body(args.prompt_file, args.prompt), parent)
        result = launch(db, row) if new else public(row)
        if result["state"] not in ACTIVE:
            received(db, attempt(db, row["id"]), parent)    # 起動の失敗などは、この応答で伝わる
        wake.ensure(row["parent_session"])
        return result
    if args.action == "list":
        project = context_project(db, args.context)
        return {"workers": [r for r in sessions(db, project["id"]) if r["context_id"] == args.context]}
    dispatch = args.dispatch_id
    if args.action == "stop":
        return stop(db, dispatch)
    parent = wake.caller(args.parent_session)
    if args.action == "wait":
        if not math.isfinite(args.timeout) or args.timeout < 0:
            raise Error("invalid", "Expected finite non-negative timeout")
        until = time.monotonic() + args.timeout
        check = 0.0
        while True:
            rows = [attempt(db, one) for one in dict.fromkeys(dispatch)]
            done = next((row for row in rows if row["state"] not in ACTIVE), None)
            # まだ受け取っていない担当。続けて待つ相手。同時に終わったものも含める
            others = {"waiting": [row["id"] for row in rows if row is not done]} if len(rows) > 1 else {}
            if done:
                received(db, done, parent)
                return dict(public(done), unread=unread(db, done["id"]), timed_out=False, **others, **conflicts_for(db, parent))
            if time.monotonic() >= until:
                return dict(public(rows[0]), timed_out=True, **others)
            if time.monotonic() >= check:
                for project in {row["project_id"] for row in rows}:
                    reconcile(db, project)
                check = time.monotonic() + 2
            time.sleep(min(0.1, max(0, until - time.monotonic())))
    reconcile(db)
    row = attempt(db, dispatch)
    received(db, row, parent)
    artifacts = db.execute("SELECT ref,version FROM artifacts WHERE dispatch_id=?", (dispatch,))
    acknowledged = db.execute("""SELECT id,prompt,acknowledged_at FROM worker_updates
                                 WHERE dispatch_id=? AND acknowledged_at IS NOT NULL ORDER BY id""", (dispatch,))
    return dict(public(row), result=row["result"], question=row["question"], unread=unread(db, dispatch),
                acknowledged=[dict(r) for r in acknowledged], exit_code=row["exit_code"],
                artifacts=[dict(r) for r in artifacts], **conflicts_for(db, parent))
