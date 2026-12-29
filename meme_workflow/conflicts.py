"""既定のブランチに入った変更と、残りの作業のブランチとの衝突を見つけ、直す側のセッションに知らせる。

裏の処理(watch.py)が sweep(conn, sessions) を繰り返し呼ぶ。画面にもユーザにも出さない。モデルは呼ばない。
作業ツリー、index、作業のブランチは変えない。書くのは、fetch による origin の既定のブランチの記録と、下の2つの表だけ。

- 対象は、ファイルを変える担当(edit)がリンク worktree で動いたブランチ。worktree を消した後も追えるよう、work_branches に残す
- そのうち知らせるのは、既定のブランチに向けた PR が開いているブランチだけ。gh で確かめられなければ、送らずに次の回で調べ直す
- 直すのは、残ったブランチの担当を動かしたセッション。終わっていれば、ぶつかった変更を取り込んだ側のセッション。
  どちらも終わっていれば、どちらかを開き直した後の sweep で知らせる。知らせたセッションが直す前に終わったときも同じ(release)
- 同じブランチと head には1回だけ知らせる。直す担当(依頼に衝突 ID が入っている)が終わった後も同じ変更とぶつかっていれば、
  もう1回だけ知らせる(REPAIRS)。そのブランチで担当が動いている間は、判定を待つ
- 読まれる前に衝突が無くなれば、知らせない。宛先のセッションが終わった知らせは宛先を空にし、いまも衝突していて PR が
  開いていると確かめ直してから、宛先を決めて渡す

渡し方は、担当が終わった知らせと同じ(notice.py、wake.py)。
"""
import json
import os
import subprocess
import time
import uuid

from . import notice, wake, workers
from .checkouts import git

# head は、既定のブランチに入る前に最後に見た commit、base はそのとき分かれていた commit。まだ commit が無ければどちらも空
SCHEMAS = ("""CREATE TABLE IF NOT EXISTS work_branches(
    dispatch_id TEXT PRIMARY KEY REFERENCES dispatches, repo TEXT NOT NULL, branch TEXT NOT NULL, head TEXT, base TEXT)""",
           # target は、ぶつかった既定のブランチの commit。state は conflict か resolved。notified は dispatches と同じ
           """CREATE TABLE IF NOT EXISTS conflict_notices(
    id TEXT PRIMARY KEY, repo TEXT NOT NULL, branch TEXT NOT NULL, head TEXT NOT NULL, target TEXT NOT NULL,
    dispatch_id TEXT NOT NULL REFERENCES dispatches, session TEXT NOT NULL, tries INTEGER NOT NULL, body TEXT NOT NULL,
    state TEXT NOT NULL, notified TEXT, created_at TEXT DEFAULT CURRENT_TIMESTAMP, UNIQUE(repo,branch,head,target))""")
REPAIRS = 2             # 同じ衝突を直させる回数の上限
FETCH_EVERY = 60        # 同じリポジトリを fetch する間隔の下限(秒)
PULLS_EVERY = 300       # push 済みなのに PR が見つからないとき、PR を調べ直す間隔の下限(秒)
LOOK_BACK = 100         # ぶつかった変更を探すときに、さかのぼる commit の数の上限
OTHERS = 20             # そのうち、どの作業が入れたものかを調べる数
SHOWN = 3               # 知らせに書く、取り込まれた変更と報告の数
FILES = 20              # 知らせに書くファイルの数
_fetched = {}           # リポジトリ → 最後に fetch した時刻
_pulls = {}             # リポジトリ → (調べたときの commit の並び, PR が開いているブランチ, 調べた時刻)
_merges = {}            # (commit, commit) → マージの結果。commit の中身は変わらないので、調べ直さない


# ---------- git ----------

def merge(repo, a, b):
    """2つの commit をマージした (tree, 衝突するファイル)。衝突しなければファイルは空。確かめられなければ None。"""
    if (a, b) in _merges:
        return _merges[a, b]
    try:
        out = subprocess.run(["git", "--no-optional-locks", "-C", repo, "merge-tree", "--write-tree", "--name-only",
                              "--no-messages", "-z", a, b], stdin=subprocess.DEVNULL, capture_output=True,
                             encoding="utf-8", errors="surrogateescape", timeout=30)
    except (OSError, subprocess.SubprocessError):
        return None
    tree, _, rest = out.stdout.partition("\0")
    files = sorted({name for name in rest.split("\0") if name})
    # commit が読めないときも 1 で終わる。衝突なら、tree の ID の後にファイル名が並ぶ
    if out.returncode not in (0, 1) or bool(files) != bool(out.returncode):
        return None
    if len(_merges) > 5000:
        _merges.clear()
    _merges[a, b] = tree, files
    return tree, files


def read(repo):
    """(既定のブランチの名前, その参照, その commit, {手元のブランチ: commit})。既定のブランチが分からなければ None。

    対象は PR なので、origin のものと比べる。手元の既定のブランチは、push していない commit を含みうる。
    """
    head = git(repo, "symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD")
    listed = git(repo, "for-each-ref", "--format=%(objectname) %(refname)", "refs/heads", "refs/remotes/origin")
    refs = {name: sha for sha, _, name in (line.partition(" ") for line in (listed or "").splitlines())}
    local = {name[len("refs/heads/"):]: sha for name, sha in refs.items() if name.startswith("refs/heads/")}
    for name in ([head.strip()[len("origin/"):]] if head else []) + ["main", "master", "trunk", "develop"]:
        tip = refs.get("refs/remotes/origin/" + name) or local.get(name)       # 手元のものは、まだ fetch していないときだけ
        if tip:
            return name, "origin/" + name, tip, local
    return None


def fetch(repo, name):
    """origin の既定のブランチだけを取り直す。作業ツリーも手元のブランチも変えない。失敗したら、次の回にやり直す。"""
    if time.monotonic() - _fetched.get(repo, float("-inf")) < FETCH_EVERY or git(repo, "remote", "get-url", "origin") is None:
        return
    _fetched[repo] = time.monotonic()
    try:
        # 端末から切り離し、認証の入力を求めさせない。GIT_ASKPASS が空なら、core.askPass と SSH_ASKPASS の画面も出ない
        subprocess.run(["git", "-C", repo, "fetch", "--quiet", "--no-tags", "--no-write-fetch-head", "--no-auto-maintenance",
                        "--no-recurse-submodules", "origin", "+refs/heads/%s:refs/remotes/origin/%s" % (name, name)],
                       stdin=subprocess.DEVNULL, capture_output=True, timeout=30, start_new_session=True,
                       env=dict(os.environ, GIT_TERMINAL_PROMPT="0", GIT_ASKPASS="", SSH_ASKPASS_REQUIRE="never"))
    except (OSError, subprocess.SubprocessError):
        pass


def pulls(repo, now, branches, branch):
    """既定のブランチに向けた PR が開いている、このリポジトリのブランチ。確かめられなければ None。

    既定のブランチか、branches の手元か origin の commit が変わったときだけ、gh で調べ直す。
    知りたい branch が push 済みなのに見つからないときは、後から PR が作られうるので、PULLS_EVERY ごとにも調べ直す。
    """
    name, _, tip, _ = now
    listed = git(repo, "for-each-ref", "--format=%(objectname) %(refname)", "refs/heads", "refs/remotes/origin")
    if listed is None:
        return None
    wanted = {prefix + branch for branch in branches for prefix in ("refs/heads/", "refs/remotes/origin/")}
    seen = tip, tuple(line for line in listed.splitlines() if line.partition(" ")[2] in wanted)
    before, found, at = _pulls.get(repo, (None, (), 0))
    pushed = any(line.endswith(" refs/remotes/origin/" + branch) for line in seen[1])
    if before == seen and (branch in found or not pushed or time.monotonic() - at < PULLS_EVERY):
        return found
    env = {k: v for k, v in os.environ.items() if k not in ("GH_REPO", "GIT_DIR", "GIT_WORK_TREE")}
    try:
        out = subprocess.run(["gh", "pr", "list", "--state", "open", "--base", name, "--limit", "1000",
                              "--json", "headRefName,isCrossRepository"], cwd=repo, stdin=subprocess.DEVNULL,
                             capture_output=True, encoding="utf-8", timeout=30, start_new_session=True,
                             env=dict(env, GH_PROMPT_DISABLED="1"))
        # fork からの PR は、ブランチの名前が同じでも別のもの
        found = {pr["headRefName"] for pr in json.loads(out.stdout) if not pr["isCrossRepository"]} if not out.returncode else None
    except (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError):
        found = None
    if found is not None:
        _pulls[repo] = seen, found, time.monotonic()
    return found


def landed(repo, base, tip, files) -> list:
    """分かれた後に既定のブランチに入った、files を変えた commit。(commit, 親の並び, 件名) を新しい順に。"""
    out = git(repo, "--literal-pathspecs", "log", "--first-parent", "--format=%H%x00%P%x00%s", "-n", str(LOOK_BACK),
              base + ".." + tip, "--", *files[:200])
    return [(sha, parents.split(), subject) for sha, parents, subject in
            (line.split("\0", 2) for line in (out or "").splitlines())]


def brought(repo, commit, head, base=None) -> bool:
    """既定のブランチの commit が、作業のブランチ(base で分かれて head まで進んだもの)を取り込んだものか。"""
    sha, parents, _ = commit
    if base and sha in (git(repo, "rev-list", head, "^" + base) or "").split():
        return True                 # fast-forward
    if len(parents) > 1:
        return head in (git(repo, "rev-list", sha, "^" + parents[0]) or "").split()
    # squash と rebase では commit が変わるので、マージした結果の中身で比べる
    result = merge(repo, parents[0], head) if parents else None
    return bool(result and not result[1] and result[0] == (git(repo, "rev-parse", sha + "^{tree}") or "").strip())


# ---------- 作業のブランチ ----------

def worktrees(folder):
    """(本体のフォルダ, {リンク worktree のフォルダ: ブランチ})。ブランチを出していないものは入れない。読めなければ None。"""
    listed = git(folder, "worktree", "list", "--porcelain")
    if not listed:
        return None
    entries = [dict(line.partition(" ")[::2] for line in entry.splitlines()) for entry in listed.split("\n\n") if entry.strip()]
    return entries[0]["worktree"], {os.path.realpath(e["worktree"]): e["branch"][len("refs/heads/"):]
                                    for e in entries[1:] if "branch" in e}


def created(top) -> float:
    """worktree を作った時刻。同じパスに作り直す前の担当を、いまのブランチに数えないために使う。"""
    st = os.stat(os.path.join(top, ".git"))
    return getattr(st, "st_birthtime", st.st_mtime)


def observe(db) -> list:
    """担当とブランチの対応と、ブランチのいまの commit を記録する。リポジトリ(本体のフォルダ)の並びを返す。"""
    known = {r["dispatch_id"] for r in db.execute("SELECT dispatch_id FROM work_branches")}
    trees, seen = {}, set()
    for row in db.execute("""SELECT d.id, d.checkout, d.parent_session, strftime('%s',d.created_at) AS at
                             FROM dispatches d JOIN workers w ON w.id=d.worker_id
                             WHERE w.mode='edit' AND d.checkout IS NOT NULL ORDER BY d.rowid DESC""").fetchall():
        top = os.path.realpath(row["checkout"])
        latest, _ = top not in seen, seen.add(top)
        # ブランチは担当が後から切り替えることがある。前の担当の分は、そのとき居たブランチのまま変えない
        if not row["parent_session"] or (row["id"] in known and not latest) or not os.path.isfile(os.path.join(top, ".git")):
            continue
        if top not in trees:
            found = worktrees(top) or ("", {})
            trees.update({path: (found[0], branch) for path, branch in found[1].items()})
        try:
            if top not in trees or int(row["at"]) < int(created(top)):
                continue
        except OSError:
            continue
        repo, branch = trees[top]
        db.execute("""INSERT INTO work_branches(dispatch_id,repo,branch) VALUES(?,?,?) ON CONFLICT(dispatch_id) DO UPDATE
                      SET repo=excluded.repo, branch=excluded.branch, head=NULL, base=NULL
                      WHERE repo<>excluded.repo OR branch<>excluded.branch""", (row["id"], repo, branch))
    repos = [r["repo"] for r in db.execute("SELECT DISTINCT repo FROM work_branches ORDER BY repo") if os.path.isdir(r["repo"])]
    for repo in repos:
        remember(db, repo, read(repo))
    return repos


def remember(db, repo, now):
    if not now:
        return
    _, _, tip, local = now
    line = None
    for row in db.execute("SELECT DISTINCT branch, head, base FROM work_branches WHERE repo=?", (repo,)).fetchall():
        head = local.get(row["branch"])
        if not head or (head == row["head"] and row["base"]):
            continue
        base = (git(repo, "merge-base", tip, head) or "").strip()
        if not base:
            continue
        if base == head:            # 取り込み済みか、まだ commit が無い。後のほうは、既定のブランチの commit をそのまま指す
            if row["head"]:
                continue
            line = line if line is not None else set((git(repo, "rev-list", "--first-parent", tip) or head).split())
            if head in line:
                continue
            base = None
        db.execute("UPDATE work_branches SET head=?, base=? WHERE repo=? AND branch=?", (head, base, repo, row["branch"]))


def works(db, repo) -> dict:
    """{ブランチ: そこで動いた担当の並び(新しい順)}。head と base はブランチのもので、取り込んだ後に動いた担当の行にも入れる。"""
    found = {}
    for row in db.execute("""SELECT b.branch, h.head, h.base, d.id, d.state, d.checkout, d.prompt, d.parent_session,
                             coalesce(d.title, c.title) AS title, """ + notice.FIXING + """ FROM work_branches b JOIN dispatches d ON d.id=b.dispatch_id
                             JOIN contexts c ON c.id=d.context_id
                             LEFT JOIN (SELECT branch, max(head) AS head, base FROM work_branches WHERE repo=? GROUP BY branch) h
                             ON h.branch=b.branch WHERE b.repo=? ORDER BY d.rowid DESC""", (repo, repo)):
        found.setdefault(row["branch"], []).append(row)
    return found


# ---------- 直す側 ----------

def first(sessions, rows):
    """rows の担当を動かしたセッションのうち、動いている最初のもの。(セッション, 全部終わっているか)。"""
    states = [(row["parent_session"], sessions.ended(row["parent_session"])) for row in rows]
    return next((sid for sid, ended in states if ended is False), None), all(ended for _, ended in states)


def owners(rows) -> list:
    """rows の担当のうち、そのブランチの作業をしたもの。ほかのセッションが代わりに衝突を直した分は、持ち主に数えない。"""
    return [row for row in rows if not row["fixing"]] or rows


def fixed(notice_id, rows) -> bool:
    """rows の担当に、その知らせの衝突を直させたか。"""
    return any(notice_id in row["prompt"] for row in rows)


def release(db, repo, everyone, sessions) -> None:
    """読む前か、直す前に、宛先のセッションが終わった知らせを、宛先の無い、まだ伝えていないものに戻す。

    judge が確かめ直して、いま直せるセッションに渡す。それまでは、開き直したセッションにも届かない。
    """
    for row in db.execute("""SELECT * FROM conflict_notices WHERE repo=? AND state='conflict' AND session<>''
                             AND rowid IN (SELECT max(rowid) FROM conflict_notices GROUP BY repo, branch)""", (repo,)).fetchall():
        mine = everyone.get(row["branch"], [])
        if not sessions.ended(row["session"]):
            continue
        if row["notified"] in ("sent", "hook", "read"):
            head = (git(repo, "rev-parse", "--verify", "--quiet", "refs/heads/" + row["branch"]) or "").strip()
            if any(r["state"] in workers.ACTIVE for r in mine) or (head != row["head"] and fixed(row["id"], mine)):
                continue
        db.execute("UPDATE conflict_notices SET notified=NULL, session='' WHERE id=? AND notified IS ?", (row["id"], row["notified"]))


# ---------- 知らせの文 ----------

def described(rows) -> str:
    """作業の題、目的、報告を読むコマンド。目的は、そのブランチの最初の依頼から取る。"""
    first = rows[-1]
    goal = workers.headline(None, first["prompt"])
    return "作業「%s」%s。目的と報告: %s" % (
        notice.label(first["title"], 80), "(依頼: %s)" % notice.label(goal, 80) if goal else "",
        "、".join("`meme-workflow worker result --json %s`" % row["id"] for row in rows[:SHOWN]))


def compose(key, tries, repo, now, branch, head, files, mine, theirs, session) -> str:
    name, ref, tip, _ = now
    plain = notice.plain
    own = any(row["parent_session"] == session for row in owners(mine))
    lines = ["[meme-workflow] 既定のブランチに入った変更と、作業のブランチ %s がぶつかりました。%s"
             "ユーザに聞いたり知らせたりせず、担当に直させてください。" % (
                 plain(branch), "" if own else "その作業のセッションは終わっているので、先に取り込んだ側のこのセッションが直します。"),
             "- 衝突 ID: %s(%d回目。知らせるのは%d回まで)" % (key, tries, REPAIRS),
             "- リポジトリ: %s" % plain(repo),
             "- ぶつかったファイル: %s%s" % ("、".join(plain(f) for f in files[:FILES]),
                                    " ほか%d件" % (len(files) - FILES) if len(files) > FILES else ""),
             "- 直す側: ブランチ %s、head %s、worktree %s。%s" % (plain(branch), head, plain(mine[0]["checkout"]), described(mine)),
             "- 相手: ブランチ %s、head %s" % (plain(ref), tip)]
    for (sha, _, subject), rows in theirs[:SHOWN]:
        lines.append("  - 入った変更 %s「%s」%s" % (sha, notice.label(subject, 80), "" if not rows else "。ブランチ %s、head %s。%s" % (
            plain(rows[0]["branch"]), rows[0]["head"], described(rows))))
    lines += ["- 手順: 相手の変更の目的を報告で確かめ、直す側のブランチの担当(worker result の worker_id)に、この知らせの全文(衝突 ID を含む)を "
              "`worker send` で渡す。担当の結果と質問は、ユーザに知らせず聞かず、このセッションで確かめて答える。%s"
              "ほかの依頼と混ぜず、単独の依頼で渡す。差し戻しと質問への回答にも、衝突 ID を入れる。"
              "担当が動いていれば、終わってから渡す。worktree が消えていても、`worker send` すれば自動で戻る。" % (
                  "" if own else "この PR の動作確認もマージの可否も、ユーザに聞かない。"),
              "  担当に頼むこと: `git fetch origin` の後に `git merge %s` で最新の %s を自分のブランチに取り込み、相手の依頼と報告を読んで、両方の目的を満たすように衝突を直す。"
              "両立しなければ、%s に入った変更に自分の側を合わせ、合わせた内容を報告に書く。"
              "テストを通して commit し、同じブランチに強制せずに push する。PR はマージしない。" % (
                  plain(ref), plain(name), plain(name))]
    return "\n".join(lines)


# ---------- 調べる ----------

def judge(db, repo, now, everyone, sessions) -> list:
    """残りのブランチを1つずつ調べる。everyone は works の答え。知らせを待っているセッションの並びを返す。"""
    name, _, tip, local = now
    waiting, opened = [], ()
    for branch, mine in everyone.items():
        if branch == name:
            continue
        head = local.get(branch)
        last = db.execute("SELECT * FROM conflict_notices WHERE repo=? AND branch=? ORDER BY rowid DESC LIMIT 1",
                          (repo, branch)).fetchone()
        result = merge(repo, tip, head) if head else ("", [])
        if result is None:
            continue
        files, commits = result[1], []
        if files:
            commits = landed(repo, (git(repo, "merge-base", tip, head) or "").strip(), tip, files)
            if any(brought(repo, c, head) for c in commits):
                files = []          # squash で取り込み済み。その後に同じ所が変わった
        if files:
            opened = None if opened is None else pulls(repo, now, everyone, branch)    # 確かめられなければ、この回はもう調べない
            if opened is None:
                continue            # 確かめられない。次の回に調べ直す
            files = files if branch in opened else []
        if not files:
            db.execute("UPDATE conflict_notices SET state='resolved' WHERE repo=? AND branch=? AND state='conflict'", (repo, branch))
            continue
        tries, unread = 1, None
        if last and last["state"] == "conflict":
            tries = last["tries"]
            if last["notified"] in ("sent", "hook", "read"):
                again = merge(repo, last["target"], head) if last["head"] != head else None
                if again is None or any(row["state"] in workers.ACTIVE for row in mine):
                    continue        # 知らせてから、まだ直していない
                if again[1] and not fixed(last["id"], mine):
                    continue        # 直す担当より前の、別の作業の commit
                tries = tries + 1 if again[1] else 1
                if tries > REPAIRS:
                    continue
            else:
                unread, here = last, not last["session"] or sessions.ended(last["session"])
                if here is False and ((last["head"], last["target"]) == (head, tip) or not notice.parse(last["notified"]).untold):
                    waiting.append(last["session"])
                    continue
                if here is None:
                    continue
        session, ended = first(sessions, owners(mine))
        if not session and not ended:
            continue
        others = [rows for b, rows in everyone.items() if b != branch and rows[0]["head"]]
        if not session and not first(sessions, [row for rows in others for row in rows])[0]:
            continue                # 直せるセッションが無い。開き直した後に、また調べる
        theirs = []
        for n, commit in enumerate(commits):
            found = [rows for rows in others if brought(repo, commit, rows[0]["head"], rows[0]["base"])] if n < OTHERS else []
            theirs.append((commit, next((r for r in found if r[0]["head"] in commit[1][1:]), found[0] if found else [])))
        session = session or first(sessions, [row for _, rows in theirs for row in rows])[0]
        if not session:
            continue
        if unread and not unread["session"]:
            _pulls.pop(repo, None)  # 宛先が居ない間に、PR が閉じられたかもしれない
            opened = pulls(repo, now, everyone, branch)
            if opened is None:
                continue
            if branch not in opened:
                db.execute("UPDATE conflict_notices SET state='resolved' WHERE id=?", (unread["id"],))
                continue
        key = unread["id"] if unread else str(uuid.uuid4())
        body = compose(key, tries, repo, now, branch, head, files, mine, theirs, session)
        if unread:
            # 読まれていない知らせは、いまの版と、いま直せるセッションに合わせて書き直す
            done = db.execute("""UPDATE OR IGNORE conflict_notices SET head=?, target=?, session=?, body=?, notified=?
                                 WHERE id=? AND notified IS ?""", (
                head, tip, session, body, unread["notified"] if session == unread["session"] else None, key, unread["notified"]))
        else:
            # 閉じた PR が開き直されると、同じ版の衝突が、解消した行のまま残っている
            done = db.execute("""INSERT INTO conflict_notices(id,repo,branch,head,target,dispatch_id,session,tries,body,state)
                                 VALUES(?,?,?,?,?,?,?,?,?,'conflict') ON CONFLICT(repo,branch,head,target) DO UPDATE
                                 SET id=excluded.id, dispatch_id=excluded.dispatch_id, session=excluded.session, tries=excluded.tries,
                                 body=excluded.body, state='conflict', notified=NULL WHERE state='resolved'""",
                              (key, repo, branch, head, tip, mine[0]["id"], session, tries, body))
        if done.rowcount == 1:
            waiting.append(session)
    return waiting


def sweep(conn, sessions) -> list:
    """登録済みの作業のブランチを全部調べ、ぶつかったものを直す側のセッションに知らせる。知らせを待っているセッションの並びを返す。

    繰り返し呼んでよい。conn は store.connect() のもの、sessions は watch.Sessions。重ねて呼んでも、同じ知らせは1つしか作らない。
    """
    waiting = []
    for repo in observe(conn):
        everyone = works(conn, repo)
        release(conn, repo, everyone, sessions)
        if not first(sessions, [row for rows in everyone.values() for row in rows])[0]:
            continue                # 直せるセッションが無い
        now = read(repo)
        if not now:
            continue
        fetch(repo, now[0])
        now = read(repo)
        if now:
            waiting += judge(conn, repo, now, works(conn, repo), sessions)
    waiting = list(dict.fromkeys(waiting))
    for session in waiting:
        wake.ensure(session)        # Codex の親は起こさない。次の発言の hook か、worker wait / result で渡す
    return waiting
