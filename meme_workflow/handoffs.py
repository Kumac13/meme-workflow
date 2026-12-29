"""引き継ぎ。指示文を保存し、それを読んで始める普通のセッションを1つ起動する。製品は、呼んだ会話と同じもの(端末からは Claude Code)。

担当(workers.py)と違い、元のセッションには結び付けない。以後はユーザが新しいセッションと直接話す。
"""
import hashlib
import json
import os
import shutil
import time
import uuid

from . import codex_threads, data, providers, sessions, store, wake, workers
from .store import Error

SCHEMA = """CREATE TABLE IF NOT EXISTS handoffs(
    id TEXT PRIMARY KEY, request_id TEXT UNIQUE NOT NULL, digest TEXT NOT NULL,
    title TEXT NOT NULL, project TEXT NOT NULL, cwd TEXT NOT NULL, model TEXT, source TEXT,
    pane TEXT, state TEXT NOT NULL, error TEXT, launched REAL NOT NULL,
    created_at TEXT DEFAULT CURRENT_TIMESTAMP, thread TEXT)"""
# id は新しいセッションの ID。Codex の会話の ID は起動するまで分からないので thread に書く(それまでは空。Claude Code では NULL)
WAIT = 60       # セッションとして登録されるまで待つ上限(秒)


def register(commands):
    p = commands.add_parser("handoff", help="start a new session that works on the given instructions")
    p.add_argument("--title", required=True)
    p.add_argument("--prompt-file", required=True, help="instructions (- reads standard input)")
    p.add_argument("--project", help="default: the project of the calling session")
    p.add_argument("--cwd", help="default: the directory of the calling session")
    p.add_argument("--model", help="default: default_model of the project")
    p.add_argument("--request-id", required=True, help="the same ID never starts a second session")


def prompt_path(session_id):
    return store.state_dir() / "handoffs" / (session_id + ".md")


def first_message(path) -> str:
    """起動の行に入れる最初の発言。/ で始まる発言はコマンドとして読まれうるので、パスを先頭に置かない。"""
    return "引き継ぎ: %s を読んで、そこに書かれた依頼を始めてください" % path


def is_codex(row) -> bool:
    return row["thread"] is not None


def document(title, prompt, source, skipped=()) -> str:
    """保存する指示文。どこから引き継いだかと、報告と質問の相手を前に付ける。skipped は、渡さなかったフォルダ。"""
    if source is None:
        origin = "端末から実行された引き継ぎ(元のセッションは分からない)"
    else:
        origin = "セッション %s(%s)" % (source.session_id, " ".join(source.title.split()))
        if source.has_note:
            origin += "。Note: %s" % data.note_path(source.session_id)
    return ("# 引き継ぎ: %s\n\n"
            "- 引き継ぎ元: %s\n"
            "- ここからは、このセッションがこの依頼を受け持つ。ユーザへの報告と質問は、このセッションで直接行う。"
            "引き継ぎ元には返さない。\n%s\n"
            "# 依頼\n\n%s\n" % (title, origin, "".join(
                "- Project のフォルダ %s は、ユーザがまだ信頼していないので開いていない。要るときはユーザに伝える。\n" % d
                for d in skipped), prompt.strip("\n")))


def save(path, text):
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    with os.fdopen(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "w", encoding="utf-8") as f:
        f.write(text)


def place(db, args, source):
    """起動する Project と場所。Project の外なら None。省いたものは、呼んだセッションに合わせる。"""
    projects = data.load_projects()[0]
    by_name = {p.name: p for p in projects}
    here = source.cwd if source is not None and source.cwd else os.getcwd()
    if args.project:
        project = by_name[store.project(db, args.project)["name"]]
    else:
        parent = db.execute("SELECT project_id FROM parents WHERE id=? OR provider_id=?", (
            os.getenv("MEME_WORKFLOW_PARENT_ID"), source.session_id if source is not None else None)).fetchone()
        if parent:
            project = by_name[store.project_by_id(db, parent["project_id"])["name"]]
        else:
            project = by_name.get(source.project if source is not None else "") or data.match_project(here, projects)
    if args.cwd:
        cwd = os.path.abspath(os.path.expanduser(args.cwd))
    else:
        cwd = data.handoff_cwd(data.Row(session_id="", state="idle", cwd=here), project)
    if not os.path.isdir(cwd):
        raise Error("invalid", "Directory not found: " + cwd)
    return project, cwd


def find(db, request_id, digest):
    row = db.execute("SELECT * FROM handoffs WHERE request_id=?", (request_id,)).fetchone()
    if row and row["digest"] != digest:
        raise Error("conflict", "Request ID already used with different input")
    return row


def handoff(db, args):
    from . import tui           # tui が sessions 経由でこのファイルを使うので、ここで読む
    if workers.delegated():
        raise Error("forbidden", "Workers cannot hand work off to a new session")
    if not args.request_id.strip() or not args.title.strip():
        raise ValueError("Provide a title and a request ID")
    if args.model is not None and (not args.model.strip() or args.model.startswith("-")):
        raise ValueError("Invalid model")
    prompt = workers.read_body(args.prompt_file)
    key = [prompt, args.project, args.cwd and os.path.abspath(os.path.expanduser(args.cwd)), args.model]
    digest = hashlib.sha256(json.dumps(key).encode()).hexdigest()
    row = find(db, args.request_id, digest)
    if row:
        return wait(db, row["id"])

    caller = wake.caller()
    source = next((r for r in sessions.conversations() if r.session_id == caller), None) if caller else None
    codex = bool(caller) and wake.is_codex(caller)
    if caller and source is None:
        source = data.Row(session_id=caller, state="ended")
    project, cwd = place(db, args, source)
    for name in ("tmux", "codex" if codex else "claude"):
        if not shutil.which(name):
            raise Error("unavailable", "Executable not found: " + name)
    group = project.name if project is not None else data.OTHER
    title = workers.headline(args.title, prompt) or args.title.strip()
    sid = str(uuid.uuid4())
    path = prompt_path(sid)
    skipped = () if codex else data.untrusted_dirs(data.add_dirs(project, cwd))     # Codex は --add-dir を信頼するか聞かない
    save(path, document(title, prompt, source, skipped))
    with db:
        db.execute("BEGIN IMMEDIATE")
        row = find(db, args.request_id, digest)
        if not row:
            db.execute("""INSERT INTO handoffs(id,request_id,digest,title,project,cwd,model,source,state,launched,thread)
                          VALUES(?,?,?,?,?,?,?,?,'starting',?,?)""",
                       (sid, args.request_id, digest, title, group, cwd, args.model, caller, time.time(), "" if codex else None))
    if row:                     # 同時に呼ばれた、もう一方が起動する
        path.unlink()
        return wait(db, row["id"])
    if codex:
        command = tui.codex_command(project, cwd, prompt=first_message(path), model=args.model or "")
    else:
        command = data.claude_command(project, cwd, model=args.model, prompt=first_message(path), session_id=sid, skip=skipped)
    pane = tui.open_window(group, cwd, command, *(["Codex"] if codex else []))
    if not pane:                # 何も起動していないので、同じ request-id でやり直せるようにする
        db.execute("DELETE FROM handoffs WHERE id=?", (sid,))
        path.unlink()
        raise Error("launch_failed", "Could not open a tmux window in " + data.tmux_session_name(group), True)
    db.execute("UPDATE handoffs SET pane=?,launched=? WHERE id=?", (pane, time.time(), sid))
    return wait(db, sid)


def public(row):
    return dict(session_id=row["thread"] or row["id"], title=row["title"], project=row["project"], cwd=row["cwd"], model=row["model"],
                pane=row["pane"], state=row["state"], source_session=row["source"],
                prompt_file=str(prompt_path(row["id"])))


def screen(pane) -> str:
    lines = [line.rstrip() for line in sessions.tmux("capture-pane", "-p", "-t", pane).splitlines() if line.strip()]
    return "\n".join(lines[-8:])


def ended(row):
    """起動しないと決まったときの理由。まだ起動の途中なら空。"""
    name = "Codex" if is_codex(row) else "Claude Code"
    late = time.time() - row["launched"] >= sessions.START_GRACE
    if not row["pane"]:
        return "The command stopped before opening a window" if late else ""
    pane, _, shell = sessions.tmux("display-message", "-p", "-t", row["pane"],
                                   "#{pane_id} #{pane_pid}").strip().partition(" ")
    if pane != row["pane"]:
        return "The window closed before %s started" % name
    # 打ち込んだ直後は、まだシェルが前にいる
    if late and providers.output("ps", "-o", "tpgid=", "-p", shell) == shell:
        return "%s exited before it was registered. Last screen:\n%s" % (name, screen(row["pane"]))
    return ""


def wait(db, sid):
    """Claude Code がセッションとして登録されるまで待つ。Codex では、ペインの題に会話の ID が出るまで。"""
    end = time.monotonic() + WAIT
    while True:
        row = db.execute("SELECT * FROM handoffs WHERE id=?", (sid,)).fetchone()
        if not row:
            raise Error("launch_failed", "Could not open a tmux window", True)
        if row["state"] == "started":
            return public(row)
        thread = codex_threads.in_pane(row["pane"]) if is_codex(row) and row["pane"] else None
        if thread or (not is_codex(row) and sid in data.load_live_sessions()):
            keep_project(row, thread or sid)
            db.execute("UPDATE handoffs SET state='started',error=NULL,thread=? WHERE id=?", (thread, sid))
            continue
        error = row["error"] or ended(row)
        if error:
            if not row["error"]:
                db.execute("UPDATE handoffs SET state='failed',error=? WHERE id=?", (error, sid))
                if row["pane"]:
                    sessions.tmux("kill-pane", "-t", row["pane"])      # 残ったシェルだけの窓
            raise Error("launch_failed", error + "\nUse a new request ID to try again")
        if time.monotonic() >= end:
            raise Error("timeout", "%s is still starting in pane %s after %d seconds. Run the same command "
                        "with the same request ID to keep waiting. Last screen:\n%s" % (
                            "Codex" if is_codex(row) else "Claude Code", row["pane"], WAIT, screen(row["pane"]) if row["pane"] else ""), True)
        time.sleep(0.1)


def keep_project(row, session_id):
    """場所だけではその Project に入らないとき、f と同じく Note の project: に書いて、その Project の下に出す。"""
    projects = data.load_projects()[0]
    home = data.match_project(row["cwd"], projects)
    if row["project"] != data.OTHER and (home is None or home.name != row["project"]):
        try:
            data.assign_project(session_id, row["project"], projects, row["cwd"])
        except (OSError, ValueError):
            pass                # 表示だけのこと。セッションは動いている


def follow(db, source, sid, cwd, pane, codex) -> None:
    """f / R で始めたセッションが、どのセッションから引き継いだかを残す。元のセッションが使う worktree を、使っている間は消さないため。"""
    db.execute("""INSERT INTO handoffs(id,request_id,digest,title,project,cwd,source,pane,state,launched,thread)
                  VALUES(?,?,'','','',?,?,?,'started',?,?)""", (sid, sid, cwd, source, pane, time.time(), "" if codex else None))


def titles(db) -> dict:
    """引き継ぎで起動したセッションの ID → 題"""
    return {r["thread"] or r["id"]: r["title"] for r in db.execute("SELECT id,thread,title FROM handoffs WHERE title<>''")}


def name_rows(db, rows):
    """Note の目的がまだ無いセッションの行に、引き継いだときの題を出す。"""
    names = titles(db)
    for row in rows:
        if not row.purpose:
            row.name = names.get(row.session_id) or row.name
