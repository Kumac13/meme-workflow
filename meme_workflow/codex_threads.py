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

from . import data
from .data import SUBAGENT_SILENCE, Row, Subagent, Transcript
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
    path = (home() / name).absolute()

    def read(mode):
        with closing(sqlite3.connect(path.as_uri() + mode, uri=True, timeout=0.3)) as db:
            return db.execute(sql, list(values)).fetchall()

    try:
        return read("?mode=ro")
    except sqlite3.OperationalError as exc:
        # Codex が DB を閉じると -wal が消え、mode=ro では開けない。そのときは中身が全部このファイルにあるので、そのまま読む
        if "unable to open" not in str(exc) or Path(str(path) + "-wal").exists():
            raise
        return read("?mode=ro&immutable=1")


def exists(thread_id: str) -> bool:
    """Codex の会話の ID か。最初の発言をするまで、会話は DB に無い。"""
    try:
        return bool(query(STATE_DB, "SELECT 1 FROM threads WHERE id=?", (thread_id,)))
    except (OSError, sqlite3.Error, ValueError):
        return False


def in_pane(pane: str) -> str:
    """ペインで動いている Codex の会話の ID。Codex が居ないか、まだ題に出ていなければ空。"""
    command, _, title = tmux("display-message", "-p", "-t", pane, "#{pane_current_command}|#{pane_title}").partition("|")
    found = read_title(title) if command == "codex" else None
    return full_id(found[0]) if found else ""


def turn_state(sid: str) -> str:
    """誰かが開いている会話の、いまの状態(busy / idle)。閉じていれば空。開いているかは、最大 LOOK_EVERY 秒前の答え。"""
    if not locked(sid) or not opened({sid}):
        return ""
    try:
        turn = read_turns([sid]).get(sid)
    except (OSError, sqlite3.Error):
        return "busy"               # 分からない間は、話しかけない
    return "busy" if turn is not None and turn[0] == "inProgress" else "idle"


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
     Codex Desktop が開いている ID の集合, 会話の ID → それだけを開いている CLI の pid)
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
    terminals, apps, servers = {}, set(), set()
    for line in output("ps", "-ww", "-o", "pid=,tty=,args=", "-p", ",".join(held)).splitlines() if held else ():
        owner, tty, *command = line.split()
        if "app-server" in command and "exec" not in command[:command.index("app-server")]:
            servers.add(owner)          # Desktop とデーモン。1つのプロセスが、いくつもの会話を持つ
        if "?" not in tty:
            terminals.setdefault("/dev/" + tty, set()).update(held.get(owner, ()))
        elif "app-server" in command and ".app/Contents/Resources/" in " ".join(command[:command.index("app-server")]):
            apps.add(owner)
    try:
        daemon = str(json.loads((home() / "app-server-daemon/daemon.pid").read_text())["pid"])
    except (OSError, ValueError, KeyError, TypeError):
        daemon = ""
    return (terminals, held.get(daemon, set()), files.difference(*held.values()),
            set().union(*(held.get(owner, ()) for owner in apps - {daemon})),
            {sid: int(owner) for owner, ids in held.items() if owner not in servers | {daemon} for sid in ids})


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
    nobody = {}, set(), {path.stem for path in (home() / "thread-writer-locks").glob("*.lock")}, set(), {}
    _locks = time.monotonic(), owners or _locks[1] or nobody, owners is not None
    return True


def locked(sid: str) -> bool:
    return (home() / "thread-writer-locks" / (sid + ".lock")).exists()


def shared(sid: str) -> bool:
    """会話を、いま共有のデーモンが開いているか。"""
    owners = lock_owners() if locked(sid) else None
    return owners is not None and sid in owners[1]


def owner(sid: str) -> int:
    """会話を開いている CLI の pid。Desktop か共有のデーモンが開いているとき、誰も開いていないときは 0。"""
    owners = lock_owners() if locked(sid) else None
    return owners[4].get(sid, 0) if owners is not None else 0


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
    files = ids & {path.stem for path in (home() / "thread-writer-locks").glob("*.lock")}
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


def read_threads(prefixes=()) -> list:
    """ユーザの会話すべてと、そのサブエージェント。ID の先頭が prefixes のどれかなら、自動審査などの子も含む。"""
    # g は、ID に使われるどの文字よりも後ろ。title は最初の発言の全文なので、題に使う分だけ読む
    return query(STATE_DB, "SELECT id,name,substr(title,1,200),cwd,recency_at_ms,source,thread_source,originator,updated_at_ms,archived,"
                           "model,rollout_path "
                           "FROM threads WHERE coalesce(thread_source,'user')='user' OR source>=? AND source<?"
                 + " OR id>=? AND id<?" * len(prefixes),
                 [SPAWNED, SPAWNED + "g"] + [v for prefix in prefixes for v in (prefix, prefix + "g")])


def subagents_of(threads: list, turns: dict, live) -> list:
    """会話が直接起動したサブエージェント threads の行。古い順。終わったとみなす決まりは data.load_subagents と同じ。

    Codex の親子の記録(thread_spawn_edges)の status は、終わっても open のままなので、最新の発言で決める。
    強制終了では inProgress が残る。動いている間は親の Codex が子のロックを開いているので、live(ID の集合)に無ければ終わっている。
    """
    found = []
    for t in sorted(threads):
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


def load(panes: list, delegating=(), noted=(), all_ended: bool = False) -> tuple:
    """(Codex の会話の行, DB にある Codex の会話の ID の集合, そのうち閉じているものの集合)。DB を読めなければ、どれも空。

    Claude Code のセッションと同じく、開いている会話は、ペインや担当や Note が無くても出す。閉じた会話は、Note があるものを ended で出す。
    Codex でしまった(archived)会話は、閉じていれば出さない。

    delegating: 起動した担当が動いている会話の ID。
    noted:      Note のある会話の ID。
    all_ended:  真なら、閉じた会話のサブエージェントも読む。
    """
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
    try:
        threads = read_threads(list(shown))
        people = [t for t in threads if (t[6] or "user") == "user" and not str(t[5]).startswith('{"subagent"')]
        at = {t[0]: place for t in people for prefix, place in shown.items() if t[0].startswith(prefix)}
        for pane_id, sid in link(guesses, [t for t in people if t[0] not in at and not t[9]]).items():
            at[sid] = guesses[pane_id][0], guesses[pane_id][3]
        ids = {t[0] for t in people}
        gone = closed(ids - set(at))
        people = [t for t in people if t[0] not in gone or t[0] in noted and not t[9]]
        # サブエージェントを出す会話。閉じた会話のものは、終わったものとして all_ended のときだけ出る
        owners = {t[0] for t in people if all_ended or t[0] not in gone}
        children = {}
        for t in threads:
            if str(t[5]).startswith(SPAWNED):
                children.setdefault(t[5][len(SPAWNED):].partition('"')[0], []).append(t)
        children = {sid: found for sid, found in children.items() if sid in owners}
        below = [t[0] for found in children.values() for t in found]
        turns = read_turns([t[0] for t in people if t[0] not in gone] + below)
        live = opened({sid for sid in below if working(turns.get(sid)) and locked(sid)})
        for sid in asking([sid for sid, (_, state) in at.items() if state == APPROVAL and turns.get(sid, ("",))[0] == "inProgress"]):
            at[sid] = at[sid][0], "busy"            # 題は承認待ちと同じだが、作業は続いている
        rows = [thread_row(t, turns.get(t[0]), t[0] in delegating, subagents_of(children.get(t[0], []), turns, live),
                           *at.get(t[0], (None, "ended" if t[0] in gone else ""))) for t in people]
    except (OSError, sqlite3.Error, ValueError, TypeError):
        return [], set(), set()
    # 最初の発言をするまで、会話は DB に無い。ID の残りは、ロックのファイルの名前から分かる
    return rows + [Row(full_id(prefix) or prefix, "busy" if state == "busy" else "idle", cwd=pane.path, pane=pane.pane_id,
                       provider="codex")
                   for prefix, (pane, state) in shown.items() if not any(t[0].startswith(prefix) for t in threads)], ids, gone


PATCH = re.compile(r"\*\*\* Begin Patch.*?(?:\*\*\* End Patch|\Z)", re.S)
PATCHED = re.compile(r"\*\*\* (?:Add File|Update File|Delete File|Move to): ([^\n\\]+)")


def rollout_line(raw: bytes) -> Transcript:
    """Codex の会話記録の1行にある、コンテキスト量と、道具の入力にある worktree。モデルは DB にあるので読まない。

    input_tokens は、キャッシュから読んだ分を含む。
    """
    out = Transcript()
    if b'"token_count"' not in raw and not (b".claude/worktrees/" in raw and b"_call" in raw):
        return out
    try:
        payload = json.loads(raw)["payload"]
        if payload["type"] == "token_count":
            out.context_tokens = int(payload["info"]["last_token_usage"]["input_tokens"])
        elif payload["type"] in ("function_call", "custom_tool_call"):
            # patch の本文は見ない(書いている文に出てくるパスは、触っている場所ではない)。書き換えるファイルの名前だけ残す
            out.worktree = data._worktree_in(PATCH.sub(lambda m: " ".join(PATCHED.findall(m.group())),
                                                       payload.get("arguments") or payload.get("input") or ""))
    except (ValueError, KeyError, TypeError):
        pass
    return out


def models() -> list:
    """f / R で選べるモデル。Codex が保存している一覧にあるもののうち、系統(sol など)ごとに一番上のもの。読めなければ空。"""
    first = {}
    try:
        found = json.loads((home() / "models_cache.json").read_text(encoding="utf-8"))["models"]
        for m in sorted(found, key=lambda m: m["priority"]):
            if m["visibility"] == "list":
                first.setdefault(data.model_short(m["slug"]), m["slug"])
    except (OSError, ValueError, KeyError, TypeError):
        return []
    return list(first.values())[:8]


def is_ours(sid: str, ids=()) -> bool:
    """Codex の会話の ID か。ids は load の答え。

    Codex の ID は UUID の版が 7 で、Claude Code は 4。発言の無かった会話や、DB を読めないときの会話も、形で分かる。
    古い Codex の会話には版が 4 のものもあるので、DB にある ID も見る。
    """
    return sid[14:15] == "7" or sid in ids


def transcript_path(sid: str) -> str:
    """会話記録のパス。分からなければ空。"""
    try:
        found = query(STATE_DB, "SELECT rollout_path FROM threads WHERE id=?", (sid,))
    except (OSError, sqlite3.Error, ValueError):
        return ""
    return found[0][0] if found and os.path.isfile(found[0][0]) else ""


def thread_row(thread, turn, delegating: bool, subagents: list, pane, state: str) -> Row:
    sid, _, _, cwd, recency, _, _, originator, _, _, model, rollout = thread
    delegating = delegating or any(not a.finished for a in subagents)
    status, started, completed = turn or ("", None, None)
    state = state or ("busy" if status == "inProgress" else "idle")
    since = started if state == "busy" else completed
    info = data.load_transcript(sid, rollout or "", rollout_line) if state != "ended" else Transcript()
    return Row(sid, state if state in ("busy", "ended") else "idle", name=title_of(thread), cwd=str(cwd),
               model=data.model_short(model) if state != "ended" else "", context_tokens=info.context_tokens,
               worktree=data.worktree_label(info.worktree, str(cwd)),
               pane=pane.pane_id if pane is not None else "", since_ms=int(since * 1000 if since else recency or 0),
               subagents=subagents, waiting=state == "idle" and delegating, provider="codex", desktop=originator == "Codex Desktop")
