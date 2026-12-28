"""Snapshot contracts for original CLI dispatch, Note hook and data helpers.

Run with either source tree on the import path. All records and session IDs
are synthetic and each test has a separate HOME without any CLI on PATH.
"""
import guard
import contextlib
import hashlib
import io
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

from meme_workflow import cli, data, tui


class Original(unittest.TestCase):
    sid = "abcde123"
    other = "abcde124"

    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.home = Path(folder.name).resolve()
        self.root = self.home / "work"
        self.src = self.root / "src"
        self.src.mkdir(parents=True)
        env = patch.dict(os.environ, {
            "HOME": str(self.home), "PATH": str(self.home),
            "MEME_WORKFLOW_CLAUDE_HOME": str(self.home), "PYTHONUTF8": "1",
        }, clear=True)
        env.start()
        self.addCleanup(env.stop)
        data.normalize_dir.cache_clear()
        self.addCleanup(data.normalize_dir.cache_clear)
        self.project = data.Project("main", str(self.root), ["src"])

    def write(self, relative, contents, stamp=None):
        path = self.home / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        text = contents if isinstance(contents, str) else json.dumps(contents)
        path.write_text(text, encoding="utf-8")
        if stamp is not None:
            os.utime(path, (stamp, stamp))
        return path


class Notes(Original):
    def test_paths_and_template(self):
        self.assertEqual(data.claude_home(), self.home)
        self.assertEqual(data.notes_dir(), self.home / "session-notes")
        self.assertEqual(data.projects_path(), self.home / "projects.json")
        path = data.note_path(self.sid)
        self.assertEqual(data.set_note_project(self.sid), path)
        self.assertFalse(path.exists())
        data.ensure_note(self.sid, "~/work")
        template = "---\ntask:\nstatus:\ncwd: ~/work\n---\n# 目的\n\n# やらないこと\n\n# いまの状況\n"
        self.assertEqual(path.read_text(), template)
        data.ensure_note(self.sid, "~/other")
        self.assertEqual(path.read_text(), template)
        self.assertEqual(data.STATUSES, ("検討", "計画", "実装", "修正"))
        del os.environ["MEME_WORKFLOW_CLAUDE_HOME"]
        self.assertEqual(data.claude_home(), self.home / ".claude")
        self.assertEqual(data.projects_path(), self.home / ".config/meme-workflow/projects.json")
        self.assertEqual(data.notes_dir(), Path(data.__file__).resolve().parents[1] / "session-notes")

    def test_metadata_and_body(self):
        for raw in ("", "plain\n", "---\nkey: no end\n"):
            self.assertEqual(data.parse_note(raw), ({}, raw))
        raw = "---\n key : value:2\nignored\n---\n\n \n# 目的\n* 確認\n"
        self.assertEqual(data.parse_note(raw), ({"key": "value:2"}, "\n \n# 目的\n* 確認"))
        self.assertEqual(data.note_body(raw), "# 目的\n* 確認")
        self.assertEqual(data.purpose_of("intro\n## 目的\n\n - 作業\n詳細"), "作業")
        self.assertEqual(data.purpose_of("# 見出し\n * text\nnext"), "text")
        self.assertEqual(data.purpose_of("intro\n# 目的\n# 今\nnext"), "")

    def test_metadata_edits(self):
        self.assertEqual(data.note_with_cwd("plain", ""), "plain")
        text = data.note_with_cwd("plain", "A")
        self.assertEqual(text, "---\ncwd: A\n---\nplain")
        self.assertEqual(data.note_with_cwd(text, "B"), text)
        raw = "---\nproject: A\nproject: B\n---\nproject: C\n"
        replaced = data.note_set_field(raw, "project", "D")
        self.assertEqual(replaced, "---\nproject: D\n---\nproject: C\n")
        self.assertEqual(data.note_set_field(replaced, "project", None), "project: C\n")
        self.assertEqual(data.note_set_field("body", "key", "x"), "---\nkey: x\n---\nbody")
        self.assertEqual(data.note_set_field("body", "key", None), "body")
        data.set_note_project(self.sid, "A", "~/work")
        data.set_note_project(self.other, "B")
        self.assertEqual(data.rename_note_project("A", "Z"), 1)
        self.assertEqual(data.rename_note_project("A", "Z"), 0)
        self.assertIn("project: Z", data.note_path(self.sid).read_text())
        self.assertIn("project: B", data.note_path(self.other).read_text())

    def hook(self, payload):
        script = Path(data.__file__).resolve().parents[1] / "hooks/note-sync.py"
        p = subprocess.run([sys.executable, str(script)], cwd=self.home, input=payload,
                           capture_output=True, encoding="utf-8", timeout=5)
        self.assertEqual((p.returncode, p.stderr), (0, ""))
        return p.stdout

    def test_hook_digest_and_deletion(self):
        msg = json.dumps({"session_id": self.sid})
        state = self.home / "session-notes/.state" / self.sid
        # Note が無く cwd も分からない間は、作られるまで毎回指示を出す(印は付けない)
        for _ in range(2):
            self.assertIn(f"{data.note_path(self.sid)} (未作成)", self.hook(msg))
            self.assertFalse(state.exists())
        for body in ("# 目的\n初回\n", "# 目的\n変更後\n"):
            self.write("session-notes/" + self.sid + ".md", body)
            self.assertTrue(self.hook(msg).endswith("\n\n" + body + "\n"))
            self.assertEqual(state.read_text(), hashlib.sha256(body.encode()).hexdigest())
            self.assertEqual(self.hook(msg), "")
        self.assertIn("未作成", self.hook(json.dumps({"session_id": self.other})))
        data.note_path(self.sid).unlink()
        self.assertIn("未作成", self.hook(msg))

    def test_hook_treats_codex_like_claude(self):
        """雛形・記入の指示・渡し済みの印は、Claude Code と Codex で同じ。違うのは、ファイルを書く道具の名前だけ。"""
        work = self.home / "work"
        config = self.home / "projects.json"
        config.write_text(json.dumps({"projects": [dict(name="demo", root=str(work))]}))
        seen = {}
        for provider, sid in (("claude", self.sid), ("codex", self.sid[:14] + "7" + self.sid[15:])):
            with self.subTest(provider):
                note = data.note_path(sid)
                turn = dict(turn_id="t") if provider == "codex" else {}

                def prompt():
                    return self.hook(json.dumps(dict(turn, session_id=sid, cwd=str(work), hook_event_name="UserPromptSubmit",
                                                     prompt="hi")))

                def wrote(name=str(note)):
                    tool = dict(tool_name="apply_patch", tool_input=dict(command="*** Begin Patch\n*** Update File: %s\n" % name)) \
                        if provider == "codex" else dict(tool_name="Edit", tool_input=dict(file_path=name))
                    self.assertEqual(self.hook(json.dumps(dict(turn, session_id=sid, cwd=str(work), hook_event_name="PostToolUse",
                                                               **tool))), "")

                asked = []
                with patch.dict(os.environ, MEME_WORKFLOW_DISPATCH="d"):
                    self.assertEqual(prompt(), "")                  # 担当の中では何もしない
                self.assertFalse(note.exists())
                asked.append(prompt())
                self.assertIn("cwd: %s\n" % work, note.read_text())
                self.assertIn(str(note), asked[0])
                asked.append(prompt())                              # 記入されるまで毎回
                self.assertTrue(asked[1])
                body = note.read_text().replace("# 目的\n", "# 目的\n確認\n")
                note.write_text(body)
                wrote()
                self.assertEqual(prompt(), "")                      # 自分で書いた分は送り返さない
                note.write_text(body + "外から\n")
                wrote(str(self.home / "other.md"))
                asked.append(prompt())
                self.assertIn("外から", asked[2])
                self.assertEqual(prompt(), "")
                seen[provider] = [t.replace(sid, "ID") for t in asked]
        guide = (Path(data.__file__).parent / "parent_guide.md").read_text().strip()
        self.assertIn(guide, seen["claude"][0])                     # 親の指示は Claude Code のもの
        self.assertNotIn(guide, seen["codex"][0])
        self.assertIn("apply_patch で記入", seen["codex"][1])
        self.assertEqual([t.replace("apply_patch", "Edit") for t in seen["codex"][1:]], seen["claude"][1:])

    def test_hook_ignores_invalid_payloads(self):
        for raw in ("{", "{}", '{"session_id":"../abcde123"}', '{"session_id":"abc"}'):
            self.assertEqual(self.hook(raw), "")
        self.assertFalse(data.notes_dir().exists())


class Discovery(Original):
    def test_pid_conditions(self):
        self.assertTrue(data.pid_alive(os.getpid()))
        self.assertFalse(data.pid_alive("bad"))
        with patch.object(os, "kill", side_effect=PermissionError):
            self.assertTrue(data.pid_alive(123))
        with patch.object(os, "kill", side_effect=ProcessLookupError):
            self.assertFalse(data.pid_alive(123))

    def test_transcript_search_and_cache(self):
        log = self.write("projects/repo/abcde123.jsonl", 'bad\n' + json.dumps({"cwd": 'a"b'}, separators=(",", ":")))
        self.assertEqual(data.ended_cwd(self.sid, {}), 'a"b')
        log.unlink()
        self.assertEqual(data.ended_cwd(self.sid, {}), 'a"b')
        self.assertEqual(data.ended_cwd(self.sid, {"cwd": "~/work"}), str(self.root))
        self.write("projects/repo/abcde124.jsonl", "{}\n" * 401 + '{"cwd":"late"}')
        self.assertEqual(data.find_cwd(self.other), "")

    def test_live_and_ended_rows(self):
        self.write("sessions/bad.json", "{")
        self.write("sessions/missing.json", {"pid": os.getpid()})
        self.write("sessions/dead.json", {"sessionId": "deadbeef", "pid": "bad"})
        for i, (sid, stamp, state) in enumerate([
                (self.sid, 10, "busy"), (self.sid, 20, "idle"),
                (self.other, 15, "idle"), ("abcde125", 5, "busy")]):
            self.write(f"sessions/{i}.json", dict(sessionId=sid, updatedAt=stamp, status=state,
                       tmux=f"socket:%{i}", cwd=str(self.src), name="fallback", pid=os.getpid()))
        self.write("session-notes/abcde123.md",
                   "---\ntask: #77\nstatus: 修正\nproject: main\ncwd: ~/stale\n---\n# 目的\n- review")
        self.write("session-notes/abcde126.md", "---\ncwd: ~/work\n---\n", 100)
        self.write("session-notes/abcde127.md", "", 200)
        self.write("session-notes/ignored.md", "invalid name")
        rows = data.build_rows()
        self.assertEqual([(r.session_id, r.state) for r in rows], [
            (self.other, "idle"), (self.sid, "idle"), ("abcde125", "busy"),
            ("abcde127", "ended"), ("abcde126", "ended")])
        r = rows[1]
        self.assertEqual((r.title, r.pane, r.task, r.status, r.project, r.cwd, r.since_ms),
                         ("review", "%1", "77", "修正", "main", str(self.src), 20))
        self.assertEqual((rows[0].title, rows[-1].title, rows[-1].cwd),
                         ("fallback", "abcde126", str(self.root)))
        self.assertTrue(r.has_note)
        self.assertFalse(rows[0].has_note)

    def test_active_and_recent_subagents(self):
        prefix = "projects/repo/abcde123/subagents/agent-"
        self.write(prefix + "bad.meta.json", "{")
        for i in range(6):
            self.write(prefix + str(i) + ".meta.json", dict(
                name="active" if i == 1 else "", agentType=f"type{i}", description="test",
                finished=i != 1), time.time() - 100 + i)
        items = data.load_subagents(self.sid)
        self.assertEqual([x.label for x in items], ["0", "active", "2", "3", "4", "5"])
        self.assertEqual([x.finished for x in items], [True, False, True, True, True, True])


class Projects(Original):
    def test_configuration_warnings(self):
        self.assertEqual(data.load_projects(), ([], []))
        for contents, warning in [("{", "invalid JSON"), ([], 'no "projects" list')]:
            self.write("projects.json", contents)
            self.assertIn(warning, data.load_projects()[1][0])
        self.write("projects.json", {"projects": [None, {"root": "~/work", "subdirs": [" src ", 5, ""]},
                   {"name": "work", "root": "~/src"}, {"root": "~/gone"}, {"root": "~/work", "name": "(other)"}]})
        projects, warnings = data.load_projects()
        self.assertEqual([p.name for p in projects], ["work", "gone"])
        self.assertEqual(projects[0].subdirs, ["src"])
        self.assertEqual(warnings, ["projects.json: entry 1 has no root, skipped",
                                    'projects.json: duplicate name "work", skipped',
                                    'projects.json: root of "gone" not found: ~/gone',
                                    'projects.json: duplicate name "(other)", skipped'])

    def test_add_edit_validation_and_defaults(self):
        data.add_project(str(self.root), subdirs=["src"], default_model=" X ", description=" test ")
        config = data.projects_path()
        self.assertEqual(json.loads(config.read_text()), {"version": 1, "projects": [
            dict(root="~/work", name="work", subdirs=["src"], default_model="X", description="test")]})
        data.add_project(str(self.src))
        before = config.read_bytes()
        for old, path, name, sub in [("work", self.root, "src", []), ("work", self.src, "new", []),
                                     ("work", self.root, "new", ["missing"]), ("work", self.root, "(other)", []),
                                     ("absent", self.root, "", []), ("work", self.home/"missing", "new", [])]:
            with self.assertRaises(ValueError):
                data.update_project(old, str(path), name, sub)
            self.assertEqual(config.read_bytes(), before)
        data.update_project("work", str(self.root))
        self.assertEqual(json.loads(config.read_text())["projects"][0], {"root": "~/work", "name": "work"})

    def test_paths_and_directory_selection(self):
        (self.home / "alias").symlink_to(self.src)
        self.assertEqual(data.input_path(" work "), str(self.root))
        self.assertEqual(data.input_path(" "), "")
        self.assertEqual(data.normalize_dir("~/alias"), str(self.src))
        self.assertEqual(data.short_path(str(self.home)), "~")
        self.assertEqual(data.project_dirs(None), [("~", str(self.home))])
        self.project.subdirs += ["~/shared"] + [f"d{i}" for i in range(12)]
        self.assertEqual(data.outer_dirs(self.project), [str(self.home/"shared")])
        self.assertEqual(data.subdir_label(str(self.home/"shared/bin"), self.project), "shared/bin")
        self.assertEqual(data.subdir_label(str(self.root), self.project), "")
        self.assertEqual(len(data.project_dirs(self.project)), 9)
        self.assertEqual(data.picker_parts(data.project_dirs(self.project))[:2], ["[1] . (root)", "[2] src"])
        self.assertEqual(shlex.split(data.claude_command(None))[1:], ["claude", *data.guide_args()])

    def test_move_picker(self):
        projects = [data.Project(str(i), str(self.root)) for i in range(40)]
        self.assertEqual(data.move_parts(projects)[-2:], ["[z] 34", "[0] clear (use cwd)"])
        self.assertEqual(data.pick_move(projects, "0"), (True, None))
        self.assertEqual(data.pick_move(projects, "a"), (True, "9"))
        for key in ("!", "12", 1, "z"):
            self.assertEqual(data.pick_move(projects[:2], key), (False, None))

    def test_project_details(self):
        lines = data.project_lines(self.project)
        self.assertEqual(lines[0], "# main")
        self.assertIn("sessions: 0 active, 0 ended shown", lines)
        self.assertIn("e: edit settings   N: new project", lines)
        self.assertIn("~/work", "\n".join(lines))
        self.assertIn("src", "\n".join(lines))
        self.assertEqual(data.project_lines(None)[0], "# (other)")


class PaneGroups(Original):
    def pane(self, session, pid, path=None):
        return data.TmuxPane(session, 1, 0, pid, "sh", path or str(self.root), False, 80, 24)

    def test_parse_and_home_view(self):
        panes = data.parse_panes("bad\nwrong\tx\t0\t%1\tsh\t/\t0\t80\t24\n"
                                 "source\t4\t2\t%2\tsh\t/\t1\t40\t22\ttitle\tmore\n")
        self.assertEqual(len(panes), 1)
        self.assertEqual((panes[0].label, panes[0].title), ("4.2", "title\tmore"))
        borrowed = self.pane("manager", "%3")
        panes.extend([borrowed, self.pane("manager", "%4")])
        self.assertEqual(data.home_view(panes, "manager"), panes[:1])
        view = data.home_view(panes, "manager", "%3", "%2")
        self.assertEqual([(p.pane_id, p.session, p.label, p.attached) for p in view], [("%3","source","4.2",True)])
        self.assertEqual(borrowed.session, "manager")
        self.assertEqual(data.home_view(panes[1:], "manager", "%3", "%2"), [])

    def test_adoption_names_and_directory_priority(self):
        self.assertEqual(data.tmux_session_name(" A.: B "), "mw-A_B")
        self.assertEqual(data.tmux_session_name(".."), "mw-project")
        self.assertEqual(data.session_name(" A. :B "), "A_B")
        self.assertEqual(data.dir_name(str(self.home)), "home")
        self.assertEqual(data.dir_name("/A:B.c d/"), "A_B_c_d")
        self.assertEqual(data.unique_name("a", {"a", "a-2"}), "a-3")
        panes = [self.pane("2", "%1"), self.pane("2", "%2", str(self.src))]
        row = data.Row(self.sid, "idle", pane="%2")
        self.assertEqual(data.workspace_dir(panes, [row]), str(self.src))
        self.assertEqual(data.adopt_plan(panes, [row]), [("2","src")])
        row.state = "ended"
        self.assertEqual(data.adopt_plan(panes, [row]), [("2","work")])

    def test_groups_and_retention(self):
        panes = [self.pane("10", "%10"), self.pane("2", "%2"), self.pane("1", "%1")]
        live = data.Row(self.sid, "idle", pane="%1", cwd=str(self.src), project="gone",
                        subagents=[data.Subagent("check", "read", False, 1)])
        ended = [data.Row(str(i), "ended", cwd=str(self.root)) for i in range(5)]
        rows = [live] + ended + [data.Row("outside", "ended")]
        grouped = data.group_items(data.build_items(panes, rows, [self.project], plain=True))
        self.assertEqual([g.group for g, _ in grouped], ["main", "(other)"])
        children = grouped[0][1]
        self.assertEqual([i.key for i in children], [
            ("pane","%1"), ("sub",self.sid,0), ("pane","%2"), ("pane","%10"),
            ("session","0"), ("session","1"), ("session","2")])
        self.assertEqual(live.project_warning, "gone")
        self.assertEqual(children[0].label, "src")
        self.assertFalse(children[1].selectable)
        self.assertEqual(data.format_item(children[1]), "   └ read  running")
        self.assertEqual(data.format_item(children[2]), "   sh  ~/work")
        self.assertEqual(data.default_child(children[1:]), children[4])
        self.assertIsNone(data.default_child(children[1:2]))
        self.assertEqual(data.default_child(children[1:4]), children[2])
        all_items = data.build_items(panes, rows, [self.project], all_ended=True)
        self.assertEqual([i.row for i in all_items if i.row], rows)
        self.assertFalse(any(i.kind == "pane" for i in all_items))

    def test_kept_pane_key_persists_after_start(self):
        pane = self.pane("2", "%2")
        keep = {"%2":"main"}
        empty = data.build_items([pane], [], [self.project], keep)
        live = data.Row(self.sid, "busy", project="main", pane="%2")
        full = data.build_items([pane], [live], [self.project], keep)
        self.assertEqual([i.kind for i in empty], ["project", "pane"])
        self.assertEqual([i.kind for i in full], ["project", "session"])
        self.assertEqual(empty[1].key, full[1].key)
        self.assertEqual(data.build_items([], [])[0].group, "(other)")
        self.assertEqual(data.build_items([pane], [], [self.project], {"%2":"old"})[-1].group, "(other)")

    def test_summary_and_session_labels(self):
        rows = [data.Row("busy", "busy", since_ms=1000), data.Row("new", "idle", since_ms=8000),
                data.Row("old", "idle", since_ms=2000), data.Row("end", "ended")]
        children = data.build_items([], rows)[1:]
        self.assertEqual(data.project_summary(children, 10), ("+2  idle   8s", rows[2]))
        self.assertEqual(data.project_summary(children[-1:]), ("", None))
        self.assertEqual(data.item_parts(children[0], 10), ("busy","busy   9s"))
        self.assertEqual(data.format_row(rows[1], "1.0", 10), "—      —      idle  2s   1.0      new")


class Display(unittest.TestCase):
    def test_elapsed_boundaries(self):
        self.assertEqual(data.elapsed(0, 100), "")
        for seconds, label in [(-1,"0s"), (59,"59s"), (60,"1m"), (3599,"59m"), (3600,"1h"), (86400,"1d")]:
            self.assertEqual(data.elapsed(1000, 1 + seconds), label)

    def test_width_and_truncation(self):
        self.assertEqual(data.char_width("\u0301"), 0)
        self.assertEqual(data.text_width("a\u0301あb"), 4)
        self.assertEqual(data.clip("本体abc", 4), "本…")
        self.assertEqual(data.pad("本体abc", 4), "本… ")
        self.assertEqual(data.tail("abc本体", 4), "…体")
        for fn in (data.clip, data.tail):
            self.assertEqual(fn("本", 0), "")
            self.assertEqual(fn("本", 1), "…")
            self.assertEqual(fn("本", 2), "本")

    def test_wrapping_and_packing(self):
        self.assertEqual(data.wrap("ab日c\n\n\tx", 4), ["ab日","c","","    ","x"])
        self.assertEqual(data.wrap("", 4), [""])
        self.assertEqual(data.wrap("日本", 1), ["日", "本"])
        self.assertEqual(data.pack(["ab", "日", "c", "oversize"], 7), ["ab   日","c","oversize"])
        self.assertEqual(data.pack([], 7), [])

    def test_note_layout(self):
        self.assertEqual([data.list_width(n) for n in (100,200,400)], [44,50,72])
        self.assertEqual(data.split_heights(101), (45,55))
        self.assertEqual(data.split_heights(1), (1,1))
        self.assertEqual(data.scroll_position(0,4,4), "")
        self.assertEqual(data.scroll_position(3,4,6), "4-6/6")
        rule = data.note_rule(60, "12345678", "確認", "1-3/5", "missing")
        self.assertTrue(rule.startswith("─ NOTE  #12345…  確認  (unknown project: missing)"))
        self.assertTrue(rule.endswith(" 1-3/5 ─"))
        self.assertEqual(data.text_width(rule), 60)
        self.assertNotIn("unknown", data.note_rule(18, unknown="missing"))


class CliDispatch(Original):
    def test_project_add_argument_forms(self):
        for args in ([], ["--name"], ["--name=","p"], ["p","p"], ["--bad"], ["p","--name"," "]):
            self.assertIsNone(cli.parse_project_add(args))
        for args in (["p","--name","A"], ["--name=A","p"], ["--name","A","p"]):
            self.assertEqual(cli.parse_project_add(args), ("p","A"))
        self.assertEqual(cli.parse_project_add(["p"]), ("p",""))

    def test_usage_and_tmux_guard(self):
        for args in (["path","../bad"], ["project","assign","bad","name"],
                     ["project","clear"], ["project","add"], ["adopt","-x"], ["list","extra"]):
            with contextlib.redirect_stderr(io.StringIO()) as err:
                self.assertEqual(cli.main(args), 2)
                self.assertIn("Usage:", err.getvalue())
        with contextlib.redirect_stderr(io.StringIO()) as err:
            self.assertEqual(cli.main([]), 1)
            self.assertEqual(err.getvalue(), "meme-workflow: run this inside tmux\n")

    def test_manager_dispatch(self):
        with patch.dict(os.environ, {"TMUX":"dummy"}), patch.object(tui, "open_manager") as manager:
            manager.side_effect = [True,False]
            self.assertEqual(cli.main([]), 0)
            self.assertEqual(cli.main([]), 1)
        for argument, method in (("ui","main"), ("placeholder","placeholder")):
            with patch.object(tui, method) as action:
                self.assertEqual(cli.main([argument]), 0)
                action.assert_called_once_with()


class FailurePaths(Original):
    def test_bad_config_does_not_overwrite_original(self):
        path = data.projects_path()
        path.write_bytes(b"\xff")
        self.assertEqual(data.load_projects(), ([], ["projects.json: invalid JSON, ignored"]))
        with self.assertRaisesRegex(ValueError, "cannot be read"):
            data.update_project("main", str(self.root))
        self.assertEqual(path.read_bytes(), b"\xff")
        self.write("projects.json", {"projects": 1})
        for operation in (lambda: data.add_project(str(self.root)),
                          lambda: data.update_project("main", str(self.root))):
            with self.assertRaisesRegex(ValueError, 'no "projects" list'):
                operation()
        self.assertEqual(json.loads(path.read_text()), {"projects": 1})
        self.assertIn("cannot read", data.load_projects(self.root)[1][0])

    def test_reject_invalid_projects(self):
        self.write("projects.json", {"projects": [None, {"root": "~/work", "name": "first"}]})
        before = data.projects_path().read_bytes()
        for path, name, subdirs, message in [
            (self.root, "duplicate", [], "already registered"),
            (self.src, "(other)", [], "cannot be used"),
            (self.src, "missing", ["absent"], "subdir is not"),
            (self.home/"absent", "invalid", [], "not a directory"),
        ]:
            with self.assertRaisesRegex(ValueError, message):
                data.add_project(str(path), name, subdirs=subdirs)
        self.assertEqual(data.projects_path().read_bytes(), before)

    def test_unreadable_notes_and_transcripts(self):
        # A directory in the place of each file fails even as root.
        (self.home / "projects/repo/abcde123.jsonl").mkdir(parents=True)
        (self.home / "session-notes/abcde123.md").mkdir(parents=True)
        self.assertEqual(data.find_cwd(self.sid), "")
        self.assertEqual(data.rename_note_project("alpha", "beta"), 0)
        self.write("sessions/no-pane.json", dict(sessionId=self.other, pid=os.getpid()))
        row, = data.build_rows()
        self.assertEqual((row.session_id, row.pane), (self.other, ""))

    def test_path_fallbacks(self):
        self.assertEqual(data.complete_dir("~/absent/a"), ("~/absent/a", []))
        self.assertEqual(data.short_path("/outside"), "/outside")
        loop = self.home / "loop"
        loop.symlink_to(loop)
        self.assertEqual(data.normalize_dir("~/loop"), str(loop))

    def test_hook_default_and_read_only_digest_location(self):
        # Import without main, redirect the hook's own path before invoking it.
        import importlib.util
        script = Path(data.__file__).resolve().parents[1] / "hooks/note-sync.py"
        spec = importlib.util.spec_from_file_location("test_hook", script)
        hook = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(hook)
        hook.__file__ = str(self.home / "hooks/note-sync.py")
        del os.environ["MEME_WORKFLOW_CLAUDE_HOME"]
        self.write("session-notes/.state", "reserved")
        self.write("session-notes/abcde123.md", "unchanged")
        with patch.object(sys, "stdin", io.StringIO('{"session_id":"abcde123"}')), \
                contextlib.redirect_stdout(io.StringIO()) as stdout:
            self.assertEqual(hook.main(), 0)
        self.assertIn(str(self.home / "session-notes/abcde123.md"), stdout.getvalue())
        self.assertIn("unchanged", stdout.getvalue())
        self.assertEqual((self.home / "session-notes/.state").read_text(), "reserved")

    def test_cli_warning_and_write_errors(self):
        self.write("projects.json", {"projects": [None, {"name":"demo", "root":"~/work"}]})
        with contextlib.redirect_stdout(io.StringIO()) as out, contextlib.redirect_stderr(io.StringIO()) as err:
            self.assertEqual(cli.main(["list"]), 0)
        self.assertEqual(out.getvalue(), " demo\n")
        self.assertEqual(err.getvalue(), "meme-workflow: projects.json: entry 1 has no root, skipped\n")
        with patch.object(data, "assign_project", side_effect=OSError("read only")), \
                contextlib.redirect_stderr(io.StringIO()) as err:
            self.assertEqual(cli.main(["project", "assign", self.sid, "demo"]), 1)
        self.assertEqual(err.getvalue(), "meme-workflow: projects.json: entry 1 has no root, skipped\n"
                         "meme-workflow: cannot write the note (read only)\n")
