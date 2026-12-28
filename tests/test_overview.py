"""一覧に出す worktree のようす(overview)。文の作り方、裏で調べる仕組み、本物の git での結果。"""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import threading
import time
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from meme_workflow import data, overview

REPO = "/r/repo"


def tree(top, branch, workers=(), linked=True):
    return dict(top=top, branch=branch, head="h-" + branch, linked=linked, locked=False, workers=list(workers))


def pair(a, b, status, files=("f",), **extra):
    return dict(dict(repo=REPO, a=a, b=b, status=status, files=list(files), conflict_files=[], uncommitted_files=[],
                     a_workers=[], b_workers=[]), **extra)


def got(pairs=(), trees=None, judged=None, servers=None, error="", at=1000.0, detail_at=None):
    trees = [tree(REPO, "main", linked=False), tree("/r/a", "a"), tree("/r/b", "b")] if trees is None else trees
    found = dict(repos=[dict(repo=REPO, trees=trees, pairs=list(pairs))], judged=judged, servers=servers or {})
    return dict(at=at, detail_at=detail_at, found=found, error=error)


class Texts(unittest.TestCase):
    def test_not_checked_error_and_none_are_told_apart(self):
        cases = [
            (None, False, "worktrees: checking…", ("worktrees", "checking", "dim")),
            (dict(at=1, found=None, error="boom", detail_at=None), True, "worktrees: could not check (boom)",
             ("worktrees", "error", "bold")),
            (dict(at=1, found=dict(repos=[], judged=None, servers={}), error="", detail_at=None), False,
             "worktrees: not a git repository", None),
            (got(trees=[tree(REPO, "main", linked=False)]), False, "worktrees: none", None),
            (got(), True, "worktrees: 2 (no conflict)", ("worktrees (2)", "no conflict", "dim")),
        ]
        for value, shown, line, row in cases:
            with self.subTest(line=line):
                self.assertEqual(overview.project_line(value, False), line)
                self.assertEqual(overview.shown(value, False), shown)
                if row:
                    self.assertEqual(overview.row_text(value, False), row)
                self.assertEqual(overview.project_mark(value), "")

    def test_problems_come_first_and_the_same_changes_are_not_problems(self):
        value = got([pair("/r/a", "/r/b", "overlap"), pair(REPO, "/r/a", "same"), pair(REPO, "/r/b", "included")])
        self.assertEqual(overview.row_text(value, False), ("worktrees (2)", "1 overlap", ""))
        self.assertEqual(overview.project_mark(value), "")       # 重なりだけなら、Project の行は騒がない
        self.assertEqual(overview.project_line(value, False), "worktrees: 2 (1 overlap, 2 same)")
        value = got([pair(REPO, "/r/a", "same")])
        self.assertEqual(overview.row_text(value, False), ("worktrees (2)", "no conflict", "dim"))
        value = got([pair("/r/a", "/r/b", "unknown"), pair(REPO, "/r/a", "conflict"), pair(REPO, "/r/b", "conflict")])
        self.assertEqual(overview.row_text(value, False), ("worktrees (2)", "2 conflict", "warn"))
        self.assertEqual(overview.project_mark(value), "2 conflict")
        value = got([pair("/r/a", "/r/b", "unknown")])
        self.assertEqual((overview.row_text(value, False)[1:], overview.project_mark(value)),
                         (("1 unknown", "bold"), "1 unknown"))
        # 前に調べた結果があって、調べ直しに失敗したときは、前の結果を出したまま失敗を伝える
        value = dict(got([pair(REPO, "/r/a", "conflict")]), error="git failed")
        self.assertEqual(overview.row_text(value, False)[1], "1 conflict")
        self.assertIn("Could not check: git failed", overview.note_lines(value, False, 60, now=1000))

    def test_note_tells_who_what_and_why(self):
        worker = dict(worker_id="w1", dispatch_id="d1234567890", title="fix login", state="running", parent_session="p")
        value = got([
            pair("/r/a", "/r/b", "conflict", ["f", "g"], conflict_files=["f"], uncommitted_files=["g"], a_workers=[worker]),
            pair(REPO, "/r/b", "same"),
            pair(REPO, "/r/a", "included", included_in="/r/a"),
        ], trees=[tree(REPO, "verify/1", linked=False), tree("/r/a", "a", [worker]), tree("/r/b", "b")],
            judged={"/r/a": dict(removable=False, reasons=[
                dict(code="worker_active", detail="A worker is running", items=["d1 fix login (running)"]),
                dict(code="not_merged", detail="The branch has commits that are not in main")]),
                "/r/b": dict(removable=True, reasons=[])},
            servers={"/r/a": [("web", "running", ["parent-1"])]}, detail_at=990.0)
        lines = overview.note_lines(value, False, 80, now=1060)
        self.assertEqual(lines[0], "conflicts checked 1m ago, clean checked 1m ago")
        body = "\n".join(lines)
        for text in ["! conflict: wt:a (a) <-> wt:b (b)", "    conflicts in: f", "    same files: f, g",
                     "    not committed yet: g", '    wt:a: "fix login" running', "    wt:b: no worker",
                     "= same: main checkout (verify/1) <-> wt:b (b)",
                     "    only the same changes (same commit). Nothing to adjust",
                     "    only the same changes (already in wt:a (a)). Nothing to adjust",
                     "    clean: kept", "      worker_active: A worker is running", "        d1 fix login (running)",
                     "      not_merged: The branch has commits that are not in main",
                     "    server web: running; checking: parent-1", "    clean: can be removed (worktree clean)"]:
            self.assertIn(text, body)
        # 衝突が先、同じ変更だけの組は後
        self.assertLess(body.index("! conflict"), body.index("= same"))
        self.assertNotIn("same files: f\n", body.split("= same")[1].split("# Worktrees")[0])

    def test_before_the_detail_and_while_checking(self):
        value = got([pair("/r/a", "/r/b", "overlap")])
        self.assertIn("    clean: not checked yet (r: check)", overview.note_lines(value, False, 60, now=1000))
        lines = overview.note_lines(value, True, 60, now=1000)
        self.assertEqual(lines[0], "Checking…")
        self.assertIn("    clean: checking…", lines)
        value["found"]["judged"] = {}                            # 詳しく調べた後に出てきた worktree
        self.assertIn("    clean: not checked (new worktree; r: check again)", overview.note_lines(value, False, 60, now=1000))
        self.assertEqual(overview.note_lines(None, True, 60), ["Checking…", "", "r: check again   q: back to projects"])

    def test_narrow_and_long_paths(self):
        long = "/very/long/path/to/some/worktrees/" + "deep-" * 10 + "name"
        value = got([pair(REPO, long, "overlap", ["src/" + "x" * 50 + ".py"])],
                    trees=[tree(REPO, "main", linked=False), tree(long, "feature/" + "y" * 30)])
        for width in (20, 30, 45):
            with self.subTest(width=width):
                lines = overview.wrap_lines(overview.note_lines(value, False, width, now=1000), width)
                self.assertTrue(all(data.text_width(line) <= width for line in lines), lines)
                body = "\n".join(lines)
                self.assertIn("…", body)                          # パスは末尾を残して切る
                self.assertIn("name", body)
        wrapped = overview.wrap_lines(["    same files: " + "a" * 40], 30)
        self.assertEqual([line[:6] for line in wrapped[1:]], ["      "] * len(wrapped[1:]))   # 続きは字下げしたまま
        path = "/private/tmp/" + "x" * 50 + "/repo-a/.claude/worktrees/fix"
        wrapped = overview.wrap_lines(["      in_use: Processes are using the folder", "        1 Python: " + path], 30)
        self.assertEqual(wrapped[:2], ["      in_use: Processes are", "        using the folder"])    # 語の途中で切らない
        self.assertEqual("".join(line.strip() for line in wrapped[3:]), path)       # 長いパスは、空白を足さずに切る
        self.assertTrue(all(data.text_width(line) <= 30 for line in wrapped))


class Background(unittest.TestCase):
    def setUp(self):
        self.gate = threading.Event()
        self.calls = []

        def collect(project, projects, detail):
            self.calls.append((project.name, detail))
            self.gate.wait(5)
            if project.name == "bad":
                raise OSError("cannot read")
            found = got()["found"]
            if detail:
                found = dict(found, judged={"/r/a": dict(removable=True, reasons=[])}, servers={})
            return found
        start = patch.object(overview, "collect", collect)
        start.start()
        self.addCleanup(start.stop)
        self.addCleanup(self.gate.set)

    def wait(self, surveys, name):
        for _ in range(500):
            if not surveys.busy(name):
                return
            time.sleep(0.01)
        self.fail("still checking")

    def test_request_returns_at_once_and_runs_once(self):
        surveys, p = overview.Surveys(), SimpleNamespace(name="p")
        began = time.monotonic()
        self.assertTrue(surveys.request(p, [p]))
        self.assertLess(time.monotonic() - began, 0.5)           # 調べ終わるのを待たない
        self.assertTrue(surveys.busy("p"))
        self.assertFalse(surveys.request(p, [p], detail=True))   # 同じ Project を重ねて調べない
        self.assertFalse(surveys.due("p", False))
        self.assertIsNone(surveys.get("p"))
        self.gate.set()
        self.wait(surveys, "p")
        self.assertEqual(self.calls, [("p", False)])
        self.assertIsNotNone(surveys.get("p")["found"])
        now = surveys.get("p")["at"]
        self.assertFalse(surveys.due("p", False, now + overview.EVERY - 1))
        self.assertTrue(surveys.due("p", False, now + overview.EVERY))
        self.assertTrue(surveys.due("p", True, now))             # 詳しいほうはまだ

    def test_light_check_keeps_the_detail_and_errors_keep_the_last_result(self):
        self.gate.set()
        surveys, p = overview.Surveys(), SimpleNamespace(name="p")
        surveys.request(p, [p], detail=True)
        self.wait(surveys, "p")
        detail_at = surveys.get("p")["detail_at"]
        self.assertIsNotNone(detail_at)
        surveys.request(p, [p])
        self.wait(surveys, "p")
        value = surveys.get("p")
        self.assertEqual((value["detail_at"], value["found"]["judged"]), (detail_at, {"/r/a": dict(removable=True, reasons=[])}))
        bad = SimpleNamespace(name="bad")
        surveys.request(bad, [bad])
        self.wait(surveys, "bad")
        self.assertEqual((surveys.get("bad")["found"], surveys.get("bad")["error"]), (None, "cannot read"))
        self.assertTrue(overview.shown(surveys.get("bad"), False))

    def test_unexpected_failures_do_not_stay_checking(self):
        self.gate.set()
        surveys, p = overview.Surveys(), SimpleNamespace(name="p")
        with patch.object(overview, "collect", side_effect=KeyError("x")):
            surveys.request(p, [p])
            self.wait(surveys, "p")
        self.assertIn("KeyError", surveys.get("p")["error"])

    def test_light_checks_run_a_few_at_a_time(self):
        surveys = overview.Surveys()
        names = [SimpleNamespace(name="p%d" % i) for i in range(4)]
        started = [surveys.request(p, names) for p in names]
        self.assertEqual(started, [True] * overview.AT_ONCE + [False] * (4 - overview.AT_ONCE))
        self.assertTrue(surveys.request(names[-1], names, detail=True))   # 選んでいる Project の詳しいほうは待たせない
        self.gate.set()
        for p in names:
            self.wait(surveys, p.name)


class Screen(unittest.TestCase):
    """一覧の上の worktrees の行。調べた結果は置いておき、キーと描き方を確かめる。"""

    def setUp(self):
        import curses
        from test_original_tui import OriginalScreen, Terminal
        from meme_workflow import tui
        self.tui, self.curses, self.Terminal = tui, curses, Terminal
        OriginalScreen.setUp(self)              # Project main(Review が動いている)と other
        self.requested = []
        self.screen.surveys.request = lambda project, projects, detail=False: self.requested.append((project.name, detail))
        now = time.time()
        self.main_tree = str(self.main)
        self.put("main", [pair(self.main_tree, "/r/a", "conflict", conflict_files=["f"]),
                          pair("/r/a", "/r/b", "same")], now)
        self.put("other", None, now)

    replace = __import__("test_original_tui").OriginalScreen.replace
    press = __import__("test_original_tui").OriginalScreen.press

    def put(self, name, pairs, now):
        trees = [tree(self.main_tree, "main", linked=False)] + ([tree("/r/a", "a"), tree("/r/b", "b")] if pairs is not None else [])
        value = got(pairs or [], trees=trees, at=now, detail_at=now,
                    judged={"/r/a": dict(removable=False, reasons=[dict(code="untracked", detail="There are untracked files",
                                                                        items=["notes.txt"])]),
                            "/r/b": dict(removable=True, reasons=[])})
        value["found"]["repos"][0]["repo"] = self.main_tree
        self.screen.surveys.results[name] = value

    def test_entry_keys_and_return(self):
        frame = self.press()
        first = frame.splitlines()[0]
        self.assertTrue(first.startswith(" main") and "1 conflict" in first, first)      # 閉じた Project の行でも気付ける
        self.assertIn("worktrees (2)", frame)
        self.assertIn("worktrees: 2 (1 conflict, 1 same)", frame)                       # PROJECT の NOTE
        self.assertEqual(self.requested, [])                     # 調べたばかりなので、調べ直さない
        frame = self.press("j", "j")
        self.assertEqual((self.screen.level, self.screen.current().kind), (self.tui.SESSIONS, "worktrees"))
        self.assertEqual(self.screen.target_pane(), "")         # 右には何も借りない
        for text in ("WORKTREES", "! conflict: main checkout (main) <-> wt:a (a)", "= same: wt:a (a) <-> wt:b (b)",
                     "untracked: There are untracked files", "notes.txt", "r: check again"):
            self.assertIn(text, frame)
        self.assertIn("clean: can be removed", self.press("J", "J", "J", "J", "J"))      # NOTE の下のほう
        self.assertIn("Checking worktrees of main", self.press("r"))
        self.assertEqual(self.requested, [("main", True)])
        self.assertIn("Not available on worktrees", self.press("x"))
        self.assertIn("Details are in the note below", self.press("\n"))
        self.assertEqual(self.screen.current().kind, "worktrees")
        self.put("main", [pair("/r/a", "/r/b", "same")], time.time())     # 衝突が無くなった
        frame = self.press()
        self.assertEqual(self.screen.current().kind, "worktrees")          # 選んでいる行はそのまま
        self.assertNotIn("1 conflict", frame)
        self.assertIn("no conflict", frame)
        self.press("q")
        self.assertEqual((self.screen.level, self.screen.ws), (self.tui.PROJECTS, "main"))
        frame = self.press("j", "j", "j")
        self.assertEqual(self.screen.ws, "other")                # other には worktree が無いので、行も無い
        self.assertIn("worktrees: none", frame)

    def test_not_checked_and_errors(self):
        self.screen.surveys.results.clear()
        frame = self.press()
        self.assertNotIn("worktrees (", frame)                    # まだ調べていない Project の並びは変えない
        self.assertIn("worktrees: checking…", frame)
        self.assertEqual(sorted(self.requested), [("main", False), ("other", False)])
        self.screen.surveys.results["main"] = dict(at=time.time(), detail_at=None, found=None, error="git failed")
        frame = self.press("j", "j")
        self.assertIn("worktrees", frame)
        self.assertIn("error", frame)
        self.assertIn("Could not check: git failed", frame)

    def test_narrow(self):
        self.window.size = (24, 40)
        self.screen.surveys.results["main"]["found"]["repos"][0]["trees"][1]["top"] = "/r/" + "long-" * 12 + "a"
        frame = self.press("j", "j")
        self.assertTrue(all(len(line) <= 40 for line in frame.splitlines()), frame)
        self.assertIn("1 conflict", frame.splitlines()[0])
        self.assertIn("worktrees (2)", frame)
        self.press("J", "J", "J")
        self.assertGreater(self.screen.note_top, 0)              # 長い NOTE は J で送れる

    def test_help(self):
        parts = self.tui.help_parts(self.tui.SESSIONS, False, False, worktrees=True)
        self.assertIn("r: check again", parts)
        self.assertIn("q: back to projects", parts)
        self.assertNotIn("x: close", parts)
        self.assertEqual(self.tui.help_parts(self.tui.PROJECTS, False, False, worktrees=True),
                         self.tui.help_parts(self.tui.PROJECTS, False, False))


class Real(unittest.TestCase):
    """本物の git で、重なり・衝突と片付けの事前判定をまとめて調べる。読むだけで、何も変えない。"""

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name).resolve()
        env = patch.dict(os.environ, dict(HOME=str(self.home), PATH=os.environ["PATH"], GIT_CONFIG_NOSYSTEM="1",
                                          MEME_WORKFLOW_CLAUDE_HOME=str(self.home)), clear=True)
        env.start()
        self.addCleanup(env.stop)
        self.repo = self.home / "repo"
        self.repo.mkdir()
        self.git(self.repo, "init", "-q", "-b", "main")
        (self.repo / "f").write_text("".join("%d\n" % n for n in range(12)))
        self.commit(self.repo)
        (self.home / "projects.json").write_text(json.dumps(dict(version=1, projects=[dict(name="p", root=str(self.repo))])))

    def git(self, folder, *args):
        return subprocess.run(["git", "-C", str(folder), "-c", "user.name=t", "-c", "user.email=t@example.com", *args],
                              check=True, capture_output=True, text=True).stdout.strip()

    def commit(self, folder):
        self.git(folder, "add", ".")
        self.git(folder, "commit", "-qm", "work")

    def worktree(self, name, start="main", line="x"):
        path = self.home / name
        self.git(self.repo, "worktree", "add", "-q", "-b", name, str(path), start)
        text = (path / "f").read_text().splitlines(True)
        text[2] = line + "\n"
        (path / "f").write_text("".join(text))
        self.commit(path)
        return path

    def test_collect(self):
        a = self.worktree("a", line="a")
        self.worktree("b", line="b")
        self.git(self.repo, "worktree", "add", "-q", "-b", "c", str(self.home / "c"), "a")   # a と同じ版
        (self.home / "b" / "notes.txt").write_text("keep me")
        projects, _ = data.load_projects()
        before = [self.git(f, "status", "--porcelain") for f in (self.repo, a, self.home / "b", self.home / "c")]
        light = overview.collect(projects[0], projects, False)
        self.assertIsNone(light["judged"])
        found = overview.collect(projects[0], projects, True)
        self.assertEqual([self.git(f, "status", "--porcelain") for f in (self.repo, a, self.home / "b", self.home / "c")],
                         before)
        statuses = sorted((Path(p["a"]).name, Path(p["b"]).name, p["status"]) for p in found["repos"][0]["pairs"])
        self.assertEqual(statuses, [("a", "b", "conflict"), ("a", "c", "same"), ("b", "c", "conflict")])
        codes = {Path(top).name: [r["code"] for r in v["reasons"]] for top, v in found["judged"].items()}
        self.assertIn("not_merged", codes["a"])
        self.assertIn("untracked", codes["b"])
        self.assertIn("not_worker_worktree", codes["c"])
        body = "\n".join(overview.note_lines(dict(at=time.time(), detail_at=time.time(), found=found, error=""), False, 70))
        self.assertIn("! conflict: wt:a (a) <-> wt:b (b)", body)
        self.assertIn("= same: wt:a (a) <-> wt:c (c)", body)
        self.assertIn("      untracked: There are untracked files", body)
        self.assertIn("        notes.txt", body)
        self.assertIsNotNone(self.git(self.repo, "rev-parse", "--verify", "c"))      # 何も消していない

    def test_lsof_runs_once_per_check(self):
        from meme_workflow import worktrees
        for name in ("a", "b", "c"):
            self.worktree(name, line=name)
        projects, _ = data.load_projects()
        run, calls = subprocess.run, []

        def counted(args, *rest, **kwargs):
            if os.path.basename(args[0]) == "lsof":
                calls.append(args)
            return run(args, *rest, **kwargs)
        with patch.object(worktrees.subprocess, "run", counted):
            found = overview.collect(projects[0], projects, True)
            self.assertEqual(len(found["judged"]), 3)
            self.assertEqual(len(calls), 1)                      # worktree ごとには読まない
            worktrees.opened(str(self.repo))
            worktrees.opened(str(self.repo))
            self.assertEqual(len(calls), 3)                      # まとめて見る外(片付けるとき)は、毎回読む

    def test_servers_in_the_worktrees(self):
        a = self.worktree("a")
        server = SimpleNamespace(title="web", state="running", folder=str(a / "app"), checks=[dict(holder="parent-1")])
        other = SimpleNamespace(title="api", state="stopped", folder=str(self.home / "elsewhere"), checks=[])
        projects = [SimpleNamespace(servers=[server, other])]
        with patch("meme_workflow.servers.listing", return_value=[server, other]):
            self.assertEqual(overview.servers_in([str(a)], projects), {str(a): [("web", "running", ["parent-1"])]})
        self.assertEqual(overview.servers_in([str(a)], [SimpleNamespace(servers=[other])]), {})    # DB を開かない


if __name__ == "__main__":
    unittest.main()
