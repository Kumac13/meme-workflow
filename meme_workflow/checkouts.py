"""git の checkout(本体とリンク worktree)を調べる。隣に開くペインの場所と名前を決めるのに使う。tmux にも画面にも触らない。"""
import os
import sqlite3
import subprocess
from contextlib import closing
from dataclasses import dataclass
from fnmatch import fnmatch

from . import data, store, workers


@dataclass
class Checkout:
    top: str        # この checkout の一番上のフォルダ
    main: str       # 同じリポジトリの本体の checkout
    branch: str     # 出ているブランチ。無ければ commit の短い ID
    base: str       # 本体が出している commit。分からなければ空

    @property
    def linked(self) -> bool:
        return self.top != self.main


def git(folder: str, *args):
    """git の出力。失敗したら None。ほかの作業を待たせないよう、index の lock は取らない。"""
    try:
        out = subprocess.run(["git", "--no-optional-locks", "-C", folder, *args], stdin=subprocess.DEVNULL,
                             capture_output=True, encoding="utf-8", errors="surrogateescape", timeout=5)
    except (OSError, subprocess.SubprocessError):
        return None
    return out.stdout if out.returncode == 0 else None


def find(folder: str):
    """folder の入っている checkout。git 管理外なら None。"""
    top = git(folder, "rev-parse", "--show-toplevel")
    listed = git(folder, "worktree", "list", "--porcelain") if top else None
    if not listed:
        return None
    top = top.rstrip("\n")
    first = dict(line.partition(" ")[::2] for line in listed.split("\n\n")[0].splitlines())    # 先頭が本体
    dirs = git(folder, "rev-parse", "--path-format=absolute", "--git-dir", "--git-common-dir") or ""
    linked = len(set(dirs.splitlines())) == 2
    branch = (git(folder, "branch", "--show-current") or git(folder, "rev-parse", "--short", "HEAD") or "").strip()
    return Checkout(top, first["worktree"] if linked else top, branch, first.get("HEAD", "") if linked else "")


def title(kind: str, folder: str, checkout) -> str:
    """ペインの枠に出す名前。例: `tig   meme-workflow / wt:fix-agg (fix-agg)`、本体なら `tig   meme-workflow (main)`。"""
    if checkout is None:
        return "%s   %s" % (kind, data.short_path(folder))
    place = os.path.basename(checkout.main)
    if checkout.linked:
        place += " / wt:" + os.path.basename(checkout.top)
    return "%s   %s (%s)" % (kind, place, checkout.branch)


def latest(session_id: str) -> str:
    """会話が最後に担当を動かした、取り込み前の worktree のパス。無ければ空。

    取り込み前は、フォルダのあるリンク worktree で、担当が動いている、未コミットの変更がある、
    本体のブランチに入っていない commit がある、のどれかに当たるもの。
    """
    if not (store.state_dir() / "workflow.db").is_file():
        return ""
    try:
        with closing(store.connect()) as db:
            rows = db.execute("""SELECT w.cwd, max(d.state IN (?,?,?,?)) FROM dispatches d JOIN workers w ON w.id=d.worker_id
                                 WHERE d.parent_session=? GROUP BY w.cwd ORDER BY max(d.rowid) DESC""",
                              (*workers.ACTIVE, session_id)).fetchall()
    except (OSError, sqlite3.Error, store.Error):
        return ""
    trees = {}                             # 一番上のフォルダ → (checkout, 担当が動いているか)。下のフォルダで動いた担当もまとめる
    for cwd, running in rows:
        checkout = find(cwd) if os.path.isdir(cwd) else None
        if checkout is not None and checkout.linked:
            trees[checkout.top] = checkout, bool(running) or trees.get(checkout.top, (None, False))[1]
    for top, (checkout, running) in trees.items():
        if (running or git(top, "status", "--porcelain")
                or (checkout.base and git(top, "rev-list", "-n1", checkout.base + "..HEAD"))):
            return top
    return ""


def changed_files(top: str):
    """変更中のファイル(未追跡を含む)の、top からの相対パス。読めなければ None。

    消したファイルは開けないので含めない。vim が編集中に作る swap(.名前.swp など)も含めない。
    """
    out = git(top, "status", "--porcelain", "-z", "--untracked-files=all")
    if out is None:
        return None
    files, fields = [], iter(out.split("\0"))
    for field in fields:
        if not field:
            continue
        if field[0] in "RC" or field[1] in "RC":
            next(fields, None)             # 元の名前
        name = field[3:]
        if os.path.isfile(os.path.join(top, name)) and not fnmatch(os.path.basename(name), ".*.sw?"):
            files.append(name)
    return files
