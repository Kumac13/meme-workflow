"""担当が使った worktree を、使っていたセッションが全部終わったら消し、再開したら元に戻す。watch.py が裏で呼ぶ。

消す前に、git だけでは戻せないものを状態の保存先(worktrees/ID)へ写す。
  files/  変更・未追跡・ignored のファイル(中身を見て作り直せると分かるもの、__pycache__ や venv などは除く)
  git/    worktree の側の git の置き場(index、rebase や merge の途中の状態、reflog)
HEAD の commit と、index にしか無い内容は、refs/meme-workflow/saved/ID に残す。後でブランチが消されても戻せる。

手順は、保存 → 隣の名前へ移す → 使っているプロセスが無く、保存したものと同じかを、もう一度確かめる → 消す。
移した後はパスを使う書き込みが入らず、中を作業フォルダにしているか、ファイルを開いているプロセスは確かめで見つかる。
使われているか、同じでなければ、元の名前に戻して残す。途中で落ちたら、次に recover が片付ける。
ブランチと PR は残す。

担当の起動・再開とは、worktree ごとのロック(checkout_lock)で互いに守る。取る順は「worktree のロック → DB」だけ。
"""
import fcntl
import hashlib
import json
import os
import re
import shutil
import sqlite3
import stat
import subprocess
import tempfile
import time
import unicodedata
import uuid
from contextlib import contextmanager
from pathlib import Path

from . import codex_threads, data, store
from .shells import tmux
from .store import Error

# mark は identity の値、gitdir は worktree の側の git の置き場、ref は残した commit の参照(保存を確かめるまでは空)。
# state は saving(まだ消してよいと確かめていない)か removed(保存を確かめた)。戻したら行を消す
SCHEMA = """CREATE TABLE IF NOT EXISTS worktree_saves(
    id TEXT PRIMARY KEY, path TEXT NOT NULL, main TEXT NOT NULL, gitdir TEXT NOT NULL, mark TEXT NOT NULL,
    ref TEXT NOT NULL DEFAULT '', state TEXT NOT NULL, created_at TEXT DEFAULT CURRENT_TIMESTAMP)"""
LOCK_WAIT = 60.0        # 担当の起動が worktree のロックを待つ上限(秒)
STARTING = 600          # 引き継いだセッションが始まるのを待つ時間(秒)。過ぎて、記録もペインも無ければ、始まらなかったとみなす
RESTORED = "meme-workflow-restored"     # 戻した worktree の git の置き場に書く、保存の ID
# git の置き場のうち、写さないもの。worktree を作ると git が書く
OWN = {"gitdir", "commondir", "locked", RESTORED}
# ignored のうち、中身を見て作り直せると分かるもの。名前だけでは決めない
VENV = {"bin", "lib", "lib64", "include", "share", "Scripts", "Lib", "Include", "pyvenv.cfg", ".gitignore"}
NODE_MODULES = {".bin", ".package-lock.json", ".modules.yaml", ".pnpm", ".yarn-state.yml", ".yarn-integrity", ".cache"}
EGG_INFO = {"PKG-INFO", "SOURCES.txt", "top_level.txt", "dependency_links.txt", "requires.txt", "entry_points.txt",
            "not-zip-safe"}
CACHES = (".pytest_cache", ".mypy_cache", ".ruff_cache")      # 中に CACHEDIR.TAG を置くもの


class Stay(Exception):
    """いまは消せない、または戻せない理由。"""


# ---------- git ----------

def run(folder, *args, env=None, input=None):
    """git の結果。動かせなければ Stay。呼んだ側の GIT_DIR などには従わない。"""
    base = {k: v for k, v in os.environ.items() if k not in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR")}
    given = dict(stdin=subprocess.DEVNULL) if input is None else dict(input=input)
    try:
        return subprocess.run(["git", "--no-optional-locks", "-c", "core.fsmonitor=false", "-c", "core.hooksPath=/dev/null",
                               "-C", str(folder), *args], capture_output=True, encoding="utf-8", errors="surrogateescape",
                              timeout=300, env=dict(base, **(env or {})), **given)
    except (OSError, subprocess.SubprocessError) as e:
        raise Stay("Could not run git %s: %s" % (args[0], e)) from e


def need(folder, *args, **options) -> str:
    out = run(folder, *args, **options)
    if out.returncode:
        raise Stay("git %s failed: %s" % (" ".join(args[:2]), out.stderr.strip()))
    return out.stdout


def listed(folder) -> list:
    """worktree の並び。先頭が本体。"""
    return [dict(line.partition(" ")[::2] for line in entry.splitlines())
            for entry in need(folder, "worktree", "list", "--porcelain").split("\n\n") if entry.strip()]


def identity(top):
    """リンク worktree の印。`ブランチ 装置:番号:作った時刻`。本体、git 管理外、読めないものは None。

    番号と時刻は、git の側の置き場(.git/worktrees/名前)のもの。同じパスに作り直すと変わる。
    """
    try:
        dirs = run(top, "rev-parse", "--path-format=absolute", "--git-dir", "--git-common-dir")
        if dirs.returncode or len(set(dirs.stdout.splitlines())) != 2:
            return None
        st = os.stat(dirs.stdout.splitlines()[0])
        branch = run(top, "symbolic-ref", "--quiet", "HEAD").stdout.strip() or "(detached)"
    except (Stay, OSError):
        return None
    return "%s %d:%d:%s" % (branch, st.st_dev, st.st_ino, getattr(st, "st_birthtime", ""))


def place(mark) -> str:
    """印のうち、worktree を見分ける部分。ブランチは切り替えられ、装置の番号は Mac の再起動で変わりうるので除く。"""
    return (mark or "").rpartition(" ")[2].partition(":")[2]


# ---------- ロックと、使っているプロセス ----------

@contextmanager
def checkout_lock(top, wait=None):
    """worktree(一番上のフォルダの実パス)ごとのロック。wait 秒たっても取れなければ busy。ロックのファイルは消さない。"""
    folder = store.state_dir() / "checkouts"
    folder.mkdir(mode=0o700, parents=True, exist_ok=True)
    name = hashlib.sha256(os.fsencode(os.path.realpath(top))).hexdigest() + ".lock"
    fd = os.open(folder / name, os.O_RDWR | os.O_CREAT, 0o600)
    try:
        end = time.monotonic() + (LOCK_WAIT if wait is None else wait)
        while True:
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                break
            except BlockingIOError:
                if time.monotonic() >= end:
                    raise Error("busy", "%s is in use by another meme-workflow command. Try again" % top, True)
                time.sleep(0.05)
        yield
    finally:
        os.close(fd)


def inside(path, top) -> bool:
    return path == top or path.startswith(top.rstrip("/") + "/")


def plain_name(value) -> str:
    """lsof が出すパスを、比べられる形にする。lsof は、表示できないと見た文字のバイトを `\\xNN` で出す。"""
    raw = re.sub(rb"\\x([0-9a-f]{2})", lambda m: bytes([int(m.group(1), 16)]), os.fsencode(value))
    name = os.fsdecode(raw)
    if name.startswith("/System/Volumes/Data/"):
        name = name[len("/System/Volumes/Data"):]
    return unicodedata.normalize("NFC", name).casefold()


def opened(top) -> list:
    """top の中を開いているプロセス(`pid コマンド: パス`)。作業フォルダと実行中のプログラムも含む。読めなければ Stay。"""
    # macOS の lsof は /usr/sbin にある。PATH の狭い起動でも見つける
    program = shutil.which("lsof") or "/usr/sbin/lsof"
    try:
        out = subprocess.run([program, "-n", "-P", "-w", "-F", "pcn"], stdin=subprocess.DEVNULL, capture_output=True,
                             encoding="utf-8", errors="surrogateescape", timeout=30,
                             env=dict(os.environ, LC_ALL="en_US.UTF-8")).stdout
    except (OSError, subprocess.SubprocessError) as e:
        raise Stay("Could not run lsof: %s" % e) from e
    if not out:
        raise Stay("Could not read which processes use the folder")
    return users_of(out, top)


def users_of(out, top) -> list:
    top, found, pid, command = plain_name(top), {}, "", ""
    for line in out.splitlines():
        kind, value = line[:1], line[1:]
        if kind == "p":
            pid, command = value, ""
        elif kind == "c":
            command = value
        elif kind == "n" and value.startswith("/") and inside(plain_name(value), top):
            found.setdefault(pid, "%s %s: %s" % (pid, command, value))
    return list(found.values())


# ---------- いまの中身 ----------

def stamp(path):
    """ファイル1つか、空のフォルダの印。中身が同じなら同じ。ソケットなど、写せないものは None。"""
    st = os.lstat(path)
    if stat.S_ISLNK(st.st_mode):
        return ["link", os.readlink(path)]
    if stat.S_ISDIR(st.st_mode):
        return ["dir", stat.S_IMODE(st.st_mode)]
    if not stat.S_ISREG(st.st_mode):
        return None
    digest = hashlib.sha256()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            digest.update(block)
    return ["file", stat.S_IMODE(st.st_mode), digest.hexdigest()]


def walk(folder):
    def fail(error):
        raise error
    return os.walk(folder, onerror=fail)


def under(top, name, skip=()) -> list:
    """top/name の下のファイルとリンクの、top からの相対パス。skip にあるフォルダには入らない。リンクはたどらない。"""
    found = []
    for root, dirs, files in walk(os.path.join(top, name)):
        at = os.path.relpath(root, top)
        path = {entry: os.path.normpath(os.path.join(at, entry)) for entry in dirs + files}
        links = [d for d in dirs if os.path.islink(os.path.join(root, d))]
        dirs[:] = [d for d in dirs if d not in links and path[d] not in skip]
        found += [path[entry] for entry in files + links if path[entry] not in skip]
    return found


def empties(top, skip) -> list:
    """空のフォルダの、top からの相対パス。git は知らせない。写せない種類のもの(ソケット、FIFO など)があれば Stay。"""
    found = []
    for root, dirs, files in walk(top):
        at = os.path.relpath(root, top)
        dirs[:] = [d for d in dirs if os.path.normpath(os.path.join(at, d)) not in skip]
        if not dirs and not files and at != ".":
            found.append(at)
        for name in files:
            mode = os.lstat(os.path.join(root, name)).st_mode
            if not stat.S_ISREG(mode) and not stat.S_ISLNK(mode):
                raise Stay("Cannot save this kind of file: " + os.path.join(root, name))
    return found


def disposable(top, name) -> bool:
    """ignored の1つ(git status の名前)が、中身まで見て、消しても作り直せると分かるか。分からなければ偽(保存する)。"""
    path = os.path.join(top, name.rstrip("/"))
    base = os.path.basename(path)
    if os.path.islink(path):
        return False
    if os.path.isfile(path):
        return base == ".DS_Store" or (base.endswith((".pyc", ".pyo")) and os.path.basename(os.path.dirname(path)) == "__pycache__")
    entries = set(os.listdir(path))
    if base == "__pycache__":
        return all(f.endswith((".pyc", ".pyo")) and os.path.isfile(os.path.join(path, f)) for f in entries)
    if base in CACHES:
        return "CACHEDIR.TAG" in entries
    if base in (".venv", "venv"):
        return "pyvenv.cfg" in entries and entries <= VENV
    if base.endswith(".egg-info"):
        return "PKG-INFO" in entries and entries <= EGG_INFO
    if base == "node_modules":
        return os.path.isfile(os.path.join(os.path.dirname(path), "package.json")) and all(
            e in NODE_MODULES or (os.path.isdir(os.path.join(path, e)) and not os.path.islink(os.path.join(path, e)))
            for e in entries)
    return False


def present(top, name) -> bool:
    """git の管理するファイル name が、top の中に実際にあるか。途中のフォルダがリンクに替わっていれば、その先のものは数えない。"""
    path = os.path.join(top, name)
    if not os.path.lexists(path) or (os.path.isdir(path) and not os.path.islink(path)):
        return False
    parent = os.path.dirname(name)
    while parent:
        if os.path.islink(os.path.join(top, parent)):
            return False
        parent = os.path.dirname(parent)
    return True


def look(top, gitdir) -> dict:
    """worktree のいまの姿。head、branch、保存するファイルと空のフォルダ(files)、消えているファイル(gone)、git の置き場のファイル(git)。

    git の管理するファイルに変更があれば changed が真。worktree も index も変えない。
    """
    if os.path.exists(os.path.join(gitdir, "index.lock")):
        raise Stay("A git command is running (index.lock)")
    with tempfile.TemporaryDirectory(dir=store.state_dir()) as scratch:
        # git status は、変更を見ないよう印を付けたファイル(assume-unchanged、skip-worktree)を出さない。写した index で印を外して調べる。
        # 更新時刻も写す(git は、index と同時に書かれたファイルを、時刻で見分けて中身まで比べる)
        index = os.path.join(scratch, "index")
        shutil.copy2(os.path.join(gitdir, "index"), index)
        env, sparse = dict(GIT_INDEX_FILE=index), ("-c", "core.sparseCheckout=false")
        assumed, skipped = [], []
        for entry in need(top, *sparse, "ls-files", "-v", "-z", env=env).split("\0"):
            tag, name = entry[:1], entry[2:]
            if tag.islower():
                assumed.append(name)
            if tag in ("S", "s") and present(top, name):    # 実体が無いのは sparse checkout。消したものではない
                skipped.append(name)
        for flag, names in (("--no-assume-unchanged", assumed), ("--no-skip-worktree", skipped)):
            if names:
                need(top, *sparse, "update-index", flag, "-z", "--stdin", env=env, input="".join(n + "\0" for n in names))
        out = need(top, *sparse, "status", "--porcelain=v1", "-z", "--no-renames", "--untracked-files=normal",
                   "--ignored=traditional", "--ignore-submodules=none", env=env)
    changed, extra, skip = [], [], set()
    for field in filter(None, out.split("\0")):
        code, name = field[:2], field[3:]
        if code == "!!" and disposable(top, name):
            skip.add(name.rstrip("/"))
        elif code in ("??", "!!"):
            extra.append(name)
        else:
            changed.append(name)
    names = {name for name in changed if present(top, name)}
    gone = sorted(set(changed) - names)
    for name in extra:
        names.update(under(top, name, skip) if name.endswith("/") else [name])
    names.update(empties(top, skip))
    return dict(head=need(top, "rev-parse", "--verify", "HEAD").strip(),
                branch=run(top, "symbolic-ref", "--quiet", "HEAD").stdout.strip(), changed=bool(changed), gone=gone,
                files=stamps(top, names), git=stamps(gitdir, [n for n in under(gitdir, "") if n not in OWN]))


def stamps(folder, names) -> dict:
    found = {name: stamp(os.path.join(folder, name)) for name in sorted(names)}
    return {name: mark for name, mark in found.items() if mark}


def copy(source, target, files) -> None:
    """files({相対パス: 印})を写し、写したものが印と同じかを確かめる。"""
    for name, mark in files.items():
        to = os.path.join(target, name)
        os.makedirs(os.path.dirname(to), exist_ok=True)
        if mark[0] == "dir":
            os.makedirs(to, exist_ok=True)
            os.chmod(to, mark[1])
            continue
        if os.path.lexists(to):
            os.unlink(to)
        if mark[0] == "link":
            os.symlink(mark[1], to)
        else:
            shutil.copy2(os.path.join(source, name), to, follow_symlinks=False)
    wrong = [name for name, mark in stamps(target, files).items() if mark != files[name]]
    if wrong:
        raise Stay("The copy differs: " + ", ".join(wrong[:5]))


def pin(top, gitdir, now, key) -> str:
    """HEAD の commit に参照を付けて残す。index にしか無い内容や途中の状態があれば、それを入れた commit に付ける。"""
    heads = [now["head"]]
    for name in now["git"]:
        # rebase や merge の途中の commit と、git が自動で退避した変更
        if re.fullmatch(r"(?:(?:MERGE|CHERRY_PICK|REVERT|REBASE)_HEAD|MERGE_AUTOSTASH|(?:rebase-merge|rebase-apply|sequencer)/"
                        r"(?:onto|orig-head|autostash|stopped-sha|head))", name):
            text = Path(gitdir, name).read_text(encoding="utf-8", errors="replace")
            heads += [sha for sha in re.findall(r"^[0-9a-f]{40,64}\b", text, re.M)
                      if not run(top, "cat-file", "-e", sha + "^{commit}").returncode]
    staged = run(top, "diff", "--cached", "--quiet", "--ignore-submodules=none", "HEAD").returncode
    commit = now["head"]
    if staged or len(set(heads)) > 1:
        with tempfile.TemporaryDirectory(dir=store.state_dir()) as scratch:
            env = dict(GIT_INDEX_FILE=os.path.join(scratch, "index"),
                       **{"GIT_%s_%s" % (who, what): value for who in ("AUTHOR", "COMMITTER")
                          for what, value in (("NAME", "meme-workflow"), ("EMAIL", "meme-workflow@localhost"))})
            need(top, "hash-object", "-w", "--stdin", input="")         # git add -N したファイルが指す、空の中身
            # 競合中は同じ名前が3つまであるので、段の番号のフォルダに分ける
            entries = [re.fullmatch(r"(\d+) ([0-9a-f]+) (\d)\t(.*)", e, re.S).groups()
                       for e in need(top, "ls-files", "--stage", "-z").split("\0") if e]
            need(top, "update-index", "-z", "--index-info", env=env,
                 input="".join("%s %s 0\t%s/%s\0" % (mode, sha, stage, name) for mode, sha, stage, name in entries))
            parents = [arg for sha in dict.fromkeys(heads) for arg in ("-p", sha)]
            commit = need(top, "commit-tree", need(top, "write-tree", env=env).strip(), *parents,
                          "-m", "Saved index of " + top, env=env).strip()
    ref = "refs/meme-workflow/saved/" + key
    need(top, "update-ref", ref, commit)
    return ref


# ---------- 使っているセッション ----------

def targets(db) -> list:
    """ファイルを変える担当(edit)が動いた、いまあるリンク worktree。"""
    rows = db.execute("""SELECT DISTINCT d.checkout FROM dispatches d JOIN workers w ON w.id=d.worker_id
                         WHERE w.mode='edit' AND d.checkout IS NOT NULL AND d.parent_session IS NOT NULL""").fetchall()
    return [r[0] for r in rows if os.path.isfile(os.path.join(r[0], ".git")) and not os.path.islink(r[0])]


def history(db, top, mark) -> list:
    """いまの worktree(印が mark)で動いた担当の試行。同じパスの、作り直す前の worktree の分は除く。"""
    born = place(mark).partition(":")[2]
    rows = db.execute("""SELECT d.id, d.state, d.parent_session, d.worktree, w.mode, strftime('%s',d.created_at) AS at
                         FROM dispatches d JOIN workers w ON w.id=d.worker_id WHERE d.checkout=?""", (top,)).fetchall()
    # 印の無い行は、印を記録する前の版のもの。worktree を作った後に始まったものだけを数える
    return [r for r in rows if (place(r["worktree"]) == place(mark) if r["worktree"]
                                else bool(born) and int(r["at"]) >= int(float(born)))]


def sessions(db, rows) -> set:
    """担当を動かしたセッションと、そこから引き継いだセッション(session handoff、f、R)。引き継ぎの引き継ぎも含む。"""
    found = {r["parent_session"] for r in rows if r["parent_session"]}
    links = db.execute("SELECT id,source,thread,pane,launched FROM handoffs WHERE source IS NOT NULL AND state<>'failed'").fetchall()
    while found:
        after = [r for r in links if r["source"] in found]
        if not after:
            break
        links = [r for r in links if r not in after]
        found |= {sid for sid in (successor(db, r) for r in after) if sid}
    return found


def successor(db, row) -> str:
    """引き継いだセッションの ID。始まらなかったものは空。始まったか分からなければ、終わりを確かめられない値にして、消させない。"""
    sid, pane = row["id"] if row["thread"] is None else row["thread"], row["pane"] or ""
    if not sid and pane:
        sid = codex_threads.in_pane(pane)           # Codex の会話の ID は、起動した後で分かる
        if sid:
            db.execute("UPDATE handoffs SET thread=? WHERE id=?", (sid, row["id"]))
    if sid and (row["thread"] is not None or data.known_closed(sid) or sid in data.load_live_sessions()):
        return sid
    waiting = time.time() - row["launched"] < STARTING or (
        pane and tmux("display-message", "-p", "-t", pane, "#{pane_id}").strip() == pane)
    return sid or "starting in " + pane if waiting else ""


# ---------- 消す ----------

def folder_of(key) -> str:
    return str(store.state_dir() / "worktrees" / key)


def beside(path, key, word) -> str:
    """消す途中か、作り直す途中の worktree を置く、隣の名前。"""
    return os.path.join(os.path.dirname(path), ".%s.%s-%s" % (os.path.basename(path), word, key[:8]))


def delete(folder) -> None:
    """フォルダを消す。リンクはたどらない。書けないフォルダの中も消す。"""
    def again(function, path, _):
        os.chmod(os.path.dirname(path), 0o700)
        if os.path.isdir(path) and not os.path.islink(path):
            os.chmod(path, 0o700)
            shutil.rmtree(path)
        else:
            os.unlink(path)
    if os.path.lexists(folder):
        shutil.rmtree(folder, onerror=again)


def check(db, top, finished):
    """消してよいかを調べ、(印, 担当の試行, 本体のフォルダ) を返す。消せなければ Stay。

    finished は、セッションの並びが全部終わり、top の中で開いている会話も無いかを、いま調べ直して答える。
    """
    mark = identity(top)
    if mark is None:
        raise Stay("Not a linked worktree, or git could not read it")
    rows = history(db, top, mark)
    if not any(r["mode"] == "edit" for r in rows) or not any(r["parent_session"] for r in rows):
        raise Stay("No worker of a known session ran in this worktree")
    from .workers import ACTIVE
    if any(r["state"] in ACTIVE for r in rows):
        raise Stay("A worker is running")
    if not finished(sessions(db, rows), top):
        raise Stay("A session that uses it is open, or could not be checked")
    projects, warnings = data.load_projects()
    if warnings and not projects:
        raise Stay("Could not read the registered projects")
    for project in projects:
        for folder in (project.root, *(data.resolve_subdir(project.root, s) for s in project.subdirs)):
            if inside(os.path.realpath(folder), top):
                raise Stay('It is a folder of project "%s"' % project.name)
    entries = listed(top)
    entry = next((e for e in entries[1:] if os.path.realpath(e["worktree"]) == top), None)
    if entry is None:
        raise Stay("git does not list it as a linked worktree")
    if "locked" in entry:
        raise Stay("git worktree lock " + entry["locked"])
    if inside(os.path.realpath(__file__), top):
        raise Stay("meme-workflow itself runs from it")
    for root, dirs, files in walk(top):
        if root != top and ".git" in dirs + files:
            raise Stay("Another git repository is in it: " + root)
    return mark, rows, entries[0]["worktree"]


def remove(db, top, finished) -> None:
    """保存してから、worktree を消す。ブランチは残す。消せなければ、何も変えずに Stay。"""
    with checkout_lock(top, 0):
        mark, rows, main = check(db, top, finished)
        gitdir = need(top, "rev-parse", "--absolute-git-dir").strip()
        now = look(top, gitdir)
        unused(top)
        size = sum(os.lstat(os.path.join(base, name)).st_size
                   for base, names in ((top, now["files"]), (gitdir, now["git"])) for name in names)
        if size > shutil.disk_usage(store.state_dir()).free:
            raise Stay("Not enough free space to save %d bytes" % size)
        key = str(uuid.uuid4())
        folder, hidden = folder_of(key), beside(top, key, "removing")
        db.execute("INSERT INTO worktree_saves(id,path,main,gitdir,mark,state) VALUES(?,?,?,?,?,'saving')",
                   (key, top, main, gitdir, mark))
        try:
            os.makedirs(folder, mode=0o700)
            copy(top, os.path.join(folder, "files"), now["files"])
            copy(gitdir, os.path.join(folder, "git"), now["git"])
            Path(folder, "state.json").write_text(json.dumps(now))
            ref = pin(top, gitdir, now, key)
            os.sync()                       # 保存がディスクに届いてから消す
            if not finished(sessions(db, rows), top):
                raise Stay("A session was opened again")
            os.rename(top, hidden)
            unused(hidden)                  # 保存している間に中で始まったもの。相対パスや開いたファイルへの書き込みは、移した後も届く
            again = look(hidden, gitdir)
            if again != now:
                raise Stay("It changed while it was being saved")
            with db:
                db.execute("BEGIN IMMEDIATE")
                # 印の無い行にも印を入れる。戻したときに、同じ worktree の担当と分かるようにする
                db.executemany("UPDATE dispatches SET worktree=? WHERE id=?", [(mark, r["id"]) for r in rows])
                db.execute("UPDATE worktree_saves SET ref=?, state='removed' WHERE id=?", (ref, key))
        except BaseException:
            undo(db, db.execute("SELECT * FROM worktree_saves WHERE id=?", (key,)).fetchone())
            raise
        finish(db.execute("SELECT * FROM worktree_saves WHERE id=?", (key,)).fetchone())


def unused(top) -> None:
    using = opened(top)
    if using:
        raise Stay("Processes are using it: " + "; ".join(using[:5]))


def undo(db, row) -> None:
    """消してよいと確かめる前にやめた分を、元に戻す。"""
    hidden = beside(row["path"], row["id"], "removing")
    if os.path.lexists(hidden):
        if os.path.lexists(row["path"]):
            raise Stay("%s and %s both exist" % (row["path"], hidden))
        os.rename(hidden, row["path"])
    delete(folder_of(row["id"]))        # 先に空きを戻す。容量不足でやめたときは、DB にも書けない
    forget(db, row)


def forget(db, row) -> None:
    """要らなくなった保存を捨てる。"""
    db.execute("DELETE FROM worktree_saves WHERE id=?", (row["id"],))
    run(row["main"], "update-ref", "-d", "refs/meme-workflow/saved/" + row["id"])
    delete(folder_of(row["id"]))


def finish(row) -> None:
    """保存を確かめた worktree の、残りを消す。途中で失敗したら、次の recover がやり直す。"""
    delete(beside(row["path"], row["id"], "removing"))
    unregister(row["main"], row["gitdir"], row["path"])


def unregister(main, gitdir, path) -> None:
    """フォルダの無くなった worktree を、git の記録から外す。同じパスに作り直されていれば触らない。"""
    try:
        at = os.path.normpath(os.path.join(gitdir, Path(gitdir, "gitdir").read_text().strip()))
    except OSError:
        return
    if at == os.path.join(path, ".git") and not os.path.lexists(path):
        need(main, "worktree", "remove", "--force", path)


# ---------- 戻す ----------

def restore(db, row) -> None:
    """消した worktree を、同じパスに、消したときの姿で作り直す。戻せなければ、保存を残したまま Stay。"""
    top, key = row["path"], row["id"]
    with checkout_lock(top):
        row = db.execute("SELECT * FROM worktree_saves WHERE id=? AND state='removed'", (key,)).fetchone()
        if row is None:
            return                          # ほかの処理が、もう戻した
        if os.path.lexists(top):
            if not restored(top, key):
                raise Stay("Another folder is at " + top)
        else:
            finish(row)
            build(row)
        gitdir = need(top, "rev-parse", "--absolute-git-dir").strip()
        Path(gitdir, "gitdir").write_text(os.path.join(top, ".git") + "\n")
        with db:
            db.execute("BEGIN IMMEDIATE")
            for r in db.execute("SELECT id, worktree FROM dispatches WHERE checkout=?", (top,)).fetchall():
                if place(r["worktree"]) == place(row["mark"]):
                    db.execute("UPDATE dispatches SET worktree=? WHERE id=?", (identity(top), r["id"]))
        forget(db, row)


def restored(top, key) -> bool:
    """top が、この保存から戻したものか(記録を消す前に落ちたとき)。"""
    try:
        return Path(need(top, "rev-parse", "--absolute-git-dir").strip(), RESTORED).read_text() == key
    except (Stay, OSError):
        return False


def build(row) -> None:
    """隣の名前で作り、できあがってから元の名前にする。"""
    top, main, folder = row["path"], row["main"], folder_of(row["id"])
    now = json.loads(Path(folder, "state.json").read_text())
    making = beside(top, row["id"], "restoring")
    discard(main, making)
    os.makedirs(os.path.dirname(top), exist_ok=True)
    branch, head = now["branch"], now["head"]
    if any(e.get("branch") == branch for e in listed(main)):
        branch = ""                         # ほかの worktree が出している。同じ commit を、ブランチ無しで出す
    if branch:
        tip = run(main, "rev-parse", "--verify", "--quiet", branch).stdout.strip()
        if not tip:
            need(main, "update-ref", branch, head, "")
        elif tip != head and (now["changed"] or need(main, "rev-parse", row["ref"]).strip() != head):
            branch = ""                     # 消した後にブランチが進んだ。変更は、元の commit の上に戻す
        elif tip != head:
            head = tip
    try:
        need(main, "worktree", "add", "--no-checkout", "--detach", making, head)
        gitdir = need(making, "rev-parse", "--absolute-git-dir").strip()
        if head == now["head"]:
            copy(os.path.join(folder, "git"), gitdir, {n: m for n, m in now["git"].items() if n != "HEAD"})
            if branch:
                need(making, "symbolic-ref", "HEAD", branch)
            need(making, "checkout-index", "--all", "--force", "--quiet")
        else:
            need(making, "symbolic-ref", "HEAD", branch)
            need(making, "reset", "--hard", "--quiet")
        for name in now["gone"]:
            path = os.path.join(making, name)
            if present(making, name):
                os.unlink(path)
            parent = os.path.dirname(path)
            while parent != making and os.path.isdir(parent) and not os.listdir(parent):
                os.rmdir(parent)
                parent = os.path.dirname(parent)
        copy(os.path.join(folder, "files"), making, now["files"])
        Path(gitdir, RESTORED).write_text(row["id"])
        os.rename(making, top)
    except BaseException:
        discard(main, making)
        raise


def discard(main, making) -> None:
    """作り直す途中のものを捨てる。"""
    delete(making)
    for entry in listed(main):
        if os.path.basename(entry["worktree"]) == os.path.basename(making):
            need(main, "worktree", "remove", "--force", entry["worktree"])


def bring_back(db, path) -> None:
    """path を含む worktree を消してあれば、戻す。担当か会話をそこで動かす前に呼ぶ。"""
    path = os.path.realpath(os.path.expanduser(path))
    for row in db.execute("SELECT * FROM worktree_saves ORDER BY rowid DESC").fetchall():
        if inside(path, row["path"]) and not os.path.lexists(row["path"]):
            try:
                recover(db, row, None)          # いま消している途中なら、終わるまで待つ
                if not os.path.lexists(row["path"]):
                    restore(db, row)
            except (Stay, OSError) as e:
                raise Error("unavailable", "Could not restore the worktree %s: %s" % (row["path"], e), True) from e


def recover(db, row, wait=0) -> None:
    """途中で落ちた分を片付ける。ロックを取れるのは、その処理がもう居ないとき。"""
    with checkout_lock(row["path"], wait):
        row = db.execute("SELECT * FROM worktree_saves WHERE id=?", (row["id"],)).fetchone()
        if row is None:
            return
        if row["state"] == "saving":
            undo(db, row)
        elif not os.path.lexists(row["path"]):
            finish(row)


def saves(db) -> list:
    return db.execute("SELECT * FROM worktree_saves ORDER BY rowid DESC").fetchall()


FAILURES = (Stay, Error, OSError, sqlite3.Error, ValueError)       # 1つの worktree の失敗。ほかの worktree の片付けは続ける
