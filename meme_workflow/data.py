"""セッション記録・目的の md・サブエージェント記録を読み、一覧の行にまとめる。"""
from __future__ import annotations

import functools
import glob
import hashlib
import heapq
import json
import os
import re
import shlex
import time
import unicodedata
import uuid
from collections import Counter
from dataclasses import dataclass, field, replace
from pathlib import Path

STATUSES = ("検討", "計画", "実装", "修正")

NOTE_TEMPLATE = """---
task:
status:
---
# 目的

# やらないこと

# いまの状況
"""

SESSION_ID_RE = re.compile(r"^[0-9a-fA-F-]{8,}$")


def claude_home() -> Path:
    return Path(os.environ.get("MEME_WORKFLOW_CLAUDE_HOME", "~/.claude")).expanduser()


def notes_dir() -> Path:
    """Note の置き場所。meme-workflow のディレクトリの中の session-notes。

    ~/.claude の中に置くと、Claude Code が Note を書くたびに利用者へ確認が出る。そのため外に置く。
    試験では MEME_WORKFLOW_CLAUDE_HOME の中を使う。
    """
    home = os.environ.get("MEME_WORKFLOW_CLAUDE_HOME")
    if home:
        return Path(home).expanduser() / "session-notes"
    return Path(__file__).resolve().parent.parent / "session-notes"


def note_path(session_id: str) -> Path:
    return notes_dir() / (session_id + ".md")


# ---------- md ----------

def parse_note(text: str):
    """冒頭の `---` で囲まれた項目と、その下の本文に分ける。"""
    meta = {}
    lines = text.splitlines()
    if not lines or lines[0].strip() != "---":
        return meta, text
    for i in range(1, len(lines)):
        if lines[i].strip() == "---":
            return meta, "\n".join(lines[i + 1:])
        key, sep, value = lines[i].partition(":")
        if sep:
            meta[key.strip()] = value.strip()
    return {}, text  # 閉じの --- が無ければ全体を本文として扱う


def purpose_of(body: str) -> str:
    """「目的」の見出しの下の最初の行。見出しが無ければ本文の最初の行。"""
    lines = body.splitlines()
    first = ""
    in_purpose = False
    for line in lines:
        s = line.strip()
        if s.startswith("#"):
            if in_purpose:
                break
            in_purpose = s.lstrip("#").strip().startswith("目的")
            continue
        if not s:
            continue
        s = s.lstrip("-* ").strip()
        if in_purpose:
            return s
        if not first:
            first = s
    return "" if any(
        l.strip().startswith("#") and l.strip().lstrip("#").strip().startswith("目的")
        for l in lines
    ) else first


def note_with_cwd(text: str, cwd: str) -> str:
    """Note の冒頭の項目に `cwd:` を足した文を返す。すでにあれば、または cwd が空なら、そのまま返す。

    終了したセッションを Project に振り分けるときに、この `cwd:` を使う。
    """
    if not cwd:
        return text
    lines = text.splitlines()
    if lines and lines[0].strip() == "---":
        for i in range(1, len(lines)):
            if lines[i].strip() == "---":
                if any(l.partition(":")[0].strip() == "cwd" for l in lines[1:i]):
                    return text
                lines.insert(i, "cwd: " + cwd)
                return "\n".join(lines) + ("\n" if text.endswith("\n") else "")
    return "---\ncwd: %s\n---\n%s" % (cwd, text)


def note_set_field(text: str, key: str, value) -> str:
    """Note の冒頭の項目(--- で囲まれた部分)の key を value にした文を返す。value が空なら、その行を消す。

    触るのは冒頭の項目の中の key の行だけ。ほかの項目と本文はそのまま残す。
    冒頭の項目が無い Note に値を入れるときは、項目ごと足す。消した結果、項目が1つも無くなったら、囲みごと外す。
    """
    lines = text.splitlines()
    newline = "\n" if text.endswith("\n") else ""
    end = None
    if lines and lines[0].strip() == "---":
        end = next((i for i in range(1, len(lines)) if lines[i].strip() == "---"), None)
    if end is None:
        return "---\n%s: %s\n---\n%s" % (key, value, text) if value else text
    head, done = [], False
    for line in lines[1:end]:
        name, sep, _ = line.partition(":")
        if sep and name.strip() == key:
            if value and not done:
                head.append("%s: %s" % (key, value))
                done = True
            continue                     # 値が空なら消す。同じ key が重なっていたら1つにする
        head.append(line)
    if value and not done:
        head.append("%s: %s" % (key, value))
    if not head:
        return "\n".join(lines[end + 1:]) + newline
    return "\n".join(["---"] + head + lines[end:]) + newline


def set_note_project(session_id: str, project_name=None, cwd: str = "") -> Path:
    """セッションの Note の `project:` を project_name にする。None か空なら `project:` の行を消す。

    Note が無ければ雛形から作る(消すだけのときは作らない)。Note のパスを返す。
    """
    path = note_path(session_id)
    if not project_name and not path.exists():
        return path
    path = ensure_note(session_id, cwd)
    text = path.read_text(encoding="utf-8")
    new = note_set_field(text, "project", project_name or None)
    if new != text:
        path.write_text(new, encoding="utf-8")
    return path


def note_context(session_id: str, context_id, cwd: str = "") -> None:
    """親の Note を雛形から作り、話題の ID を `context_id:` に書く。話題が無ければ、Note を作るだけ。"""
    note = ensure_note(session_id, cwd)
    if context_id:
        text = note.read_text(encoding="utf-8")
        updated = note_set_field(text, "context_id", context_id)
        if updated != text:
            note.write_text(updated, encoding="utf-8")


def ensure_note(session_id: str, cwd: str = "") -> Path:
    """Note が無ければ雛形から作る。cwd が分かっていれば、作るときに `cwd:` を入れる。既にある Note は変えない。"""
    path = note_path(session_id)
    if not path.exists():
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(note_with_cwd(NOTE_TEMPLATE, cwd), encoding="utf-8")
    return path


# ---------- Claude Code の記録 ----------

def pid_alive(pid) -> bool:
    try:
        os.kill(int(pid), 0)
    except PermissionError:
        return True
    except (OSError, ValueError, TypeError):
        return False
    return True


def load_live_sessions() -> dict:
    """稼働中のセッションを sessionId で引けるようにして返す。"""
    live = {}
    for f in glob.glob(str(claude_home() / "sessions" / "*.json")):
        try:
            with open(f, encoding="utf-8") as fh:
                d = json.load(fh)
        except (OSError, ValueError):
            continue
        sid = d.get("sessionId")
        if not sid or not pid_alive(d.get("pid")):
            continue
        prev = live.get(sid)
        if prev is None or (d.get("updatedAt") or 0) >= (prev.get("updatedAt") or 0):
            live[sid] = d
    return live


def source_version() -> str:
    """パッケージの *.py の内容から決まる値。動いている一覧と裏の処理のコードと、いまのソースを比べるのに使う。"""
    root = Path(__file__).resolve().parent
    digest = hashlib.sha256()
    for path in sorted(root.rglob("*.py")):
        body = path.read_bytes()
        digest.update(("%s %d\n" % (path.relative_to(root), len(body))).encode() + body)
    return digest.hexdigest()


def known_closed(session_id: str) -> bool:
    """稼働中の一覧に無い Claude Code のセッションが、閉じているか。一覧を読めないか、セッションの記録が無ければ、分からないので偽。"""
    return os.access(claude_home() / "sessions", os.R_OK | os.X_OK) and bool(
        transcript_path(session_id) or (notes_dir() / (session_id + ".md")).is_file())


@dataclass
class Subagent:
    label: str            # 付けた名前。無ければ ID の先頭
    description: str
    finished: bool
    mtime: float
    depth: int = 1        # セッションが直接起動したものは 1。サブエージェントが起動したものは 2 以上

    @property
    def title(self) -> str:
        return " ".join((self.description or self.label).split())

    @property
    def state(self) -> str:
        return "done" if self.finished else "running"


@dataclass
class Task:
    """親が任せた担当(Worker)。一覧には、サブエージェントと同じ形で題と状態だけを出す。"""
    title: str
    state: str
    finished: bool = False
    project: str = ""
    parent: str = ""      # 起動した会話の ID


SUBAGENT_SILENCE = 6 * 3600       # 記録がこの秒数のあいだ進まなければ、終わったものとして扱う
_SUBAGENT_CACHE = {}              # meta.json のパス → (両方の記録の更新時刻と大きさ, Subagent, 最後に進んだ時刻)


def load_subagents(session_id: str, started_ms: int = 0, live: bool = True) -> list:
    """セッションが直接起動したサブエージェントを、記録の古い順に返す。サブエージェントがさらに起動したものは含めない。

    finished の印は、止められたときや、セッションごと終わったときには付かない。印が無くても、次のものは終わったとみなす。
- セッションが動いていない(live が偽)
- 最後の記録が、いまのプロセスの起動(started_ms)より前(前のプロセスと一緒に終わった)
- 会話記録が、最後の応答か中断で終わっている
- 記録が SUBAGENT_SILENCE のあいだ進んでいない
    """
    pattern = str(claude_home() / "projects" / "*" / session_id / "subagents" / "agent-*.meta.json")
    items = []
    for f in glob.glob(pattern):
        try:
            item, moved = _read_subagent(f)
        except (OSError, ValueError, AttributeError):
            continue
        if item.depth > 1:
            continue
        if not live or moved < started_ms / 1000 or time.time() - moved > SUBAGENT_SILENCE:
            item = replace(item, finished=True)
        items.append(item)
    return sorted(items, key=lambda a: a.mtime)


def _read_subagent(path: str):
    """(Subagent, 最後に記録が進んだ時刻)。どちらのファイルも変わっていなければ、読まずに前の結果を返す。"""
    base = path[:-len(".meta.json")]
    meta = os.stat(path)
    try:
        log = os.stat(base + ".jsonl")
    except FileNotFoundError:
        log = None
    stamp = (meta.st_mtime, meta.st_size, log and (log.st_mtime, log.st_size))
    cached = _SUBAGENT_CACHE.get(path)
    if cached is None or cached[0] != stamp:
        with open(path, encoding="utf-8") as fh:
            d = json.load(fh)
        finished = bool(d.get("finished")) or (log is not None and _log_ended(base + ".jsonl", log.st_size))
        item = Subagent(label=str(d.get("name") or os.path.basename(base)[len("agent-"):][:8]),
                        description=str(d.get("description") or ""), finished=finished, mtime=meta.st_mtime,
                        depth=d["spawnDepth"] if isinstance(d.get("spawnDepth"), int) else 1)
        cached = _SUBAGENT_CACHE[path] = (stamp, item, max(meta.st_mtime, log.st_mtime if log else 0))
    return cached[1], cached[2]


def _log_ended(path: str, size: int) -> bool:
    """サブエージェントの会話記録が、最後の応答か、止められた印で終わっているか。"""
    limit = TAIL_BYTES
    while True:
        for raw in reversed(read_tail_lines(path, size, limit)):
            try:
                d = json.loads(raw.decode("utf-8", "replace"))
            except ValueError:
                continue
            message = d.get("message") if isinstance(d, dict) and d.get("type") in ("assistant", "user") else None
            if not isinstance(message, dict):
                continue                         # 添付など、会話ではない行
            if d["type"] == "assistant":
                return message.get("stop_reason") in ("end_turn", "stop_sequence", "refusal")
            content = message.get("content")
            texts = [content] if isinstance(content, str) else [
                part.get("text") for part in content or [] if isinstance(part, dict) and part.get("type") == "text"]
            return any(str(t).startswith("[Request interrupted by user") for t in texts)
        if limit >= size or limit >= TAIL_BYTES_MAX:
            return False
        limit = min(TAIL_BYTES_MAX, limit * 4)


def find_cwd(session_id: str) -> str:
    """終了したセッションを再開するための作業ディレクトリを会話記録から探す。"""
    pattern = str(claude_home() / "projects" / "*" / (session_id + ".jsonl"))
    for f in glob.glob(pattern):
        try:
            with open(f, encoding="utf-8") as fh:
                for i, line in enumerate(fh):
                    if i > 400:
                        break
                    m = re.search(r'"cwd":"((?:[^"\\]|\\.)*)"', line)
                    if m:
                        return json.loads('"' + m.group(1) + '"')
        except OSError:
            continue
    return ""


_CWD_CACHE = {}


def ended_cwd(session_id: str, meta: dict) -> str:
    """終了したセッションの作業ディレクトリ。Note の `cwd:`、無ければ会話記録から探す。

    会話記録を探した結果は覚えておく(一覧を読み直すたびに探さない)。
    """
    cwd = (meta or {}).get("cwd", "")
    if cwd:
        return os.path.expanduser(cwd)
    key = (str(claude_home()), session_id)
    if key not in _CWD_CACHE:
        _CWD_CACHE[key] = find_cwd(session_id)
    return _CWD_CACHE[key]


# ---------- 会話記録(.jsonl)から読むもの: 本体モデル・コンテキスト量・worktree ----------

MODEL_FAMILIES = ("fable", "mythos", "opus", "sonnet", "haiku")
TAIL_BYTES = 128 * 1024          # 会話記録の末尾から、まずこれだけ読む
TAIL_BYTES_MAX = 2 * 1024 * 1024  # 直近の assistant の usage が見つからないときに広げる上限
WORKTREE_RE = re.compile(r"""(~?/[^\s"'\\:]*?)/\.claude/worktrees/([^/\s"'\\:]+)""")


AGENT_WORKTREE_PREFIX = "agent-"   # サブエージェントが作る一時 worktree の名前の先頭
# tool の入力のうち、ファイルの中身を運ぶ項目(Edit / Write / MultiEdit / NotebookEdit)。worktree を探すときは見ない
CONTENT_KEYS = ("old_string", "new_string", "content", "new_source", "edits")


@dataclass
class Transcript:
    model: str = ""            # 最後の assistant メッセージの message.model(そのまま)
    context_tokens: int = 0    # 最後の有効な usage の input + cache_creation + cache_read
    worktree: str = ""         # 直近の tool_use の入力にあった <repo>/.claude/worktrees/<name>


def model_short(model: str) -> str:
    """モデル名の短い表示。claude-fable-5-2 → fable、claude-opus-5-5 → opus、gpt-6.2-sol → sol。分からなければ空。

    系統の名前が無い Codex のモデル(gpt-5.5)は、そのまま返す。
    """
    text = str(model or "").lower()
    for name in MODEL_FAMILIES:
        if name in text:
            return name
    m = re.match(r"claude-([a-z]+)|gpt-[\d.]+(?:-([a-z]+))?", text)
    return (m.group(1) or m.group(2) or m.group()) if m else ""


_TRANSCRIPT_PATHS = {}


def transcript_path(session_id: str) -> str:
    """セッションの会話記録(~/.claude/projects/*/<session_id>.jsonl)のパス。無ければ空。見つけた場所は覚えておく。"""
    key = (str(claude_home()), session_id)
    path = _TRANSCRIPT_PATHS.get(key)
    if path and os.path.isfile(path):
        return path
    found = sorted(glob.glob(str(claude_home() / "projects" / "*" / (session_id + ".jsonl"))))
    path = found[0] if found else ""
    if path:
        _TRANSCRIPT_PATHS[key] = path
    return path


def read_tail_lines(path: str, size: int, limit: int) -> list:
    """ファイルの末尾 limit バイトにある行(途中から始まる最初の行は捨てる)。size はファイルの大きさ。"""
    with open(path, "rb") as fh:
        start = max(0, size - limit)
        fh.seek(start)
        chunk = fh.read(limit)
    lines = chunk.split(b"\n")
    if start > 0:
        lines = lines[1:]
    return lines


def _usage_tokens(usage) -> int:
    if not isinstance(usage, dict):
        return 0
    total = 0
    for key in ("input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"):
        value = usage.get(key)
        if isinstance(value, (int, float)) and not isinstance(value, bool):
            total += int(value)
    return total


def _worktree_in(value) -> str:
    """tool_use の入力(ファイルパスやコマンド)にある worktree のディレクトリ。無ければ空。

    サブエージェントの一時 worktree(名前が agent- で始まる)は拾わない。本体が触っている worktree ではないため。
    """
    if isinstance(value, str):
        for m in WORKTREE_RE.finditer(value):
            if not m.group(2).startswith(AGENT_WORKTREE_PREFIX):
                return m.group(0)
        return ""
    if isinstance(value, dict):
        # ファイルの中身を運ぶ項目は見ない(書いている文やコードの中に出てくるパスは、触っている場所ではない)
        value = [v for k, v in value.items() if k not in CONTENT_KEYS]
    if isinstance(value, list):
        for v in value:
            found = _worktree_in(v)
            if found:
                return found
    return ""


def _assistant_message(raw: bytes):
    """会話記録の1行が本体の assistant メッセージなら、その message。それ以外(サブエージェントの行を含む)は None。"""
    if b'"assistant"' not in raw:
        return None
    try:
        d = json.loads(raw.decode("utf-8", "replace"))
    except ValueError:
        return None
    if not isinstance(d, dict) or d.get("type") != "assistant" or d.get("isSidechain"):
        return None
    message = d.get("message")
    return message if isinstance(message, dict) else None


def _message_worktree(raw: bytes, message: dict) -> str:
    """assistant メッセージの tool_use の入力にある worktree。無ければ空。"""
    if b".claude/worktrees/" not in raw:
        return ""
    content = message.get("content")
    for part in content if isinstance(content, list) else []:
        if isinstance(part, dict) and part.get("type") == "tool_use":
            found = _worktree_in(part.get("input"))
            if found:
                return found
    return ""


def claude_line(raw: bytes) -> Transcript:
    """Claude Code の会話記録の1行にあるもの。本体の assistant の行でなければ、すべて空。"""
    message = _assistant_message(raw)
    if message is None:
        return Transcript()
    model = message.get("model")
    return Transcript(model if isinstance(model, str) and model_short(model) else "", _usage_tokens(message.get("usage")),
                      _message_worktree(raw, message))


def scan_transcript(path: str, size: int, read=claude_line) -> Transcript:
    """会話記録の末尾から逆順に見て、直近の assistant の model / usage と、tool_use の入力にある worktree を取る。

    先頭からは読まない。末尾 TAIL_BYTES に usage が無ければ(大きな tool の結果が続いたとき)、
    TAIL_BYTES_MAX まで読む範囲を広げる。サブエージェントの行(isSidechain)は数えない。
    read は、1行から読む関数(Codex の会話では codex_threads.rollout_line)。
    """
    limit = TAIL_BYTES
    while True:
        out = Transcript()
        for raw in reversed(read_tail_lines(path, size, limit)):
            line = read(raw)
            out.model = out.model or line.model
            out.context_tokens = out.context_tokens or line.context_tokens
            out.worktree = out.worktree or line.worktree
            if out.model and out.context_tokens and out.worktree:
                break
        if out.context_tokens or limit >= size or limit >= TAIL_BYTES_MAX:
            return out
        limit = min(TAIL_BYTES_MAX, limit * 4)


def find_worktree(path: str, size: int, limit: int, read=claude_line) -> str:
    """会話記録の末尾 limit バイトを逆順に見て、一番新しい worktree を返す。無ければ空。

    パスを含む行だけを読む(ほかの行は中身を見ない)。
    """
    return next(filter(None, (read(raw).worktree for raw in reversed(read_tail_lines(path, size, limit))
                              if b".claude/worktrees/" in raw)), "")


_TRANSCRIPT_CACHE = {}        # 会話記録のパス → ((mtime, size), Transcript)


def load_transcript(session_id: str, path=None, read=claude_line) -> Transcript:
    """セッションの会話記録から Transcript を作る。(パス, mtime, 大きさ) が前と同じなら、読まずに前の結果を返す。

    worktree は、読んだ範囲にある一番新しいものを使う(別の worktree に移れば、そちらに変わる)。
    読んだ範囲(末尾 TAIL_BYTES)に1つも無いときは、
- その会話記録を初めて読むとき: 1回だけ、末尾 TAIL_BYTES_MAX まで広げて探す
        (実際の会話記録は tool の結果や添付で1行が大きく、TAIL_BYTES には数ターン分しか入らない)
- 2回目から: 前に見つけたものを引き継ぐ
    path は会話記録のパス。None なら Claude Code の記録から探す。
    """
    path = transcript_path(session_id) if path is None else path
    if not path:
        return Transcript()
    try:
        st = os.stat(path)
    except OSError:
        return Transcript()
    stamp = (st.st_mtime, st.st_size)
    cached = _TRANSCRIPT_CACHE.get(path)
    if cached is not None and cached[0] == stamp:
        return cached[1]
    try:
        info = scan_transcript(path, st.st_size, read)
        if not info.worktree:
            if cached is not None:
                info.worktree = cached[1].worktree
            elif st.st_size > TAIL_BYTES:
                info.worktree = find_worktree(path, st.st_size, TAIL_BYTES_MAX, read)
    except OSError:
        return cached[1] if cached is not None else Transcript()
    _TRANSCRIPT_CACHE[path] = (stamp, info)
    return info


_TALKED = set()     # 利用者の発言を見つけた会話記録のパス。発言は消えないので、2回目からは読まない


def _user_talk(raw: bytes) -> bool:
    """会話記録の1行が、利用者の発言か。tool の結果、Claude Code が足した文(isMeta)、サブエージェントの行は数えない。"""
    if b'"user"' not in raw:
        return False
    try:
        d = json.loads(raw.decode("utf-8", "replace"))
    except ValueError:
        return False
    if not isinstance(d, dict) or d.get("type") != "user" or d.get("isMeta") or d.get("isSidechain"):
        return False
    message = d.get("message")
    content = message.get("content") if isinstance(message, dict) else None
    if isinstance(content, list):
        return any(isinstance(part, dict) and part.get("type") != "tool_result" for part in content)
    return isinstance(content, str) and bool(content.strip())


def has_talk(session_id: str) -> bool:
    """会話記録に利用者の発言があるか。記録が無ければ偽、あるのに読めなければ真(話している会話を隠さない)。

    最初の発言は記録の先頭の近くにあるので、先頭から見つかるまで読む。
    """
    path = transcript_path(session_id)
    if not path or path in _TALKED:
        return bool(path)
    try:
        with open(path, "rb") as fh:
            found = any(_user_talk(raw) for raw in fh)
    except OSError:
        return True
    if found:
        _TALKED.add(path)
    return found


def worktree_label(worktree: str, cwd: str = "") -> str:
    """worktree の短い表示。<repo>/.claude/worktrees/<name> は、cwd がその repo の中なら <name>、外なら <repo 名>/<name>。

    その形でない文(Note の `worktree:` に名前だけ書かれたときなど)は、そのまま返す。
    """
    text = str(worktree or "").strip()
    m = WORKTREE_RE.search(text)
    if not m:
        return text
    repo, name = os.path.expanduser(m.group(1)), m.group(2)
    if cwd and _inside(normalize_dir(cwd), normalize_dir(repo)):
        return name
    return "%s/%s" % (os.path.basename(repo.rstrip(os.sep)) or repo, name)


def format_tokens(tokens: int) -> str:
    """コンテキスト量の短い表記(44k / 214k / 1.2M)。0 なら空。"""
    if not tokens or tokens <= 0:
        return ""
    if tokens < 1000:
        return str(int(tokens))
    if tokens < 999_500:
        return "%dk" % int(tokens / 1000 + 0.5)
    return "%.1fM" % (tokens / 1_000_000)


def context_tag(row, compact: bool = False) -> str:
    """一覧の行に出す、モデルの頭文字とコンテキスト量(F:214k)。compact か、モデルが分からなければ量だけ。量が 0 なら空。"""
    tokens = format_tokens(row.context_tokens)
    if not tokens:
        return ""
    return tokens if compact or not row.model else "%s:%s" % (row.model[0].upper(), tokens)


WARN_IDLE_SECONDS = 3600          # これ以上返事待ちが続くと、プロンプトキャッシュが切れている
WARN_IDLE_TOKENS = 100_000        # キャッシュが切れた状態で発言すると、これだけの cache_write が起きる
WARN_TOKENS = 200_000             # 稼働に関係なく、肥大化として知らせる量


def context_warning(row, now=None) -> bool:
    """コンテキスト量を警告色で出すか。

    返事待ち(idle)が 1 時間以上で 10 万トークン以上(このまま発言すると大きな cache_write が起きる)、
    または 20 万トークン以上。
    """
    if row is None or row.state == "ended":
        return False
    if row.context_tokens >= WARN_TOKENS:
        return True
    if row.state != "idle" or row.context_tokens < WARN_IDLE_TOKENS or not row.since_ms:
        return False
    return (now if now is not None else time.time()) - row.since_ms / 1000 >= WARN_IDLE_SECONDS


# ---------- Project ----------

OTHER = "(other)"          # どの Project にも入らないセッションのまとまり
SERVERS = "(servers)"      # 登録した server のまとまり。一覧の最後に出す
RECENT_ENDED = 3           # Project ごとに、既定で出す終了済みセッションの数


@dataclass
class Server:
    """Project に登録した server。cwd までが登録の内容で、state から後ろは servers.listing が入れる。"""
    project: str
    name: str
    command: list                               # プログラムと引数
    folder: str                                 # 動かすフォルダの絶対パス
    id: str = ""                                # 動いているペイン(@mw_server)との対応に使う。手で書いた登録では、起動するか直すまで空
    port: object = None                         # 一覧に出すポート番号。登録に無ければ None。実際の待ち受けは調べない
    cwd: str = ""                               # 登録に書いてあるフォルダ。空ならメインフォルダ
    state: str = "stopped"                      # running / stopping(終わるのを待っている)/ stopped
    exit_code: object = None                    # 自分から終わったときの終了コード。ほかは None
    since_ms: int = 0
    pane: str = ""
    pid: int = 0
    keep_running: bool = False                  # 動かしておくもの。自分で止めたものと、まだ起動していないものは偽

    @property
    def title(self) -> str:
        return "%s/%s" % (self.project, self.name)


@dataclass
class Project:
    name: str
    root: str                                   # 正規化した絶対パス
    subdirs: list = field(default_factory=list)
    default_model: str = ""
    description: str = ""
    orchestrator: dict = field(default_factory=dict)
    worker: dict = field(default_factory=dict)
    servers: list = field(default_factory=list)  # Server の並び


def projects_path() -> Path:
    """Project の一覧を書いたファイル。試験では MEME_WORKFLOW_CLAUDE_HOME の中を使う。"""
    home = os.environ.get("MEME_WORKFLOW_CLAUDE_HOME")
    if home:
        return Path(home).expanduser() / "projects.json"
    return Path("~/.config/meme-workflow/projects.json").expanduser()


@functools.lru_cache(maxsize=2048)
def normalize_dir(path: str) -> str:
    """~ を展開し、シンボリックリンクを解決した絶対パス。"""
    try:
        return str(Path(path).expanduser().resolve())
    except (OSError, RuntimeError, ValueError):
        return os.path.abspath(os.path.expanduser(path))


def load_projects(path=None):
    """projects.json を読む。(Project の並び, 警告の並び) を返す。

    ファイルが無ければ空の一覧。壊れていても、root が存在しなくても、例外は出さずに警告にする。
    """
    path = Path(path) if path else projects_path()
    try:
        text = path.read_text(encoding="utf-8")
    except FileNotFoundError:
        return [], []
    except OSError as e:
        return [], ["projects.json: cannot read (%s)" % (e.strerror or e)]
    except ValueError:
        return [], ["projects.json: invalid JSON, ignored"]
    try:
        raw = json.loads(text)
    except ValueError:
        return [], ["projects.json: invalid JSON, ignored"]
    entries = raw.get("projects") if isinstance(raw, dict) else None
    if not isinstance(entries, list):
        return [], ['projects.json: no "projects" list, ignored']
    projects, warnings, seen, ids = [], [], set(), set()
    shared = raw["worker"] if isinstance(raw.get("worker"), dict) else {}      # すべての Project の担当の既定
    for i, e in enumerate(entries):
        if not isinstance(e, dict) or not isinstance(e.get("root"), str) or not e["root"].strip():
            warnings.append("projects.json: entry %d has no root, skipped" % (i + 1))
            continue
        root = normalize_dir(e["root"].strip())
        name = str(e.get("name") or os.path.basename(root) or root).strip()
        if name in seen or name in (OTHER, SERVERS):
            warnings.append('projects.json: duplicate name "%s", skipped' % name)
            continue
        seen.add(name)
        own = e["worker"] if isinstance(e.get("worker"), dict) else {}
        own = {k: v for k, v in own.items() if k != "max_parallel"}     # 親ごとの上限なので、Project では変えられない
        subdirs = e.get("subdirs")
        subdirs = [s.strip() for s in subdirs if isinstance(s, str) and s.strip()] if isinstance(subdirs, list) else []
        if not os.path.isdir(root):
            warnings.append('projects.json: root of "%s" not found: %s' % (name, short_path(root)))
        servers, wrong = read_servers(name, root, e.get("servers"), ids)
        warnings += wrong
        projects.append(Project(name=name, root=root, subdirs=subdirs, servers=servers,
                                orchestrator=e["orchestrator"] if isinstance(e.get("orchestrator"), dict) else {},
                                worker=dict(shared, **own),
                                default_model=str(e.get("default_model") or "").strip(),
                                description=str(e.get("description") or "").strip()))
    return projects, warnings


def common_dir(checkout):
    """checkout がリンク worktree なら、本体の側の git の置き場。違えば None。

    リンク worktree の .git は、本体の側の置き場を指すファイルで、その置き場に commondir がある。
    """
    try:
        text = (Path(checkout) / ".git").read_text(encoding="utf-8", errors="replace")
        folder = Path(checkout) / text.partition("gitdir:")[2].strip()
        return Path(os.path.realpath(folder / (folder / "commondir").read_text(encoding="utf-8").strip()))
    except (OSError, ValueError):
        return None


def main_checkout(checkout) -> str:
    """checkout がリンク worktree なら、本体の checkout のパス。違えば空。"""
    common = common_dir(checkout)
    return "" if common is None else str(common.parent if common.name == ".git" else common)


def is_bare(common) -> bool:
    """git の置き場 common が bare で、本体の checkout が無いか。"""
    for name in ("config", "config.worktree"):      # extensions.worktreeConfig を使うと、後のほうに書かれる
        try:
            if re.search(r"^\s*bare\s*=\s*true\s*$", (common / name).read_text(encoding="utf-8", errors="replace"), re.M | re.I):
                return True
        except OSError:
            pass
    return False


def server_refusal(folder: str) -> str:
    """folder で server を動かせない理由。リンク worktree の中でなければ空。本体の checkout が無い構成でも、断らない。"""
    path = Path(os.path.realpath(folder))
    top = next((p for p in (path, *path.parents) if common_dir(p)), None)
    main = main_checkout(top) if top and not is_bare(common_dir(top)) else ""
    return main and "Servers do not run in a worktree (%s). Use the main checkout: %s" % (folder, main)


SERVER_NAME = re.compile(r"(?!-)[\w.-]+")


def valid_port(port) -> bool:
    return type(port) is int and 1 <= port <= 65535


def read_servers(project: str, root: str, entries, ids: set):
    """Project の `servers` を (Server の並び, 警告の並び) にする。

    ids は、ここまでに読んだ server の id。書き写して重なったものは、id が無いものとして扱う。
    """
    servers, warnings = [], []
    for i, e in enumerate(entries if isinstance(entries, list) else [] if entries is None else [None]):
        name, command, cwd = (e.get(k) for k in ("name", "command", "cwd")) if isinstance(e, dict) else (None,) * 3
        if (not isinstance(name, str) or not SERVER_NAME.fullmatch(name) or not isinstance(command, list) or not command
                or not all(isinstance(a, str) for a in command) or not isinstance(cwd, (str, type(None)))):
            warnings.append('projects.json: server %d of "%s" is invalid, skipped' % (i + 1, project))
        elif any(s.name == name for s in servers):
            warnings.append('projects.json: duplicate server "%s/%s", skipped' % (project, name))
        else:
            id = e["id"] if isinstance(e.get("id"), str) and e["id"] not in ids else ""
            ids.add(id)
            port = e.get("port")
            if port is not None and not valid_port(port):      # 表示だけのものなので、server は飛ばさない
                warnings.append('projects.json: port of server "%s/%s" is not 1-65535, ignored' % (project, name))
                port = None
            server = Server(project, name, command, resolve_subdir(root, cwd) if cwd else root, id, port, cwd or "")
            refusal = server_refusal(server.folder)
            if refusal:      # 起動は servers が断る。動いているものを止めたり、登録を消したりできるよう、行は残す
                warnings.append('projects.json: server "%s": %s' % (server.title, refusal))
            servers.append(server)
    return servers, warnings


# 引用符で囲んだところと、\ を付けた文字
QUOTED = re.compile(r"""\\.|'[^']*'|"(?:\\.|[^"\\])*\"""", re.DOTALL)


def parse_command(text: str) -> list:
    """入力欄に打ち込まれた起動コマンドを、プログラムと引数の並びにする。shlex.join の逆。できないときは ValueError。

    シェルは通さないので、引用符の外に && や | などがあれば、そのまま引数にせずに断る。
    """
    command = shlex.split(text)
    if not command or not command[0]:
        raise ValueError("Enter a command")
    if re.search(r"[&|;<>()]", QUOTED.sub("", text)):
        raise ValueError("Use sh -c '...' for && and pipes")
    return command


def resolve_subdir(root: str, sub: str) -> str:
    """subdirs の1つを絶対パスにする。/ か ~ で始まるものは root の外のディレクトリ、それ以外は root からの相対。"""
    if sub.startswith(("/", "~")):
        return normalize_dir(sub)
    return normalize_dir(os.path.join(root, sub))


def _inside(path: str, base: str) -> bool:
    return path == base or path.startswith(base.rstrip(os.sep) + os.sep)


def outer_dirs(project) -> list:
    """subdirs のうち、root の外にあるディレクトリ(別のリポジトリなど)の絶対パス。これも Project の範囲に入る。"""
    out = []
    for s in project.subdirs:
        path = resolve_subdir(project.root, s)
        if not _inside(path, project.root):
            out.append(path)
    return out


def match_project(cwd: str, projects):
    """cwd が入る Project。無ければ None。

    Project の範囲は、root と、subdirs に書いた root の外のディレクトリ。
    cwd に前方一致するもののうち、一番長いものを持つ Project に入る。
    """
    if not cwd:
        return None
    path = normalize_dir(cwd)
    best, best_len = None, -1
    for p in projects:
        for base in [p.root] + outer_dirs(p):
            if _inside(path, base) and len(base) > best_len:
                best, best_len = p, len(base)
    return best


DESKTOP_DIRS = "~/Documents/Codex"      # Codex Desktop が、フォルダを選ばずに始めた会話ごとに、作業ディレクトリを作る場所


def is_placeless(cwd: str, projects) -> bool:
    """Codex Desktop の会話の cwd から、Project が決まらないか。

    Desktop が作った作業ディレクトリは、ユーザの選んだ場所ではない。ホームを Project にしていると必ずそこに入るが、決まったとはみなさない。
    """
    found = match_project(cwd, projects)
    made = normalize_dir(DESKTOP_DIRS)
    return found is None or (_inside(normalize_dir(cwd), made) and found is match_project(os.path.dirname(made), projects))


def subdir_label(cwd: str, project) -> str:
    """Project の root から見た相対パス。root そのもの、または Project の外なら空。

    subdirs に書いた root の外のディレクトリの中なら、そのディレクトリの名前から始まるパス。
    """
    if project is None or not cwd:
        return ""
    path = normalize_dir(cwd)
    if path == project.root:
        return ""
    if _inside(path, project.root):
        return os.path.relpath(path, project.root)
    for base in outer_dirs(project):
        if _inside(path, base):
            return os.path.normpath(os.path.join(os.path.basename(base), os.path.relpath(path, base)))
    return ""


def project_dirs(project) -> list:
    """新しく作るときに選べるディレクトリ。(表示名, パス) の並び。先頭は root。

    Project の外(OTHER)ではホームディレクトリだけ。
    """
    if project is None:
        return [("~", os.path.expanduser("~"))]
    dirs = [(". (root)", project.root)]
    for s in project.subdirs:
        path = resolve_subdir(project.root, s)
        # root の外のディレクトリは、起動する場所の選択には出さない。Claude Code に --add-dir で渡す(add_dir_args)
        if _inside(path, project.root) and len(dirs) < 9:      # 選ぶキーは 1〜9
            dirs.append((s, path))
    return dirs


def add_dirs(project, cwd: str = "") -> list:
    """Project の範囲(root と、subdirs に書いた root の外のディレクトリ)のうち、起動する場所 cwd が中に入っていないもの。

    cwd が空なら root で起動するものとして扱う。
    """
    if project is None:
        return []
    here = normalize_dir(cwd) if cwd else project.root
    return [d for d in [project.root] + outer_dirs(project) if not _inside(here, d)]


def add_dir_args(project, cwd: str = "", skip=()) -> str:
    """Claude Code に Project の範囲を渡す引数(` --add-dir <dir> ...`)。渡すものが無ければ空。skip にあるものは渡さない。"""
    return "".join(" --add-dir " + shlex.quote(d) for d in add_dirs(project, cwd) if d not in skip)


def untrusted_dirs(dirs) -> list:
    """利用者が Claude Code で信頼していないディレクトリ。渡すと、Claude Code が信頼するかを聞いて起動の途中で止まる。

    信頼は中のディレクトリにも及ぶが、中にある別の git リポジトリには及ばない。
    記録(~/.claude.json)が読めなければ、すべて信頼していないものとして扱う。
    """
    def covers(trusted_dir, path):
        repo = next((str(p) for p in [Path(path), *Path(path).parents] if (p / ".git").exists()), "")
        return _inside(path, trusted_dir) and (not repo or _inside(trusted_dir, repo))
    try:
        projects = json.loads((Path.home() / ".claude.json").read_text(encoding="utf-8"))["projects"]
        trusted = [normalize_dir(k) for k, v in projects.items() if v.get("hasTrustDialogAccepted") is True]
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        trusted = []
    return [d for d in dirs if not any(covers(t, d) for t in trusted)]


def picker_parts(dirs: list) -> list:
    """ディレクトリを選ぶ案内。例: ["[1] . (root)", "[2] lookml"]"""
    return ["[%d] %s" % (i + 1, label) for i, (label, _) in enumerate(dirs)]


def pick_dir(dirs: list, ch) -> str:
    """押されたキー(1〜9)に当たるディレクトリ。当たらなければ空。"""
    if isinstance(ch, str) and len(ch) == 1 and ch in "123456789" and int(ch) <= len(dirs):
        return dirs[int(ch) - 1][1]
    return ""


def tmux_session_name(group: str) -> str:
    """Project の窓を置く tmux セッションの名前(mw-<Project 名>)。tmux は名前に . と : を使えない。"""
    return "mw-" + (re.sub(r"[^\w-]+", "_", group).strip("_") or "project")


PARENT_GUIDE = Path(__file__).resolve().parent / "parent_guide.md"


def guide_args() -> list:
    """対話セッションに、親として動く指示と、親の権限(parent_guard.py)を起動時に渡す引数。

    --append-system-prompt は利用者のシェルの claude 関数が使っていることがあり、重ねると片方が消える。-file 版は両方届く。
    --settings は再開では引き継がれないので、開くたびに渡す。
    """
    return ["--append-system-prompt-file", str(PARENT_GUIDE), "--settings", str(parent_settings())] if PARENT_GUIDE.is_file() else []


def parent_settings() -> Path:
    """親にだけ渡す設定のファイル。起動の行が長くなると打ち込む途中で切れるので、行には入れない。

    名前に中身のハッシュを入れる。別の版の meme-workflow が、開いている親の設定を書き換えないようにするため。
    hook も、その時点の写しを置いて指す。checkout の中のファイルを指すと、それが無いブランチに切り替えたときに、
    開いている親の操作がすべて止まる。
    """
    from . import parent_guard
    return keep_settings("parent", parent_guard.settings)


def worker_settings() -> Path:
    """Claude の担当に渡す設定のファイル。"""
    from . import parent_guard
    return keep_settings("worker", parent_guard.worker_settings)


def keep_settings(role, settings) -> Path:
    """hook の写しを置き、settings(写しのパス) を書いたファイルを返す。"""
    from . import parent_guard, store

    def keep(name, content):
        path = store.state_dir() / (name % hashlib.sha256(content).hexdigest()[:12])
        if not path.is_file() or path.read_bytes() != content:
            path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
            draft = path.with_name("%s.%d" % (path.name, os.getpid()))
            draft.write_bytes(content)
            os.replace(draft, path)
        return path

    guard = keep("parent-guard-%s.py", Path(parent_guard.__file__).read_bytes())
    return keep(role + "-settings-%s.json", json.dumps(settings(guard), ensure_ascii=False, indent=1).encode("utf-8"))


def guide_env() -> dict:
    """指示を起動時に渡したという印(中身のハッシュ)。これがあれば hooks/note-sync.py は同じ指示を出さない。

    新しい会話にだけ付ける。再開では、Claude Code が会話の最初に記録したシステムプロンプトを使い続け、
    引数で渡した指示が届かない。その分は hook が渡す。
    """
    try:
        return {"MEME_WORKFLOW_GUIDE": hashlib.sha256(PARENT_GUIDE.read_bytes()).hexdigest()[:16]}
    except OSError:
        return {}


def claude_command(project, cwd: str = "", model=None, prompt: str = "", session_id: str = "", skip=()) -> str:
    """Project で Claude Code を起動するコマンド。

    model が None なら Project の default_model を使う。文字列なら、それを使う(空なら --model を付けない)。
    Project の範囲のうち、起動する場所 cwd の外にあるディレクトリを --add-dir で渡す(Claude がそこも読み書きできる)。
    prompt は最初の発言として渡す。--add-dir は後ろの引数をいくつでもディレクトリとして取るので、
    prompt はオプションより前に置く。
    session_id があれば、新しい会話をその ID で始める。skip のディレクトリは --add-dir で渡さない。
    """
    if model is None:
        model = project.default_model if project is not None else ""
    return ("".join(k + "=" + v + " " for k, v in guide_env().items())
            + "claude" + (" " + shlex.quote(prompt) if prompt else "")
            + (" --session-id " + shlex.quote(session_id) if session_id else "")
            + "".join(" " + shlex.quote(a) for a in guide_args())
            + (" --model " + shlex.quote(model) if model else "") + add_dir_args(project, cwd, skip))


PRODUCTS = (("claude", "Claude Code"), ("codex", "Codex"))     # n で起動できるもの


def product_parts(default: str) -> list:
    """起動するものを選ぶ案内。例: ["[1] Claude Code (default)", "[2] Codex"]"""
    return ["[%d] %s%s" % (i + 1, label, " (default)" if name == default else "") for i, (name, label) in enumerate(PRODUCTS)]


def pick_product(default: str, ch) -> str:
    """押されたキーに当たるもの。Enter は default。当たらなければ空。"""
    if ch in ("\n", "\r"):
        return default
    return next((name for i, (name, _) in enumerate(PRODUCTS) if ch == str(i + 1)), "")


MODEL_CHOICES = ("fable", "opus", "sonnet")     # f / R で選べるモデル。[1] は Project の既定


def model_parts(project, codex=None) -> list:
    """モデルを選ぶ案内。例: ["[1] default (fable)", "[2] fable", "[3] opus", "[4] sonnet"]

    codex は、Codex の会話のときの (既定のモデル, 選べるモデルの並び)。
    """
    default, names = codex or (project.default_model if project is not None else "", MODEL_CHOICES)
    return ["[1] default (%s)" % (default or ("codex default" if codex else "claude default"))] + [
        "[%d] %s" % (i + 2, name) for i, name in enumerate(names)]


def pick_model(project, ch, codex=None):
    """押されたキーに当たるモデル。(当たったか, --model に渡す値。空なら付けない)。

    1 か Enter は Project の既定(default_model。無ければ Claude Code の既定)。2〜 は MODEL_CHOICES。
    """
    if not isinstance(ch, str) or len(ch) != 1:
        return False, ""
    default, names = codex or (project.default_model if project is not None else "", MODEL_CHOICES)
    if ch in "1\n\r":
        return True, default
    if ch.isdigit() and 2 <= int(ch) <= len(names) + 1:
        return True, names[int(ch) - 2]
    return False, ""


def handoff_cwd(row, project) -> str:
    """f / R で新しいセッションを起動する場所。元のセッションの cwd。分からなければ(無くなっていれば)Project の root。

    Project の外(OTHER)で cwd も分からなければ、ホームディレクトリ。
    """
    if row.cwd and os.path.isdir(row.cwd):
        return row.cwd
    return project.root if project is not None else os.path.expanduser("~")


def handoff_prompt(row, mode: str, transcript=None) -> str:
    """f(fork)/ R(rotate)で起動する新しいセッションに、最初の発言として渡す1行の文。

    Note の中身は埋め込まず、Note のファイルを読ませる(コマンドラインが長くならず、改行や引用符で壊れない)。
    Note が無いセッションでは、分かっていること(会話記録のパス・cwd・worktree)だけを渡す。
    transcript は会話記録のパス。None なら Claude Code の記録から探す。
    """
    sid = row.session_id
    facts = []
    if row.task:
        facts.append("task: #" + row.task)
    if row.worktree:
        facts.append("worktree: " + row.worktree)
    if mode == "rotate":
        head = "前セッション %s の続き(文脈を捨てて入れ替えた新しいセッション)。" % sid
    else:
        head = "前セッション %s から分岐した新しいセッション(元のセッションは別に残っている)。" % sid
    if row.has_note:
        body = ("引き継ぎ元の Note %s を読んで文脈を引き継ぎ、このセッションの Note を作成して、"
                "状況を簡潔に確認してから指示を待ってください。" % note_path(sid))
    else:
        if row.cwd:
            facts.append("cwd: " + row.cwd)
        transcript = transcript_path(sid) if transcript is None else transcript
        body = "前セッションに Note は無い。"
        if transcript:
            body += "必要なときだけ、会話記録 %s の末尾を参照する(全文は読まない)。" % transcript
        body += "このセッションの Note を作成して、指示を待ってください。"
    text = head + body + ("(%s)" % ", ".join(facts) if facts else "")
    return " ".join(text.split())


MOVE_KEYS = "123456789abcdefghijklmnopqrstuvwxyz"   # 移す先の Project を選ぶキー。0 は「上書きを外す」
CLEAR_LABEL = "[0] clear (use cwd)"


def move_parts(projects) -> list:
    """セッションを移す先を選ぶ案内。例: ["[1] hr", "[2] tools", "[0] clear (use cwd)"]"""
    parts = ["[%s] %s" % (MOVE_KEYS[i], p.name) for i, p in enumerate(projects[:len(MOVE_KEYS)])]
    return parts + [CLEAR_LABEL]


def pick_move(projects, ch):
    """押されたキーに当たる移し先。(当たったか, Project 名。上書きを外すなら None)。"""
    if not isinstance(ch, str) or len(ch) != 1:
        return False, None
    if ch == "0":
        return True, None
    i = MOVE_KEYS.find(ch)
    if 0 <= i < len(projects):
        return True, projects[i].name
    return False, None


def assign_project(session_id: str, name, projects, cwd: str = ""):
    """セッションの表示上の所属を Project name にする(Note の `project:` に書く)。name が None なら上書きを外す。

    登録に無い名前なら、何も書かずに ValueError。
    cwd だけで同じ Project に入るなら、`project:` は要らないので消す。
    書いた値(消したなら None)を返す。
    """
    if name:
        if name not in {p.name for p in projects}:
            raise ValueError('unknown project "%s" (not in %s)' % (name, projects_path()))
        home = match_project(cwd, projects)
        if home is not None and home.name == name:
            name = None
    set_note_project(session_id, name or None, cwd)
    return name or None


def input_path(text: str) -> str:
    """画面で打ち込まれたパスを絶対パスにする。/ と ~ で始まらないものは、ホームディレクトリからの相対として扱う。"""
    text = text.strip()
    if not text:
        return ""
    if not text.startswith(("/", "~")):
        text = "~/" + text
    return os.path.expanduser(text)


def complete_dir(text: str):
    """打ち込み途中のパスを、ディレクトリ名で補う。(補った文, 候補の名前の並び) を返す。

    候補が1つならその名前と / まで、複数なら共通する先頭まで補う。候補が無ければ文はそのまま。
    . で始まるディレクトリは、. から打ち込んだときだけ候補にする。
    """
    if text.strip() == "~":
        return "~/", []
    head, sep, prefix = text.rpartition("/")
    if not sep:
        head = "~"
    base = input_path(head + "/") if head else "/"
    try:
        names = sorted(n for n in os.listdir(base)
                       if n.startswith(prefix) and (prefix.startswith(".") or not n.startswith("."))
                       and os.path.isdir(os.path.join(base, n)))
    except OSError:
        return text, []
    if not names:
        return text, []
    if len(names) == 1:
        return head + "/" + names[0] + "/", names
    return head + "/" + os.path.commonprefix(names), names


def tail(text: str, width: int) -> str:
    """表示幅 width に収まるよう、先頭を切って末尾を残す(入力欄で、打っている場所を見せるため)。"""
    if width <= 0:
        return ""
    if text_width(text) <= width:
        return text
    out, used = [], 0
    for c in reversed(text):
        w = char_width(c)
        if used + w > width - 1:
            break
        out.append(c)
        used += w
    return "…" + "".join(reversed(out))


def parse_subdirs(text: str) -> list:
    """入力欄に , で区切って打ち込まれたサブディレクトリの並びにする。重なりは除く。

    root からの相対パス。/ か ~ で始まるものは、root の外のディレクトリ(そのまま残す)。
    """
    out = []
    for part in text.split(","):
        s = part.strip()
        s = (s.rstrip("/") or "/") if s.startswith(("/", "~")) else s.strip("/")
        if s and s not in out:
            out.append(s)
    return out


def complete_subdir(text: str, root: str):
    """, で区切った入力の最後の1つを、root の下のディレクトリ名で補う。(補った文, 候補の名前の並び) を返す。"""
    before, sep, token = text.rpartition(",")
    pad_left = token[:len(token) - len(token.lstrip())]
    done, names = complete_folder(token.lstrip(), root)
    return (before + sep + pad_left + done, names) if names else (text, [])


def complete_folder(text: str, root: str):
    """complete_dir と同じ。/ か ~ で始まらないものは、root の下のディレクトリ名で補う。"""
    if text.startswith(("/", "~")):                 # root の外のディレクトリは、パスとしてそのまま補う
        return complete_dir(text)
    base = root.rstrip("/") + "/"
    done, names = complete_dir(base + text)
    return (done[len(base):], names) if names and done.startswith(base) else (text, [])


def complete_name(text: str, names: list):
    """打ち込み途中の名前を、names のどれかで補う。(補った文, 候補の並び) を返す。複数なら共通する先頭まで。"""
    found = [n for n in names if n.startswith(text.lstrip())]
    return (os.path.commonprefix(found), found) if found else (text, [])


def project_lines(project, children=(), width=None, group: str = OTHER) -> list:
    """PROJECTS の階層で NOTE の場所に出す、Project の設定。project が None なら OTHER か SERVERS(group)。"""
    rows = [c.row for c in children if c.kind != "sub" and c.row is not None]
    active = sum(1 for r in rows if r.state != "ended")
    count = "sessions: %d active, %d ended shown" % (active, len(rows) - active)
    if project is None:
        if group == SERVERS:
            running = sum(c.server.state != "stopped" for c in children)      # 終わるまでは、動いているほうに数える
            return ["# " + SERVERS, "Servers registered in projects.", "",
                    "servers: %d running, %d stopped" % (running, len(children) - running), "", "n: new server"]
        return ["# " + OTHER, "Sessions that belong to no project.", "", count, "", "N: new project"]
    missing = "" if os.path.isdir(project.root) else " (missing)"
    # 一覧はフォルダごとに1行とし、長いパスはスクロール先で全文も読めるようにする。
    full_paths = []

    def folder(label, path, prefix):
        if width and text_width(prefix + path) > width:
            full_paths.extend(["# " + label, path])
            return prefix + tail(path, max(1, width - text_width(prefix)))
        return prefix + path

    main = folder("Primary folder", short_path(project.root) + missing, "  ")
    folders = [folder("Additional folder %d" % i, sub, " %2d  " % i)
               for i, sub in enumerate(project.subdirs, 1)]
    return [
        "# " + project.name,
        "# Primary folder (one required)",
        main,
        "# Additional folders (optional)",
        *(folders or ["  None"]),
        "",
        "Description  " + (project.description or "None"),
        "Model        " + (project.default_model or "Default"),
        count,
        "",
        "e: edit settings   N: new project",
        *full_paths,
    ]


def rename_note_project(old: str, new: str) -> int:
    """Note の `project: old` を `project: new` に書き換える(Project の名前を変えたとき)。書き換えた数を返す。"""
    done = 0
    for f in glob.glob(str(notes_dir() / "*.md")):
        try:
            text = Path(f).read_text(encoding="utf-8")
            if parse_note(text)[0].get("project") != old:
                continue
            Path(f).write_text(note_set_field(text, "project", new), encoding="utf-8")
            done += 1
        except OSError:
            continue
    return done


def entry_name(e) -> str:
    """projects.json の Project 1つの名前。無ければ root のディレクトリ名。"""
    r = e.get("root")
    return str(e.get("name") or (os.path.basename(normalize_dir(r.strip())) if isinstance(r, str) else "")).strip()


def edit_servers(*edits) -> None:
    """projects.json の `servers` を直す。edits は (Project の名前, 並びを受け取って新しい並びを返す関数)。ほかの項目は残す。

    全部できてから1回で書く。途中で ValueError になれば、何も書かない。
    """
    config, raw = projects_path(), None
    for project, change in edits:
        try:
            raw = raw or json.loads(config.read_text(encoding="utf-8"))
            entry = next(e for e in raw["projects"] if isinstance(e, dict) and entry_name(e) == project)
        except (OSError, ValueError, KeyError, TypeError, StopIteration):
            raise ValueError('cannot read project "%s" in %s' % (project, config)) from None
        servers = entry.get("servers", [])
        if not isinstance(servers, list):
            raise ValueError('"servers" of "%s" in %s is not a list; fix it first' % (project, config))
        servers = change(servers)
        if servers:
            entry["servers"] = servers
        else:
            entry.pop("servers", None)
    config.write_text(json.dumps(raw, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")


def named(servers: list, name: str):
    """`servers` の並びのうち、名前が name のもの。無ければ None。"""
    return next((s for s in servers if isinstance(s, dict) and s.get("name") == name), None)


def check_server_name(name: str) -> None:
    if not SERVER_NAME.fullmatch(name):
        raise ValueError('"%s" cannot be used as a server name; use letters, digits, ".", "_" and "-"' % name)


def add_server(project: str, name: str, command: list, cwd: str = "", port=None) -> None:
    """projects.json の Project に server を足す。cwd が空ならメインフォルダで動かす。足せないときは ValueError。"""
    check_server_name(name)
    if not command:
        raise ValueError("put the command after --")
    if cwd and not os.path.isdir(cwd):
        raise ValueError("not a directory: %s" % cwd)
    if port is not None and not valid_port(port):
        raise ValueError("port must be 1-65535")

    def change(servers):
        if named(servers, name):
            raise ValueError('a server named "%s/%s" already exists' % (project, name))
        return servers + [dict(id=str(uuid.uuid4()), name=name, command=list(command),
                               **({"cwd": short_path(cwd)} if cwd else {}), **({"port": port} if port else {}))]
    edit_servers((project, change))


def update_server(old_project: str, old_name: str, project: str, name: str, command: list, cwd: str = "") -> None:
    """登録した server の名前・Project・起動コマンド・フォルダを書き換える。書き換えられないときは ValueError。

    cwd は、そのまま書く。id と、利用者が足したほかの項目は残す。Project を変えなければ、並びの中の位置も変えない。
    """
    check_server_name(name)
    same, taken = project == old_project, []

    def take(servers):
        entry = named(servers, old_name)
        if entry is None:
            raise ValueError('no server named "%s/%s"' % (old_project, old_name))
        taken.append(entry)
        return servers if same else [s for s in servers if s is not entry]

    def place(servers):
        entry, = taken
        if named([s for s in servers if s is not entry], name):
            raise ValueError('a server named "%s/%s" already exists' % (project, name))
        entry.update(name=name, command=list(command))
        if cwd:
            entry["cwd"] = cwd
        elif entry.get("cwd"):
            del entry["cwd"]
        return servers if same else servers + [entry]
    edit_servers((old_project, take), (project, place))


def identify_server(project: str, name: str) -> str:
    """手で書いた登録に id を付けて、その id を返す。"""
    id = str(uuid.uuid4())

    def change(servers):
        entry = named(servers, name)
        if entry is None:
            raise ValueError('no server named "%s/%s"' % (project, name))
        entry["id"] = id
        return servers
    edit_servers((project, change))
    return id


def remove_server(project: str, name: str) -> None:
    edit_servers((project, lambda servers: [s for s in servers if not (isinstance(s, dict) and s.get("name") == name)]))


def update_project(old_name: str, path: str, name: str = "", subdirs=None, default_model: str = "",
                   config=None, description: str = "") -> Project:
    """projects.json の Project old_name の設定を書き換える。書き換えられないときは ValueError。

    名前を変えたときは、Note の `project: 古い名前` も新しい名前に書き換える。
    書いていないほかの項目(利用者が足したもの)は残す。
    """
    config = Path(config) if config else projects_path()
    root = normalize_dir(path)
    if not os.path.isdir(root):
        raise ValueError("not a directory: %s" % path)
    try:
        raw = json.loads(config.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        raise ValueError("%s cannot be read as JSON; fix it first" % config) from None
    if not isinstance(raw, dict) or not isinstance(raw.get("projects"), list):
        raise ValueError('%s has no "projects" list; fix it first' % config)

    entries = [e for e in raw["projects"] if isinstance(e, dict)]
    target = next((e for e in entries if entry_name(e) == old_name), None)
    if target is None:
        raise ValueError('no project named "%s" in %s' % (old_name, config))
    name = name.strip() or os.path.basename(root) or root
    if name in (OTHER, SERVERS):
        raise ValueError('"%s" cannot be used as a project name' % name)
    for e in entries:
        if e is target:
            continue
        if entry_name(e) == name:
            raise ValueError('a project named "%s" already exists' % name)
        if isinstance(e.get("root"), str) and normalize_dir(e["root"].strip()) == root:
            raise ValueError('%s is already registered as "%s"' % (short_path(root), entry_name(e)))
    subdirs = [s for s in (subdirs or []) if s]
    for s in subdirs:
        if not os.path.isdir(resolve_subdir(root, s)):
            raise ValueError("subdir is not a directory: %s" % s)
    default_model, description = default_model.strip(), description.strip()
    target["name"] = name
    target["root"] = short_path(root)
    for key, value in (("description", description), ("subdirs", subdirs), ("default_model", default_model)):
        if value:
            target[key] = value
        else:
            target.pop(key, None)
    config.write_text(json.dumps(raw, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    if name != old_name:
        rename_note_project(old_name, name)
    return Project(name=name, root=root, subdirs=subdirs, default_model=default_model, description=description)


def add_project(path: str, name: str = "", config=None, subdirs=None, default_model: str = "",
                description: str = "") -> Project:
    """projects.json に Project を足す。足せないときは ValueError(理由を英語で持つ)。

    subdirs は、n / s で新しく作るときに選べるディレクトリ(root からの相対パス)。
    """
    config = Path(config) if config else projects_path()
    root = normalize_dir(path)
    if not os.path.isdir(root):
        raise ValueError("not a directory: %s" % path)
    try:
        raw = json.loads(config.read_text(encoding="utf-8"))
    except FileNotFoundError:
        raw = {"version": 1, "projects": []}
    except (OSError, ValueError):
        raise ValueError("%s cannot be read as JSON; fix it first" % config) from None
    if not isinstance(raw, dict) or not isinstance(raw.setdefault("projects", []), list):
        raise ValueError('%s has no "projects" list; fix it first' % config)
    name = name.strip() or os.path.basename(root) or root
    if name in (OTHER, SERVERS):
        raise ValueError('"%s" cannot be used as a project name' % name)
    for e in raw["projects"]:
        if not isinstance(e, dict):
            continue
        if e.get("name") == name:
            raise ValueError('a project named "%s" already exists' % name)
        if isinstance(e.get("root"), str) and normalize_dir(e["root"].strip()) == root:
            raise ValueError('%s is already registered as "%s"' % (short_path(root), e.get("name") or ""))
    subdirs = [s for s in (subdirs or []) if s]
    for s in subdirs:
        if not os.path.isdir(resolve_subdir(root, s)):
            raise ValueError("subdir is not a directory: %s" % s)
    entry = {"name": name, "root": short_path(root)}
    default_model, description = default_model.strip(), description.strip()
    if description:
        entry["description"] = description
    if subdirs:
        entry["subdirs"] = subdirs
    if default_model:
        entry["default_model"] = default_model
    raw["projects"].append(entry)
    raw.setdefault("version", 1)
    config.parent.mkdir(parents=True, exist_ok=True)
    config.write_text(json.dumps(raw, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    return Project(name=name, root=root, subdirs=subdirs, default_model=default_model, description=description)


# ---------- 行 ----------

@dataclass
class Row:
    session_id: str
    state: str            # busy / idle / ended。開いたばかりの Claude Code の親は starting(sessions.dashboard が入れる)
    task: str = ""
    status: str = ""
    purpose: str = ""
    name: str = ""
    cwd: str = ""
    project: str = ""     # Note の `project:`。登録済みの Project の名前なら、cwd より優先してそこに入れる
    project_warning: str = ""   # `project:` が登録に無い名前だったときの、その名前(build_items が入れる。cwd で振り分けた)
    pane: str = ""        # tmux のペイン ID (%41)
    pid: int = 0
    since_ms: int = 0     # 稼働状態が変わった時刻
    has_note: bool = False
    note_text: str = ""
    subagents: list = field(default_factory=list)
    model: str = ""       # 本体モデルの短い名前(fable / opus / sonnet)。会話記録から。稼働中だけ
    context_tokens: int = 0   # 直近のコンテキスト量(トークン数)。会話記録から。稼働中だけ
    worktree: str = ""    # 触っている worktree の短い表示。Note の `worktree:`、無ければ会話記録から
    talked: bool = True   # 利用者の発言がある。claude rc が用意しただけの会話では偽
    waiting: bool = False # 発言待ちで、自分が起動したサブエージェントか Worker(sessions.dashboard が入れる)が動いている
    provider: str = "claude"  # claude / codex。codex の行は codex_threads.load が作る
    desktop: bool = False # Codex Desktop の会話
    launched: str = ""    # cwd から Project の決まらない Codex Desktop の会話が、最後に担当を起動した Project(tui.arrange が入れる)

    @property
    def shown_state(self) -> str:
        """一覧に出す稼働。state は変えない(操作と警告は idle のまま扱う)。"""
        return "waiting" if self.waiting and self.state == "idle" else self.state

    @property
    def title(self) -> str:
        return self.purpose or self.name or self.session_id[:8]


def _pane_id(tmux_field) -> str:
    if not tmux_field:
        return ""
    m = re.search(r"%\d+", str(tmux_field))
    return m.group(0) if m else ""


def build_rows(ended_subagents: bool = False) -> list:
    """稼働中のセッションと、Note だけ残ったセッション。ended_subagents が真なら、後者のサブエージェントも読む。"""
    live = load_live_sessions()
    notes = {}
    for f in glob.glob(str(notes_dir() / "*.md")):
        sid = Path(f).stem
        if not SESSION_ID_RE.match(sid):
            continue
        try:
            notes[sid] = (Path(f).read_text(encoding="utf-8"), os.path.getmtime(f))
        except OSError:
            continue

    rows = []
    for sid, d in live.items():
        row = Row(
            session_id=sid,
            state="busy" if d.get("status") == "busy" else "idle",
            name=str(d.get("name") or ""),
            cwd=str(d.get("cwd") or ""),
            pane=_pane_id(d.get("tmux")),
            pid=int(d.get("pid") or 0),
            since_ms=int(d.get("statusUpdatedAt") or d.get("updatedAt") or 0),
            subagents=load_subagents(sid, int(d.get("startedAt") or 0)),
        )
        # 承認や質問の画面(waiting)は、ユーザの返事が要るので含めない
        row.waiting = d.get("status") in ("idle", "shell") and any(not a.finished for a in row.subagents)
        # promptedAt は最後の発言の時刻。会話記録に書かれる前でも分かるが、claude -p で始めた会話には無い
        row.talked = bool(d.get("promptedAt")) or has_talk(sid)
        info = load_transcript(sid)
        row.model = model_short(info.model)
        row.context_tokens = info.context_tokens
        row.worktree = worktree_label(info.worktree, row.cwd)
        rows.append(row)
    for sid, (text, mtime) in notes.items():
        if sid not in live:
            rows.append(Row(session_id=sid, state="ended", since_ms=int(mtime * 1000),
                            subagents=load_subagents(sid, live=False) if ended_subagents else []))
    for row in rows:
        if row.session_id in notes:
            text = notes[row.session_id][0]
            meta, body = parse_note(text)
            row.has_note = True
            row.note_text = text
            row.task = meta.get("task", "").lstrip("#")
            row.status = meta.get("status", "")
            row.project = meta.get("project", "")
            row.purpose = purpose_of(body)
            if row.state == "ended":
                row.cwd = ended_cwd(row.session_id, meta)
            if meta.get("worktree"):                     # Note に書かれていれば、会話記録より優先する
                row.worktree = worktree_label(meta["worktree"], row.cwd)

    rows.sort(key=row_order)
    return rows


def row_order(row):
    """返事待ち(idle が長い順)→ 作業中と起動中 → 終了(新しい順)"""
    return ({"idle": 0, "busy": 1, "starting": 1, "ended": 2}[row.state],
            -row.since_ms if row.state == "ended" else row.since_ms, row.session_id)


def add_codex(rows: list, found: list, is_codex) -> list:
    """rows に Codex の会話の行 found を差し込む。元の行どうしの並びは変えない。is_codex は、ID が Codex の会話のものか。

    起動中の親だけは、Note だけの行として並べた後に state が変わっている(sessions.dashboard)ので、差し込み直す。
    """
    # Codex の会話の Note は、終了した Claude Code のセッションとして rows に入っている。Note から読んだものを会話の行に移す
    notes = {r.session_id: r for r in rows if r.state == "ended" and is_codex(r.session_id)}
    for row in found:
        note = notes.get(row.session_id)
        if note is not None:
            for name in ("has_note", "note_text", "task", "status", "project", "purpose"):
                setattr(row, name, getattr(note, name))
            row.worktree = note.worktree or row.worktree     # Note に書かれていれば、会話記録より優先する
            if row.state == "ended":
                row.since_ms = note.since_ms
    rows = [r for r in rows if r.session_id not in notes]
    starting = [r for r in rows if r.state == "starting"]
    return list(heapq.merge([r for r in rows if r.state != "starting"], sorted(found + starting, key=row_order), key=row_order))


# ---------- 表示用 ----------

def elapsed(since_ms: int, now=None) -> str:
    if not since_ms:
        return ""
    sec = max(0, int((now if now is not None else time.time()) - since_ms / 1000))
    if sec < 60:
        return "%ds" % sec
    if sec < 3600:
        return "%dm" % (sec // 60)
    if sec < 86400:
        return "%dh" % (sec // 3600)
    return "%dd" % (sec // 86400)


def char_width(ch: str) -> int:
    if unicodedata.combining(ch):
        return 0
    return 2 if unicodedata.east_asian_width(ch) in ("W", "F") else 1


def text_width(text: str) -> int:
    return sum(char_width(c) for c in text)


def clip(text: str, width: int) -> str:
    """表示幅 width に収まるよう切り詰める。"""
    if width <= 0:
        return ""
    if text_width(text) <= width:
        return text
    out, used = [], 0
    for c in text:
        w = char_width(c)
        if used + w > width - 1:
            break
        out.append(c)
        used += w
    return "".join(out) + "…"


def pad(text: str, width: int) -> str:
    text = clip(text, width)
    return text + " " * (width - text_width(text))


def wrap(text: str, width: int) -> list:
    """表示幅で折り返す。"""
    out = []
    for line in text.splitlines() or [""]:
        line = line.replace("\t", "    ")
        if not line:
            out.append("")
            continue
        cur, used = [], 0
        for c in line:
            w = char_width(c)
            if used + w > width and cur:
                out.append("".join(cur))
                cur, used = [], 0
            cur.append(c)
            used += w
        out.append("".join(cur))
    return out


def format_row(row: Row, pane_label: str = "", now=None) -> str:
    task = ("#" + row.task) if row.task else "—"
    state = row.state
    since = "" if row.state == "ended" else elapsed(row.since_ms, now)
    return "%s %s %s %s %s  %s" % (
        pad(task, 6), pad(row.status or "—", 6), pad(state, 5),
        pad(since, 4), pad(pane_label or row.pane, 7), row.title,
    )


# ---------- tmux の作業場所(セッション)とペイン ----------

PANE_FORMAT = "\t".join([
    "#{session_name}", "#{window_index}", "#{pane_index}", "#{pane_id}",
    "#{pane_current_command}", "#{pane_current_path}", "#{session_attached}",
    "#{pane_width}", "#{pane_height}", "#{pane_title}",
])

@dataclass
class TmuxPane:
    session: str
    window: int
    index: int
    pane_id: str
    command: str
    path: str
    attached: bool
    width: int
    height: int
    title: str = ""

    @property
    def label(self) -> str:
        return "%d.%d" % (self.window, self.index)


def parse_panes(text: str) -> list:
    panes = []
    for line in text.splitlines():
        f = line.split("\t")
        if len(f) < 9:
            continue
        try:
            panes.append(TmuxPane(
                session=f[0], window=int(f[1]), index=int(f[2]), pane_id=f[3],
                command=f[4], path=f[5], attached=f[6] not in ("", "0"),
                width=int(f[7]), height=int(f[8]), title="\t".join(f[9:]),
            ))
        except ValueError:
            continue
    return panes


@dataclass
class Item:
    """一覧の1行。kind は project / session(Claude Code か Codex)/ pane(Claude Code の無いペイン)/ sub(担当)/ server。

    sub は、親が何を任せているかを見せるだけの行。選べず、ペインも持たない。

    key は、tmux のペインに1つだけ居る行なら ("pane", ペイン ID)、居ない行(終了済みなど)なら ("session", セッション ID)。
    ペインで後から Claude Code が起動しても、同じ key のまま session の行になる。
    同じペインに稼働中の会話が2つ以上あるとき(claude rc の下の会話)は、その全行を ("session", セッション ID) にする。
    その行にも pane は入れるので、ペインから行を探すときは key ではなく pane を見る。
    """
    kind: str
    key: tuple
    group: str = ""          # 入っている Project の名前。どれにも入らなければ OTHER
    project: object = None   # Project。OTHER では None
    pane: object = None      # TmuxPane。右に借りられるのは、これがある行だけ
    row: object = None       # Row(Claude Code か Codex のセッション)
    sub: object = None       # Task(Worker)か Subagent
    server: object = None    # Server
    tree: str = ""           # 起動したセッションの下に並べるときの枝(「├ 」か「└ 」)
    label: str = ""          # Project の root から見た相対パス(サブディレクトリで動いているとき)

    @property
    def selectable(self) -> bool:
        return self.kind != "sub"


def natural_key(name: str):
    return [int(p) if p.isdigit() else p.lower() for p in re.split(r"(\d+)", name)]


def short_path(path: str) -> str:
    home = os.path.expanduser("~")
    if path == home:
        return "~"
    if path.startswith(home + os.sep):
        return "~" + path[len(home):]
    return path


def dir_name(path: str) -> str:
    """ディレクトリから作業場所の名前を作る。tmux は名前に . と : を使えない。"""
    if not path or os.path.abspath(path) == os.path.expanduser("~"):
        return "home"
    base = os.path.basename(path.rstrip(os.sep)) or "workspace"
    return re.sub(r"[.:\s]", "_", base)


def unique_name(base: str, existing) -> str:
    if base not in existing:
        return base
    n = 2
    while "%s-%d" % (base, n) in existing:
        n += 1
    return "%s-%d" % (base, n)


def drop_silent(rows: list) -> list:
    """同じペインに稼働中の会話が2つ以上あるとき、発言のないものを除く。

    claude rc は、利用者が話す会話のほかに、誰も話していない会話を1つ用意しておく。
    発言のある会話が1つも無ければ、ペインが一覧から消えないように、ID が最小のものを残す。
    """
    shared = {}
    for r in rows:
        if r.state != "ended" and r.pane:
            shared.setdefault(r.pane, []).append(r)
    dropped = set()
    for group in shared.values():
        kept = [r for r in group if r.talked] or [min(group, key=lambda r: r.session_id)]
        dropped |= {r.session_id for r in group} - {r.session_id for r in kept}
    return [r for r in rows if r.session_id not in dropped]


def build_items(panes: list, rows: list, projects=(), keep=None,
                all_ended: bool = False, plain: bool = False, tasks=None, servers=None) -> list:
    """Project ごとに、その中の Claude Code セッションをまとめた行の並び。

    セッションは cwd から Project に振り分ける(match_project)。どれにも入らなければ OTHER。
    Note に `project: <登録済みの名前>` があれば、cwd より優先してその Project に入れる。
    Project の中の並びは、稼働中のセッション → 親が並びに居ない担当 → Claude Code の無いペイン → 終了済み(新しい順)。
    親が居る担当は、親のすぐ下に枝を付けて、1階層で並べる。担当が使ったサブエージェントは出さない。
    同じペインに会話が2つ以上あれば、発言のないものは出さない(drop_silent)。
    Codex の会話も同じ。ただし cwd から Project の決まらない Codex Desktop の会話は、最後に担当を起動した Project に入れる。

    keep       : {ペイン ID: Project 名}。Claude Code が無くても、その Project の行として出すペイン
                 (管理画面で作ったばかりの窓。claude が起動するまでの間も選んだままにするため)
    all_ended  : 偽なら、終了済みは Project ごとに直近 RECENT_ENDED 件だけ出し、終わったサブエージェントは出さない
    plain      : 真なら、keep に無い Claude Code の無いペイン(シェルやサーバー)も出す
    tasks      : {Worker のペイン ID: Task}。このペインと、そこで動いている会話は、セッションとしては出さない
    servers    : 登録した Server の並び。最後に SERVERS としてまとめる。空でも見出しは出す(n の行き先)。None なら出さない。
                 そのペインは、plain が真でも別の行にしない
    """
    keep, tasks = keep or {}, tasks or {}
    rows = drop_silent(rows)
    by_id = {p.pane_id: p for p in panes}
    by_name = {p.name: p for p in projects}
    children = {p.name: [] for p in projects}
    children[OTHER] = []

    def group_of(path):
        p = match_project(path, projects)
        return p.name if p is not None else OTHER

    def row_group(row):
        # Note の `project:` が登録済みの Project を指していれば、cwd より優先する
        # (ホームディレクトリで起動したセッションを、後から Project に入れるため)
        # 登録に無い名前なら cwd で決め、その名前を row.project_warning に残す(画面で知らせるため)
        known = row.project in by_name
        row.project_warning = "" if known or not row.project else row.project
        return row.project if known else row.launched if row.launched in by_name else group_of(row.cwd)

    sharing = Counter(r.pane for r in rows if r.state != "ended")      # ペイン ID → そこに居る稼働中の会話の数

    def session_item(row, name, pane=None):
        alone = pane is not None and sharing[pane.pane_id] == 1
        key = ("pane", pane.pane_id) if alone else ("session", row.session_id)
        return Item("session", key, group=name, project=by_name.get(name), pane=pane, row=row,
                    label=subdir_label(row.cwd, by_name.get(name)))

    def task_group(task):
        return task.project if task.project in children else OTHER

    def block(item, subagents):
        """[行, そのサブエージェントの行, …]"""
        owner = item.row.session_id if item.row is not None else item.key[1]
        shown = [s for s in subagents if all_ended or not s.finished]
        return [item] + [Item("sub", ("sub", owner, j), group=item.group, sub=s) for j, s in enumerate(shown)]

    session_panes = set()
    working = {}                                 # Worker のペイン ID → そこで動いている会話
    for r in rows:
        if r.state == "ended":
            continue
        if r.pane in tasks:
            working[r.pane] = r
            continue
        pane = by_id.get(r.pane)
        if pane is not None:
            session_panes.add(pane.pane_id)
        name = row_group(r)
        children[name].append(block(session_item(r, name, pane), r.subagents))

    served = {s.pane for s in servers or ()}
    plain_blocks = []
    for p in sorted(panes, key=lambda p: (natural_key(p.session), p.window, p.index)):
        if p.pane_id in session_panes or p.pane_id in tasks or p.pane_id in served:
            continue
        name = keep.get(p.pane_id)
        if name is None:
            if not plain:
                continue
            name = group_of(p.path)
        elif name not in children:
            name = OTHER
        plain_blocks.append([Item("pane", ("pane", p.pane_id), group=name, project=by_name.get(name),
                                  pane=p, label=subdir_label(p.path, by_name.get(name)))])

    ended = {}
    for r in rows:                               # 終了済みは build_rows が新しい順に並べている
        if r.state != "ended":
            continue
        name = row_group(r)
        ended.setdefault(name, [])
        if all_ended or len(ended[name]) < RECENT_ENDED:
            ended[name].append(block(session_item(r, name), r.subagents))

    under = {}                                   # (Project, 会話の ID) → その下に並べる担当
    for name in children:
        under.update({(name, b[0].row.session_id): [] for b in children[name] + ended.get(name, [])})
    for pane_id, task in tasks.items():
        name = task_group(task)
        under.get((name, task.parent), children[name]).append(
            [Item("sub", ("sub", pane_id), group=name, sub=task, row=working.get(pane_id))])
    for made in plain_blocks:
        children[made[0].group].append(made)

    items = []
    for name in [p.name for p in projects] + [OTHER]:
        blocks = children[name] + ended.get(name, [])
        if name == OTHER and projects and not blocks:
            continue                             # Project が1つも無いときは、空でも OTHER を出す(n の行き先)
        items.append(Item("project", ("project", name), group=name, project=by_name.get(name)))
        for head, *subs in blocks:
            if head.kind == "session":
                subs = [made[0] for made in under[(name, head.row.session_id)]] + subs
            for sub in subs:
                sub.tree = "└ " if sub is subs[-1] else "├ "
            items += [head] + subs
    if servers is not None:
        items.append(Item("project", ("project", SERVERS), group=SERVERS))
        items += [Item("server", ("server", s.title), group=SERVERS, pane=by_id.get(s.pane), server=s) for s in servers]
    return items


def workspace_dir(members: list, rows: list) -> str:
    """作業場所のディレクトリ。Claude Code のペインがあればその場所、無ければ最初のペイン。"""
    claude = {r.pane for r in rows if r.state != "ended" and r.pane}
    for p in members:
        if p.pane_id in claude:
            return p.path
    return members[0].path if members else ""


INDENT = {"project": 1, "pane": 3, "session": 3, "sub": 3, "server": 3}


def indent_of(item: Item) -> int:
    return INDENT[item.kind]


def worktree_suffix(label: str, worktree: str) -> str:
    """題名の後ろに付ける、触っている worktree(` [wt:名前]`)。無ければ空。

    題名の後ろに置くのは、幅が足りないときに題名ではなくこちらが先に切れるようにするため。
    サブディレクトリの表示(label)がその worktree そのものを指しているときは、重ねて出さない。
    """
    if not worktree or worktree == label or os.path.basename(label) == os.path.basename(worktree):
        return ""
    # 長いときは先頭を切る(別のリポジトリの worktree は <repo 名>/<名前>。区別が付くのは後ろの名前)
    return " [wt:%s]" % tail(worktree, 24)


def state_text(state: str, since: str) -> str:
    """稼働と経過。経過は右に揃える。"""
    return "%s %s" % (state.ljust(5), since.rjust(3))


def right_segments(row, now=None, room=None) -> list:
    """セッションの行の右端に寄せる文を、(文, 種類) の並びで返す。種類は tags / context / state。

    tags は Task とステータス、context はモデルの頭文字とコンテキスト量(F:214k)、state は稼働と経過。
    room(右端に使える桁数)に収まらないときは、context を量だけ(214k)にする。
    waiting は idle より長いので、それでも収まらなければ tags を省いて稼働を残す。
    """
    # Note の task: / status: に長い文が書かれていても、右端の表示は短く保つ(題名を押し出さない)
    tags = " ".join(t for t in (clip("#" + row.task, 7) if row.task else "", clip(row.status, 6)) if t)
    since = "" if row.state == "ended" else elapsed(row.since_ms, now)
    state = state_text(row.shown_state, since)

    def build(compact):
        context = "" if row.state == "ended" else context_tag(row, compact)
        return [(t, k) for t, k in ((tags, "tags"), (context, "context"), (state, "state")) if t]

    parts = build(False)
    if room is not None and text_width(join_segments(parts)) > room:
        parts = build(True)
        if row.shown_state == "waiting" and text_width(join_segments(parts)) > room:
            parts = [p for p in parts if p[1] != "tags"]
    return parts


def join_segments(parts: list) -> str:
    return "  ".join(t for t, _ in parts)


def item_parts(item: Item, now=None, room=None):
    """行の左側の文と、右端に寄せる文(Task・ステータス・コンテキスト量・稼働・経過)。

    サブディレクトリで動いている行は、左の先頭に [lookml] のように相対パスを付ける。
    worktree を触っている行は、題名の後ろに [wt:名前] を付ける。
    """
    if item.kind == "project":
        return item.group, ""
    if item.kind == "sub":
        return item.sub.title, item.sub.state
    if item.kind == "server":
        s = item.server
        state = s.state if s.exit_code is None else "%s (exit %d)" % (s.state, s.exit_code)
        right = state_text(state, elapsed(s.since_ms, now))
        with_port = ":%s  %s" % (s.port, right)
        # 収まらないときは、ポートのほうを省いて、状態と経過を残す
        return s.title, with_port if s.port and (room is None or text_width(with_port) <= room) else right
    row = item.row
    where = ("[%s] " % item.label) if item.label else ""
    if row is None:
        return "%s%s  %s" % (where, item.pane.command, short_path(item.pane.path)), ""
    return (where + row.title + worktree_suffix(item.label, row.worktree),
            join_segments(right_segments(row, now, room)))


def format_item(item: Item, now=None) -> str:
    """1行のテキスト(list 出力用)。"""
    left, right = item_parts(item, now)
    return " " * indent_of(item) + item.tree + left + ("  " + right.rstrip() if right else "")


def adopt_plan(panes: list, rows: list) -> list:
    """番号だけの名前の作業場所に、ディレクトリから付けた名前を割り当てる。(旧名, 新名) の並び。"""
    groups = {}
    for p in panes:
        groups.setdefault(p.session, []).append(p)
    names = set(groups)
    plan = []
    for old in sorted(groups, key=natural_key):
        if not old.isdigit():
            continue
        members = sorted(groups[old], key=lambda p: (p.window, p.index))
        new = unique_name(dir_name(workspace_dir(members, rows)), names)
        names.add(new)
        plan.append((old, new))
    return plan


# ---------- Project ごとのまとまり ----------

def group_items(items: list) -> list:
    """(Project の行, その中の行の並び) の並びにする。"""
    groups = []
    for item in items:
        if item.kind == "project":
            groups.append((item, []))
        elif groups:
            groups[-1][1].append(item)
    return groups


def default_child(children: list):
    """Project を選んだときに最初に指す行。Claude Code のセッションがあればそれ、無ければ最初の行。"""
    for c in children:
        if c.kind != "sub" and c.row is not None:
            return c
    for c in children:
        if c.kind != "sub":
            return c
    return None


def project_summary(children: list, now=None):
    """Project の行の右端に出す要約と、その元になったセッション。稼働中のセッションだけを数える。

    返事待ち(idle)が一番長いものを優先し、無ければ作業中、それも無ければ Worker かサブエージェントを待っているもの(waiting)。
    稼働中のセッションが複数あれば、残りの数を +N で付ける。
    Worker の会話は、稼働中のセッションが無いときだけ数える。
    server のまとまりでは、止まっている数。
    """
    stopped = sum(c.kind == "server" and c.server.state == "stopped" for c in children)
    if stopped:
        return "%d stopped" % stopped, None
    live = [c for c in children if c.row is not None and c.row.state != "ended"]
    rows = [c.row for c in live if c.kind != "sub"] or [c.row for c in live]
    if not rows:
        return "", None
    order = {"idle": 0, "busy": 1}
    row = sorted(rows, key=lambda r: (order.get(r.shown_state, 2), r.since_ms))[0]
    text = state_text(row.shown_state, elapsed(row.since_ms, now))
    if len(rows) > 1:
        text = "+%d  %s" % (len(rows) - 1, text)
    return text, row


def session_name(text: str) -> str:
    """入力された文字列を tmux のセッション名として使える形にする。"""
    return re.sub(r"[.:\s]+", "_", text.strip())


# ---------- 管理用のセッション ----------

def home_view(panes: list, manager: str, borrowed: str = "", placeholder: str = "") -> list:
    """管理用のセッションのペインを除き、右下に借りているペインを元の場所にあるものとして並べる。

    借りている間は、置き場のペイン(placeholder)が借りたペインの元の場所に居る。
    """
    slot = next((p for p in panes if p.pane_id == placeholder), None) if placeholder else None
    out = []
    for p in panes:
        if placeholder and p.pane_id == placeholder:
            continue
        if borrowed and p.pane_id == borrowed and slot is not None and slot.session != manager:
            p = replace(p, session=slot.session, window=slot.window, index=slot.index,
                        attached=slot.attached)
        if p.session == manager:
            continue
        out.append(p)
    return out


def list_width(window_width: int) -> int:
    """左のペイン(LIST と NOTE)の幅。画面の 1/4、44〜72 桁。残りは右のセッションに使う。"""
    return max(44, min(72, window_width // 4))


def split_heights(body_h: int):
    """左のペインの本体(下のキーの案内を除いた行数)を、LIST 45% : 区切り線 1 行 : NOTE 55% に分ける。

    (LIST の行数, NOTE の行数) を返す。
    """
    avail = max(2, body_h - 1)
    list_h = min(max(3, avail * 45 // 100), avail - 1)
    return list_h, max(1, avail - list_h)


def note_body(text: str) -> str:
    """Note の本文。冒頭の項目(--- で囲まれた部分)と、本文の先頭の空行を除く。"""
    lines = parse_note(text)[1].splitlines()
    while lines and not lines[0].strip():
        lines.pop(0)
    return "\n".join(lines)


def context_label(row) -> str:
    """NOTE の区切り線に出す、本体モデルとコンテキスト量(fable 214k)。どちらも無ければ空。"""
    if row is None or row.state == "ended":
        return ""
    return " ".join(t for t in (row.model, format_tokens(row.context_tokens)) if t)


def scroll_position(top: int, shown: int, total: int) -> str:
    """NOTE が枠に収まらないときの行の位置(例: 1-25/48)。収まっていれば空。"""
    if total <= shown or shown <= 0:
        return ""
    return "%d-%d/%d" % (top + 1, min(total, top + shown), total)


def note_rule(width: int, task: str = "", status: str = "", position: str = "", unknown: str = "",
              title: str = "NOTE", context: str = "", worktree: str = "") -> str:
    """LIST と NOTE の間の区切り線。Task 番号・ステータス・行の位置をこの1行に入れる。

    worktree は触っている worktree、context は本体モデルとコンテキスト量(fable 214k)。幅に余りがあれば、この順に出す
    (コンテキスト量は一覧の行にも出ているので、worktree を先にする)。
    unknown は、Note の `project:` に書かれていた登録に無い名前。幅に余りがあれば (unknown project: 名前) と出す。
    """
    head = "─ " + title
    for tag in (clip("#" + task, 7) if task else "", clip(status, 6)):
        if tag:
            head += "  " + tag
    end = (" " + position + " ─") if position else ""
    if worktree:
        room = width - text_width(head) - text_width(end) - 4
        if room >= 8:
            head += "  wt:" + tail(worktree, room - 3)      # 収まらないときは先頭を切って、後ろの名前を残す
    if context and width - text_width(head) - text_width(end) - 4 >= text_width(context):
        head += "  " + context
    if unknown:
        room = width - text_width(head) - text_width(end) - 4
        if room >= 10:
            head += "  " + clip("(unknown project: %s)" % unknown, room)
    head += " "
    fill = width - text_width(head) - text_width(end)
    return clip(head + "─" * max(0, fill) + end, width)


def pack(parts, width: int) -> list:
    """短い文の並びを、幅に収まるだけ1行に詰めて、行の並びにする。"""
    lines, cur = [], ""
    for part in parts:
        trial = part if not cur else cur + "   " + part
        if cur and text_width(trial) > width:
            lines.append(cur)
            cur = part
        else:
            cur = trial
    if cur:
        lines.append(cur)
    return lines
