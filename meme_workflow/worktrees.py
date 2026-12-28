"""取り込み済みの作業用 worktree とブランチを、安全なときだけ片付ける(`meme-workflow worktree clean PATH...`)。

対象は名前で渡したものだけ。片付けるのは、次のどれにも当たらないもの。どれかに当たるか、確かめられなければ残し、理由を返す。

- 登録した Project のリポジトリの、リンク worktree でない(本体、別のリポジトリ、worktree の下のフォルダ)
- いまの worktree(同じ置き場、同じブランチ)で meme-workflow の担当(edit)が動いていない。利用者が自分で作った worktree と、
  同じパスに作り直した worktree や、別のブランチに切り替えた worktree は、前の担当の履歴があっても残す
- ほかの親の担当が動いた、担当がいま動いているか質問で止まっている(起動を予約しただけのものも含む)
- ロックされている、git の操作(rebase、merge など)の途中、ブランチが無い(detached)か、本体の既定のブランチ
- 作ってから一度も commit していない(これから作業を始めるところかもしれない)、既定のブランチに取り込んでいない
- 未コミット、未追跡、ignored のファイルがある(中身まで見て作り直せると分かるもの、__pycache__ や venv などは除く)
- 登録した server がその中で動く、ほかのプロセスがその中を開いている(端末、エディタ、Claude Code など)

片付ける直前に、もう一度全部を確かめる。消すのは `git worktree remove` と `git branch -d` だけで、強制(--force、-D)はしない。

担当の起動・再開(worker start / send)とは、worktree ごとのロック(checkout_lock)で互いに守る。担当は、場所を確かめてから
起動を予約する(dispatch を starting で書く)までロックを持つ。片付けは、確かめ直してから消し終えるまでロックを持つ。
担当が先なら、片付けは予約を見て残す。片付けが先なら、担当はロックを取った後で場所が無いと分かり、起動しない。
ロックは worktree ごとなので、別の worktree の担当と片付けは並行して進む。取る順は「片付け全体のロック → worktree のロック
→ DB」だけで、担当は worktree のロックの後に DB を使うので、輪にならない。
"""
import fcntl
import hashlib
import os
import shutil
import sqlite3
import subprocess
import threading
import time
from contextlib import closing, contextmanager

from . import data, store
from .checkouts import git
from .conflicts import bases
from .store import Error

# ignored のうち、中身を見て作り直せると分かるもの。名前だけでは決めない。これ以外の ignored(.env など)があれば残す
VENV = {"bin", "lib", "lib64", "include", "share", "Scripts", "Lib", "Include", "pyvenv.cfg", ".gitignore"}
NODE_MODULES = {".bin", ".package-lock.json", ".modules.yaml", ".pnpm", ".yarn-state.yml", ".yarn-integrity", ".cache"}
EGG_INFO = {"PKG-INFO", "SOURCES.txt", "top_level.txt", "dependency_links.txt", "requires.txt", "entry_points.txt",
            "not-zip-safe"}
CACHES = (".pytest_cache", ".mypy_cache", ".ruff_cache")      # 中に CACHEDIR.TAG を置くもの
# この中のファイルがあれば、git の操作の途中
BUSY = ("MERGE_HEAD", "rebase-merge", "rebase-apply", "CHERRY_PICK_HEAD", "REVERT_HEAD", "BISECT_LOG", "index.lock")
LOCK_WAIT = 60.0      # worktree のロックを待つ上限(秒)。過ぎたら busy で、やり直してもらう


def register(groups):
    commands = groups.add_parser("worktree").add_subparsers(dest="action", required=True)
    clean = commands.add_parser("clean", help="remove merged worktrees and their branches, only when it is safe")
    clean.add_argument("paths", nargs="+", metavar="PATH")
    clean.add_argument("--dry-run", action="store_true", help="only show what would be removed and why others are kept")


def run(folder, *args):
    """git の終了コードと出力。動かせなければ None。"""
    try:
        return subprocess.run(["git", "--no-optional-locks", "-C", folder, *args], stdin=subprocess.DEVNULL,
                              capture_output=True, encoding="utf-8", errors="surrogateescape", timeout=60)
    except (OSError, subprocess.SubprocessError):
        return None


def inside(path, top) -> bool:
    return path == top or path.startswith(top.rstrip("/") + "/")


@contextmanager
def checkout_lock(top, wait=None):
    """worktree(一番上のフォルダの実パス)ごとのロック。片付けと、担当の起動の予約を、同じ worktree では1つずつにする。

    wait 秒たっても取れなければ busy(retryable)。ロックのファイルは消さない(消すと、待っている側と別のファイルを取り合う)。
    """
    folder = store.state_dir() / "checkouts"
    folder.mkdir(mode=0o700, parents=True, exist_ok=True)
    fd = os.open(folder / (hashlib.sha256(os.path.realpath(top).encode()).hexdigest() + ".lock"), os.O_RDWR | os.O_CREAT, 0o600)
    try:
        end = time.monotonic() + (LOCK_WAIT if wait is None else wait)
        while True:
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                break
            except BlockingIOError:
                if time.monotonic() >= end:
                    raise Error("busy", "%s is being cleaned or a worker is starting there. Try again" % top, True)
                time.sleep(0.05)
        yield
    finally:
        os.close(fd)


def identity(top):
    """リンク worktree の、いまの姿の印。ブランチと、git の側の置き場(.git/worktrees/名前)のフォルダそのもの。

    同じパスに作り直すか、別のブランチに切り替えると変わる。本体の checkout、git 管理外、読めなければ None。
    """
    dirs = git(top, "rev-parse", "--path-format=absolute", "--git-dir", "--git-common-dir")
    if dirs is None or len(set(dirs.split("\n")[:2])) != 2:
        return None
    try:
        st = os.stat(dirs.split("\n")[0])
    except OSError:
        return None
    branch = (git(top, "symbolic-ref", "--quiet", "HEAD") or "(detached)").strip()
    return "%s %d:%d:%s" % (branch, st.st_dev, st.st_ino, getattr(st, "st_birthtime", ""))


_shared = threading.local()


@contextmanager
def one_listing():
    """この中では、lsof をこのスレッドで1回だけ走らせ、出力を使い回す。

    一覧(overview)が、いくつもの worktree の片付けの事前判定をまとめて見るときに使う。消すとき(removing)は使わず、毎回読む。
    """
    _shared.keep, _shared.out, _shared.real = True, None, {}
    try:
        yield
    finally:
        _shared.keep, _shared.out, _shared.real = False, None, {}


def listing():
    """lsof の出力(-F pcn)。読めなければ None。one_listing の中では、最初に読んだものを返す。"""
    if getattr(_shared, "keep", False) and _shared.out is not None:
        return _shared.out
    # macOS の lsof は /usr/sbin にある。PATH の狭い起動(launchd、tmux の既定のシェルなど)でも見つける
    program = shutil.which("lsof") or next((p for p in ("/usr/sbin/lsof", "/usr/bin/lsof") if os.access(p, os.X_OK)), "lsof")
    try:
        out = subprocess.run([program, "-n", "-P", "-w", "-F", "pcn"], stdin=subprocess.DEVNULL, capture_output=True,
                             encoding="utf-8", errors="surrogateescape", timeout=30)
    except (OSError, subprocess.SubprocessError):
        return None
    if not out.stdout:
        return None
    if getattr(_shared, "keep", False):
        _shared.out = out.stdout
    return out.stdout


def opened(top):
    """top の中を開いているプロセス {pid: (コマンド, 開いているもの)}。作業フォルダ、開いているファイル、実行中のプログラムを含む。

    自分(このコマンドと、その子の git)は除く。読めなければ None。
    """
    out = listing()
    if out is None:
        return None
    # 同じパス(共有ライブラリなど)が何度も出る。たどった先は1つの出力の中で1回だけ求める
    real = _shared.real if getattr(_shared, "keep", False) else {}
    found, pid, command = {}, None, ""
    for line in out.splitlines():
        kind, value = line[:1], line[1:]
        if kind == "p":
            pid, command = int(value), ""
        elif kind == "c":
            command = value
        elif kind == "n" and pid not in (None, os.getpid()) and value.startswith("/"):
            if value not in real:
                real[value] = os.path.realpath(value)
            if inside(real[value], top):
                found.setdefault(pid, (command, value))
    return found


def history(top):
    """top の中で動いた担当の試行。新しい順。読めなければ Error。"""
    if not (store.state_dir() / "workflow.db").is_file():
        return []
    from . import workers
    try:
        with closing(store.connect()) as db:
            workers.reconcile(db)          # 異常終了した担当を、終わったものにしてから見る
            rows = db.execute("""SELECT d.id, d.worker_id, d.state, d.parent_session, d.title, d.worktree, w.mode, w.cwd,
                                        d.rowid = (SELECT max(rowid) FROM dispatches WHERE worker_id=w.id) AS latest
                                 FROM dispatches d JOIN workers w ON w.id=d.worker_id ORDER BY d.rowid DESC""").fetchall()
    except (OSError, sqlite3.Error) as e:
        raise Error("unavailable", "Could not read the workers: %s" % e) from e
    return [dict(r) for r in rows if inside(os.path.realpath(r["cwd"]), top)]


def files_under(folder):
    """folder の下のファイルの、folder からの相対パス。リンクはたどらない。読めなければ None。"""
    def fail(error):
        raise error

    found = []
    try:
        for root, dirs, files in os.walk(folder, onerror=fail):
            found += [os.path.relpath(os.path.join(root, f), folder) for f in files]
            found += [os.path.relpath(os.path.join(root, d), folder) for d in dirs if os.path.islink(os.path.join(root, d))]
    except OSError:
        return None
    return found


def disposable(top, name) -> bool:
    """ignored の1つ(git status の名前。フォルダは / で終わる)が、中身まで見て、消しても作り直せると分かるか。

    名前だけでは決めない。分からなければ偽(残す)。親のフォルダの名前は見ない(node_modules の下の .env などを消さない)。
    """
    path = os.path.join(top, name.rstrip("/"))
    base = os.path.basename(name.rstrip("/"))
    if os.path.islink(path):
        return False
    if os.path.isfile(path):
        return base == ".DS_Store" or (base.endswith((".pyc", ".pyo")) and os.path.basename(os.path.dirname(path)) == "__pycache__")
    if not os.path.isdir(path):
        return False
    try:
        entries = set(os.listdir(path))
    except OSError:
        return False
    if base == "__pycache__":
        files = files_under(path)
        return files is not None and all(f.endswith((".pyc", ".pyo")) and "/" not in f for f in files)
    if base in CACHES:
        return "CACHEDIR.TAG" in entries
    if base in (".venv", "venv"):
        return "pyvenv.cfg" in entries and entries <= VENV
    if base.endswith(".egg-info"):
        return "PKG-INFO" in entries and entries <= EGG_INFO
    if base == "node_modules":
        # npm などで入れ直せる場所で、中が入れたパッケージのフォルダだけのとき。パッケージの中を手で直したものは見分けられない
        parent = os.path.dirname(path)
        return os.path.isfile(os.path.join(parent, "package.json")) and all(
            e in NODE_MODULES or (os.path.isdir(os.path.join(path, e)) and not os.path.islink(os.path.join(path, e)))
            for e in entries)
    return False


def ignored_kept(top, lines) -> list:
    """ignored のうち、作り直せると分からないもの。"""
    return [name for name in lines if not disposable(top, name)]


def judge(target, projects, caller):
    """1つの対象を調べる。(結果, 消すときに使う情報) を返す。結果の reasons が空なら消せる。"""
    path = os.path.realpath(os.path.expanduser(target))
    result = dict(path=path, repo=None, branch=None, head=None, removable=False, reasons=[])
    plan = {}

    def keep(code, detail, items=None):
        result["reasons"].append(dict(code=code, detail=detail, **({"items": items} if items is not None else {})))
        return result, plan

    if not os.path.isdir(path):
        return keep("missing", "The folder does not exist")
    top = git(path, "rev-parse", "--show-toplevel")
    if top is None:
        return keep("not_git", "Not in a git repository")
    if os.path.realpath(top.rstrip("\n")) != path:
        return keep("not_top", "Not the top folder of a worktree (%s)" % top.rstrip("\n"))
    listed = git(path, "worktree", "list", "--porcelain")
    if listed is None:
        return keep("unknown", "Could not read the worktrees")
    entries = [dict(line.partition(" ")[::2] for line in entry.splitlines()) for entry in listed.split("\n\n") if entry.strip()]
    main = entries[0]["worktree"]
    result["repo"] = main
    entry = next((e for e in entries if os.path.realpath(e["worktree"]) == path), None)
    if os.path.realpath(main) == path or entry is None:
        return keep("main_checkout", "The main checkout of the repository is never removed")
    if not any(inside(os.path.realpath(main), base) for p in projects for base in (p.root, *data.outer_dirs(p))):
        return keep("outside_projects", "The repository is not in a registered project")
    branch = entry.get("branch", "")[len("refs/heads/"):]
    result["branch"], result["head"] = branch or None, entry.get("HEAD")
    plan.update(main=main, branch=branch, head=entry.get("HEAD"))

    # 担当
    try:
        tried = history(path)
    except Error as e:
        keep("unknown", str(e))
        tried = None
    if tried is not None:
        from .workers import ACTIVE
        now = identity(path)
        edits = [r for r in tried if r["mode"] == "edit"]
        if not edits:
            keep("not_worker_worktree", "No meme-workflow edit worker ran here. Worktrees made by hand are kept")
        elif now is None or not any(r["worktree"] == now for r in edits):
            # パスだけでは決めない。作り直した worktree、切り替えたブランチ、印の無い前の版の履歴は、担当の worktree とみなさない
            keep("history_mismatch", "Edit workers ran at this path, but in an earlier worktree, on another branch, "
                 "or before this version recorded it. It is kept as a worktree made by hand")
        others = sorted({r["parent_session"] for r in tried if r["parent_session"] and r["parent_session"] != caller})
        if caller and others:
            keep("other_parent", "Workers of other parent sessions ran here", others)
        busy = [r for r in tried if r["latest"] and (r["state"] in ACTIVE or r["state"] == "waiting_input")]
        if busy:
            keep("worker_active", "A worker is running or waiting for an answer here",
                 ["%s %s (%s)" % (r["id"], r["title"] or "", r["state"]) for r in busy])

    # git の状態
    if "locked" in entry:
        keep("locked", "The worktree is locked" + (": " + entry["locked"] if entry["locked"] else ""))
    gitdir = git(path, "rev-parse", "--absolute-git-dir")
    if gitdir is None:
        keep("unknown", "Could not read the git folder of the worktree")
    else:
        busy = [name for name in BUSY if os.path.exists(os.path.join(gitdir.strip(), name))]
        if busy:
            keep("git_operation", "A git operation is in progress", busy)
    refs = bases(main, "")
    default = next((ref for ref in refs if ref.startswith("refs/heads/")), None)
    if not branch:
        keep("detached", "No branch is checked out (detached HEAD)")
    elif default is None:
        keep("unknown", "Could not find the default branch of the repository")
    elif "refs/heads/" + branch == default or branch == entries[0].get("branch", "")[len("refs/heads/"):]:
        keep("protected_branch", "The default branch and the branch of the main checkout are never removed")
    else:
        plan["default"] = default
        moved = run(main, "reflog", "show", "--format=%H", "refs/heads/" + branch, "--")
        if moved is None or moved.returncode:
            keep("unknown", "Could not read the history of the branch")
        elif len(moved.stdout.split()) < 2:
            keep("no_commits_yet", "The branch has not moved since it was made (or its reflog is gone). New work may be starting here")
        merged = run(main, "merge-base", "--is-ancestor", entry["HEAD"], default)
        if merged is None or merged.returncode not in (0, 1):
            keep("unknown", "Could not tell whether the branch is merged")
        elif merged.returncode == 1:
            keep("not_merged", "The branch has commits that are not in %s" % default[len("refs/heads/"):])

    # ファイル
    status = run(path, "status", "--porcelain=v1", "-z", "--untracked-files=normal", "--ignored=traditional")
    if status is None or status.returncode:
        keep("unknown", "Could not read the status of the files")
    else:
        fields = iter(status.stdout.split("\0"))
        changed, untracked, ignored = [], [], []
        for field in fields:
            if not field:
                continue
            code, name = field[:2], field[3:]
            if "R" in code or "C" in code:
                next(fields, None)
            (untracked if code == "??" else ignored if code == "!!" else changed).append(name)
        if changed:
            keep("uncommitted", "There are uncommitted changes", changed[:20])
        if untracked:
            keep("untracked", "There are untracked files", untracked[:20])
        valuable = ignored_kept(path, ignored)
        if valuable:
            keep("ignored_files", "There are ignored files that may be needed (only caches and environments whose "
                 "contents show they can be made again are removed)", valuable[:20])

    # server とプロセス
    try:
        users = servers_in(path)
    except (Error, OSError, sqlite3.Error) as e:
        keep("unknown", "Could not read the servers: %s" % e)
    else:
        if users:
            keep("server", "Registered servers run in this folder. Move or remove them first", users)
    found = opened(path)
    if found is None:
        keep("unknown", "Could not read which processes use the folder (lsof)")
    elif found:
        keep("in_use", "Processes are using the folder (terminals, editors, sessions, servers)",
             ["%d %s: %s" % (pid, command, name) for pid, (command, name) in sorted(found.items())][:20])
    result["removable"] = not result["reasons"]
    return result, plan


def servers_in(top) -> list:
    """top の中で動くよう登録した server。動いていなくても数える(片付けると起動できなくなる)。"""
    projects = data.load_projects()[0]
    found = [s for p in projects for s in p.servers if inside(os.path.realpath(s.folder), top)]
    if not found:
        return []
    from . import servers
    with closing(store.connect()) as db:
        states = {s.id: s.state for s in servers.listing(db, projects)}
    return ["%s (%s)" % (s.title, states.get(s.id, "stopped")) for s in found]


@contextmanager
def lock():
    """片付けを、同時に1つだけにする。"""
    folder = store.state_dir()
    folder.mkdir(mode=0o700, parents=True, exist_ok=True)
    fd = os.open(folder / "worktree-clean.lock", os.O_RDWR | os.O_CREAT, 0o600)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX)
        yield
    finally:
        os.close(fd)


def remove(result, plan, projects, caller):
    """worktree のロックを取り、もう一度確かめてから、worktree とブランチを消す。強制はしない。

    ロックの間は、この worktree で担当の起動を予約できない。予約が先なら、確かめ直したときに worker_active で残す。
    """
    try:
        with checkout_lock(result["path"]):
            return removing(result, projects, caller)
    except Error as e:
        return dict(result, removable=False, removed=False, branch_removed=False,
                    reasons=[dict(code=e.code, detail=str(e))])


def removing(result, projects, caller):
    again, plan = judge(result["path"], projects, caller)
    if again["reasons"] or again["head"] != result["head"]:
        if not again["reasons"]:
            again["reasons"].append(dict(code="changed", detail="The worktree changed after it was checked (%s → %s). Check it again"
                                         % (result["head"], again["head"])))
        again["removable"] = False
        return dict(again, removed=False, branch_removed=False)
    out = run(plan["main"], "worktree", "remove", again["path"])
    if out is None or out.returncode:
        again["reasons"].append(dict(code="git_refused", detail=(out.stderr.strip() if out else "Could not run git")))
        return dict(again, removable=False, removed=False, branch_removed=False)
    done = dict(again, removed=True, branch_removed=False)
    # ブランチは、取り込み済みのままで、どこにも出ていないときだけ消す。git branch -d も同じことを確かめる
    merged = run(plan["main"], "merge-base", "--is-ancestor", "refs/heads/" + plan["branch"], plan["default"])
    if merged is None or merged.returncode:
        done["reasons"].append(dict(code="branch_kept", detail="The branch was kept: it is no longer merged, or could not be checked"))
        return done
    out = run(plan["main"], "branch", "-d", plan["branch"])
    if out is None or out.returncode:
        done["reasons"].append(dict(code="branch_kept", detail="git branch -d refused: " + (out.stderr.strip() if out else "")))
    else:
        done["branch_removed"] = True
    return done


def handle(args):
    from .wake import caller
    projects, warnings = data.load_projects()
    if warnings and not projects:
        raise Error("unavailable", warnings[0])
    me = caller()
    results = []
    with lock():
        for target in dict.fromkeys(args.paths):
            result, plan = judge(target, projects, me)
            if args.dry_run or not result["removable"]:
                results.append(dict(result, removed=False, branch_removed=False))
            else:
                results.append(remove(result, plan, projects, me))
    return dict(dry_run=args.dry_run, worktrees=results)
