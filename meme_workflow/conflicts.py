"""同じリポジトリの worktree どうしで、同じファイルを変更しているもの(overlap)と、マージで衝突するもの(conflict)を見分ける。

読むだけで、作業ツリー、index、ブランチは変えない。どちらも知らせるだけで、担当の起動や作業は止めない。
"""
import os
import sqlite3
import subprocess
from contextlib import closing
from dataclasses import dataclass, field
from itertools import combinations

from . import data, store
from .checkouts import git
from .store import Error


@dataclass
class Tree:
    top: str
    head: str
    changed: set        # 分かれた後に変えたファイル。コミット済み、未コミット、未追跡のどれも含む。読めなければ None
    committed: set      # そのうち、コミット済みの変更があるもの
    pending: set = field(default_factory=set)       # そのうち、未コミットか未追跡の変更があるもの
    branch: str = ""


def register(groups):
    parser = groups.add_parser("conflicts", help="show worktrees that change the same files, and those that conflict when merged")
    parser.add_argument("--cwd", help="only the pairs with the worktree that has this folder")


def names(out) -> set:
    return {name for name in out.split("\0") if name}


def bases(repo, branch) -> list:
    """分かれた元とみなすブランチ。既定のブランチの、origin のものと手元のもの。"""
    head = git(repo, "symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD")
    found = set((git(repo, "for-each-ref", "--format=%(refname)", "refs/heads", "refs/remotes/origin") or "").split())
    for name in ([head.strip()[len("origin/"):]] if head else []) + ["main", "master", "trunk", "develop", branch]:
        refs = [ref for ref in ("refs/remotes/origin/" + name, "refs/heads/" + name) if ref in found]
        if refs:
            return refs
    return []


def read(top, head, refs, branch="") -> Tree:
    """worktree の変更を集める。改名は、元の名前と新しい名前の両方に数える。"""
    # 元のブランチを2つ渡すと、近いほうで分かれた commit になる。push していない取り込みを、変更に数えない
    base = git(top, "merge-base", head, *refs) if refs else None
    if not base:
        return Tree(top, head, None, set(), set(), branch)
    base = base.strip()
    diff = "diff", "--name-only", "--no-renames", "-z"
    outs = (git(top, *diff, base, head), git(top, *diff, "HEAD"),
            git(top, "ls-files", "--others", "--exclude-standard", "-z"))
    if None in outs:
        return Tree(top, head, None, set(), set(), branch)
    committed, edited, untracked = map(names, outs)
    return Tree(top, head, committed | edited | untracked, committed, edited | untracked, branch)


def merge(repo, a, b):
    """2つの commit をマージすると衝突するファイル。衝突しなければ空。確かめられなければ None。"""
    try:
        out = subprocess.run(["git", "--no-optional-locks", "-C", repo, "merge-tree", "--write-tree", "--name-only",
                              "--no-messages", "-z", a, b], stdin=subprocess.DEVNULL, capture_output=True,
                             encoding="utf-8", errors="surrogateescape", timeout=30)
    except (OSError, subprocess.SubprocessError):
        return None
    if out.returncode == 0:
        return []
    # commit が読めないときも 1 で終わる。衝突なら、tree の ID の後にファイル名が並ぶ
    return sorted(names(out.stdout.partition("\0")[2])) or None if out.returncode == 1 else None


def compare(repo, a, b):
    """2つの worktree の関係。同じファイルを変更していなければ None。"""
    pair = dict(repo=repo, a=a.top, b=b.top, status="unknown", files=[], conflict_files=[], uncommitted_files=[],
                a_branch=a.branch, b_branch=b.branch)
    if a.changed is None or b.changed is None:
        # 片方に変更が無いと分かっていれば、もう片方が読めなくても重ならない
        return None if set() in (a.changed, b.changed) else pair
    files = a.changed & b.changed
    pair["files"] = sorted(files)
    if not files:
        return None
    pair["status"] = "overlap"
    # マージを試せるのは、両方でコミット済みで、どちらにも未コミットの変更が無いファイルだけ。残りは、コミットした後に確かめ直す
    pair["uncommitted_files"] = sorted(files - ((a.committed & b.committed) - a.pending - b.pending))
    if not files & (a.pending | b.pending):
        # 同じ commit(same)か、片方がもう一方に入っている(included)なら、同じ変更しかない。調整することは無い
        # (例えば、確かめるために本体で担当のブランチを出しているとき)。未コミットの変更が重なれば、ここでは決めない
        if a.head == b.head:
            pair["status"] = "same"
            return pair
        for inner, outer in ((a, b), (b, a)):
            if git(repo, "merge-base", "--is-ancestor", inner.head, outer.head) is not None:
                pair["status"], pair["included_in"] = "included", outer.top
                return pair
    if a.committed & b.committed and a.head != b.head:
        found = merge(repo, a.head, b.head)
        if found is None:
            pair["status"] = "unknown"
        elif found:
            pair["status"], pair["conflict_files"] = "conflict", found
    return pair


def owners(tops) -> dict:
    """{worktree の一番上のフォルダ: そこで動いた担当の並び}。ファイルを変える担当(edit)と、いま動いている担当を、新しい順に出す。

    担当の作業フォルダは、それを含む一番深い worktree に数える(本体のフォルダの下に worktree があるため)。
    """
    found = {top: [] for top in tops}
    if not (store.state_dir() / "workflow.db").is_file():
        return found
    from .workers import ACTIVE
    try:
        with closing(store.connect()) as db:
            rows = db.execute("""SELECT w.id AS worker_id, w.cwd, w.mode, d.id AS dispatch_id, d.title, d.state, d.parent_session
                                 FROM workers w JOIN dispatches d ON d.rowid=(SELECT max(rowid) FROM dispatches WHERE worker_id=w.id)
                                 ORDER BY d.rowid DESC""").fetchall()
    except (OSError, sqlite3.Error, Error):
        return found
    for row in rows:
        if row["mode"] != "edit" and row["state"] not in ACTIVE:
            continue
        cwd = os.path.realpath(row["cwd"])
        inside = [top for top in tops if cwd == top or cwd.startswith(top.rstrip("/") + "/")]
        if inside:
            found[max(inside, key=len)].append({k: row[k] for k in (
                "worker_id", "dispatch_id", "title", "state", "parent_session")})
    return found


def in_repo(folder, only=None) -> list:
    """folder の入っているリポジトリの worktree を2つずつ比べる。(本体のフォルダ, 結果の並び) を返す。git 管理外なら None。

    only に worktree の一番上のフォルダを渡すと、それを含む組だけを比べる。
    """
    found = scan(folder, only)
    return None if found is None else (found["repo"], found["pairs"])


def scan(folder, only=None):
    """in_repo と同じく比べ、worktree の並び(trees)も返す。{repo, trees, pairs}。git 管理外なら None。

    trees の1つは {top, branch, head, linked, locked, workers}。workers は owners と同じ。
    """
    listed = git(folder, "worktree", "list", "--porcelain")
    if listed is None:
        parents = [folder]
        while os.path.dirname(parents[-1]) != parents[-1]:
            parents.append(os.path.dirname(parents[-1]))
        if not os.path.isdir(folder) or not any(os.path.exists(os.path.join(p, ".git")) for p in parents):
            return None
        raise Error("unavailable", "Could not read the worktrees of %s" % folder)
    entries = [dict(line.partition(" ")[::2] for line in entry.splitlines()) for entry in listed.split("\n\n") if entry.strip()]
    repo = entries[0]["worktree"]
    refs = bases(repo, entries[0].get("branch", "")[len("refs/heads/"):])
    trees = [read(e["worktree"], e["HEAD"], refs, e.get("branch", "")[len("refs/heads/"):])
             for e in entries if "bare" not in e and os.path.isdir(e["worktree"])]
    only = only and os.path.realpath(only)
    pairs = [pair for a, b in combinations(trees, 2) if only in (None, os.path.realpath(a.top), os.path.realpath(b.top))
             for pair in [compare(repo, a, b)] if pair]
    people = owners([os.path.realpath(t.top) for t in trees]) if pairs or only is None else {}
    for pair in pairs:
        pair["a_workers"], pair["b_workers"] = (people.get(os.path.realpath(pair[k]), []) for k in ("a", "b"))
    shown = {e["worktree"]: e for e in entries}
    listed = [dict(top=t.top, branch=t.branch, head=t.head, linked=t.top != repo, locked="locked" in shown[t.top],
                   workers=people.get(os.path.realpath(t.top), [])) for t in trees]
    return dict(repo=repo, trees=listed, pairs=pairs)


def around(folder):
    """folder の入っている worktree と、同じリポジトリのほかの worktree との組。git 管理外なら空。読めなければ Error。"""
    if not folder or not os.path.isdir(folder):
        return []
    top = git(folder, "rev-parse", "--show-toplevel")
    if top is None:
        found = in_repo(folder)          # git 管理外なら None。リポジトリが読めなければ Error
        return [] if found is None else found[1]
    found = in_repo(folder, top.rstrip("\n"))
    return found[1] if found else []


def handle(args):
    if args.cwd:
        folder = os.path.realpath(os.path.expanduser(args.cwd))
        if not os.path.isdir(folder):
            raise Error("invalid", "Not a directory: %s" % args.cwd)
        return dict(conflicts=around(folder))
    projects, warnings = data.load_projects()
    if warnings and not projects:
        raise Error("unavailable", warnings[0])
    found = {}
    for folder in dict.fromkeys(f for p in projects for f in (p.root, *data.outer_dirs(p))):
        result = in_repo(folder)
        if result:
            found[result[0]] = result[1]
    return dict(conflicts=[pair for pairs in found.values() for pair in pairs])
