"""Codex の会話(CLI と Desktop)を、Codex の DB から読み取り専用で読み、一覧の行にする。

DB は Codex の内部形式で、版によって変わりうる。無い、開けない、列が違うときは、Codex の行を出さない。
"""
import os
import re
import sqlite3
from contextlib import closing
from pathlib import Path

from .data import Row
from .shells import SHELLS

STATE_DB, HISTORY_DB = "state_5.sqlite", "thread_history_1.sqlite"
# ペインの題に出る会話の ID。Codex は先頭の 29 文字に切り詰める
THREAD_ID = re.compile(r"(?<![0-9a-f-])[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{5,12}(?![0-9a-f-])")
APPROVAL = "approval"       # 承認や質問の画面。一覧では、Claude Code と同じく idle のまま出す
TITLE_STATES = ((re.compile(r"\[ . \] Action Required"), APPROVAL),
                (re.compile(r"Working(\s+\S)?"), "busy"), (re.compile("Ready"), "idle"))


def home() -> Path:
    """Codex のフォルダ。試験では MEME_WORKFLOW_CLAUDE_HOME の中を使う。"""
    test = os.environ.get("MEME_WORKFLOW_CLAUDE_HOME")
    return Path(os.environ.get("CODEX_HOME") or (os.path.join(test, "codex") if test else "~/.codex")).expanduser()


def read_title(title: str):
    """ペインの題にある (会話の ID の先頭, 状態)。ID が無ければ None。状態が分からなければ空。"""
    found = THREAD_ID.search(title)
    if not found:
        return None
    parts = [part.strip() for part in title.split("|")]
    return found.group(), next((state for pattern, state in TITLE_STATES if any(map(pattern.fullmatch, parts))), "")


def query(name: str, sql: str, values) -> list:
    with closing(sqlite3.connect((home() / name).absolute().as_uri() + "?mode=ro", uri=True, timeout=0.3)) as db:
        return db.execute(sql, list(values)).fetchall()


def exists(thread_id: str) -> bool:
    """Codex の会話の ID か。最初の発言をするまで、会話は DB に無い。"""
    try:
        return bool(query(STATE_DB, "SELECT 1 FROM threads WHERE id=?", (thread_id,)))
    except (OSError, sqlite3.Error, ValueError):
        return False


def full_id(prefix: str) -> str:
    """題に出る先頭だけの ID から、会話の ID。最初の発言の前は、Codex が会話ごとに作るロックの名前から取る。決まらなければ空。"""
    if len(prefix) == 36:
        return prefix
    try:
        found = [r[0] for r in query(STATE_DB, "SELECT id FROM threads WHERE id>=? AND id<?", (prefix, prefix + "g"))]
    except (OSError, sqlite3.Error):
        found = []
    found = found or [path.stem for path in (home() / "thread-writer-locks").glob(prefix + "*.lock")]
    return found[0] if len(found) == 1 else ""


def read_threads(prefixes, ids) -> list:
    """ID の先頭が prefixes のどれかか、ID が ids のどれかの会話。自動審査などの子も含む。"""
    where = ["id>=? AND id<?"] * len(prefixes) + ["id=?"] * len(ids)
    # g は、ID に使われるどの文字よりも後ろ。title は最初の発言の全文なので、題に使う分だけ読む
    return query(STATE_DB, "SELECT id,name,substr(title,1,200),cwd,recency_at_ms,source,thread_source,originator "
                           "FROM threads WHERE " + " OR ".join(where),
                 [v for prefix in prefixes for v in (prefix, prefix + "g")] + list(ids))


def read_turns(ids) -> dict:
    """会話の ID → 最新の発言の (status, 始まり, 終わり)。強制終了で残った古い inProgress は見ない。"""
    if not ids:
        return {}
    return {row[0]: row[1:] for row in query(HISTORY_DB, """
        SELECT t.thread_id,t.status,t.started_at,t.completed_at FROM thread_turns t
        JOIN (SELECT thread_id,MAX(rollout_ordinal) last FROM thread_turns WHERE thread_id IN (%s) GROUP BY thread_id) m
        ON t.thread_id=m.thread_id AND t.rollout_ordinal=m.last""" % ",".join("?" * len(ids)), ids)}


def load(panes: list, parents: dict) -> list:
    """一覧に出す Codex の会話の行。題に ID の出ているペインの会話と、parents にある会話。

    parents: 担当を起動した会話の ID → その担当が動いているか。Codex の会話でない ID は無視する。
    """
    shown = {}
    for pane in panes:
        # 強制終了した Codex の題は、シェルに戻った後もペインに残る
        found = read_title(pane.title) if pane.command.lstrip("-") not in SHELLS else None
        if found:
            shown.setdefault(found[0], (pane, found[1]))
    if not shown and not parents:
        return []
    try:
        threads = read_threads(list(shown), list(parents))
        people = [t for t in threads if (t[6] or "user") == "user" and not str(t[5]).startswith('{"subagent"')]
        turns = read_turns([t[0] for t in people])
        rows = [thread_row(t, turns.get(t[0]), parents.get(t[0], False),
                           *next((at for prefix, at in shown.items() if t[0].startswith(prefix)), (None, "")))
                for t in people]
    except (OSError, sqlite3.Error, ValueError, TypeError):
        return []
    # 最初の発言をするまで、会話は DB に無い
    return rows + [Row(prefix, "busy" if state == "busy" else "idle", cwd=pane.path, pane=pane.pane_id, provider="codex")
                   for prefix, (pane, state) in shown.items() if not any(t[0].startswith(prefix) for t in threads)]


def thread_row(thread, turn, delegating: bool, pane, state: str) -> Row:
    sid, name, title, cwd, recency, _, _, originator = thread
    status, started, completed = turn or ("", None, None)
    state = state or ("busy" if status == "inProgress" else "idle")
    since = started if state == "busy" else completed
    return Row(sid, "busy" if state == "busy" else "idle", name=" ".join(str(name or title or "").split()), cwd=str(cwd),
               pane=pane.pane_id if pane is not None else "", since_ms=int(since * 1000 if since else recency or 0),
               waiting=state == "idle" and delegating, provider="codex", desktop=originator == "Codex Desktop")
