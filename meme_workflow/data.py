"""セッション記録・目的の md・サブエージェント記録を読み、一覧の行にまとめる。"""
from __future__ import annotations

import functools
import glob
import json
import os
import re
import shlex
import time
import unicodedata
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


@dataclass
class Subagent:
    label: str
    description: str
    finished: bool
    mtime: float


def load_subagents(session_id: str, recent_finished: int = 3) -> list:
    """動いているものすべてと、直近に終わったものを古い順に返す。"""
    pattern = str(claude_home() / "projects" / "*" / session_id / "subagents" / "agent-*.meta.json")
    items = []
    for f in glob.glob(pattern):
        try:
            with open(f, encoding="utf-8") as fh:
                d = json.load(fh)
            mtime = os.path.getmtime(f)
        except (OSError, ValueError):
            continue
        items.append(Subagent(
            label=str(d.get("name") or d.get("agentType") or "agent"),
            description=str(d.get("description") or ""),
            finished=bool(d.get("finished")),
            mtime=mtime,
        ))
    items.sort(key=lambda a: a.mtime)
    running = [a for a in items if not a.finished]
    done = [a for a in items if a.finished][-recent_finished:] if recent_finished else []
    return sorted(running + done, key=lambda a: a.mtime)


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


# ---------- Project ----------

OTHER = "(other)"          # どの Project にも入らないセッションのまとまり
RECENT_ENDED = 3           # Project ごとに、既定で出す終了済みセッションの数


@dataclass
class Project:
    name: str
    root: str                                   # 正規化した絶対パス
    subdirs: list = field(default_factory=list)
    default_model: str = ""
    description: str = ""
    orchestrator: dict = field(default_factory=dict)
    worker: dict = field(default_factory=dict)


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
    projects, warnings, seen = [], [], set()
    for i, e in enumerate(entries):
        if not isinstance(e, dict) or not isinstance(e.get("root"), str) or not e["root"].strip():
            warnings.append("projects.json: entry %d has no root, skipped" % (i + 1))
            continue
        root = normalize_dir(e["root"].strip())
        name = str(e.get("name") or os.path.basename(root) or root).strip()
        if name in seen or name == OTHER:
            warnings.append('projects.json: duplicate name "%s", skipped' % name)
            continue
        seen.add(name)
        subdirs = e.get("subdirs")
        subdirs = [s.strip() for s in subdirs if isinstance(s, str) and s.strip()] if isinstance(subdirs, list) else []
        if not os.path.isdir(root):
            warnings.append('projects.json: root of "%s" not found: %s' % (name, short_path(root)))
        projects.append(Project(name=name, root=root, subdirs=subdirs,
                                orchestrator=e["orchestrator"] if isinstance(e.get("orchestrator"), dict) else {},
                                worker=e["worker"] if isinstance(e.get("worker"), dict) else {},
                                default_model=str(e.get("default_model") or "").strip(),
                                description=str(e.get("description") or "").strip()))
    return projects, warnings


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


def add_dir_args(project, cwd: str = "") -> str:
    """Claude Code に Project の範囲を渡す引数(` --add-dir <dir> ...`)。渡すものが無ければ空。

    Project の範囲(root と、subdirs に書いた root の外のディレクトリ)のうち、
    起動する場所 cwd が中に入っていないものを渡す。cwd が空なら root で起動するものとして扱う。
    """
    if project is None:
        return ""
    here = normalize_dir(cwd) if cwd else project.root
    dirs = [d for d in [project.root] + outer_dirs(project) if not _inside(here, d)]
    return "".join(" --add-dir " + shlex.quote(d) for d in dirs)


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


def claude_command(project, cwd: str = "") -> str:
    """Project で Claude Code を起動するコマンド。

    default_model があれば --model を付ける。
    Project の範囲のうち、起動する場所 cwd の外にあるディレクトリを --add-dir で渡す(Claude がそこも読み書きできる)。
    """
    model = project.default_model if project is not None else ""
    return "claude" + (" --model " + shlex.quote(model) if model else "") + add_dir_args(project, cwd)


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
    if token.lstrip().startswith(("/", "~")):       # root の外のディレクトリは、パスとしてそのまま補う
        done, names = complete_dir(token.lstrip())
        return (before + sep + pad_left + done, names) if names else (text, [])
    base = root.rstrip("/") + "/"
    done, names = complete_dir(base + token.lstrip())
    if not names or not done.startswith(base):
        return text, []
    return before + sep + pad_left + done[len(base):], names


def project_lines(project, children=(), width=None) -> list:
    """PROJECTS の階層で NOTE の場所に出す、Project の設定。project が None なら OTHER。"""
    rows = [c.row for c in children if c.kind != "sub" and c.row is not None]
    active = sum(1 for r in rows if r.state != "ended")
    count = "sessions: %d active, %d ended shown" % (active, len(rows) - active)
    if project is None:
        return ["# " + OTHER, "Sessions that belong to no project.", "", count, "", "N: new project"]
    missing = "" if os.path.isdir(project.root) else "（見つかりません）"
    # 一覧はフォルダごとに1行とし、長いパスはスクロール先で全文も読めるようにする。
    full_paths = []

    def folder(label, path, prefix):
        if width and text_width(prefix + path) > width:
            full_paths.extend(["# " + label, path])
            return prefix + tail(path, max(1, width - text_width(prefix)))
        return prefix + path

    main = folder("メインフォルダ", short_path(project.root) + missing, "  ")
    folders = [folder("サブフォルダ %d" % i, sub, " %2d  " % i)
               for i, sub in enumerate(project.subdirs, 1)]
    return [
        "# " + project.name,
        "# メインフォルダ（必須・1つ）",
        main,
        "# サブフォルダ（任意・複数）",
        *(folders or ["  なし"]),
        "",
        "説明    " + (project.description or "なし"),
        "モデル  " + (project.default_model or "指定なし"),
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

    def entry_name(e):
        r = e.get("root")
        return str(e.get("name") or (os.path.basename(normalize_dir(r.strip())) if isinstance(r, str) else "")).strip()

    entries = [e for e in raw["projects"] if isinstance(e, dict)]
    target = next((e for e in entries if entry_name(e) == old_name), None)
    if target is None:
        raise ValueError('no project named "%s" in %s' % (old_name, config))
    name = name.strip() or os.path.basename(root) or root
    if name == OTHER:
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
    if name == OTHER:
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
    state: str            # busy / idle / ended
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

    @property
    def title(self) -> str:
        return self.purpose or self.name or self.session_id[:8]


def _pane_id(tmux_field) -> str:
    if not tmux_field:
        return ""
    m = re.search(r"%\d+", str(tmux_field))
    return m.group(0) if m else ""


def build_rows() -> list:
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
            subagents=load_subagents(sid),
        )
        rows.append(row)
    for sid, (text, mtime) in notes.items():
        if sid not in live:
            rows.append(Row(session_id=sid, state="ended", since_ms=int(mtime * 1000)))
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

    # 返事待ち(idle が長い順)→ 作業中 → 終了(新しい順)
    order = {"idle": 0, "busy": 1, "ended": 2}
    rows.sort(key=lambda r: (
        order[r.state],
        -r.since_ms if r.state == "ended" else r.since_ms,
        r.session_id,
    ))
    return rows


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


def format_subagent(sub: Subagent, last: bool) -> str:
    return "  %s %s  %s%s" % ("└" if last else "├", sub.label, sub.description,
                              "  ✓" if sub.finished else "")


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
    """一覧の1行。kind は project / session(Claude Code)/ pane(Claude Code の無いペイン)/ sub。

    key は、tmux のペインに居る行なら ("pane", ペイン ID)、居ない行(終了済みなど)なら ("session", セッション ID)。
    ペインで後から Claude Code が起動しても、同じ key のまま session の行になる。
    """
    kind: str
    key: tuple
    group: str = ""          # 入っている Project の名前。どれにも入らなければ OTHER
    project: object = None   # Project。OTHER では None
    pane: object = None      # TmuxPane。右に借りられるのは、これがある行だけ
    row: object = None       # Row(Claude Code のセッション)
    sub: object = None       # Subagent
    last: bool = False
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


def build_items(panes: list, rows: list, projects=(), keep=None,
                all_ended: bool = False, plain: bool = False) -> list:
    """Project ごとに、その中の Claude Code セッションをまとめた行の並び。

    セッションは cwd から Project に振り分ける(match_project)。どれにも入らなければ OTHER。
    Note に `project: <登録済みの名前>` があれば、cwd より優先してその Project に入れる。
    Project の中の並びは、稼働中のセッション → Claude Code の無いペイン → 終了済み(新しい順)。

    keep       : {ペイン ID: Project 名}。Claude Code が無くても、その Project の行として出すペイン
                 (管理画面で作ったばかりの窓。claude が起動するまでの間も選んだままにするため)
    all_ended  : 偽なら、終了済みは Project ごとに直近 RECENT_ENDED 件だけ出す
    plain      : 真なら、keep に無い Claude Code の無いペイン(シェルやサーバー)も出す
    """
    keep = keep or {}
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
        return row.project if known else group_of(row.cwd)

    def session_item(row, name, pane=None):
        key = ("pane", pane.pane_id) if pane is not None else ("session", row.session_id)
        return Item("session", key, group=name, project=by_name.get(name), pane=pane, row=row,
                    label=subdir_label(row.cwd, by_name.get(name)))

    claude_panes = set()
    for r in rows:
        if r.state == "ended":
            continue
        name = row_group(r)
        pane = by_id.get(r.pane)
        if pane is not None:
            claude_panes.add(pane.pane_id)
        children[name].append(session_item(r, name, pane))
        for j, sub in enumerate(r.subagents):
            children[name].append(Item("sub", ("sub", r.session_id, j), group=name, sub=sub,
                                       last=j == len(r.subagents) - 1))

    for p in sorted(panes, key=lambda p: (natural_key(p.session), p.window, p.index)):
        if p.pane_id in claude_panes:
            continue
        name = keep.get(p.pane_id)
        if name is None:
            if not plain:
                continue
            name = group_of(p.path)
        elif name not in children:
            name = OTHER
        children[name].append(Item("pane", ("pane", p.pane_id), group=name, project=by_name.get(name),
                                   pane=p, label=subdir_label(p.path, by_name.get(name))))

    shown = {}
    for r in rows:                               # 終了済みは build_rows が新しい順に並べている
        if r.state != "ended":
            continue
        name = row_group(r)
        shown[name] = shown.get(name, 0) + 1
        if all_ended or shown[name] <= RECENT_ENDED:
            children[name].append(session_item(r, name))

    items = []
    for name in [p.name for p in projects] + [OTHER]:
        if name == OTHER and projects and not children[OTHER]:
            continue                             # Project が1つも無いときは、空でも OTHER を出す(n の行き先)
        items.append(Item("project", ("project", name), group=name, project=by_name.get(name)))
        items.extend(children[name])
    return items


def workspace_dir(members: list, rows: list) -> str:
    """作業場所のディレクトリ。Claude Code のペインがあればその場所、無ければ最初のペイン。"""
    claude = {r.pane for r in rows if r.state != "ended" and r.pane}
    for p in members:
        if p.pane_id in claude:
            return p.path
    return members[0].path if members else ""


INDENT = {"project": 1, "pane": 3, "session": 3, "sub": 5}


def item_parts(item: Item, now=None):
    """行の左側の文と、右端に寄せる文(Task・ステータス・稼働・経過)。

    サブディレクトリで動いている行は、左の先頭に [lookml] のように相対パスを付ける。
    """
    if item.kind == "project":
        return item.group, ""
    if item.kind == "sub":
        return format_subagent(item.sub, item.last).strip(), ""
    row = item.row
    where = ("[%s] " % item.label) if item.label else ""
    if row is None:
        return "%s%s  %s" % (where, item.pane.command, short_path(item.pane.path)), ""
    # Note の task: / status: に長い文が書かれていても、右端の表示は短く保つ(題名を押し出さない)
    tags = " ".join(t for t in (clip("#" + row.task, 7) if row.task else "", clip(row.status, 6)) if t)
    since = "" if row.state == "ended" else elapsed(row.since_ms, now)
    tail = "%s %s" % (pad(row.state, 5), " " * (3 - text_width(since)) + since)
    return where + row.title, (tags + "  " + tail) if tags else tail


def format_item(item: Item, now=None) -> str:
    """1行のテキスト(list 出力用)。"""
    left, right = item_parts(item, now)
    return " " * INDENT[item.kind] + left + ("  " + right.rstrip() if right else "")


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

    返事待ち(idle)が一番長いものを優先し、無ければ作業中。
    稼働中のセッションが複数あれば、残りの数を +N で付ける。
    """
    rows = [c.row for c in children if c.kind != "sub" and c.row is not None and c.row.state != "ended"]
    if not rows:
        return "", None
    order = {"idle": 0, "busy": 1}
    row = sorted(rows, key=lambda r: (order.get(r.state, 2), r.since_ms))[0]
    since = elapsed(row.since_ms, now)
    text = "%s %s" % (pad(row.state, 5), " " * (3 - text_width(since)) + since)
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


def scroll_position(top: int, shown: int, total: int) -> str:
    """NOTE が枠に収まらないときの行の位置(例: 1-25/48)。収まっていれば空。"""
    if total <= shown or shown <= 0:
        return ""
    return "%d-%d/%d" % (top + 1, min(total, top + shown), total)


def note_rule(width: int, task: str = "", status: str = "", position: str = "", unknown: str = "",
              title: str = "NOTE") -> str:
    """LIST と NOTE の間の区切り線。Task 番号・ステータス・行の位置をこの1行に入れる。

    unknown は、Note の `project:` に書かれていた登録に無い名前。幅に余りがあれば (unknown project: 名前) と出す。
    """
    head = "─ " + title
    for tag in (clip("#" + task, 7) if task else "", clip(status, 6)):
        if tag:
            head += "  " + tag
    tail = (" " + position + " ─") if position else ""
    if unknown:
        room = width - text_width(head) - text_width(tail) - 4
        if room >= 10:
            head += "  " + clip("(unknown project: %s)" % unknown, room)
    head += " "
    fill = width - text_width(head) - text_width(tail)
    return clip(head + "─" * max(0, fill) + tail, width)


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
