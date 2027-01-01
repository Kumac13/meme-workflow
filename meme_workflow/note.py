"""セッションの Note を CLI から読み書きする。

session-notes/.state/<セッション ID> は、その会話に最後に渡した Note の SHA-256(hooks/note-sync.py と共用)。
いまの Note がこれと違えば、渡した後にユーザが書き換えている。その場合は上書きしない。
書いた後は印を最新にするので、自分で書いた Note が次の発言で送り返されない。
"""
import contextlib
import fcntl
import hashlib
import os

from . import data, wake, workers
from .skills_cli import replace
from .store import Error


def register(groups):
    actions = groups.add_parser("note").add_subparsers(dest="action", required=True)
    actions.add_parser("show").add_argument("--session", help="read another session's note")
    for action in ("write", "set"):
        p = actions.add_parser(action)
        if action == "write":
            workers.add_text(p, "--file", "--text", "new body without the --- fields")
        p.add_argument("--task", help="meme-gtd Task number; empty to clear")
        p.add_argument("--status", choices=[*data.STATUSES, ""])
        p.add_argument("--worktree", help="worktree name or path; empty to clear")


def state(session_id):
    return data.notes_dir() / ".state" / session_id


def read(path):
    try:
        text = path.read_text(encoding="utf-8")
    except FileNotFoundError:
        raise Error("not_found", "No note at %s" % path) from None
    return text, hashlib.sha256(text.encode("utf-8")).hexdigest()


def remember(session_id, digest):
    path = state(session_id)
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(digest, encoding="utf-8")


@contextlib.contextmanager
def lock(session_id):
    """同じ会話が同時に2つ書いて、片方が消えないようにする。"""
    path = state(session_id + ".lock")
    path.parent.mkdir(parents=True, exist_ok=True)
    with open(path, "w") as handle:
        fcntl.flock(handle, fcntl.LOCK_EX)
        yield


def fields(args):
    """指定された項目だけ。空の文字列は、その項目を空にする。"""
    found = {key: value.strip() for key in ("task", "status", "worktree")
             for value in [getattr(args, key)] if value is not None}
    if found.get("task") and not (found["task"].isdigit() and int(found["task"])):
        raise ValueError("--task must be a positive number, or empty to clear it")
    if any("\n" in value for value in found.values()):
        raise ValueError("Note fields must be one line")
    return found


def body_of(text):
    """本文を body に替えられるように、冒頭の項目と本文に分ける。"""
    lines = text.splitlines(keepends=True)
    if lines and lines[0].strip() == "---":
        end = next((i for i in range(1, len(lines)) if lines[i].strip() == "---"), None)
        if end is not None:
            return "".join(lines[:end + 1]), "".join(lines[end + 1:])
    return "", text


def worker_path(dispatch):
    return data.notes_dir() / "workers" / (dispatch + ".md")


def save_worker(dispatch, cwd, body):
    """Only the dispatch runner writes this Note. Session Notes have their own directory and state."""
    path = worker_path(dispatch)
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    replace(path, data.note_with_cwd("---\n---\n\n" + body, cwd).encode("utf-8"), 0o600)


def untouched(text):
    """雛形のまま、誰も何も書いていない。項目か本文に1行でも足されていれば偽。"""
    (head, body), (empty_head, empty_body) = body_of(text), body_of(data.NOTE_TEMPLATE)

    def filled(part):
        return [line.strip() for line in part.splitlines() if line.strip()]
    return [line for line in filled(head) if not line.startswith("cwd:")] == filled(empty_head) and filled(body) == filled(empty_body)


def handle(args):
    own = wake.caller()
    if args.action == "show":
        session_id = args.session or own
        if not session_id or not data.SESSION_ID_RE.match(session_id):
            raise ValueError("Pass --session SESSION_ID")
        path = data.note_path(session_id)
        text, digest = read(path)
        if session_id == own and not workers.delegated():
            remember(own, digest)
        return dict(session_id=session_id, path=str(path), text=text)

    if workers.delegated():
        raise Error("forbidden", "Workers do not write notes. Report to the parent instead")
    if not own:
        raise Error("not_found", "Run this from the session that owns the note")
    changes = fields(args)
    body = workers.read_body(args.file, args.text) if args.action == "write" else None
    if body is not None and body.lstrip().startswith("---"):
        raise ValueError("Pass the body only. Set the fields with --task, --status and --worktree")
    if body is None and not changes:
        raise ValueError("Pass at least one of --task, --status and --worktree")
    with lock(own):
        path = data.ensure_note(own, os.getcwd())
        before, digest = read(path)
        try:
            seen = state(own).read_text(encoding="utf-8").strip()
        except OSError:
            seen = ""
        if digest != seen and not untouched(before):        # 一度も渡していなくても、雛形のままなら失うものは無い
            raise Error("conflict", "The note changed after you last read it, probably by the user. Nothing was written. "
                        "Read it with `meme-workflow note show`, keep those edits, and write again")
        text = before if body is None else body_of(before)[0] + body.rstrip("\n") + "\n"
        for key, value in changes.items():
            text = data.note_set_field(text, key, value)
        if text != before:
            target = path.resolve()
            replace(target, text.encode("utf-8"), target.stat().st_mode & 0o777)
        remember(own, hashlib.sha256(text.encode("utf-8")).hexdigest())
    return dict(session_id=own, path=str(path), changed=text != before)
