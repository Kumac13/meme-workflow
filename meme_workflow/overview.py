"""一覧(TUI)で見せる、Project の worktree のようす。重なり・衝突(conflicts)と、片付けの事前判定(worktree clean --dry-run)。

判定は重い(git、DB、lsof)ので、一覧の描画やキーの処理では行わない。Surveys が Project ごとに裏のスレッドで1つずつ行い、
結果を覚えておく。一覧は覚えている結果を描くだけ。読むだけで、worktree、ブランチ、server には何もしない。

  重なり・衝突だけ(軽いほう) : Project ごとに EVERY 秒に1回
  片付けの事前判定(重いほう) : worktrees の行を選んでいる Project だけ。DETAIL_EVERY 秒に1回か、r を押したとき
"""
import os
import sqlite3
import threading
import time
from contextlib import closing

from . import conflicts, data, store
from .store import Error

EVERY = 60.0
DETAIL_EVERY = 60.0
AT_ONCE = 2         # 軽いほうを同時に調べる Project の数
# 一覧に出す並び。衝突 → 判定できない → 重なり → 同じ変更だけ
ORDER = {"conflict": 0, "unknown": 1, "overlap": 2, "included": 3, "same": 4}
MARK = {"conflict": "!", "unknown": "?", "overlap": "~", "included": "=", "same": "="}


def collect(project, projects, detail):
    """project のリポジトリ(メインフォルダと、外にあるサブフォルダ)の worktree を調べる。

    {repos: [conflicts.scan の結果], judged: {worktree: worktree clean の判定} か None, servers: {worktree: [server]}}
    detail が偽なら、片付けの事前判定と server は調べない(judged は None)。
    """
    from . import worktrees
    found, seen = [], set()
    for folder in (project.root, *data.outer_dirs(project)):
        result = conflicts.scan(folder)
        if result and result["repo"] not in seen:
            seen.add(result["repo"])
            found.append(result)
    judged, used = None, {}
    if detail:
        judged = {}
        with worktrees.one_listing():          # lsof は全体を読むので、worktree ごとではなく1回だけ
            for repo in found:
                for tree in repo["trees"]:
                    if tree["linked"]:
                        judged[tree["top"]] = worktrees.judge(tree["top"], projects, None)[0]     # 呼んだ親は分からない(端末の利用者)
        used = servers_in([t["top"] for repo in found for t in repo["trees"] if t["linked"]], projects)
    return dict(repos=found, judged=judged, servers=used)


def servers_in(tops, projects) -> dict:
    """{worktree: [(server の名前, 状態, [確かめている人])]}。登録した server のうち、フォルダがその中にあるもの。"""
    from . import servers
    from .worktrees import inside
    registered = [s for p in projects for s in p.servers]
    if not any(inside(os.path.realpath(s.folder), top) for s in registered for top in tops):
        return {}
    with closing(store.connect()) as db:
        listed = servers.listing(db, projects)
    found = {}
    for s in listed:
        top = max((t for t in tops if inside(os.path.realpath(s.folder), t)), key=len, default=None)
        if top:
            found.setdefault(top, []).append((s.title, s.state, [c["holder"] for c in s.checks]))
    return found


class Surveys:
    """Project ごとの調べた結果と、調べている途中か。スレッドから書き、一覧から読む。"""

    def __init__(self):
        self.lock = threading.Lock()
        self.results = {}       # Project の名前 → {"at", "detail_at", "found", "error"}
        self.running = {}       # Project の名前 → 調べている途中なら、詳しく調べているか

    def get(self, name):
        with self.lock:
            return dict(self.results[name]) if name in self.results else None

    def busy(self, name) -> bool:
        with self.lock:
            return name in self.running

    def due(self, name, detail, now=None) -> bool:
        """もう一度調べる頃か。"""
        now = time.time() if now is None else now
        with self.lock:
            if name in self.running:
                return False
            got = self.results.get(name)
        if got is None:
            return True
        if detail:
            return got.get("detail_at") is None or now - got["detail_at"] >= DETAIL_EVERY
        return now - got["at"] >= EVERY

    def request(self, project, projects, detail=False) -> bool:
        """裏で調べ始める。調べている途中なら何もしない。始めたら真。すぐ戻る。

        軽いほうは、同時に AT_ONCE 件まで(Project が多くても、git を一度に走らせすぎない)。詳しいほうは待たせない。
        """
        with self.lock:
            if project.name in self.running or not detail and len(self.running) >= AT_ONCE:
                return False
            self.running[project.name] = detail
        threading.Thread(target=self.work, args=(project, list(projects), detail), daemon=True).start()
        return True

    def work(self, project, projects, detail):
        try:
            found, error = collect(project, projects, detail), ""
        except (Error, OSError, sqlite3.Error, ValueError) as e:
            found, error = None, str(e) or type(e).__name__
        except Exception as e:     # 裏のスレッドで落ちると、ずっと「調べている途中」のままになる
            found, error = None, "%s: %s" % (type(e).__name__, e)
        now = time.time()
        with self.lock:
            old = self.results.get(project.name) or {}
            if found is not None and not detail and old.get("found") and old.get("detail_at"):
                # 軽いほうで調べ直したときも、前の片付けの判定は残す(古さは detail_at で分かる)
                found = dict(found, judged=old["found"]["judged"], servers=old["found"]["servers"])
            self.results[project.name] = dict(at=now, found=found if found is not None else old.get("found"), error=error,
                                              detail_at=now if detail and found is not None else old.get("detail_at"))
            del self.running[project.name]


# ---------- 一覧に出す文 ----------

def counts(got) -> dict:
    found = (got or {}).get("found")
    out = dict(conflict=0, unknown=0, overlap=0, same=0, linked=0)
    for repo in (found or {}).get("repos", []):
        out["linked"] += sum(t["linked"] for t in repo["trees"])
        for pair in repo["pairs"]:
            key = "same" if pair["status"] in ("same", "included") else pair["status"]
            out[key] += 1
    return out


def shown(got, busy) -> bool:
    """Project の中に worktrees の行を出すか。worktree が見つかったときと、読めなかったとき(0件と見分ける)。

    まだ調べていない間は出さない(worktree の無い Project の並びを変えない)。そのことは PROJECT の NOTE に出す。
    """
    if got is None:
        return False
    if got.get("found") is None:
        return bool(got.get("error"))
    return counts(got)["linked"] > 0


def row_text(got, busy) -> tuple:
    """worktrees の行の (左, 右, 目立たせ方)。目立たせ方は warn / bold / dim / ""。"""
    if got is None:
        return "worktrees", "checking", "dim"
    c = counts(got)
    left = "worktrees (%d)" % c["linked"] if got.get("found") is not None else "worktrees"
    if got.get("error") and got.get("found") is None:
        return left, "error", "bold"
    if c["conflict"]:
        return left, "%d conflict" % c["conflict"], "warn"
    if c["unknown"]:
        return left, "%d unknown" % c["unknown"], "bold"
    if c["overlap"]:
        return left, "%d overlap" % c["overlap"], ""
    return left, "no conflict", "dim"


def project_mark(got) -> str:
    """Project の行の右端に足す文。衝突と判定できない組があるときだけ。狭い一覧でも気付けるよう短くする。"""
    c = counts(got)
    if c["conflict"]:
        return "%d conflict" % c["conflict"]
    if c["unknown"]:
        return "%d unknown" % c["unknown"]
    return ""


def project_line(got, busy) -> str:
    """PROJECTS の階層の NOTE に出す1行。まだ調べていない、読めない、0件を見分ける。"""
    if got is None:
        return "worktrees: checking…"
    if got.get("found") is None:
        return "worktrees: could not check (%s)" % got.get("error")
    if not got["found"]["repos"]:
        return "worktrees: not a git repository"
    c = counts(got)
    if not c["linked"]:
        return "worktrees: none"
    parts = ["%d %s" % (c[k], k) for k in ("conflict", "unknown", "overlap", "same") if c[k]]
    return "worktrees: %d (%s)" % (c["linked"], ", ".join(parts) or "no conflict")


def name_of(top, repo, branch) -> str:
    """worktree の短い名前。本体は main checkout、ほかは wt:名前。ブランチを括弧に付ける。"""
    name = "main checkout" if top == repo else "wt:" + os.path.basename(top)
    return "%s (%s)" % (name, branch or "detached")


def workers_text(workers) -> str:
    if not workers:
        return "no worker"
    return ", ".join('"%s" %s' % (w["title"] or w["dispatch_id"][:8], w["state"]) for w in workers[:3]) + (
        " +%d" % (len(workers) - 3) if len(workers) > 3 else "")


def files_text(files, limit=5) -> str:
    return ", ".join(files[:limit]) + (" +%d more" % (len(files) - limit) if len(files) > limit else "")


def ago(seconds, now) -> str:
    return (data.elapsed(int(seconds * 1000), now) or "0s") + " ago"


def wrap_words(text, width, rest=None) -> list:
    """語の切れ目(空白)で折り返す。1語が幅を越えるとき(長いパスなど)だけ、語の途中で切る。

    1行目は width、2行目からは rest(省けば width)に収める。
    """
    rest = width if rest is None else rest
    out, cur = [], ""

    def room():
        return width if not out else rest

    for word in text.split(" "):
        joined = cur + " " + word if cur else word
        if data.text_width(joined) <= room():
            cur = joined
            continue
        if cur:
            out.append(cur)
            cur = ""
        while data.text_width(word) > room():
            piece = data.wrap(word, room())[0]
            out.append(piece)
            word = word[len(piece):]
        cur = word
    return out + [cur] if cur or not out else out


def wrap_lines(lines, width) -> list:
    """幅 width で折り返す。字下げした行は、続きも同じだけ(と2桁)下げて、どの項目の続きか分かるようにする。"""
    out, width = [], max(4, width)
    for line in lines:
        depth = len(line) - len(line.lstrip(" "))
        if not line.strip() or data.text_width(line) <= width:
            out.append(line)
            continue
        if depth + 2 >= width // 2:
            depth = 0
        first, *rest = wrap_words(line.strip(" "), width - depth, width - depth - 2)
        out.append(" " * depth + first)
        out.extend(" " * (depth + 2) + part for part in rest)
    return out


def note_lines(got, busy, width, now=None) -> list:
    """worktrees の行を選んだときに NOTE に出す行。# で始まる行は見出し。長い行は描くときに折り返す。"""
    now = time.time() if now is None else now
    head = []
    if busy:
        head.append("Checking…")
    if got is None:
        return head + ["", "r: check again   q: back to projects"]
    if got.get("error"):
        head.append("Could not check: %s" % got["error"])
    found = got.get("found")
    if found is None:
        return head + ["", "r: check again   q: back to projects"]
    checked = "conflicts checked %s" % ago(got["at"], now)
    cleaned = ("clean checked %s" % ago(got["detail_at"], now)) if got.get("detail_at") else "clean not checked yet"
    lines = head + [checked + ", " + cleaned, "r: check again   J/K: scroll   q: back", ""]
    if not found["repos"]:
        return lines + ["Not a git repository"]
    for repo in found["repos"]:
        names = {t["top"]: name_of(t["top"], repo["repo"], t["branch"]) for t in repo["trees"]}
        workers = {t["top"]: t["workers"] for t in repo["trees"]}
        if len(found["repos"]) > 1:
            lines.append("# " + data.tail(data.short_path(repo["repo"]), max(8, width - 4)))
        lines.append("# Conflicts and overlaps")
        pairs = sorted(repo["pairs"], key=lambda p: ORDER.get(p["status"], 9))
        if not pairs:
            lines.append("  none: no two worktrees change the same file")
        for pair in pairs:
            status = pair["status"]
            lines.append("%s %s: %s <-> %s" % (MARK.get(status, "?"), status, names.get(pair["a"], pair["a"]),
                                               names.get(pair["b"], pair["b"])))
            if status == "conflict":
                lines.append("    conflicts in: " + files_text(pair["conflict_files"]))
            elif status == "same":
                lines.append("    only the same changes (same commit). Nothing to adjust")
            elif status == "included":
                lines.append("    only the same changes (already in %s). Nothing to adjust" % names.get(
                    pair.get("included_in"), "the other"))
            elif status == "unknown":
                lines.append("    could not tell. Check again later")
            if status not in ("same", "included"):
                lines.append("    same files: " + files_text(pair["files"]))
                if pair["uncommitted_files"]:
                    lines.append("    not committed yet: " + files_text(pair["uncommitted_files"]))
                people = {side: pair.get(side + "_workers") or workers.get(pair[side]) for side in ("a", "b")}
                if not any(people.values()):
                    lines.append("    workers: none on either side")
                for side in ("a", "b") if any(people.values()) else ():
                    lines.append("    %s: %s" % (names.get(pair[side], pair[side]).split(" (")[0], workers_text(people[side])))
        lines += ["", "# Worktrees (worktree clean --dry-run)"]
        linked = [t for t in repo["trees"] if t["linked"]]
        if not linked:
            lines.append("  none")
        for tree in linked:
            lines.append(names[tree["top"]])
            lines.append("    " + data.tail(data.short_path(tree["top"]), max(8, width - 6)))
            lines.append("    workers: " + workers_text(tree["workers"]))
            judged = (found.get("judged") or {}).get(tree["top"]) if found.get("judged") is not None else None
            if found.get("judged") is None:
                lines.append("    clean: checking…" if busy else "    clean: not checked yet (r: check)")
            elif judged is None:
                lines.append("    clean: not checked (new worktree; r: check again)")
            elif judged["removable"]:
                lines.append("    clean: can be removed (worktree clean)")
            else:
                lines.append("    clean: kept")
                for reason in judged["reasons"]:
                    items = reason.get("items") or []
                    lines.append("      %s: %s" % (reason["code"], reason["detail"]))
                    if items:
                        lines.append("        " + files_text([str(i) for i in items], 3))
            for title, state, holders in (found.get("servers") or {}).get(tree["top"], []):
                lines.append("    server %s: %s%s" % (title, state, ("; checking: " + ", ".join(holders)) if holders else ""))
        lines.append("")
    return lines
