"""Codex の会話(CLI と Desktop)を、Codex の DB から読み取り専用で読み、一覧の行にする。

DB は Codex の内部形式で、版によって変わりうる。無い、開けない、列が違うときは、Codex の行を出さない。
"""
import json
import os
import re
import shutil
import sqlite3
import subprocess
import time
from collections import Counter
from contextlib import closing
from pathlib import Path

from .data import SUBAGENT_SILENCE, Row, Subagent
from .shells import tmux

STATE_DB, HISTORY_DB = "state_5.sqlite", "thread_history_1.sqlite"
# ペインの題に出る会話の ID。Codex は先頭の 29 文字に切り詰める
THREAD_ID = re.compile(r"(?<![0-9a-f-])[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{5,12}(?![0-9a-f-])")
APPROVAL = "approval"       # 承認や質問の画面。一覧では、Claude Code と同じく idle のまま出す。作業が続いていれば busy(asking)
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


def read_default_title(title: str):
    """設定を変えずに起動した Codex の題にある (会話の名前, フォルダ, 状態)。最初の発言の前は名前が無く、None。

    形は `名前 | フォルダ`。作業中は先頭にスピナー、承認待ちは `[ ! ] Action Required | ` が付く。
    """
    approval = re.match(r"\[ . \] Action Required \| ", title)
    title = title[approval.end():] if approval else title
    spinner = re.match(r"[\u2800-\u28ff] ", title)
    name, _, folder = (title[spinner.end():] if spinner else title).rpartition(" | ")
    if not name.strip() or not folder.strip():
        return None
    return name, folder, APPROVAL if approval else "busy" if spinner else "idle"


def displayed(text: str, shown: str) -> bool:
    """shown が、題に出た text か。長いものは切り詰めて ... が付く。"""
    return shown == text or (shown.endswith("...") and len(text) > len(shown) - 3 and text.startswith(shown[:-3].rstrip()))


def lock_owners():
    """会話のロックを開いているもの。

    (端末 → 会話の ID の集合, 共有のデーモンが開いている ID の集合, ロックはあるが誰も開いていない ID の集合,
     Codex Desktop が開いている ID の集合)
    単独で動く Codex はペインのプロセスが、デーモンを使うものはデーモンだけが開いている。
    Desktop では、アプリの中の codex が app-server として開いている。端末の無い codex exec などと区別する。
    調べられなければ None。
    """
    files = {path.stem for path in (home() / "thread-writer-locks").glob("*.lock")}
    found = output(shutil.which("lsof") or "/usr/sbin/lsof", "-nP", "-w", "-a", "-c", "codex", "-Fpn",
                   "+d", str((home() / "thread-writer-locks").resolve()), strict=True)
    if found is None:
        return None
    held, pid = {}, ""
    for line in found.splitlines():
        if line.startswith("p"):
            pid = line[1:]
        elif line.startswith("n") and line.endswith(".lock"):
            held.setdefault(pid, set()).add(Path(line[1:]).stem)
    terminals, apps = {}, set()
    for line in output("ps", "-ww", "-o", "pid=,tty=,args=", "-p", ",".join(held)).splitlines() if held else ():
        owner, tty, *command = line.split()
        if "?" not in tty:
            terminals.setdefault("/dev/" + tty, set()).update(held.get(owner, ()))
        elif "app-server" in command and ".app/Contents/Resources/" in " ".join(command[:command.index("app-server")]):
            apps.add(owner)
    try:
        daemon = str(json.loads((home() / "app-server-daemon/daemon.pid").read_text())["pid"])
    except (OSError, ValueError, KeyError, TypeError):
        daemon = ""
    return (terminals, held.get(daemon, set()), files.difference(*held.values()),
            set().union(*(held.get(owner, ()) for owner in apps - {daemon})))


def output(*args, strict: bool = False):
    """コマンドの出力。動かせないか時間切れなら空。strict が真なら、失敗したときは空ではなく None。"""
    try:
        done = subprocess.run(args, capture_output=True, text=True, errors="replace", timeout=5)
    except (OSError, subprocess.SubprocessError):
        return None if strict else ""
    # lsof は、開いているものが無いときも、見られないプロセスがあるときも、失敗と同じ 1 を返す。失敗なら理由だけが出る
    if strict and (done.returncode not in (0, 1) or (done.stderr.strip() and not done.stdout)):
        return None
    return done.stdout


LOOK_EVERY = 5          # ロックを調べる間隔の下限(秒)
_links = {}             # ペイン ID → (名前と場所の合う会話の ID, そのうち、そのペインにある会話)
_locks = (float("-inf"), None, True)    # 最後に調べた時刻、最後に分かった lock_owners()、最後に調べられたか
_closed = set()         # 調べられた最後のときに、閉じていた会話の ID


def look() -> bool:
    """会話のロックを調べ直したか。続けては調べない。調べられなければ、前の答えを残す。"""
    global _locks
    if time.monotonic() - _locks[0] < LOOK_EVERY:
        return False
    owners = lock_owners()
    nobody = {}, set(), {path.stem for path in (home() / "thread-writer-locks").glob("*.lock")}, set()
    _locks = time.monotonic(), owners or _locks[1] or nobody, owners is not None
    return True


def locked(sid: str) -> bool:
    return (home() / "thread-writer-locks" / (sid + ".lock")).exists()


def shared(sid: str) -> bool:
    """会話を、いま共有のデーモンが開いているか。"""
    owners = lock_owners() if locked(sid) else None
    return owners is not None and sid in owners[1]


def in_desktop(sid: str) -> bool:
    """会話を Codex Desktop が開いているか。続けては調べないので、最大 LOOK_EVERY 秒前の答え。"""
    if not locked(sid):
        return False
    look()
    return sid in _locks[1][3]


def opened(ids: set) -> set:
    """ロックのある会話 ids のうち、CLI か Desktop かデーモンがいま開いているもの。最後に調べた後にできたロックは、開いているとみなす。"""
    if not ids:
        return set()
    look()
    return ids - _locks[1][2]


def closed(ids: set) -> set:
    """ペインの無い会話 ids のうち、誰も開いていないもの。調べられなければ、前に閉じていたものだけ。"""
    global _closed
    files = {sid for sid in ids if locked(sid)}
    gone = ids - opened(files)
    if files and not _locks[2]:
        return ids - files | files & _closed
    _closed = gone
    return gone


def link(guesses: dict, threads: list) -> dict:
    """題に ID の無いペインにある会話。ペイン ID → 会話の ID。1つに決まらないペインは入れない。

    作業ディレクトリと、題に出ている名前の合う会話のうち、そのペインの Codex(かデーモン)がロックを開いているもの。
    外部コマンドは、まだ決まっていないか、合う会話の顔ぶれが変わったか、合う会話が2つ以上あるペインがあるときだけ動かす。
    """
    fits = {}
    for pane_id, (pane, name, folder, _) in guesses.items():
        ids = frozenset(t[0] for t in threads if t[3] == pane.path and displayed(title_of(t), name)
                        and any(displayed(part, folder) for part in Path(pane.path).parts))
        if ids:
            fits[pane_id] = ids
    for pane_id in set(_links) - set(guesses):
        del _links[pane_id]
    # 同じ名前の会話へ中で移っても題は変わらないので、2つ以上あれば決まった後も見直す
    unknown = [pane_id for pane_id, ids in fits.items() if len(ids) > 1 or _links.get(pane_id, ("",))[0] != ids]
    if unknown and look():
        terminals, daemon, *_ = _locks[1]
        ttys = dict(line.split() for line in tmux("list-panes", "-a", "-F", "#{pane_id} #{pane_tty}").splitlines()
                    if len(line.split()) == 2)
        for pane_id in unknown:
            _links.pop(pane_id, None)
            found = fits[pane_id] & (terminals.get(ttys.get(pane_id)) or daemon)
            if len(found) == 1:
                _links[pane_id] = fits[pane_id], next(iter(found))
    linked = {pane_id: _links[pane_id][1] for pane_id, ids in fits.items() if _links.get(pane_id, ("",))[0] == ids}
    twice = Counter(linked.values())        # 同じ会話を2つのペインで開いていれば、どちらにも結び付けない
    return {pane_id: sid for pane_id, sid in linked.items() if twice[sid] == 1}


def title_of(thread) -> str:
    """会話の名前。まだ無ければ、最初の発言。"""
    return " ".join(str(thread[1] or thread[2] or "").split())


SPAWNED = '{"subagent":{"thread_spawn":{"parent_thread_id":"'       # サブエージェントの会話の source の先頭。親の会話の ID が続く


def read_threads(prefixes=(), ids=(), places=(), parents=()) -> list:
    """ID の先頭が prefixes のどれか、ID が ids のどれか、cwd が places のどれかの会話と、parents のどれか(ID の先頭でもよい)が
    起動したサブエージェント。自動審査などの子も含む。
    """
    where = (["id>=? AND id<?"] * len(prefixes) + ["id=?"] * len(ids) + ["archived=0 AND cwd=?"] * len(places)
             + ["source>=? AND source<?"] * len(parents))
    # g は、ID に使われるどの文字よりも後ろ。title は最初の発言の全文なので、題に使う分だけ読む
    return query(STATE_DB, "SELECT id,name,substr(title,1,200),cwd,recency_at_ms,source,thread_source,originator,updated_at_ms "
                           "FROM threads WHERE " + " OR ".join(where),
                 [v for prefix in prefixes for v in (prefix, prefix + "g")] + list(ids) + list(places)
                 + [v for parent in parents for v in (SPAWNED + parent, SPAWNED + parent + "g")])


def subagents_of(sid: str, threads: list, turns: dict, live) -> list:
    """会話 sid が直接起動したサブエージェント。古い順。終わったとみなす決まりは data.load_subagents と同じ。

    Codex の親子の記録(thread_spawn_edges)の status は、終わっても open のままなので、最新の発言で決める。
    強制終了では inProgress が残る。動いている間は親の Codex が子のロックを開いているので、live(ID の集合)に無ければ終わっている。
    """
    found = []
    for t in sorted(t for t in threads if str(t[5]).startswith(SPAWNED + sid)):
        path = str(json.loads(t[5])["subagent"]["thread_spawn"].get("agent_path") or "")
        moved = (t[8] or 0) / 1000
        found.append(Subagent(path.rpartition("/")[2] or t[0][:8], "", mtime=moved, finished=(
            not working(turns.get(t[0])) or t[0] not in live or time.time() - moved > SUBAGENT_SILENCE)))
    return found


def working(turn) -> bool:
    """最新の発言が終わっていないか。まだ発言の記録が無い、起動した直後のものも含む。"""
    return turn is None or turn[0] == "inProgress"


def asking(ids) -> set:
    """会話 ids のうち、作業を止めずに出した質問に、ユーザがまだ返事をしていないもの。

    承認や、作業を止める質問は、返事があるまで記録に残らない。
    """
    try:
        return {row[0] for row in query(HISTORY_DB, """
            SELECT DISTINCT i.thread_id FROM thread_items i WHERE i.thread_id IN (%s) AND i.item_type='agentMessage'
            AND i.item_json LIKE '%%"delivery":"async"%%' AND i.rollout_ordinal > (
                SELECT coalesce(MAX(rollout_ordinal),-1) FROM thread_items WHERE thread_id=i.thread_id AND item_type='userMessage')
            """ % ",".join("?" * len(ids)), ids)} if ids else set()
    except sqlite3.Error:       # 分からなければ、承認待ちとして扱う
        return set()


def read_turns(ids) -> dict:
    """会話の ID → 最新の発言の (status, 始まり, 終わり)。強制終了で残った古い inProgress は見ない。"""
    if not ids:
        return {}
    return {row[0]: row[1:] for row in query(HISTORY_DB, """
        SELECT t.thread_id,t.status,t.started_at,t.completed_at FROM thread_turns t
        JOIN (SELECT thread_id,MAX(rollout_ordinal) last FROM thread_turns WHERE thread_id IN (%s) GROUP BY thread_id) m
        ON t.thread_id=m.thread_id AND t.rollout_ordinal=m.last""" % ",".join("?" * len(ids)), ids)}


def load(panes: list, parents: dict, past=None, all_ended: bool = False) -> list:
    """一覧に出す Codex の会話の行。題に ID の出ているペインの会話、題から1つに決まるペインの会話と、担当を起動した会話。

    parents:   一覧に出ている担当を起動した会話の ID → その担当が動いているか。Codex の会話でない ID は無視する。
    past:      担当を起動したことのある会話の ID → 担当のある Project の名前。担当がすべて終わっても、開いている間は出す。
    all_ended: 真なら、past の閉じた会話も出す。
    """
    past = past or {}
    near = {sid for sid in past if locked(sid)}
    shown, guesses = {}, {}
    for pane in panes:
        # 強制終了した Codex の題は、シェルに戻っても、ほかのプログラムを動かしても、ペインに残る
        if pane.command != "codex":
            continue
        found = read_title(pane.title)
        if found:
            shown.setdefault(found[0], (pane, found[1]))
        elif read_default_title(pane.title):
            guesses[pane.pane_id] = (pane, *read_default_title(pane.title))
    ids = set(parents) | (set(past) if all_ended else near)
    if not shown and not ids and not guesses:
        return []
    try:
        threads = read_threads(list(shown), sorted(ids), sorted({pane.path for pane, *_ in guesses.values()}),
                               list(shown) + sorted(ids))
        people = [t for t in threads if (t[6] or "user") == "user" and not str(t[5]).startswith('{"subagent"')]
        at = {t[0]: place for t in people for prefix, place in shown.items() if t[0].startswith(prefix)}
        linked = link(guesses, [t for t in people if t[0] not in at])
        for pane_id, sid in linked.items():
            at[sid] = guesses[pane_id][0], guesses[pane_id][3]
        children = [t for t in threads if str(t[5]).startswith(SPAWNED)]
        if set(linked.values()) - ids:              # ID が分かったのは今なので、まだ読んでいない
            children = list({t[0]: t for t in children + read_threads(parents=sorted(set(linked.values()) - ids))}.values())
        stay = set(past) if all_ended else set(at) | opened({t[0] for t in people if t[0] in near and t[0] not in at})
        people = [t for t in people if t[0] in at or t[0] in parents or t[0] in stay]
        children = [t for t in children if any(t[5].startswith(SPAWNED + p[0]) for p in people)]
        turns = read_turns([t[0] for t in people + children])
        live = opened({t[0] for t in children if working(turns.get(t[0])) and locked(t[0])})
        for sid in asking([sid for sid, (_, state) in at.items() if state == APPROVAL and turns.get(sid, ("",))[0] == "inProgress"]):
            at[sid] = at[sid][0], "busy"            # 題は承認待ちと同じだが、作業は続いている
        gone = closed({t[0] for t in people if t[0] not in at})
        rows = [thread_row(t, turns.get(t[0]), parents.get(t[0], False), subagents_of(t[0], children, turns, live),
                           *at.get(t[0], (None, "ended" if t[0] in gone else ""))) for t in people]
        for row in rows:
            row.projects = past.get(row.session_id, ()) if row.session_id in stay else ()
    except (OSError, sqlite3.Error, ValueError, TypeError):
        return []
    # 最初の発言をするまで、会話は DB に無い
    return rows + [Row(prefix, "busy" if state == "busy" else "idle", cwd=pane.path, pane=pane.pane_id, provider="codex")
                   for prefix, (pane, state) in shown.items() if not any(t[0].startswith(prefix) for t in threads)]


def thread_row(thread, turn, delegating: bool, subagents: list, pane, state: str) -> Row:
    sid, _, _, cwd, recency, _, _, originator, _ = thread
    delegating = delegating or any(not a.finished for a in subagents)
    status, started, completed = turn or ("", None, None)
    state = state or ("busy" if status == "inProgress" else "idle")
    since = started if state == "busy" else completed
    return Row(sid, state if state in ("busy", "ended") else "idle", name=title_of(thread), cwd=str(cwd),
               pane=pane.pane_id if pane is not None else "", since_ms=int(since * 1000 if since else recency or 0),
               subagents=subagents, waiting=state == "idle" and delegating, provider="codex", desktop=originator == "Codex Desktop")
