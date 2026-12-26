import hashlib
import json
import os
import shlex
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(ROOT))

from meme_workflow import data  # noqa: E402

LIVE = "11111111-1111-1111-1111-111111111111"
BUSY = "22222222-2222-2222-2222-222222222222"
OLD_IDLE = "33333333-3333-3333-3333-333333333333"
ENDED = "44444444-4444-4444-4444-444444444444"
DEAD = "55555555-5555-5555-5555-555555555555"

NOTE = """---
task: 1067
status: 実装
---
# 目的
ワークフローの PR を出して Task に結ぶ

# やらないこと
- merge はしない
"""


def dead_pid() -> int:
    p = subprocess.Popen([sys.executable, "-c", "pass"])
    p.wait()
    return p.pid


class ProjectInputTest(unittest.TestCase):
    """画面で新しい Project を足すときの、パスの入力欄。"""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = os.path.realpath(self.tmp.name)
        for name in ("alpha", "alps", "beta", ".hidden"):
            os.mkdir(os.path.join(self.root, name))
        Path(self.root, "alfile").write_text("x", encoding="utf-8")

    def test_input_path(self):
        home = os.path.expanduser("~")
        self.assertEqual(data.input_path(""), "")
        self.assertEqual(data.input_path("  /tmp/x "), "/tmp/x")
        self.assertEqual(data.input_path("~/work"), os.path.join(home, "work"))
        self.assertEqual(data.input_path("work"), os.path.join(home, "work"))

    def test_complete_single(self):
        self.assertEqual(data.complete_dir(self.root + "/b"), (self.root + "/beta/", ["beta"]))

    def test_complete_common_prefix(self):
        # ファイル(alfile)と . で始まるディレクトリは候補にしない
        self.assertEqual(data.complete_dir(self.root + "/a"), (self.root + "/alp", ["alpha", "alps"]))

    def test_complete_hidden_only_when_typed(self):
        self.assertEqual(data.complete_dir(self.root + "/."), (self.root + "/.hidden/", [".hidden"]))

    def test_complete_no_match(self):
        self.assertEqual(data.complete_dir(self.root + "/zzz"), (self.root + "/zzz", []))
        self.assertEqual(data.complete_dir(self.root + "/none/x"), (self.root + "/none/x", []))

    def test_complete_tilde(self):
        self.assertEqual(data.complete_dir("~"), ("~/", []))

    def test_parse_subdirs(self):
        self.assertEqual(data.parse_subdirs(""), [])
        self.assertEqual(data.parse_subdirs(" alpha, beta/ ,,alpha , a/b "), ["alpha", "beta", "a/b"])

    def test_complete_subdir(self):
        # , で区切った最後の1つだけを、root の下のディレクトリ名で補う
        self.assertEqual(data.complete_subdir("b", self.root), ("beta/", ["beta"]))
        self.assertEqual(data.complete_subdir("beta, a", self.root), ("beta, alp", ["alpha", "alps"]))
        self.assertEqual(data.complete_subdir("zzz", self.root), ("zzz", []))

    def test_add_project_with_subdirs(self):
        config = Path(self.root, "conf", "projects.json")
        project = data.add_project(self.root, "mine", config=config, subdirs=["alpha", "beta"])
        self.assertEqual((project.name, project.subdirs), ("mine", ["alpha", "beta"]))
        entry = json.loads(config.read_text(encoding="utf-8"))["projects"][0]
        self.assertEqual((entry["name"], entry["subdirs"]), ("mine", ["alpha", "beta"]))
        loaded, warnings = data.load_projects(config)
        self.assertEqual((loaded[0].name, loaded[0].subdirs, warnings), ("mine", ["alpha", "beta"], []))

    def test_add_project_rejects_missing_subdir(self):
        config = Path(self.root, "conf", "projects.json")
        with self.assertRaises(ValueError):
            data.add_project(self.root, "mine", config=config, subdirs=["nope"])
        self.assertFalse(config.exists())

    def test_add_project_without_subdirs_writes_no_key(self):
        config = Path(self.root, "conf", "projects.json")
        data.add_project(self.root, "mine", config=config)
        self.assertNotIn("subdirs", json.loads(config.read_text(encoding="utf-8"))["projects"][0])

    def test_add_project_with_description_and_model(self):
        config = Path(self.root, "conf", "projects.json")
        data.add_project(self.root, "mine", config=config, default_model="fable", description=" what it is ")
        entry = json.loads(config.read_text(encoding="utf-8"))["projects"][0]
        self.assertEqual((entry["description"], entry["default_model"]), ("what it is", "fable"))
        self.assertEqual(data.load_projects(config)[0][0].description, "what it is")

    def test_update_project_keeps_other_keys(self):
        config = Path(self.root, "conf", "projects.json")
        data.add_project(self.root, "mine", config=config, subdirs=["alpha"], default_model="fable")
        raw = json.loads(config.read_text(encoding="utf-8"))
        raw["projects"][0]["extra"] = 1
        config.write_text(json.dumps(raw), encoding="utf-8")
        project = data.update_project("mine", self.root, "mine", ["beta"], "", config=config,
                                      description="what it is")
        self.assertEqual((project.subdirs, project.default_model, project.description),
                         (["beta"], "", "what it is"))
        entry = json.loads(config.read_text(encoding="utf-8"))["projects"][0]
        self.assertEqual(entry, {"name": "mine", "root": data.short_path(self.root), "subdirs": ["beta"],
                                 "description": "what it is", "extra": 1})

    def test_update_project_rejects_unknown_and_duplicate(self):
        config = Path(self.root, "conf", "projects.json")
        data.add_project(os.path.join(self.root, "alpha"), "a", config=config)
        data.add_project(os.path.join(self.root, "beta"), "b", config=config)
        before = config.read_text(encoding="utf-8")
        with self.assertRaises(ValueError):
            data.update_project("nope", self.root, "x", config=config)
        with self.assertRaises(ValueError):                       # 名前がほかの Project と重なる
            data.update_project("a", os.path.join(self.root, "alpha"), "b", config=config)
        with self.assertRaises(ValueError):                       # ディレクトリがほかの Project と重なる
            data.update_project("a", os.path.join(self.root, "beta"), "a", config=config)
        self.assertEqual(config.read_text(encoding="utf-8"), before)

    def test_update_project_rename_rewrites_notes(self):
        from unittest import mock
        with mock.patch.dict(os.environ, {"MEME_WORKFLOW_CLAUDE_HOME": self.root}):
            data.add_project(os.path.join(self.root, "alpha"), "old")
            data.set_note_project(LIVE, "old")
            data.set_note_project(BUSY, "other-name")
            data.update_project("old", os.path.join(self.root, "alpha"), "new")
            self.assertEqual(data.load_projects()[0][0].name, "new")
            self.assertEqual(data.parse_note(data.note_path(LIVE).read_text(encoding="utf-8"))[0]["project"], "new")
            self.assertEqual(data.parse_note(data.note_path(BUSY).read_text(encoding="utf-8"))[0]["project"],
                             "other-name")

    def test_project_lines(self):
        project = data.Project("mine", self.root, ["alpha", "beta"], "fable", "what it is")
        lines = data.project_lines(project)
        self.assertEqual(lines[:3], ["# mine", "# Primary folder (one required)", "  " + data.short_path(self.root)])
        at = lines.index("# Additional folders (optional)")
        self.assertEqual(lines[at + 1:at + 3], ["  1  alpha", "  2  beta"])
        self.assertIn("Description  what it is", lines)
        self.assertIn("Model        fable", lines)
        empty = data.project_lines(data.Project("mine", os.path.join(self.root, "gone")))
        self.assertIn("Description  None", empty)
        self.assertIn("Model        Default", empty)
        self.assertEqual(empty[empty.index("# Additional folders (optional)") + 1], "  None")
        self.assertTrue(empty[2].endswith(" (missing)"))
        self.assertEqual(data.project_lines(None)[0], "# " + data.OTHER)

    def test_note_rule_title(self):
        self.assertTrue(data.note_rule(30, title="PROJECT").startswith("─ PROJECT "))
        self.assertTrue(data.note_rule(30).startswith("─ NOTE "))

    def test_outer_subdir_belongs_to_project(self):
        # subdirs に / か ~ で始まるパスを書くと、root の外のディレクトリ(別のリポジトリ)も Project に入る
        alpha, beta = os.path.join(self.root, "alpha"), os.path.join(self.root, "beta")
        os.mkdir(os.path.join(beta, "deep"))
        project = data.Project("mine", alpha, [beta])
        other = data.Project("other", os.path.join(self.root, "alps"))
        self.assertEqual(data.outer_dirs(project), [beta])
        self.assertIs(data.match_project(os.path.join(beta, "deep"), [other, project]), project)
        self.assertIs(data.match_project(alpha, [other, project]), project)
        self.assertIsNone(data.match_project(self.root, [other, project]))
        self.assertEqual(data.subdir_label(beta, project), "beta")
        self.assertEqual(data.subdir_label(os.path.join(beta, "deep"), project), "beta/deep")
        self.assertEqual(data.subdir_label(alpha, project), "")
        # 起動する場所の選択には出さず、Claude Code に --add-dir で渡す
        self.assertEqual(data.project_dirs(project), [(". (root)", alpha)])
        self.assertEqual(data.claude_command(project, alpha), GUIDED + " --add-dir " + beta)
        self.assertEqual(data.claude_command(project), GUIDED + " --add-dir " + beta)
        # 外のディレクトリで起動する(再開する)ときは、root のほうを渡す
        self.assertEqual(data.add_dir_args(project, os.path.join(beta, "deep")), " --add-dir " + alpha)
        self.assertEqual(data.add_dir_args(None, alpha), "")
        self.assertIn("  1  " + beta, data.project_lines(project))

    def test_inner_subdir_is_not_outer(self):
        os.mkdir(os.path.join(self.root, "alpha", "sub"))
        project = data.Project("mine", os.path.join(self.root, "alpha"), ["sub"])
        self.assertEqual(data.outer_dirs(project), [])
        self.assertEqual(data.project_dirs(project)[1], ("sub", os.path.join(self.root, "alpha", "sub")))
        self.assertEqual(data.claude_command(project, os.path.join(self.root, "alpha", "sub")), GUIDED)

    def test_parse_subdirs_keeps_outer_paths(self):
        self.assertEqual(data.parse_subdirs("sub/, /abs/dir/, ~/repo/"), ["sub", "/abs/dir", "~/repo"])

    def test_add_project_with_outer_subdir(self):
        config = Path(self.root, "conf", "projects.json")
        beta = os.path.join(self.root, "beta")
        data.add_project(os.path.join(self.root, "alpha"), "mine", config=config, subdirs=[beta])
        loaded = data.load_projects(config)[0][0]
        self.assertIs(data.match_project(beta, [loaded]), loaded)
        with self.assertRaises(ValueError):
            data.add_project(os.path.join(self.root, "alps"), "x", config=config, subdirs=["/no/such/dir"])

    def test_complete_subdir_outer(self):
        self.assertEqual(data.complete_subdir("sub, " + self.root + "/b", self.root + "/alpha"),
                         ("sub, " + self.root + "/beta/", ["beta"]))

    def test_tail(self):
        self.assertEqual(data.tail("abcdef", 10), "abcdef")
        self.assertEqual(data.tail("abcdef", 4), "…def")
        self.assertEqual(data.tail("abcdef", 0), "")


class Base(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.home = Path(self.tmp.name)
        # 親セッションの中から試験を動かしても、その印や保存先を引き継がない
        for key in ("MEME_WORKFLOW_GUIDE", "MEME_WORKFLOW_PARENT_ID", "MEME_WORKFLOW_STATE_DIR", "CLAUDE_CODE_SESSION_ID"):
            os.environ.pop(key, None)
        os.environ["MEME_WORKFLOW_CLAUDE_HOME"] = str(self.home)
        (self.home / "sessions").mkdir()
        (self.home / "session-notes").mkdir()

    def tearDown(self):
        os.environ.pop("MEME_WORKFLOW_CLAUDE_HOME", None)
        self.tmp.cleanup()

    def session(self, sid, status="idle", since=0, pid=None, tmux="1:@1.%41", name="名前", cwd="/work"):
        pid = os.getpid() if pid is None else pid
        f = self.home / "sessions" / ("%s-%s.json" % (pid, sid[:4]))
        f.write_text(json.dumps({
            "pid": pid, "sessionId": sid, "cwd": cwd, "tmux": tmux, "name": name,
            "status": status, "statusUpdatedAt": since, "updatedAt": since,
        }), encoding="utf-8")

    def note(self, sid, text=NOTE):
        (self.home / "session-notes" / (sid + ".md")).write_text(text, encoding="utf-8")

    def subagent(self, sid, agent, **meta):
        d = self.home / "projects" / "-work" / sid / "subagents"
        d.mkdir(parents=True, exist_ok=True)
        (d / ("agent-%s.meta.json" % agent)).write_text(json.dumps(meta), encoding="utf-8")


class NoteTest(Base):
    def test_parse_note(self):
        meta, body = data.parse_note(NOTE)
        self.assertEqual(meta, {"task": "1067", "status": "実装"})
        self.assertTrue(body.startswith("# 目的"))

    def test_note_without_frontmatter_is_all_body(self):
        meta, body = data.parse_note("# 目的\nやる\n")
        self.assertEqual(meta, {})
        self.assertEqual(data.purpose_of(body), "やる")

    def test_unclosed_frontmatter_is_all_body(self):
        meta, body = data.parse_note("---\ntask: 1\n# 目的\nやる\n")
        self.assertEqual(meta, {})
        self.assertIn("やる", body)

    def test_purpose_is_first_line_under_heading(self):
        self.assertEqual(data.purpose_of(data.parse_note(NOTE)[1]),
                         "ワークフローの PR を出して Task に結ぶ")

    def test_empty_purpose_does_not_take_another_section(self):
        self.assertEqual(data.purpose_of("# 目的\n\n# やらないこと\n- merge\n"), "")

    def test_purpose_without_heading_is_first_line(self):
        self.assertEqual(data.purpose_of("\n- 調べる\n続き\n"), "調べる")

    def test_ensure_note_creates_template_once(self):
        path = data.ensure_note(LIVE)
        self.assertEqual(path, self.home / "session-notes" / (LIVE + ".md"))
        self.assertEqual(data.parse_note(path.read_text(encoding="utf-8"))[0],
                         {"task": "", "status": ""})
        path.write_text("自分で書いた", encoding="utf-8")
        data.ensure_note(LIVE)
        self.assertEqual(path.read_text(encoding="utf-8"), "自分で書いた")

    def test_ensure_note_saves_known_cwd_only_when_creating(self):
        path = data.ensure_note(BUSY, "/w/hr")
        meta, body = data.parse_note(path.read_text(encoding="utf-8"))
        self.assertEqual(meta, {"task": "", "status": "", "cwd": "/w/hr"})
        self.assertTrue(body.startswith("# 目的"))
        data.ensure_note(BUSY, "/w/other")          # 既にある Note は変えない
        self.assertEqual(data.parse_note(path.read_text(encoding="utf-8"))[0]["cwd"], "/w/hr")

    def test_note_with_cwd(self):
        text = data.note_with_cwd(NOTE, "/w")
        self.assertEqual(data.parse_note(text)[0], {"task": "1067", "status": "実装", "cwd": "/w"})
        self.assertEqual(data.parse_note(text)[1], data.parse_note(NOTE)[1])
        self.assertEqual(data.note_with_cwd(text, "/other"), text)       # すでにあれば変えない
        self.assertEqual(data.note_with_cwd(NOTE, ""), NOTE)
        # 冒頭の項目が無い Note(以前からあるもの)には、項目ごと足す
        self.assertEqual(data.note_with_cwd("# 目的\nやる\n", "/w"), "---\ncwd: /w\n---\n# 目的\nやる\n")


class NoteProjectTest(Base):
    def read(self, sid):
        return (self.home / "session-notes" / (sid + ".md")).read_text(encoding="utf-8")

    def test_note_set_field_adds_replaces_and_removes(self):
        added = data.note_set_field(NOTE, "project", "hr")
        self.assertEqual(data.parse_note(added)[0], {"task": "1067", "status": "実装", "project": "hr"})
        self.assertEqual(data.parse_note(added)[1], data.parse_note(NOTE)[1])        # 本文はそのまま
        replaced = data.note_set_field(added, "project", "tools")
        self.assertEqual(data.parse_note(replaced)[0], {"task": "1067", "status": "実装", "project": "tools"})
        self.assertEqual(replaced.count("project:"), 1)
        self.assertEqual(data.note_set_field(replaced, "project", None), NOTE)       # 消すと元に戻る
        self.assertEqual(data.note_set_field(NOTE, "project", None), NOTE)
        # 本文にある同じ書き出しの行には触らない
        body = "---\ntask: 1\n---\n# 目的\nproject: これは本文\n"
        self.assertEqual(data.note_set_field(body, "project", "hr"),
                         "---\ntask: 1\nproject: hr\n---\n# 目的\nproject: これは本文\n")
        self.assertEqual(data.note_set_field(body, "project", ""), body)

    def test_note_set_field_without_frontmatter(self):
        plain = "# 目的\nやる\n"
        added = data.note_set_field(plain, "project", "hr")
        self.assertEqual(added, "---\nproject: hr\n---\n# 目的\nやる\n")
        self.assertEqual(data.note_set_field(added, "project", None), plain)         # 項目が無くなれば囲みも外す
        self.assertEqual(data.note_set_field(plain, "project", None), plain)
        # 閉じの --- が無い Note は、全体を本文として扱い、前に足す
        unclosed = "---\ntask: 1\n# 目的\n"
        self.assertEqual(data.note_set_field(unclosed, "project", "hr"), "---\nproject: hr\n---\n" + unclosed)

    def test_set_note_project_keeps_other_fields_and_body(self):
        self.note(LIVE, "---\ntask: 1067\nstatus: 実装\ncwd: /w/hr\n---\n# 目的\nやる\n\n# いまの状況\n- 途中\n")
        path = data.set_note_project(LIVE, "tools")
        self.assertEqual(path, self.home / "session-notes" / (LIVE + ".md"))
        self.assertEqual(self.read(LIVE),
                         "---\ntask: 1067\nstatus: 実装\ncwd: /w/hr\nproject: tools\n---\n# 目的\nやる\n\n# いまの状況\n- 途中\n")
        data.set_note_project(LIVE, "hr")
        self.assertEqual(data.parse_note(self.read(LIVE))[0],
                         {"task": "1067", "status": "実装", "cwd": "/w/hr", "project": "hr"})
        data.set_note_project(LIVE, None)
        self.assertEqual(self.read(LIVE),
                         "---\ntask: 1067\nstatus: 実装\ncwd: /w/hr\n---\n# 目的\nやる\n\n# いまの状況\n- 途中\n")

    def test_set_note_project_creates_note_only_when_setting(self):
        data.set_note_project(BUSY, None)
        self.assertFalse((self.home / "session-notes" / (BUSY + ".md")).exists())
        data.set_note_project(BUSY, "hr", "/w/elsewhere")
        meta, body = data.parse_note(self.read(BUSY))
        self.assertEqual(meta, {"task": "", "status": "", "cwd": "/w/elsewhere", "project": "hr"})
        self.assertTrue(body.startswith("# 目的"))

    def test_assign_project_checks_name_and_drops_redundant_override(self):
        projects = [HR, TOOLS]
        self.assertEqual(data.assign_project(LIVE, "tools", projects, "/w/hr"), "tools")
        self.assertEqual(data.parse_note(self.read(LIVE))[0]["project"], "tools")
        with self.assertRaises(ValueError):
            data.assign_project(LIVE, "nope", projects, "/w/hr")
        self.assertEqual(data.parse_note(self.read(LIVE))[0]["project"], "tools")    # 拒んだときは書かない
        # cwd だけで入る Project を選んだら、project: は消す
        self.assertIsNone(data.assign_project(LIVE, "hr", projects, "/w/hr/lookml"))
        self.assertNotIn("project", data.parse_note(self.read(LIVE))[0])
        self.assertEqual(data.assign_project(LIVE, "tools", projects, "/w/hr"), "tools")
        self.assertIsNone(data.assign_project(LIVE, None, projects, "/w/hr"))
        self.assertNotIn("project", data.parse_note(self.read(LIVE))[0])

    def test_move_choices(self):
        self.assertEqual(data.move_parts([HR, TOOLS]), ["[1] hr", "[2] tools", "[0] clear (use cwd)"])
        self.assertEqual(data.pick_move([HR, TOOLS], "2"), (True, "tools"))
        self.assertEqual(data.pick_move([HR, TOOLS], "0"), (True, None))
        for ch in ("3", "a", "", "12", 258):
            self.assertEqual(data.pick_move([HR, TOOLS], ch), (False, None))
        many = [data.Project("p%d" % i, "/w/p%d" % i) for i in range(12)]
        self.assertEqual(data.move_parts(many)[9], "[a] p9")
        self.assertEqual(data.pick_move(many, "c"), (True, "p11"))


class ProjectAssignCliTest(Base):
    def run_cli(self, *args):
        import contextlib
        import io
        from meme_workflow import cli
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = cli.main(list(args))
        return code, out.getvalue(), err.getvalue()

    def setUp(self):
        super().setUp()
        for name in ("hr", "tools"):
            (self.home / name).mkdir()
        (self.home / "projects.json").write_text(json.dumps({"version": 1, "projects": [
            {"name": "hr", "root": str(self.home / "hr")},
            {"name": "tools", "root": str(self.home / "tools")}]}), encoding="utf-8")

    def meta(self, sid):
        return data.parse_note((self.home / "session-notes" / (sid + ".md")).read_text(encoding="utf-8"))[0]

    def group_of(self, sid):
        items = data.build_items([], data.build_rows(), data.load_projects()[0])
        return next(i.group for i in items if i.row is not None and i.row.session_id == sid)

    def test_assign_moves_a_live_session_and_clear_puts_it_back(self):
        self.session(LIVE, tmux=None, cwd=str(self.home))            # どの Project の外でもある場所で起動
        self.assertEqual(self.group_of(LIVE), data.OTHER)
        code, out, _ = self.run_cli("project", "assign", LIVE, "tools")
        self.assertEqual(code, 0)
        self.assertIn('"tools"', out)
        self.assertEqual(self.meta(LIVE)["project"], "tools")
        self.assertEqual(self.meta(LIVE)["cwd"], str(self.home))      # 新しく作った Note には cwd: も入る
        self.assertEqual(self.group_of(LIVE), "tools")
        self.assertEqual(data.build_rows()[0].cwd, str(self.home))    # 再開に使う cwd は変わらない
        self.assertEqual(self.run_cli("project", "clear", LIVE)[0], 0)
        self.assertNotIn("project", self.meta(LIVE))
        self.assertEqual(self.group_of(LIVE), data.OTHER)
        self.assertEqual(self.run_cli("project", "assign", LIVE, "hr")[0], 0)
        self.assertEqual(self.run_cli("project", "assign", LIVE, "--clear")[0], 0)
        self.assertNotIn("project", self.meta(LIVE))

    def test_assign_keeps_an_existing_note(self):
        self.note(ENDED)
        self.assertEqual(self.run_cli("project", "assign", ENDED, "hr")[0], 0)
        self.assertEqual(self.meta(ENDED), {"task": "1067", "status": "実装", "project": "hr"})
        self.assertEqual(self.group_of(ENDED), "hr")

    def test_assign_refuses_unknown_project_without_writing(self):
        self.note(ENDED)
        before = (self.home / "session-notes" / (ENDED + ".md")).read_text(encoding="utf-8")
        code, _, err = self.run_cli("project", "assign", ENDED, "nope")
        self.assertEqual(code, 1)
        self.assertIn('unknown project "nope"', err)
        self.assertEqual((self.home / "session-notes" / (ENDED + ".md")).read_text(encoding="utf-8"), before)
        self.assertEqual(self.run_cli("project", "assign", LIVE, "nope")[0], 1)
        self.assertFalse((self.home / "session-notes" / (LIVE + ".md")).exists())   # Note も作らない

    def test_assign_rejects_bad_arguments(self):
        self.assertEqual(self.run_cli("project", "assign", LIVE)[0], 2)
        self.assertEqual(self.run_cli("project", "assign", "../x", "hr")[0], 2)
        self.assertEqual(self.run_cli("project", "clear")[0], 2)
        self.assertEqual(self.run_cli("project", "clear", LIVE, "hr")[0], 2)


class RowsTest(Base):
    def test_rows_join_session_note_and_order(self):
        now = int(time.time() * 1000)
        self.session(LIVE, "idle", now - 60_000)
        self.session(BUSY, "busy", now - 5_000, tmux="9:@9.%31")
        self.session(OLD_IDLE, "idle", now - 3_600_000, tmux=None, name="古い待ち")
        self.session(DEAD, "idle", now, pid=dead_pid())
        self.note(LIVE)
        self.note(ENDED, "---\ntask: #1070\nstatus: 修正\n---\n# 目的\n困りごと整理\n")

        rows = data.build_rows()
        self.assertEqual([r.session_id for r in rows], [OLD_IDLE, LIVE, BUSY, ENDED])

        old, live, busy, ended = rows
        self.assertEqual((old.state, old.pane, old.has_note, old.title), ("idle", "", False, "古い待ち"))
        self.assertEqual((live.task, live.status, live.pane), ("1067", "実装", "%41"))
        self.assertEqual(live.title, "ワークフローの PR を出して Task に結ぶ")
        self.assertEqual((busy.state, busy.pane), ("busy", "%31"))
        self.assertEqual((ended.state, ended.task, ended.status, ended.title),
                         ("ended", "1070", "修正", "困りごと整理"))

    def test_dead_process_with_note_is_ended(self):
        self.session(DEAD, "busy", 1, pid=dead_pid())
        self.note(DEAD)
        rows = data.build_rows()
        self.assertEqual([(r.session_id, r.state) for r in rows], [(DEAD, "ended")])

    def test_state_files_are_not_rows(self):
        (self.home / "session-notes" / ".state").mkdir()
        (self.home / "session-notes" / ".state" / LIVE).write_text("x", encoding="utf-8")
        (self.home / "session-notes" / "README.md").write_text("x", encoding="utf-8")
        self.assertEqual(data.build_rows(), [])

    def test_subagents_running_and_recent_finished(self):
        self.session(LIVE)
        for i in range(5):
            self.subagent(LIVE, "done%d" % i, agentType="general-purpose",
                          description="済み%d" % i, finished=True)
            os.utime(self.home / "projects" / "-work" / LIVE / "subagents" /
                     ("agent-done%d.meta.json" % i), (100 + i, 100 + i))
        self.subagent(LIVE, "run", name="実装担当", agentType="general-purpose",
                      description="フィルタを直す")
        self.subagent(BUSY, "other", agentType="x", description="別セッション")

        subs = data.build_rows()[0].subagents
        self.assertEqual([(s.label, s.title, s.finished) for s in subs],
                         [("done%d" % i, "済み%d" % i, True) for i in range(5)] + [("実装担当", "フィルタを直す", False)])

    def log(self, agent, *entries, age=0, tail=""):
        """サブエージェントの会話記録。entries は (type, stop_reason, content)。"""
        d = self.home / "projects" / "-work" / LIVE / "subagents"
        path = d / ("agent-%s.jsonl" % agent)
        path.write_text("".join(json.dumps(dict(type=t, isSidechain=True, message=dict(stop_reason=r, content=c))) + "\n"
                                for t, r, c in entries) + json.dumps({"type": "attachment"}) + "\n" + tail, encoding="utf-8")
        for f in (path, d / ("agent-%s.meta.json" % agent)):
            os.utime(f, (time.time() - age,) * 2)

    def test_subagents_that_ended_without_the_finished_mark(self):
        self.session(LIVE)
        text = lambda t: [{"type": "text", "text": t}]
        logs = {
            "working": dict(entries=[("assistant", "tool_use", [{"type": "tool_use"}])]),
            "result": dict(entries=[("user", None, [{"type": "tool_result", "content": "[Request interrupted by user]"}])]),
            "partial": dict(entries=[("user", None, "go")], tail='{"type": "assist'),
            "quiet": dict(entries=[("user", None, "go")], age=3600),
            "answered": dict(entries=[("assistant", "end_turn", text("done"))]),
            "stopped": dict(entries=[("user", None, text("[Request interrupted by user]"))]),
            "silent": dict(entries=[("user", None, "go")], age=7 * 3600),
        }
        for agent, log in logs.items():
            self.subagent(LIVE, agent, description=agent)
            self.log(agent, *log.pop("entries"), **log)
        self.subagent(LIVE, "new", description="new")           # 起動した直後で、会話記録がまだ無い

        def running(**kw):
            return {s.title for s in data.load_subagents(LIVE, **kw) if not s.finished}
        self.assertEqual(running(), {"working", "result", "partial", "quiet", "new"})
        # 前のプロセスで動いていたものは、再開しても戻らない
        self.assertEqual(running(started_ms=int((time.time() - 1800) * 1000)), {"working", "result", "partial", "new"})
        self.assertEqual(running(live=False), set())
        self.log("stopped", ("user", None, "続けて"))            # 続きを頼まれて、また動き出した
        self.assertIn("stopped", running())
        self.subagent(LIVE, "working", description="working", finished=True)
        self.assertNotIn("working", running())

    def test_parent_waits_for_its_subagents(self):
        self.session(LIVE)
        record = next((self.home / "sessions").glob("*.json"))
        self.subagent(LIVE, "a", description="a")
        for status, shown in (("idle", "waiting"), ("shell", "waiting"), ("waiting", "idle"), ("busy", "busy")):
            record.write_text(json.dumps(dict(json.loads(record.read_text()), status=status)))
            self.assertEqual(data.build_rows()[0].shown_state, shown)
        started = int((time.time() + 60) * 1000)            # 親が起動し直した
        record.write_text(json.dumps(dict(json.loads(record.read_text()), status="idle", startedAt=started)))
        self.assertEqual(data.build_rows()[0].shown_state, "idle")

    def test_subagents_of_subagents_are_not_listed(self):
        self.session(LIVE)
        self.subagent(LIVE, "direct", description="direct", spawnDepth=1)
        self.subagent(LIVE, "inner", description="inner", spawnDepth=2)
        self.assertEqual([s.title for s in data.build_rows()[0].subagents], ["direct"])

    def test_ended_session_loads_its_subagents_on_request(self):
        self.note(LIVE)
        self.subagent(LIVE, "a", description="a")
        self.assertEqual(data.build_rows()[0].subagents, [])
        self.assertEqual([s.finished for s in data.build_rows(True)[0].subagents], [True])

    def test_find_cwd_from_transcript(self):
        d = self.home / "projects" / "-work"
        d.mkdir(parents=True)
        (d / (ENDED + ".jsonl")).write_text(
            '{"type":"mode"}\n{"type":"user","cwd":"/Users/x/作業 dir"}\n', encoding="utf-8")
        self.assertEqual(data.find_cwd(ENDED), "/Users/x/作業 dir")
        self.assertEqual(data.find_cwd(LIVE), "")

    def test_ended_cwd_from_note_then_transcript(self):
        # Note の cwd: が先。無ければ会話記録。どちらも無ければ空
        self.note(ENDED, "---\ntask:\nstatus:\ncwd: /w/hr/lookml\n---\n# 目的\nx\n")
        self.note(DEAD)
        self.note(LIVE)
        d = self.home / "projects" / "-work"
        d.mkdir(parents=True)
        (d / (ENDED + ".jsonl")).write_text('{"type":"user","cwd":"/w/ignored"}\n', encoding="utf-8")
        (d / (DEAD + ".jsonl")).write_text('{"type":"user","cwd":"/w/zaimu"}\n', encoding="utf-8")
        rows = {r.session_id: r for r in data.build_rows()}
        self.assertEqual({r.state for r in rows.values()}, {"ended"})
        self.assertEqual((rows[ENDED].cwd, rows[DEAD].cwd, rows[LIVE].cwd), ("/w/hr/lookml", "/w/zaimu", ""))

    def test_live_cwd_comes_from_session_record(self):
        self.session(LIVE, cwd="/w/hr")
        self.note(LIVE, "---\ncwd: /w/stale\nproject: tools\n---\n# 目的\nx\n")
        row = data.build_rows()[0]
        self.assertEqual((row.cwd, row.project), ("/w/hr", "tools"))


class FormatTest(unittest.TestCase):
    def test_width_counts_japanese_as_two(self):
        self.assertEqual(data.text_width("abc"), 3)
        self.assertEqual(data.text_width("検討a"), 5)

    def test_clip_and_pad_use_display_width(self):
        self.assertEqual(data.clip("検討計画実装", 7), "検討計…")
        self.assertEqual(data.text_width(data.pad("検討計画実装", 7)), 7)
        self.assertEqual(data.pad("ab", 5), "ab   ")
        self.assertEqual(data.clip("abc", 0), "")

    def test_wrap_by_display_width(self):
        self.assertEqual(data.wrap("あいうえお\n\nabc", 6), ["あいう", "えお", "", "abc"])

    def test_elapsed(self):
        now = 1_000_000
        self.assertEqual(data.elapsed((now - 5) * 1000, now), "5s")
        self.assertEqual(data.elapsed((now - 180) * 1000, now), "3m")
        self.assertEqual(data.elapsed((now - 7200) * 1000, now), "2h")
        self.assertEqual(data.elapsed((now - 172800) * 1000, now), "2d")
        self.assertEqual(data.elapsed(0, now), "")

    def test_format_row(self):
        now = 1_000_000
        row = data.Row(session_id="s", state="idle", task="1078", status="検討",
                       purpose="役職割合を出す", pane="%0", since_ms=(now - 2520) * 1000)
        self.assertEqual(data.format_row(row, "0:0.0", now),
                         "#1078  検討   idle  42m  0:0.0    役職割合を出す")
        ended = data.Row(session_id="s", state="ended", name="名前だけ")
        self.assertEqual(data.format_row(ended, "", now),
                         "—      —      ended" + " " * 15 + "名前だけ")


def pane(session, window, index, pane_id, command="fish", path="/w", attached=True, width=200):
    return data.TmuxPane(session, window, index, pane_id, command, path, attached, width, 50)


class WorkspaceTest(unittest.TestCase):
    def test_parse_panes(self):
        text = "\t".join(["repo", "0", "1", "%7", "fish", "/w/repo", "1", "120", "40", '"pnpm dev"', "a\ttitle"]) + "\nbroken\n"
        self.assertEqual(data.PANE_FORMAT.split("\t")[9:], ["#{pane_start_command}", "#{pane_title}"])
        (p,) = data.parse_panes(text)
        self.assertEqual((p.session, p.label, p.pane_id, p.command, p.path, p.attached, p.width, p.start_command, p.title),
                         ("repo", "0.1", "%7", "fish", "/w/repo", True, 120, '"pnpm dev"', "a\ttitle"))

    def test_plain_pane_shows_its_start_command(self):
        """起動コマンドは、tmux の #{pane_start_command} が返すとおりの文字で渡す。"""
        for start, command, shown in (
                ('"env MGTD_API_URL=http://127.0.0.1:3000 MGTD_MCP_TRANSPORT=http '
                 '/opt/homebrew/bin/node packages/mcp/dist/index.js"', "fish", "node packages/mcp/dist/index.js"),
                ('"env PATH=/Users/me/.asdf/installs/nodejs/22.23.5/bin:/usr/bin:/sbin pnpm server:start"', "fish",
                 "pnpm server:start"),
                ('"/opt/homebrew/bin/fish -lc \\"exec /opt/homebrew/bin/tunnel-client run --profile meme-gtd\\""', "fish",
                 "tunnel-client run --profile meme-gtd"),
                # tmux に引数を分けて渡したときは、全体は包まれない
                ('/opt/homebrew/bin/fish -lc "exec /opt/homebrew/bin/tunnel-client run"', "fish", "tunnel-client run"),
                ('"X=1 bash -l -c \'env Y=2 /bin/sleep 3\'"', "-zsh", "sleep 3"),
                ('"bash scripts/dev.sh"', "bash", "bash scripts/dev.sh"),
                ('"sleep 1\\n\\tsleep 2"', "sh", "sleep 1 sleep 2"),      # tmux は改行とタブを \n と \t で返す
                # 今の表示のまま: 起動コマンドが無い、解釈できない、何も残らない、いまのコマンドがシェルではない
                ("", "fish", "fish"),
                ('"echo it\'s"', "fish", "fish"),
                ('"fish -c \\"echo it\'s\\""', "fish", "fish"),
                ('"env -u X sleep 3"', "fish", "fish"),
                ('"env X=1"', "fish", "fish"),
                ('"echo P-TWO; exec /bin/cat -v"', "cat", "cat")):
            with self.subTest(start=start, command=command):
                p = data.TmuxPane("repo", 0, 0, "%7", command, "/w/repo", True, 120, 40, start_command=start)
                self.assertEqual(data.item_parts(data.Item("pane", ("pane", "%7"), pane=p)), (shown + "  /w/repo", ""))
                self.assertEqual(data.item_parts(data.Item("pane", ("pane", "%7"), pane=p, label="sub"))[0],
                                 "[sub] " + shown + "  /w/repo")

    def test_item_parts_right_side(self):
        now = 1_000_000
        busy = data.Row(session_id="s1", state="busy", task="7", status="実装", purpose="PR を出す")
        self.assertEqual(data.item_parts(data.Item("session", ("session", "s1"), row=busy), 0),
                         ("PR を出す", "#7 実装  busy     "))
        idle = data.Row(session_id="s", state="idle", name="n", since_ms=(now - 180) * 1000)
        self.assertEqual(data.item_parts(data.Item("session", ("session", "s"), row=idle), now),
                         ("n", "idle   3m"))
        # サブディレクトリで動いている行は、先頭に相対パスが付く
        self.assertEqual(data.item_parts(data.Item("session", ("session", "s"), row=idle, label="lookml"), now)[0],
                         "[lookml] n")
        # Note の task: / status: に長い文が書かれていても、右端は短いまま(題名を押し出さない)
        long = data.Row(session_id="s", state="idle", name="n", since_ms=(now - 180) * 1000,
                        task="1094 入社コホートの集計を直す", status="実装(PR を出して確認待ち)")
        right = data.item_parts(data.Item("session", ("session", "s"), row=long), now)[1]
        self.assertLessEqual(data.text_width(right), 26)
        self.assertTrue(right.endswith("idle   3m"))

    def test_session_name(self):
        self.assertEqual(data.session_name("  my repo.v2:x "), "my_repo_v2_x")
        self.assertEqual(data.session_name("   "), "")

    def test_home_view_puts_borrowed_pane_back_in_its_session(self):
        # %2 を右下に借りている: %2 は管理用のセッションに、置き場 %9 は repo の 0.1 に居る
        panes = [pane("mgr", 0, 0, "%7"), pane("mgr", 0, 1, "%8"), pane("mgr", 0, 2, "%2", "claude"),
                 pane("repo", 0, 0, "%1"), pane("repo", 0, 1, "%9", "python", attached=False)]
        view = data.home_view(panes, "mgr", "%2", "%9")
        self.assertEqual([(p.session, p.label, p.pane_id, p.command, p.attached) for p in view],
                         [("repo", "0.1", "%2", "claude", False), ("repo", "0.0", "%1", "fish", True)])
        # 借りていないとき: 置き場は管理用のセッションに居て、どちらも一覧に出ない
        idle = [pane("mgr", 0, 0, "%7"), pane("mgr", 0, 2, "%9"), pane("repo", 0, 0, "%1")]
        self.assertEqual([p.pane_id for p in data.home_view(idle, "mgr", "", "%9")], ["%1"])
        self.assertEqual([p.pane_id for p in data.home_view(idle, "mgr")], ["%1"])

    def test_names_from_directories(self):
        self.assertEqual(data.dir_name("/a/example-semantic-layer"), "example-semantic-layer")
        self.assertEqual(data.dir_name("/a/my.repo v2/"), "my_repo_v2")
        self.assertEqual(data.dir_name(os.path.expanduser("~")), "home")
        self.assertEqual(data.unique_name("x", {"y"}), "x")
        self.assertEqual(data.unique_name("x", {"x", "x-2"}), "x-3")
        self.assertEqual(data.short_path(os.path.expanduser("~/a/b")), "~/a/b")

    def test_adopt_plan_renames_only_numbered_workspaces(self):
        panes = [
            pane("9", 0, 0, "%1", path="/w/skills"), pane("9", 0, 1, "%2", path="/w/app"),
            pane("12", 0, 0, "%3", path="/w/app"), pane("13", 0, 0, "%4", path="/w/app"),
            pane("app", 0, 0, "%5", path="/w/app"), pane("named", 0, 0, "%6", path="/w/zzz"),
        ]
        rows = [data.Row(session_id="s", state="idle", pane="%2")]
        # 9 は Claude Code がいるペイン(%2)の場所から名前を付ける。app は使用済みなので番号が付く
        self.assertEqual(data.adopt_plan(panes, rows),
                         [("9", "app-2"), ("12", "app-3"), ("13", "app-4")])


HR = data.Project("hr", "/w/hr", ["lookml"])
# 対話セッションの起動コマンドの、どれにも共通の部分
GUIDED = " ".join(["MEME_WORKFLOW_GUIDE=" + data.guide_env()["MEME_WORKFLOW_GUIDE"], "claude",
                   *map(shlex.quote, data.guide_args())])
TOOLS = data.Project("tools", "/w/tools")


class ProjectMatchTest(unittest.TestCase):
    def test_longest_prefix_wins(self):
        mono = data.Project("mono", "/w/mono")
        app = data.Project("app", "/w/mono/packages/app")
        projects = [mono, app, HR]
        self.assertIs(data.match_project("/w/mono/packages/app/src", projects), app)
        self.assertIs(data.match_project("/w/mono/packages/app", projects), app)
        self.assertIs(data.match_project("/w/mono/docs", projects), mono)
        self.assertIs(data.match_project("/w/mono", projects), mono)
        self.assertIs(data.match_project("/w/hr/", projects), HR)
        # 名前が前方一致するだけの別のディレクトリは入らない
        self.assertIsNone(data.match_project("/w/hr-data", projects))
        self.assertIsNone(data.match_project("/elsewhere", projects))
        self.assertIsNone(data.match_project("", projects))
        self.assertIsNone(data.match_project("/w/hr", []))

    def test_subdir_label(self):
        self.assertEqual(data.subdir_label("/w/hr/lookml/views", HR), "lookml/views")
        self.assertEqual(data.subdir_label("/w/hr", HR), "")
        self.assertEqual(data.subdir_label("/elsewhere", HR), "")
        self.assertEqual(data.subdir_label("", HR), "")
        self.assertEqual(data.subdir_label("/w/hr/lookml", None), "")

    def test_dirs_to_choose_from(self):
        p = data.Project("hr", "/w/hr", ["lookml", "dbt"])
        dirs = data.project_dirs(p)
        self.assertEqual(dirs, [(". (root)", "/w/hr"), ("lookml", "/w/hr/lookml"), ("dbt", "/w/hr/dbt")])
        self.assertEqual(data.picker_parts(dirs), ["[1] . (root)", "[2] lookml", "[3] dbt"])
        self.assertEqual(data.pick_dir(dirs, "1"), "/w/hr")
        self.assertEqual(data.pick_dir(dirs, "3"), "/w/hr/dbt")
        for ch in ("4", "0", "x", "", "12", 258):
            self.assertEqual(data.pick_dir(dirs, ch), "")
        # subdirs が無ければ root だけ(選ばせない)。Project の外ではホームディレクトリ
        self.assertEqual(data.project_dirs(TOOLS), [(". (root)", "/w/tools")])
        self.assertEqual(data.project_dirs(None), [("~", os.path.expanduser("~"))])
        many = data.Project("m", "/w/m", ["d%d" % i for i in range(12)])
        self.assertEqual(len(data.project_dirs(many)), 9)       # 選ぶキーは 1〜9

    def test_tmux_session_name_and_claude_command(self):
        self.assertEqual(data.tmux_session_name("hr"), "mw-hr")
        self.assertEqual(data.tmux_session_name("hr-data.analytics v2"), "mw-hr-data_analytics_v2")
        self.assertEqual(data.tmux_session_name(data.OTHER), "mw-other")
        self.assertEqual(data.claude_command(data.Project("p", "/w/p", default_model="fable")),
                         GUIDED + " --model fable")
        self.assertEqual(data.claude_command(TOOLS), GUIDED)
        self.assertEqual(data.claude_command(None), GUIDED)


class ProjectItemsTest(unittest.TestCase):
    PANES = [pane("9", 0, 0, "%1", "2.1.3", "/w/hr"), pane("9", 0, 1, "%2", "fish", "/w/hr/lookml"),
             pane("x", 0, 0, "%4", "node", "/w/tools"), pane("y", 0, 0, "%5", "vim", "/elsewhere")]

    def rows(self):
        sub = data.Subagent("実装担当", "直す", False, 1.0)
        rows = [
            data.Row(session_id="s1", state="busy", task="7", status="実装", purpose="PR を出す",
                     pane="%1", cwd="/w/hr/lookml", subagents=[sub]),
            data.Row(session_id="s2", state="idle", name="外のセッション", pane="%99", cwd="/w/hr"),
            data.Row(session_id="s3", state="idle", name="どこにも入らない", cwd="/elsewhere"),
        ]
        rows += [data.Row(session_id="e%d" % i, state="ended", purpose="終わり%d" % i, cwd="/w/hr")
                 for i in range(1, 5)]
        rows.append(data.Row(session_id="e5", state="ended", purpose="場所が分からない"))
        return rows

    def keys(self, items, group):
        return [i.key[1] for i in items if i.group == group and i.kind != "project"]

    def test_sessions_are_grouped_by_project(self):
        items = data.build_items(self.PANES, self.rows(), [HR, TOOLS])
        self.assertEqual([(i.kind, i.key[1]) for i in items], [
            ("project", "hr"), ("session", "%1"), ("sub", "s1"), ("session", "s2"),
            ("session", "e1"), ("session", "e2"), ("session", "e3"),
            ("project", "tools"),
            ("project", data.OTHER), ("session", "s3"), ("session", "e5"),
        ])
        # ペインに居る行の key はペイン、居ない行の key はセッション
        self.assertEqual([i.key[0] for i in items[1:4]], ["pane", "sub", "session"])
        self.assertEqual((items[1].pane.pane_id, items[3].pane, items[4].pane), ("%1", None, None))
        self.assertEqual((items[1].project, items[7].project, items[8].project), (HR, TOOLS, None))
        self.assertFalse(items[2].selectable)
        text = [data.format_item(i, 0) for i in items]
        self.assertEqual(text[0], " hr")
        self.assertEqual(text[1], "   [lookml] PR を出す  #7 実装  busy")
        self.assertEqual(text[2], "   └ 直す  running")
        self.assertEqual(text[3], "   外のセッション  idle")
        self.assertEqual(text[4], "   終わり1  ended")
        self.assertEqual(text[8], " (other)")
        self.assertEqual(text[10], "   場所が分からない  ended")

    def test_ended_are_limited_per_project_until_all_is_asked(self):
        rows = self.rows()
        self.assertEqual(self.keys(data.build_items(self.PANES, rows, [HR, TOOLS]), "hr"),
                         ["%1", "s1", "s2", "e1", "e2", "e3"])
        self.assertEqual(self.keys(data.build_items(self.PANES, rows, [HR, TOOLS], all_ended=True), "hr"),
                         ["%1", "s1", "s2", "e1", "e2", "e3", "e4"])

    def test_panes_without_claude_are_hidden_by_default(self):
        rows = self.rows()
        items = data.build_items(self.PANES, rows, [HR, TOOLS], plain=True)
        self.assertEqual(self.keys(items, "hr"), ["%1", "s1", "s2", "%2", "e1", "e2", "e3"])
        self.assertEqual(self.keys(items, "tools"), ["%4"])
        self.assertEqual(self.keys(items, data.OTHER), ["s3", "%5", "e5"])
        shell = next(i for i in items if i.key == ("pane", "%2"))
        self.assertEqual((shell.kind, shell.row), ("pane", None))
        self.assertEqual(data.format_item(shell, 0), "   [lookml] fish  /w/hr/lookml")
        # 管理画面で作ったペイン(keep)は、Claude Code が無くても、その Project の行として出る
        items = data.build_items(self.PANES, rows, [HR, TOOLS], keep={"%5": "tools"})
        self.assertEqual(self.keys(items, "tools"), ["%5"])
        self.assertEqual(self.keys(items, "hr"), ["%1", "s1", "s2", "e1", "e2", "e3"])
        # keep の Project が無くなっていたら OTHER へ
        items = data.build_items(self.PANES, rows, [HR, TOOLS], keep={"%5": "gone"})
        self.assertEqual(self.keys(items, data.OTHER), ["s3", "%5", "e5"])
        # そのペインで Claude Code が起動したら、同じ key のままセッションの行になる
        started = rows + [data.Row(session_id="s9", state="idle", name="起動した", pane="%5", cwd="/w/tools")]
        item, = [i for i in data.build_items(self.PANES, started, [HR, TOOLS], keep={"%5": "tools"})
                 if i.group == "tools" and i.kind != "project"]
        self.assertEqual((item.kind, item.key, item.row.session_id), ("session", ("pane", "%5"), "s9"))

    def test_sessions_sharing_a_pane_have_their_own_keys(self):
        """claude rc の下の会話は、すべて同じペインに居る。"""
        rows = [data.Row(session_id=sid, state=state, pane=pane_id, cwd="/w/hr") for sid, state, pane_id in (
            ("s2", "idle", "%1"), ("s1", "busy", "%1"), ("s3", "idle", "%2"), ("e1", "ended", "%2"))]
        def keys(rows):
            return [(i.key, i.pane and i.pane.pane_id) for i in data.build_items(self.PANES, rows, [HR]) if i.row]
        alone, ended = (("pane", "%2"), "%2"), (("session", "e1"), None)
        self.assertEqual(keys(rows), [(("session", "s2"), "%1"), (("session", "s1"), "%1"), alone, ended])
        # 1つだけになれば、ペインの key に戻る。終了済みの会話は数えない
        rows[0].state = "ended"
        self.assertEqual(keys(rows), [(("pane", "%1"), "%1"), alone, (("session", "s2"), None), ended])

    def test_silent_sessions_sharing_a_pane_are_not_listed(self):
        """claude rc が用意しただけで、誰も話していない会話は行にしない。"""
        def row(sid, talked, state="idle", pane_id="%1"):
            return data.Row(session_id=sid, state=state, pane=pane_id, cwd="/w/hr", talked=talked)
        def listed(*rows):
            items = data.build_items(self.PANES, list(rows), [HR, TOOLS])
            return [(i.row.session_id, i.key) for i in items if i.row], data.project_summary(items[1:-1])[0]
        only = [("s2", ("pane", "%1"))]
        quiet, talk = row("s1", False), row("s2", True)
        self.assertEqual(listed(quiet, talk)[0], only)
        # Project の要約も、話している会話だけのときと同じ
        self.assertEqual(listed(quiet, talk), listed(talk))
        self.assertEqual(listed(quiet, talk, row("s3", True))[0], [("s2", ("session", "s2")), ("s3", ("session", "s3"))])
        # 全部が発言なしなら ID が最小の1行、1つだけなら今までどおり出す
        self.assertEqual(listed(row("s3", False), quiet, row("s2", False))[0], [("s1", ("pane", "%1"))])
        self.assertEqual(listed(quiet)[0], [("s1", ("pane", "%1"))])
        # 別のペイン、ペインの無い会話、終了済みの会話とは比べない
        for other in (row("s2", True, pane_id="%2"), row("s2", True, pane_id=""), row("s2", True, state="ended")):
            self.assertEqual([sid for sid, _ in listed(quiet, other)[0]], ["s1", "s2"])
        self.assertEqual([sid for sid, _ in listed(row("s1", False, pane_id=""), row("s2", True, pane_id=""))[0]], ["s1", "s2"])

    def test_note_project_overrides_cwd(self):
        rows = [
            data.Row(session_id="s1", state="idle", name="ホームで起動", cwd="/elsewhere", project="tools"),
            data.Row(session_id="s2", state="idle", name="知らない名前", cwd="/w/hr", project="gone"),
            data.Row(session_id="e1", state="ended", purpose="終わり", cwd="", project="hr"),
        ]
        items = data.build_items([], rows, [HR, TOOLS])
        self.assertEqual(self.keys(items, "tools"), ["s1"])
        self.assertEqual(self.keys(items, "hr"), ["s2", "e1"])      # 登録に無い名前は無視して cwd で決める
        self.assertEqual([i.group for i in items if i.kind == "project"], ["hr", "tools"])
        # 登録に無い名前は握りつぶさず、行に残す(NOTE の区切り線で知らせる)
        self.assertEqual([r.project_warning for r in rows], ["", "gone", ""])
        # Project を登録し直せば、警告は消えて、その Project に入る
        gone = data.Project("gone", "/w/gone")
        items = data.build_items([], rows, [HR, TOOLS, gone])
        self.assertEqual(self.keys(items, "gone"), ["s2"])
        self.assertEqual([r.project_warning for r in rows], ["", "", ""])

    def test_note_rule_shows_unknown_project(self):
        rule = data.note_rule(60, "1067", "実装", unknown="foo")
        self.assertIn("(unknown project: foo)", rule)
        self.assertTrue(rule.startswith("─ NOTE  #1067  実装  (unknown project: foo) ─"))
        self.assertEqual(data.text_width(rule), 60)
        # 狭いときは切り詰め、行の位置は残す。入る幅が無ければ出さない
        rule = data.note_rule(44, "1067", "実装", "1-25/48", unknown="a-very-long-project-name")
        self.assertEqual(data.text_width(rule), 44)
        self.assertIn("(unknown", rule)
        self.assertTrue(rule.endswith(" 1-25/48 ─"))
        self.assertNotIn("unknown", data.note_rule(24, "1067", "実装", "1-25/48", unknown="foo"))
        self.assertNotIn("unknown", data.note_rule(60, "1067", "実装"))

    def test_other_group_and_empty_projects(self):
        # Project が1つも無ければ、空でも (other) を出す
        self.assertEqual([i.key for i in data.build_items([], [], [])], [("project", data.OTHER)])
        self.assertEqual(self.keys(data.build_items(self.PANES, self.rows(), []), data.OTHER),
                         ["%1", "s1", "s2", "s3", "e1", "e2", "e3"])
        # Project があって、どこにも入らないものが無ければ (other) は出さない。空の Project は出す
        self.assertEqual([i.key[1] for i in data.build_items([], [], [HR, TOOLS])], ["hr", "tools"])

    def test_groups_default_child_and_summary(self):
        now = 1_000_000
        rows = [
            data.Row(session_id="s1", state="busy", purpose="実装中", pane="%1", cwd="/w/hr",
                     since_ms=(now - 60) * 1000, subagents=[data.Subagent("実装担当", "直す", False, 1.0)]),
            data.Row(session_id="s2", state="idle", purpose="返事待ち", cwd="/w/hr/lookml",
                     since_ms=(now - 7200) * 1000),
            data.Row(session_id="e1", state="ended", purpose="終わった", cwd="/w/tools"),
        ]
        groups = data.group_items(data.build_items(self.PANES, rows, [HR, TOOLS], plain=True))
        self.assertEqual([(g.group, [c.key[1] for c in ch]) for g, ch in groups], [
            ("hr", ["%1", "s1", "s2", "%2"]), ("tools", ["%4", "e1"]), (data.OTHER, ["%5"])])
        hr, tools, other = [ch for _, ch in groups]
        # 最初に指すのは Claude Code のセッション。無ければ最初の行
        self.assertEqual(data.default_child(hr).key, ("pane", "%1"))
        self.assertEqual(data.default_child(tools).key, ("session", "e1"))
        self.assertEqual(data.default_child(other).key, ("pane", "%5"))
        self.assertIsNone(data.default_child([]))
        # 要約は稼働中だけ。返事待ちが一番長いものを出し、残りの数を +N で付ける
        text, row = data.project_summary(hr, now)
        self.assertEqual((text, row.session_id), ("+1  idle   2h", "s2"))
        self.assertEqual(data.project_summary(tools, now), ("", None))
        self.assertEqual(data.project_summary(other, now), ("", None))
        # Worker を待っている親は、返事待ちにも作業中にも数えない。Worker の会話は、セッションがあれば数えない
        rows[1].waiting = True
        self.assertEqual(data.project_summary(hr, now)[0], "+1  busy   1m")
        hr[0].kind = "sub"
        self.assertEqual(data.project_summary(hr, now), ("waiting  2h", rows[1]))
        rows[1].state = "ended"
        self.assertEqual(data.project_summary(hr, now), ("busy   1m", rows[0]))      # 担当だけが動いている


class ProjectsFileTest(Base):
    def write(self, text):
        (self.home / "projects.json").write_text(text, encoding="utf-8")

    def test_path_follows_test_home_or_config_dir(self):
        self.assertEqual(data.projects_path(), self.home / "projects.json")
        os.environ.pop("MEME_WORKFLOW_CLAUDE_HOME")
        self.assertEqual(data.projects_path(), Path("~/.config/meme-workflow/projects.json").expanduser())

    def test_missing_file_is_an_empty_list(self):
        self.assertEqual(data.load_projects(), ([], []))

    def test_load_normalizes_and_warns_without_failing(self):
        (self.home / "hr").mkdir()
        (self.home / "zaimu").mkdir()
        self.write(json.dumps({"version": 1, "projects": [
            {"name": "hr", "root": str(self.home / "hr") + "/", "subdirs": ["lookml", " dbt ", 3, ""],
             "default_model": "fable"},
            {"root": str(self.home / "zaimu")},                    # 名前が無ければディレクトリ名
            {"name": "gone", "root": str(self.home / "nope")},     # root が無くても一覧には残す
            {"name": "hr", "root": str(self.home / "zaimu")},      # 同じ名前
            {"name": "x"},                                          # root が無い
            "junk",
        ]}))
        projects, warnings = data.load_projects()
        self.assertEqual([p.name for p in projects], ["hr", "zaimu", "gone"])
        hr = projects[0]
        self.assertEqual(hr.root, data.normalize_dir(str(self.home / "hr")))
        self.assertFalse(hr.root.endswith("/"))
        self.assertEqual((hr.subdirs, hr.default_model), (["lookml", "dbt"], "fable"))
        self.assertEqual((projects[1].subdirs, projects[1].default_model), ([], ""))
        self.assertEqual(len(warnings), 4)
        self.assertIn('root of "gone" not found', warnings[0])
        self.assertIn('duplicate name "hr"', warnings[1])
        self.assertIn("entry 5 has no root", warnings[2])
        self.assertIn("entry 6 has no root", warnings[3])

    def test_root_with_tilde_is_expanded(self):
        self.write(json.dumps({"projects": [{"name": "home", "root": "~"}]}))
        (project,), warnings = data.load_projects()
        self.assertEqual(project.root, data.normalize_dir(os.path.expanduser("~")))
        self.assertEqual(warnings, [])

    def test_broken_file_falls_back_to_empty_list(self):
        for text, expected in (("{not json", "invalid JSON"), ("[1, 2]", 'no "projects" list'),
                               ('{"projects": "x"}', 'no "projects" list'), ("", "invalid JSON")):
            self.write(text)
            projects, warnings = data.load_projects()
            self.assertEqual(projects, [])
            self.assertEqual(len(warnings), 1)
            self.assertIn(expected, warnings[0])
        # 読めなくても一覧は作れる(すべて (other) に入る)
        self.session(LIVE, tmux=None)
        items = data.build_items([], data.build_rows(), data.load_projects()[0])
        self.assertEqual([i.key for i in items], [("project", data.OTHER), ("session", LIVE)])

    def test_live_and_ended_sessions_fall_under_their_project(self):
        hr = self.home / "hr"
        (hr / "lookml").mkdir(parents=True)
        self.write(json.dumps({"version": 1, "projects": [{"name": "hr", "root": str(hr)}]}))
        self.session(LIVE, tmux=None, cwd=str(hr / "lookml"))
        self.note(ENDED, "---\ntask:\nstatus:\ncwd: %s\n---\n# 目的\n終わった作業\n" % hr)
        self.note(DEAD)                                    # cwd が分からない終了済み
        projects, warnings = data.load_projects()
        self.assertEqual(warnings, [])
        items = data.build_items([], data.build_rows(), projects)
        self.assertEqual([(i.kind, i.key[1], i.group, i.label) for i in items], [
            ("project", "hr", "hr", ""), ("session", LIVE, "hr", "lookml"), ("session", ENDED, "hr", ""),
            ("project", data.OTHER, data.OTHER, ""), ("session", DEAD, data.OTHER, ""),
        ])


class ProjectAddTest(Base):
    def add(self, *args):
        import contextlib
        import io
        from meme_workflow import cli
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            return cli.main(["project", "add"] + list(args))

    def names(self):
        return [p.name for p in data.load_projects()[0]]

    def test_add_creates_file_and_appends(self):
        a, b = self.home / "repo-a", self.home / "repo-b"
        a.mkdir()
        b.mkdir()
        self.assertEqual(self.add(str(a)), 0)
        self.assertEqual(self.names(), ["repo-a"])
        self.assertEqual(self.add("--name", "二つ目", str(b)), 0)
        self.assertEqual(self.names(), ["repo-a", "二つ目"])
        raw = json.loads((self.home / "projects.json").read_text(encoding="utf-8"))
        self.assertEqual(raw["version"], 1)
        projects, warnings = data.load_projects()
        self.assertEqual(warnings, [])
        self.assertEqual(projects[1].root, data.normalize_dir(str(b)))

    def test_add_keeps_existing_entries_and_fields(self):
        a, b = self.home / "repo-a", self.home / "repo-b"
        a.mkdir()
        b.mkdir()
        (self.home / "projects.json").write_text(json.dumps({"version": 1, "projects": [
            {"name": "a", "root": str(a), "subdirs": ["x"], "default_model": "fable"}]}), encoding="utf-8")
        self.assertEqual(self.add(str(b), "--name=b"), 0)
        projects, _ = data.load_projects()
        self.assertEqual([(p.name, p.subdirs, p.default_model) for p in projects],
                         [("a", ["x"], "fable"), ("b", [], "")])

    def test_add_refuses_duplicates_missing_dirs_and_bad_arguments(self):
        a, b = self.home / "repo-a", self.home / "repo-b"
        a.mkdir()
        b.mkdir()
        self.assertEqual(self.add(str(a)), 0)
        self.assertEqual(self.add(str(a), "--name", "again"), 1)     # 同じディレクトリ
        self.assertEqual(self.add(str(b), "--name", "repo-a"), 1)    # 同じ名前
        self.assertEqual(self.add(str(self.home / "nope")), 1)       # 無いディレクトリ
        self.assertEqual(self.add(), 2)
        self.assertEqual(self.add(str(b), "--name"), 2)
        self.assertEqual(self.add(str(b), "extra"), 2)
        self.assertEqual(self.names(), ["repo-a"])

    def test_add_does_not_overwrite_a_broken_file(self):
        a = self.home / "repo-a"
        a.mkdir()
        (self.home / "projects.json").write_text("{broken", encoding="utf-8")
        self.assertEqual(self.add(str(a)), 1)
        self.assertEqual((self.home / "projects.json").read_text(encoding="utf-8"), "{broken")


class LayoutTest(unittest.TestCase):
    def test_left_pane_is_a_quarter_of_the_window(self):
        self.assertEqual(data.list_width(330), 72)     # 大きい画面でも 72 桁まで
        self.assertEqual(data.list_width(200), 50)
        self.assertEqual(data.list_width(120), 44)     # 小さい画面でも 44 桁は取る

    def test_body_splits_into_list_rule_and_note(self):
        # LIST 45% : 区切り線 1 行 : NOTE 55%
        self.assertEqual(data.split_heights(50), (22, 27))
        self.assertEqual(data.split_heights(10), (4, 5))
        for body_h in range(3, 80):
            list_h, note_h = data.split_heights(body_h)
            self.assertEqual(list_h + 1 + note_h, body_h)
            self.assertGreaterEqual(min(list_h, note_h), 1)
        self.assertEqual(data.split_heights(3), (1, 1))      # 狭くても両方に 1 行は残す


class NoteViewTest(unittest.TestCase):
    def test_note_body_drops_frontmatter_and_leading_blank_lines(self):
        self.assertEqual(data.note_body("---\ntask: 1\nstatus: 実装\n---\n\n\n# 目的\nやる\n"), "# 目的\nやる")
        self.assertEqual(data.note_body("# 目的\nやる\n"), "# 目的\nやる")
        # 閉じの --- が無ければ全文を本文として出す
        self.assertEqual(data.note_body("---\ntask: 1\n# 目的\nやる\n"), "---\ntask: 1\n# 目的\nやる")
        self.assertEqual(data.note_body(""), "")

    def test_scroll_position_only_when_note_overflows(self):
        self.assertEqual(data.scroll_position(0, 25, 48), "1-25/48")
        self.assertEqual(data.scroll_position(23, 25, 48), "24-48/48")
        self.assertEqual(data.scroll_position(0, 25, 25), "")
        self.assertEqual(data.scroll_position(0, 25, 3), "")
        self.assertEqual(data.scroll_position(0, 0, 3), "")

    def test_note_rule_carries_task_status_and_position(self):
        self.assertEqual(data.note_rule(12), "─ NOTE ─────")
        rule = data.note_rule(40, "1067", "実装")
        self.assertTrue(rule.startswith("─ NOTE  #1067  実装 ─"))
        self.assertEqual(data.text_width(rule), 40)
        rule = data.note_rule(40, "1067", "実装", "1-25/48")
        self.assertTrue(rule.endswith("─ 1-25/48 ─"))
        self.assertEqual(data.text_width(rule), 40)
        # task: / status: に長い文が書かれていても、1 行に収める
        rule = data.note_rule(44, "1094 入社コホートの集計を直す", "実装(PR を出して確認待ち)", "1-9/30")
        self.assertEqual(data.text_width(rule), 44)
        self.assertTrue(rule.endswith(" 1-9/30 ─"))


class PackTest(unittest.TestCase):
    def test_pack_fills_lines_without_cutting(self):
        self.assertEqual(data.pack(["j/k: move", "Enter: panes", "q: leave"], 26), ["j/k: move   Enter: panes", "q: leave"])
        self.assertEqual(data.pack(["a very long part"], 5), ["a very long part"])
        self.assertEqual(data.pack([], 10), [])


class CloseTest(unittest.TestCase):
    def spawn(self, name):
        p = subprocess.Popen(["bash", "-c", "exec -a %s sleep 30" % name])
        self.addCleanup(lambda: (p.kill(), p.wait()))
        time.sleep(0.3)
        return p

    def test_closes_claude_process(self):
        from meme_workflow import tui
        p = self.spawn("claude")
        self.assertTrue(tui.close_session(data.Row(session_id="s", state="idle", pid=p.pid)))
        self.assertEqual(p.wait(timeout=5), -15)

    def test_refuses_other_process_and_missing_pid(self):
        from meme_workflow import tui
        p = self.spawn("notclaude")
        self.assertFalse(tui.close_session(data.Row(session_id="s", state="idle", pid=p.pid)))
        self.assertIsNone(p.poll())
        self.assertFalse(tui.close_session(data.Row(session_id="s", state="idle", pid=0)))
        self.assertFalse(tui.close_session(data.Row(session_id="s", state="idle", pid=dead_pid())))


class HookTest(Base):
    def run_hook(self, payload):
        out = subprocess.run([sys.executable, str(ROOT / "hooks" / "note-sync.py")],
                             input=json.dumps(payload), capture_output=True, text=True,
                             env=dict(os.environ))
        self.assertEqual(out.returncode, 0, out.stderr)
        return out.stdout

    def path(self, sid=LIVE):
        return self.home / "session-notes" / (sid + ".md")

    def state(self, sid=LIVE):
        return (self.home / "session-notes" / ".state" / sid).read_text(encoding="utf-8")

    def digest(self, sid=LIVE):
        import hashlib
        return hashlib.sha256(self.path(sid).read_bytes()).hexdigest()

    def test_tells_sessions_in_a_project_to_act_as_the_parent_once(self):
        # 利用者は親とだけ話す。p を押さなくても、Project の中のセッションは最初の発言で親として動く指示を受ける
        root = self.home / "proj"
        (root / "sub").mkdir(parents=True)
        (self.home / "projects.json").write_text(json.dumps(
            {"version": 1, "projects": [{"name": "proj", "root": str(root)}]}), encoding="utf-8")
        inside = {"session_id": LIVE, "prompt": "x", "cwd": str(root / "sub")}
        first = self.run_hook(inside)
        self.assertIn("このセッションは親として動く", first)
        self.assertIn("meme-workflow-orchestration", first)
        self.assertNotIn("親として動く", self.run_hook(inside))          # 1回だけ
        # Project の外のセッションには渡さない
        self.assertNotIn("親として動く", self.run_hook({"session_id": BUSY, "prompt": "x", "cwd": str(self.home)}))
        # Worker には渡さない。親として開かれたセッションには、Project の外でも渡す
        for env, told in (({"MEME_WORKFLOW_DISPATCH": "d"}, False), ({"MEME_WORKFLOW_PARENT_ID": "p"}, True)):
            sid = "0f" * 4 + ("a" if told else "b") * 4
            with unittest.mock.patch.dict(os.environ, env):
                out = self.run_hook({"session_id": sid, "prompt": "x",
                                     "cwd": str(self.home if told else root)})
            self.assertEqual("親として動く" in out, told)

    def test_guide_is_not_repeated_when_given_at_launch(self):
        env = dict(data.guide_env(), MEME_WORKFLOW_PARENT_ID="p")
        self.assertEqual(env["MEME_WORKFLOW_GUIDE"], hashlib.sha256(data.PARENT_GUIDE.read_bytes()).hexdigest()[:16])
        payload = {"session_id": LIVE, "prompt": "x", "cwd": str(self.home)}
        with unittest.mock.patch.dict(os.environ, env):
            self.assertNotIn("親として動く", self.run_hook(payload))
        # 後で再開しても(起動時の印は付かない)、その会話には届いているので出さない
        with unittest.mock.patch.dict(os.environ, {"MEME_WORKFLOW_PARENT_ID": "p"}):
            self.assertNotIn("親として動く", self.run_hook(payload))
            # 指示が書き換わったら、新しいものを1回だけ渡す(以前の版の hook が付けた印も同じ)
            (self.home / "session-notes" / ".state" / (LIVE + ".parent")).write_text("told")
            self.assertIn(data.PARENT_GUIDE.read_text(encoding="utf-8").strip(), self.run_hook(payload))
            self.assertNotIn("親として動く", self.run_hook(payload))

    def test_does_nothing_in_a_worker(self):
        # Worker の会話に Note を作ると、終了済みの普通のセッションとして一覧に出てしまう
        with unittest.mock.patch.dict(os.environ, {"MEME_WORKFLOW_DISPATCH": "d", "MEME_WORKFLOW_PARENT_ID": "p"}):
            for payload in ({"hook_event_name": "UserPromptSubmit", "prompt": "x"},
                            {"hook_event_name": "PostToolUse", "tool_name": "Write",
                             "tool_input": {"file_path": str(self.path())}}):
                self.assertEqual(self.run_hook(dict(payload, session_id=LIVE, cwd="/w/hr")), "")
        self.assertEqual(list((self.home / "session-notes").iterdir()), [])

    def test_tells_to_create_every_time_while_note_is_missing(self):
        # cwd が分からないときは作らず、作られるまで毎回、短い指示を出す
        for _ in range(3):
            out = self.run_hook({"session_id": LIVE, "prompt": "x"})
            self.assertIn(str(self.path()), out)
            self.assertIn("未作成", out)
            self.assertIn("20〜30 行以内", out)
            self.assertLessEqual(len(out.strip().splitlines()), 8)
        self.assertFalse(self.path().exists())
        self.assertFalse((self.home / "session-notes" / ".state" / LIVE).exists())   # "none" を記録して黙らない

    def test_creates_template_with_cwd_and_keeps_asking_until_filled(self):
        out = self.run_hook({"session_id": LIVE, "cwd": "/w/hr", "hook_event_name": "UserPromptSubmit"})
        self.assertEqual(self.path().read_text(encoding="utf-8"), data.note_with_cwd(data.NOTE_TEMPLATE, "/w/hr"))
        self.assertIn(str(self.path()), out)
        self.assertIn("未記入", out)
        self.assertLessEqual(len(out.strip().splitlines()), 8)
        self.assertNotIn("# やらないこと\n", out)                 # 雛形の全文は出さない
        # 記入されるまでは、次の発言でも指示を出す(作っただけで放置されない)
        again = self.run_hook({"session_id": LIVE, "cwd": "/w/hr"})
        self.assertIn("未記入", again)
        # 画面の e や m が作った雛形(未記入)でも同じ
        data.ensure_note(BUSY, "/w/hr")
        self.assertIn("未記入", self.run_hook({"session_id": BUSY}))

    def test_existing_note_is_not_overwritten_by_template(self):
        self.note(LIVE)
        self.run_hook({"session_id": LIVE, "cwd": "/w/hr"})
        self.assertEqual(self.path().read_text(encoding="utf-8"), NOTE)

    def test_outputs_note_only_when_changed(self):
        self.run_hook({"session_id": LIVE})
        self.note(LIVE)
        self.assertIn("ワークフローの PR を出して Task に結ぶ", self.run_hook({"session_id": LIVE}))
        self.assertEqual(self.run_hook({"session_id": LIVE}), "")
        self.note(LIVE, NOTE.replace("実装", "修正"))
        self.assertIn("status: 修正", self.run_hook({"session_id": LIVE}))
        self.assertEqual(self.run_hook({"session_id": LIVE}), "")

    def test_post_tool_use_updates_digest_silently(self):
        # Claude が自分の Note を書いた後の PostToolUse: 何も出さず、渡し済みの印だけを最新にする
        self.run_hook({"session_id": LIVE, "cwd": "/w/hr"})
        self.note(LIVE)                                               # Claude が Write で記入した
        out = self.run_hook({"session_id": LIVE, "hook_event_name": "PostToolUse", "tool_name": "Write",
                             "tool_input": {"file_path": str(self.path()), "content": NOTE}})
        self.assertEqual(out, "")
        self.assertEqual(self.state(), self.digest())
        # 次の発言では、Claude が自分で書いた Note を送り返さない
        self.assertEqual(self.run_hook({"session_id": LIVE, "hook_event_name": "UserPromptSubmit"}), "")
        # Edit でも同じ(hook_event_name が無くても、tool_name があれば PostToolUse として扱う)
        self.note(LIVE, NOTE.replace("実装", "修正"))
        self.assertEqual(self.run_hook({"session_id": LIVE, "tool_name": "Edit",
                                        "tool_input": {"file_path": str(self.path())}}), "")
        self.assertEqual(self.state(), self.digest())
        self.assertEqual(self.run_hook({"session_id": LIVE}), "")
        # 人間が外から書き換えたときは、次の発言で全文を出す
        self.note(LIVE, NOTE + "- 人間が足した\n")
        self.assertIn("人間が足した", self.run_hook({"session_id": LIVE}))

    def test_post_tool_use_matches_the_note_by_any_spelling_of_its_path(self):
        notes = self.home / "session-notes"
        link = self.home / "link"
        os.symlink(str(notes), str(link))
        spellings = [
            {"tool_input": {"file_path": str(link / (LIVE + ".md"))}},                       # シンボリックリンク経由
            {"tool_input": {"file_path": "session-notes/" + LIVE + ".md"}, "cwd": str(self.home)},   # cwd からの相対
            {"tool_input": {"file_path": str(notes / "." / ".." / "session-notes" / (LIVE + ".md"))}},
            # Bash を matcher に入れたとき: コマンドに Note のファイル名が出てくれば、Note を触ったものとして扱う
            {"tool_name": "Bash", "tool_input": {"command": "printf x >> %s" % self.path()}},
        ]
        home = os.path.expanduser("~")
        if str(self.home).startswith(home + os.sep):
            spellings.append({"tool_input": {"file_path": "~" + str(self.path())[len(home):]}})
        self.note(LIVE)
        self.run_hook({"session_id": LIVE})
        for i, extra in enumerate(spellings):
            self.note(LIVE, NOTE + "- Claude が足した %d\n" % i)
            payload = {"session_id": LIVE, "hook_event_name": "PostToolUse", "tool_name": "Edit"}
            payload.update(extra)
            self.assertEqual(self.run_hook(payload), "")
            self.assertEqual(self.state(), self.digest(), extra)
            self.assertEqual(self.run_hook({"session_id": LIVE}), "")
        # Note に触れない Bash では印を動かさない
        self.note(LIVE, NOTE + "- 人間が足した\n")
        self.run_hook({"session_id": LIVE, "hook_event_name": "PostToolUse", "tool_name": "Bash",
                       "tool_input": {"command": "ls session-notes"}})
        self.assertIn("人間が足した", self.run_hook({"session_id": LIVE}))

    def test_post_tool_use_ignores_other_files(self):
        self.note(LIVE)
        self.run_hook({"session_id": LIVE})
        before = self.state()
        self.note(LIVE, NOTE + "- 人間が足した\n")                     # Claude の作業中に、人間が外から書き換えた
        self.note(BUSY)
        for tool_input in ({"file_path": str(self.home / "other.py")},      # 別のファイル
                           {"file_path": str(self.path(BUSY))},             # 別のセッションの Note
                           {"command": "ls"}, None):
            out = self.run_hook({"session_id": LIVE, "hook_event_name": "PostToolUse", "tool_name": "Write",
                                 "tool_input": tool_input})
            self.assertEqual(out, "")
            self.assertEqual(self.state(), before)                    # 印は動かない
        self.assertIn("人間が足した", self.run_hook({"session_id": LIVE}))   # 人間の変更は次の発言で渡る
        # Note が無いセッションの PostToolUse は何も作らない
        self.assertEqual(self.run_hook({"session_id": DEAD, "hook_event_name": "PostToolUse", "tool_name": "Edit",
                                        "tool_input": {"file_path": str(self.path(DEAD))}}), "")
        self.assertFalse(self.path(DEAD).exists())

    def test_ignores_bad_input(self):
        self.assertEqual(self.run_hook({"session_id": "../../etc/passwd"}), "")
        self.assertEqual(self.run_hook({}), "")
        self.assertEqual(self.run_hook([1, 2]), "")
        self.assertEqual(list((self.home / "session-notes").iterdir()), [])


def usage_line(tokens=(2, 15576, 16684), model="claude-fable-5-2", content=None, **extra):
    """会話記録の assistant の1行。tokens は (input, cache_creation, cache_read)。"""
    d = {"type": "assistant", "isSidechain": False, "message": {
        "model": model, "content": content or [{"type": "text", "text": "ok"}],
        "usage": {"input_tokens": tokens[0], "cache_creation_input_tokens": tokens[1],
                  "cache_read_input_tokens": tokens[2], "output_tokens": 411}}}
    d.update(extra)
    return json.dumps(d, ensure_ascii=False)


def tool_use(**tool_input):
    return [{"type": "tool_use", "id": "t", "name": "Edit", "input": tool_input}]


class TranscriptTest(Base):
    def setUp(self):
        super().setUp()
        data._TRANSCRIPT_CACHE.clear()
        data._TRANSCRIPT_PATHS.clear()

    def write(self, sid, lines, project="-work"):
        d = self.home / "projects" / project
        d.mkdir(parents=True, exist_ok=True)
        path = d / (sid + ".jsonl")
        path.write_text("".join(l + "\n" for l in lines), encoding="utf-8")
        return path

    def test_model_short(self):
        self.assertEqual(data.model_short("claude-fable-5-2"), "fable")
        self.assertEqual(data.model_short("claude-opus-5-5-20261001"), "opus")
        self.assertEqual(data.model_short("claude-sonnet-5-5"), "sonnet")
        self.assertEqual(data.model_short("claude-3-5-haiku-20241022"), "haiku")
        self.assertEqual(data.model_short("claude-newname-9"), "newname")
        for unknown in ("", None, "<synthetic>", "gpt-x"):
            self.assertEqual(data.model_short(unknown), "")

    def test_format_tokens(self):
        self.assertEqual([data.format_tokens(n) for n in (0, -5, 999, 1000, 44_321, 213_600, 999_499)],
                         ["", "", "999", "1k", "44k", "214k", "999k"])
        self.assertEqual(data.format_tokens(1_234_000), "1.2M")

    def test_last_usage_model_and_worktree(self):
        self.write(LIVE, [
            '{"type":"user","cwd":"/w/hr","message":{"content":"x"}}',
            usage_line((10, 1000, 2000), "claude-opus-5-5",
                       tool_use(file_path="/w/hr/.claude/worktrees/old-one/a.py")),
            usage_line((2, 15576, 16684), "claude-fable-5-2",
                       tool_use(command="cd /w/hr/.claude/worktrees/fix-agg && git status")),
            # 後ろにある、数えない行: サブエージェント、usage の無い行、合成の行、壊れた行、本文に書かれただけのパス
            usage_line((9, 9, 9), "claude-haiku-5-5", isSidechain=True),
            '{"type":"assistant","message":{"model":"<synthetic>","content":[{"type":"text","text":'
            '"/w/hr/.claude/worktrees/only-text"}],"usage":{"input_tokens":0}}}',
            '{"type":"assistant","message":',
            '{"type":"user","message":{"content":"assistant /x/.claude/worktrees/in-user"}}',
        ])
        info = data.load_transcript(LIVE)
        self.assertEqual((info.model, info.context_tokens), ("claude-fable-5-2", 2 + 15576 + 16684))
        self.assertEqual(info.worktree, "/w/hr/.claude/worktrees/fix-agg")
        self.assertEqual(data.load_transcript(BUSY), data.Transcript())          # 会話記録が無い

    def test_worktree_follows_the_latest_and_skips_agent_worktrees(self):
        wt = "/w/hr/.claude/worktrees/"
        path = self.write(LIVE, [usage_line((1, 2, 3), content=tool_use(file_path=wt + "first/a.py"))])
        self.assertEqual(data.load_transcript(LIVE).worktree, wt + "first")
        # 別の worktree に移ったら、新しいほうに変わる(最初の1つに固定しない)
        with open(path, "a", encoding="utf-8") as fh:
            fh.write(usage_line((1, 2, 4), content=tool_use(command="cd %ssecond && ls" % wt)) + "\n")
        self.assertEqual(data.load_transcript(LIVE).worktree, wt + "second")
        # サブエージェントの一時 worktree(agent-*)は拾わない。同じ入力に両方あれば、本体のほうを取る
        with open(path, "a", encoding="utf-8") as fh:
            fh.write(usage_line((1, 2, 5), content=tool_use(command="git -C %sagent-a1b2c3 diff" % wt)) + "\n")
        self.assertEqual(data.load_transcript(LIVE).worktree, wt + "second")
        with open(path, "a", encoding="utf-8") as fh:
            fh.write(usage_line((1, 2, 6), content=tool_use(
                command="cp %sagent-a1b2c3/a.py %sthird/a.py" % (wt, wt))) + "\n")
        self.assertEqual(data.load_transcript(LIVE).worktree, wt + "third")
        self.write(BUSY, [usage_line((1, 2, 3), content=tool_use(file_path=wt + "agent-ffff/a.py"))])
        self.assertEqual(data.load_transcript(BUSY).worktree, "")

    def test_rows_know_whether_the_user_has_talked(self):
        def user(content, **kw):
            return json.dumps(dict(type="user", message=dict(role="user", content=content), **kw))
        def talked():
            row, = data.build_rows()
            return row.talked
        self.session(LIVE)
        self.assertFalse(talked())                                       # 会話記録が無い
        silent = ['{"type":"session-owner"}', "", '{"type":"user","message":', '{"type":"user","message":null}', user(""),
                  user("足された文", isMeta=True), user("担当への依頼", isSidechain=True),
                  user([dict(type="tool_result", content="x")]), usage_line((1, 2, 3))]
        self.write(LIVE, silent)
        self.assertFalse(talked())
        for content in ("始めたい", [dict(type="text", text="始めたい")], [dict(type="image", source={})]):
            with self.subTest(content=content):
                data._TALKED.clear()
                self.write(LIVE, silent + [user(content)])               # 同じ会話に発言が入れば、次に読んだときに変わる
                self.assertTrue(talked())
        # 会話記録に書かれる前でも、発言の時刻が記録されていれば分かる
        data._TALKED.clear()
        self.write(LIVE, silent)
        path, = (self.home / "sessions").glob("*.json")
        path.write_text(json.dumps(dict(json.loads(path.read_text()), promptedAt=1)))
        self.assertTrue(talked())

    def test_unreadable_transcript_counts_as_talk(self):
        path = self.write(LIVE, ['{"type":"session-owner"}'])
        self.assertFalse(data.has_talk(LIVE))
        path.chmod(0)
        try:
            self.assertTrue(data.has_talk(LIVE))
        finally:
            path.chmod(0o600)

    def test_worktree_label(self):
        wt = "/w/hr/.claude/worktrees/fix-agg"
        self.assertEqual(data.worktree_label(wt, "/w/hr"), "fix-agg")             # 同じリポジトリの中
        self.assertEqual(data.worktree_label(wt + "/src/a.py", "/w/hr/lookml"), "fix-agg")
        self.assertEqual(data.worktree_label(wt, "/w/tools"), "hr/fix-agg")       # 別のリポジトリ
        self.assertEqual(data.worktree_label(wt, ""), "hr/fix-agg")
        self.assertEqual(data.worktree_label(" my-branch ", "/w/hr"), "my-branch")   # Note に名前だけ書いたとき
        self.assertEqual(data.worktree_label("", "/w/hr"), "")

    def test_rows_carry_model_tokens_and_worktree(self):
        self.session(LIVE, cwd="/w/hr")
        self.session(BUSY, "busy", tmux="9:@9.%31", cwd="/w/tools")
        self.write(LIVE, [usage_line((4, 100_000, 113_996), "claude-opus-5-5",
                                     tool_use(file_path="/w/hr/.claude/worktrees/fix-agg/a.py"))])
        self.write(BUSY, [usage_line((1, 0, 43_999), "claude-fable-5-2",
                                     tool_use(file_path="/w/hr/.claude/worktrees/fix-agg/a.py"))])
        self.note(BUSY, "---\ntask: 7\nworktree: /w/tools/.claude/worktrees/from-note\n---\n# 目的\nx\n")
        self.note(ENDED, "---\nworktree: kept\n---\n# 目的\ny\n")
        self.write(ENDED, [usage_line((1, 2, 3))])
        rows = {r.session_id: r for r in data.build_rows()}
        live, busy, ended = rows[LIVE], rows[BUSY], rows[ENDED]
        self.assertEqual((live.model, live.context_tokens, live.worktree), ("opus", 214_000, "fix-agg"))
        # Note の worktree: が会話記録より優先
        self.assertEqual((busy.model, busy.context_tokens, busy.worktree), ("fable", 44_000, "from-note"))
        # 終了済みは会話記録を読まない。Note の worktree: だけ持つ
        self.assertEqual((ended.model, ended.context_tokens, ended.worktree), ("", 0, "kept"))

    def test_cache_reuses_result_until_file_changes(self):
        from unittest import mock
        path = self.write(LIVE, [usage_line((1, 2, 3))])
        with mock.patch.object(data, "scan_transcript", wraps=data.scan_transcript) as scan:
            first = data.load_transcript(LIVE)
            for _ in range(5):
                self.assertIs(data.load_transcript(LIVE), first)
            self.assertEqual(scan.call_count, 1)                  # 変わっていなければ読み直さない
            with open(path, "a", encoding="utf-8") as fh:
                fh.write(usage_line((1, 2, 300)) + "\n")
            self.assertEqual(data.load_transcript(LIVE).context_tokens, 303)
            self.assertEqual(scan.call_count, 2)

    def test_reads_only_the_tail_of_a_large_file(self):
        from unittest import mock
        filler = json.dumps({"type": "user", "message": {"content": "x" * 2000}})
        old = usage_line((1, 1, 1), "claude-opus-5-5", tool_use(file_path="/w/hr/.claude/worktrees/early/a"))
        path = self.write(LIVE, [old] + [filler] * 600 + [usage_line((5, 50, 500))])   # 1.2MB ほど
        size = os.path.getsize(path)
        self.assertGreater(size, 8 * data.TAIL_BYTES)
        with mock.patch.object(data, "read_tail_lines", wraps=data.read_tail_lines) as read, \
                mock.patch.object(data, "TAIL_BYTES_MAX", 4 * data.TAIL_BYTES):
            info = data.load_transcript(LIVE)
            self.assertEqual((info.model, info.context_tokens), ("claude-fable-5-2", 555))
            self.assertEqual(info.worktree, "")                   # 先頭の行までは読まない
            # 初めて読むときだけ、worktree を探しに上限まで広げる。2回目からは末尾だけ
            self.assertEqual([c.args[2] for c in read.call_args_list], [data.TAIL_BYTES, 4 * data.TAIL_BYTES])
            read.reset_mock()
            with open(path, "a", encoding="utf-8") as fh:
                fh.write(usage_line((5, 50, 501)) + "\n")
            self.assertEqual(data.load_transcript(LIVE).context_tokens, 556)
            self.assertEqual([c.args[2] for c in read.call_args_list], [data.TAIL_BYTES])
            size = os.path.getsize(path)
        # 末尾は途中の行から始まる。途中で切れた行は捨てる
        lines = data.read_tail_lines(str(path), size, 3000)
        self.assertEqual(len(lines[0]), len(filler))
        self.assertEqual(json.loads(lines[-2])["message"]["usage"]["cache_read_input_tokens"], 501)

    def test_first_read_finds_a_worktree_beyond_the_first_tail(self):
        # 実際の会話記録では、worktree のパスが出る行が末尾 128KB より前にあることが多い。初めて読むときに広げて探す
        filler = json.dumps({"type": "user", "message": {"content": "x" * 2000}})
        self.write(LIVE, [usage_line((1, 1, 1), content=tool_use(file_path="/w/sl/.claude/worktrees/evals/a.py"))]
                   + [filler] * 150 + [usage_line((5, 50, 500))])                       # 300KB ほど
        info = data.load_transcript(LIVE)
        self.assertEqual((info.context_tokens, info.worktree), (555, "/w/sl/.claude/worktrees/evals"))

    def test_worktree_ignores_paths_inside_file_contents(self):
        wt = "/w/hr/.claude/worktrees/"
        self.write(LIVE, [
            usage_line((1, 2, 3), content=tool_use(file_path=wt + "real/a.py", new_string="x")),
            # Edit / Write が書いている文やコードの中のパスは、触っている場所ではない
            usage_line((1, 2, 4), content=tool_use(file_path="/w/hr/tests/t.py", old_string=wt + "in-old",
                                                   new_string="p = '%sin-new/a.py'" % wt)),
            usage_line((1, 2, 5), content=tool_use(file_path="/w/hr/README.md", content=wt + "in-content")),
            usage_line((1, 2, 6), content=tool_use(file_path="/w/hr/a.py", edits=[{"new_string": wt + "in-edits"}])),
        ])
        self.assertEqual(data.load_transcript(LIVE).worktree, wt + "real")

    def test_widens_the_tail_when_a_large_tool_result_follows(self):
        big = json.dumps({"type": "user", "message": {"content": "y" * (data.TAIL_BYTES + 5000)}})
        self.write(LIVE, [usage_line((1, 2, 3))] * 3 + [usage_line((7, 70, 700), "claude-sonnet-5-5"), big])
        info = data.load_transcript(LIVE)
        self.assertEqual((data.model_short(info.model), info.context_tokens), ("sonnet", 777))

    def test_worktree_is_kept_after_it_scrolls_out_of_the_tail(self):
        filler = json.dumps({"type": "user", "message": {"content": "x" * 2000}})
        path = self.write(LIVE, [usage_line((1, 2, 3), content=tool_use(
            file_path="/w/hr/.claude/worktrees/fix-agg/a.py"))])
        self.assertEqual(data.load_transcript(LIVE).worktree, "/w/hr/.claude/worktrees/fix-agg")
        with open(path, "a", encoding="utf-8") as fh:
            fh.write("".join([filler + "\n"] * 100 + [usage_line((1, 2, 30)) + "\n"]))
        info = data.load_transcript(LIVE)
        self.assertEqual((info.context_tokens, info.worktree), (33, "/w/hr/.claude/worktrees/fix-agg"))


class ContextViewTest(unittest.TestCase):
    NOW = 1_000_000

    def row(self, state="idle", tokens=0, age=180, **kw):
        return data.Row(session_id="s", state=state, name="n", since_ms=(self.NOW - age) * 1000,
                        context_tokens=tokens, **kw)

    def item(self, row, label=""):
        return data.Item("session", ("session", "s"), row=row, label=label)

    def test_right_side_carries_model_and_tokens(self):
        row = self.row(tokens=214_000, model="fable", task="7", status="実装")
        self.assertEqual(data.item_parts(self.item(row), self.NOW), ("n", "#7 実装  F:214k  idle   3m"))
        self.assertEqual(data.right_segments(row, self.NOW),
                         [("#7 実装", "tags"), ("F:214k", "context"), ("idle   3m", "state")])
        # 幅が狭ければ、量だけにする
        self.assertEqual(data.item_parts(self.item(row), self.NOW, room=24)[1], "#7 実装  214k  idle   3m")
        self.assertEqual(data.item_parts(self.item(row), self.NOW, room=26)[1], "#7 実装  F:214k  idle   3m")
        # モデルが分からなければ量だけ。量が 0 なら出さない
        self.assertEqual(data.item_parts(self.item(self.row(tokens=136_000)), self.NOW)[1], "136k  idle   3m")
        self.assertEqual(data.item_parts(self.item(self.row(model="opus")), self.NOW)[1], "idle   3m")
        self.assertEqual(data.context_tag(self.row(tokens=136_400, model="opus")), "O:136k")
        # 終了済みには出さない
        ended = self.row("ended", tokens=5000, model="opus")
        self.assertEqual(data.item_parts(self.item(ended), self.NOW)[1], "ended    ")

    def test_worktree_in_row_label(self):
        # 題名の後ろに付ける(幅が足りないとき、題名より先に切れる)
        row = self.row(worktree="fix-agg")
        self.assertEqual(data.item_parts(self.item(row), self.NOW)[0], "n [wt:fix-agg]")
        self.assertEqual(data.item_parts(self.item(row, "lookml"), self.NOW)[0], "[lookml] n [wt:fix-agg]")
        # サブディレクトリの表示がその worktree を指していれば、重ねて出さない
        self.assertEqual(data.item_parts(self.item(row, ".claude/worktrees/fix-agg"), self.NOW)[0],
                         "[.claude/worktrees/fix-agg] n")
        self.assertEqual(data.item_parts(self.item(row, "fix-agg"), self.NOW)[0], "[fix-agg] n")
        self.assertEqual(data.item_parts(self.item(self.row(), "lookml"), self.NOW)[0], "[lookml] n")

    def test_note_rule_carries_context_and_worktree(self):
        row = self.row(tokens=214_000, model="fable", worktree="fix-agg")
        self.assertEqual(data.context_label(row), "fable 214k")
        self.assertEqual(data.context_label(self.row(tokens=44_000)), "44k")
        self.assertEqual(data.context_label(self.row("ended", tokens=44_000, model="opus")), "")
        self.assertEqual(data.context_label(None), "")
        rule = data.note_rule(60, "1067", "実装", context="fable 214k", worktree="fix-agg")
        self.assertTrue(rule.startswith("─ NOTE  #1067  実装  wt:fix-agg  fable 214k ─"), rule)
        self.assertEqual(data.text_width(rule), 60)
        # 狭いときは worktree を先に出し(切り詰める)、コンテキスト量は落とす。行の位置は残す
        rule = data.note_rule(49, "1067", "実装", "1-25/48", context="fable 214k", worktree="fix-agg")
        self.assertTrue(rule.startswith("─ NOTE  #1067  実装  wt:fix-agg ─"), rule)
        self.assertNotIn("fable", rule)
        self.assertEqual(data.text_width(rule), 49)
        rule = data.note_rule(44, "1067", "実装", "1-25/48", context="fable 214k", worktree="a-long-worktree-name")
        self.assertEqual(data.text_width(rule), 44)
        self.assertNotIn("a-long-worktree-name", rule)
        self.assertIn("  wt:…ee-name ", rule)                    # 先頭を切って、後ろの名前を残す
        self.assertTrue(rule.endswith(" 1-25/48 ─"))
        # 別のリポジトリの worktree(<repo 名>/<名前>)が長いときも、後ろの名前が残る
        far = self.row(worktree="example-semantic-layer/hr-data-interview-evaluations")
        self.assertEqual(data.item_parts(self.item(far), self.NOW)[0], "n [wt:…a-interview-evaluations]")
        rule = data.note_rule(49, "1067", "実装", worktree=far.worktree)
        self.assertIn("  wt:…", rule)
        self.assertIn("-interview-evaluations ─", rule)
        self.assertEqual(data.text_width(rule), 49)
        rule = data.note_rule(30, "1067", "実装", "1-25/48", context="fable 214k", worktree="fix-agg")
        self.assertNotIn("fable", rule)
        self.assertNotIn("wt:", rule)
        self.assertEqual(data.text_width(rule), 30)

    def test_context_warning(self):
        hour = data.WARN_IDLE_SECONDS
        # 返事待ちが 1 時間以上で 10 万以上: このまま発言すると大きな cache_write が起きる
        self.assertTrue(data.context_warning(self.row("idle", 100_000, hour), self.NOW))
        self.assertFalse(data.context_warning(self.row("idle", 100_000, hour - 1), self.NOW))
        self.assertFalse(data.context_warning(self.row("idle", 99_999, hour * 5), self.NOW))
        self.assertFalse(data.context_warning(self.row("busy", 150_000, hour * 5), self.NOW))
        # 20 万以上は、稼働に関係なく
        self.assertTrue(data.context_warning(self.row("busy", 200_000, 5), self.NOW))
        self.assertTrue(data.context_warning(self.row("idle", 200_000, 5), self.NOW))
        self.assertFalse(data.context_warning(self.row("idle", 199_999, 5), self.NOW))
        self.assertFalse(data.context_warning(self.row("ended", 500_000, hour * 5), self.NOW))
        self.assertFalse(data.context_warning(None, self.NOW))


class HandoffTest(Base):
    """f(fork)と R(rotate)で起動する claude のコマンドと、最初の発言。"""

    def run_sh(self, command):
        """コマンドをシェルに通したときの引数の並び(`claude` を、引数を1行ずつ出すスクリプトに置き換えて確かめる)。"""
        bin_dir = self.home / "bin"
        bin_dir.mkdir(exist_ok=True)
        fake = bin_dir / "claude"
        fake.write_text('#!/bin/sh\nfor a in "$@"; do printf "%s\\n" "$a"; done\n', encoding="utf-8")
        fake.chmod(0o755)
        out = subprocess.run(["sh", "-c", command], capture_output=True, text=True,
                             env=dict(os.environ, PATH="%s:/usr/bin:/bin" % bin_dir))
        self.assertEqual((out.returncode, out.stderr), (0, ""))
        return out.stdout.splitlines()

    def test_prompt_points_at_the_note(self):
        self.note(LIVE)
        row = data.Row(session_id=LIVE, state="idle", task="1099", has_note=True, cwd="/w/hr", worktree="fix-agg")
        path = str(self.home / "session-notes" / (LIVE + ".md"))
        fork, rotate = data.handoff_prompt(row, "fork"), data.handoff_prompt(row, "rotate")
        for text in (fork, rotate):
            self.assertTrue(text.startswith("前セッション "), text)   # - で始まらない(オプションと取り違えられない)
            self.assertNotIn("\n", text)
            self.assertIn(LIVE, text)
            self.assertIn("Note %s を読んで" % path, text)
            self.assertIn("このセッションの Note を作成", text)
            self.assertTrue(text.endswith("(task: #1099, worktree: fix-agg)"), text)
            self.assertLess(len(text), 400)
            self.assertNotIn("ワークフローの PR", text)           # Note の中身は埋め込まない
            self.assertNotIn("meme-gtd-workflow", text)           # 特定の skill を名指ししない
        self.assertIn("分岐", fork)
        self.assertIn("続き", rotate)
        self.assertNotEqual(fork, rotate)

    def test_prompt_without_task(self):
        # Task 番号の無い調査や、PR 起点のセッション
        row = data.Row(session_id=LIVE, state="idle", has_note=True, cwd="/w/hr")
        text = data.handoff_prompt(row, "fork")
        self.assertNotIn("task", text)
        self.assertFalse(text.endswith(")"))
        self.assertIn("Note %s を読んで" % (self.home / "session-notes" / (LIVE + ".md")), text)

    def test_prompt_without_note(self):
        data._TRANSCRIPT_PATHS.clear()
        row = data.Row(session_id=LIVE, state="idle", cwd="/w/hr", worktree="fix-agg")
        text = data.handoff_prompt(row, "rotate")
        self.assertIn("Note は無い", text)
        self.assertNotIn("会話記録", text)                        # 会話記録が見つからなければ触れない
        self.assertTrue(text.endswith("(worktree: fix-agg, cwd: /w/hr)"), text)
        d = self.home / "projects" / "-w-hr"
        d.mkdir(parents=True)
        (d / (LIVE + ".jsonl")).write_text("{}\n", encoding="utf-8")
        text = data.handoff_prompt(row, "fork")
        self.assertIn("会話記録 %s の末尾" % (d / (LIVE + ".jsonl")), text)
        self.assertNotIn("\n", text)
        # 分かっていることが何も無ければ、末尾に ( ) は付かない
        bare = data.handoff_prompt(data.Row(session_id=LIVE, state="ended"), "fork")
        self.assertTrue(bare.endswith("このセッションの Note を作成して、指示を待ってください。"), bare)

    def test_command_quotes_prompt_safely(self):
        project = data.Project("p", "/w/p", ["/w/other dir"], default_model="fable")
        # 引用符・空白・シェルが解釈する記号を含む文。壊れていれば、印のファイル marker ができる
        marker = self.home / "marker"
        prompt = "Note /w/it's \"here\" $(touch %s) `touch %s` ; touch %s & を読む\t(task: #1)" % (
            marker, marker, marker)
        command = data.claude_command(project, "/w/p", model="opus", prompt=prompt)
        self.assertNotIn("\n", command)
        self.assertEqual(self.run_sh(command), [prompt, *data.guide_args(), "--model", "opus", "--add-dir", "/w/other dir"])
        self.assertFalse(marker.exists())
        # prompt はオプションより前(--add-dir は後ろの引数をいくつでもディレクトリとして取る)
        self.assertEqual(self.run_sh(data.claude_command(project, "/w/p", model="", prompt="続き")),
                         ["続き", *data.guide_args(), "--add-dir", "/w/other dir"])
        # 実際の引き継ぎの文(Note のパスに空白や引用符があっても壊れない)
        from unittest import mock
        odd = self.home / "it's a \"dir\""
        with mock.patch.dict(os.environ, {"MEME_WORKFLOW_CLAUDE_HOME": str(odd)}):
            row = data.Row(session_id=LIVE, state="idle", task="1099", has_note=True)
            text = data.handoff_prompt(row, "fork")
            self.assertIn(str(odd / "session-notes" / (LIVE + ".md")), text)
            self.assertEqual(self.run_sh(data.claude_command(None, "", prompt=text)), [text, *data.guide_args()])

    def test_command_model(self):
        fable = data.Project("p", "/w/p", default_model="fable")
        # model を渡さなければ default_model(n の動き。これまでどおり)
        self.assertEqual(data.claude_command(fable), GUIDED + " --model fable")
        self.assertEqual(data.claude_command(fable, model="opus"), GUIDED + " --model opus")
        self.assertEqual(data.claude_command(fable, model=""), GUIDED)
        self.assertEqual(data.claude_command(TOOLS, model=None), GUIDED)
        self.assertEqual(data.claude_command(None, model="sonnet", prompt="a b"), GUIDED.replace(" claude", " claude 'a b'") + " --model sonnet")

    def test_model_choices(self):
        fable = data.Project("p", "/w/p", default_model="fable")
        self.assertEqual(data.model_parts(fable), ["[1] default (fable)", "[2] fable", "[3] opus", "[4] sonnet"])
        self.assertEqual(data.model_parts(TOOLS)[0], "[1] default (claude default)")
        self.assertEqual(data.model_parts(None)[0], "[1] default (claude default)")
        self.assertEqual([data.pick_model(fable, ch) for ch in ("1", "\n", "\r")], [(True, "fable")] * 3)
        self.assertEqual([data.pick_model(TOOLS, ch) for ch in ("1", "\n")], [(True, "")] * 2)
        self.assertEqual(data.pick_model(None, "1"), (True, ""))
        self.assertEqual([data.pick_model(fable, ch) for ch in "234"],
                         [(True, "fable"), (True, "opus"), (True, "sonnet")])
        for ch in ("5", "0", "x", "", "12", 343, None):
            self.assertEqual(data.pick_model(fable, ch), (False, ""))

    def test_handoff_cwd(self):
        project = data.Project("p", str(self.home))
        (self.home / "sub").mkdir()
        sub = str(self.home / "sub")
        self.assertEqual(data.handoff_cwd(data.Row(session_id="s", state="idle", cwd=sub), project), sub)
        # 分からない、または無くなっているときは Project の root。Project の外ならホームディレクトリ
        self.assertEqual(data.handoff_cwd(data.Row(session_id="s", state="ended"), project), str(self.home))
        self.assertEqual(data.handoff_cwd(data.Row(session_id="s", state="ended", cwd="/no/such"), project),
                         str(self.home))
        self.assertEqual(data.handoff_cwd(data.Row(session_id="s", state="ended"), None), os.path.expanduser("~"))


class FakeSlot:
    """tmux に触らない、右の枠の代わり。"""
    ui = placeholder = borrowed = ""
    moved = False

    def ready(self):
        return False

    def show(self, pane_id):
        self.borrowed = pane_id

    def focus(self):
        return True

    def focused(self):
        return False

    def restore(self):
        self.borrowed = ""


class HandoffKeysTest(Base):
    """f / R を押してから、モデルを選び、新しいセッションが起動するまでの画面の動き(tmux と curses には触らない)。"""

    def setUp(self):
        super().setUp()
        from unittest import mock
        from meme_workflow import tui
        self.tui = tui
        self.root = os.path.realpath(str(self.home / "hr"))
        os.makedirs(os.path.join(self.root, "lookml"))
        self.elsewhere = os.path.realpath(str(self.home / "elsewhere"))
        os.mkdir(self.elsewhere)
        self.project = data.Project("hr", self.root, ["lookml"], default_model="fable")
        (self.home / "projects.json").write_text(json.dumps({"version": 1, "projects": [
            {"name": "hr", "root": self.root, "subdirs": ["lookml"], "default_model": "fable"}]}), encoding="utf-8")
        new_window = data.TmuxPane("mw-hr", 1, 0, "%77", "sh", self.root, False, 80, 24)
        self.calls = []
        for name, fake in (
                ("Slot", FakeSlot),
                ("tmux", lambda *args: ""),
                ("open_window", lambda group, cwd, command="": (self.calls.append(("open", group, cwd, command)),
                                                                self.new_pane)[1]),
                ("close_session", lambda row: (self.calls.append(("close", row.session_id)), self.close_ok)[1]),
                ("wait_exit", lambda pids, seconds=2.0: self.calls.append(("wait", list(pids)))),
                ("list_panes", lambda slot=None: [new_window] if self.opened() else [])):
            patcher = mock.patch.object(tui, name, fake)
            patcher.start()
            self.addCleanup(patcher.stop)
        self.new_pane, self.close_ok, self.dead = "%77", True, dead_pid()
        self.screen = tui.Screen(None)
        self.screen.projects = [self.project]
        self.screen.ws, self.screen.level = "hr", tui.SESSIONS

    def item(self, row, group="hr"):
        return data.Item("session", ("session", row.session_id), group=group,
                         project=self.project if group == "hr" else None, row=row)

    def live(self, **kw):
        kw.setdefault("cwd", os.path.join(self.root, "lookml"))
        kw.setdefault("state", "idle")
        kw.setdefault("pid", self.dead)        # 閉じた後に終了している pid
        return data.Row(session_id=LIVE, task="1099", has_note=True, purpose="集計を直す", **kw)

    def opened(self):
        return [c for c in self.calls if c[0] == "open"]

    def test_fork_keeps_the_original_and_starts_in_the_same_cwd(self):
        s, row = self.screen, self.live()
        s.key_session("f", self.item(row))
        self.assertEqual(s.modeler[0], "fork")
        self.assertIn("Fork", s.message)
        self.assertEqual(self.calls, [])                          # モデルを選ぶまでは何も起こさない
        s.handle_modeler("j")                                     # 選んでいる間、ほかのキーは受けない
        self.assertIsNotNone(s.modeler)
        s.handle_modeler("3")
        self.assertIsNone(s.modeler)
        # 元のセッションは閉じない。subdirs のある Project でも、ディレクトリは選ばせず元の cwd で起動する
        self.assertEqual([c[0] for c in self.calls], ["open"])
        self.assertIsNone(s.picker)
        _, group, cwd, command = self.calls[0]
        self.assertEqual((group, cwd), ("hr", os.path.join(self.root, "lookml")))
        self.assertEqual(command, data.claude_command(self.project, cwd, model="opus",
                                                      prompt=data.handoff_prompt(row, "fork")))
        self.assertIn("--model opus", command)
        self.assertIn("分岐", command)
        # 新しい窓が同じ Project の行になり、選ばれて、右に出て中に入る
        self.assertEqual((s.ws, s.homes, s.inner["hr"]), ("hr", {"%77": "hr"}, ("pane", "%77")))
        self.assertEqual((s.slot.borrowed, s.level, s.inside), ("%77", self.tui.PANE, True))
        self.assertEqual(s.pending, {})                           # cwd で同じ Project に入るので、上書きは要らない

    def test_fork_default_model_with_enter_and_cancel(self):
        s, row = self.screen, self.live()
        s.key_session("f", self.item(row))
        s.handle_modeler("\x1b")
        self.assertEqual((s.modeler, s.message, self.calls), (None, "Cancelled", []))
        s.key_session("f", self.item(row))
        s.handle_modeler("\n")
        self.assertIn(" --model fable", self.opened()[0][3])      # Enter は Project の既定
        self.calls.clear()
        s.key_session("f", self.item(row))
        s.handle_modeler(self.tui.curses.KEY_ENTER)
        self.assertEqual(len(self.opened()), 1)

    def test_fork_works_for_ended_sessions_and_without_task_or_note(self):
        s = self.screen
        ended = data.Row(session_id=ENDED, state="ended", name="調査", cwd="")      # Note も Task も cwd も無い
        s.key_session("f", self.item(ended))
        s.handle_modeler("1")
        _, group, cwd, command = self.opened()[0]
        self.assertEqual((group, cwd), ("hr", self.root))         # cwd が分からなければ Project の root
        self.assertIn("Note は無い", command)
        self.assertNotIn("task", command)

    def test_fork_keeps_the_project_of_an_overridden_session(self):
        # 元のセッションは、Project の外の cwd で動き、Note の project: で hr に入っている
        s, row = self.screen, self.live(cwd=self.elsewhere, project="hr")
        s.key_session("f", self.item(row))
        s.handle_modeler("1")
        self.assertEqual(self.opened()[0][1:3], ("hr", self.elsewhere))
        self.assertIn(" --add-dir " + self.root, self.opened()[0][3])
        self.assertEqual(s.pending, {"%77": "hr"})
        # その窓で Claude Code が起動したら、新しいセッションの Note に project: を書いて、同じ Project に出す
        self.session(BUSY, tmux="1:@1.%77", cwd=self.elsewhere)
        s.reload()
        self.assertEqual(s.pending, {})
        self.assertEqual(data.parse_note(data.note_path(BUSY).read_text(encoding="utf-8"))[0]["project"], "hr")
        items = data.build_items([], data.build_rows(), [self.project])
        self.assertEqual([i.group for i in items if i.row is not None and i.row.session_id == BUSY], ["hr"])

    def test_rotate_closes_the_old_session_then_starts_fresh(self):
        s, row = self.screen, self.live(state="busy")
        s.key_session("R", self.item(row))
        self.assertEqual(s.modeler[0], "rotate")
        self.assertIn("Rotate", s.message)
        self.assertIn("(busy)", s.message)
        self.assertEqual(self.calls, [])
        s.handle_modeler("4")
        self.assertEqual([c[0] for c in self.calls], ["close", "wait", "open"])     # 閉じてから起動する
        self.assertEqual(self.calls[:2], [("close", LIVE), ("wait", [self.dead])])
        _, group, cwd, command = self.calls[2]
        self.assertEqual((group, cwd), ("hr", os.path.join(self.root, "lookml")))
        self.assertEqual(command, data.claude_command(self.project, cwd, model="sonnet",
                                                      prompt=data.handoff_prompt(row, "rotate")))
        self.assertEqual((s.inner["hr"], s.slot.borrowed, s.level), (("pane", "%77"), "%77", self.tui.PANE))

    def test_rotate_cancel_and_failures(self):
        s, row = self.screen, self.live()
        s.key_session("R", self.item(row))
        s.handle_modeler("\x1b")
        self.assertEqual((s.modeler, s.message, self.calls), (None, "Cancelled", []))
        # 閉じられなければ、新しいセッションは起動しない
        self.close_ok = False
        s.key_session("R", self.item(row))
        s.handle_modeler("1")
        self.assertEqual([c[0] for c in self.calls], ["close"])
        self.assertIn("Could not close", s.message)
        # 終了シグナルは送れたが、待ってもプロセスが終わらないときも、起動しない(2つ同時に動かさない)
        self.close_ok = True
        self.calls.clear()
        s.key_session("R", self.item(self.live(pid=os.getpid())))
        s.handle_modeler("1")
        self.assertEqual(self.calls, [("close", LIVE), ("wait", [os.getpid()])])
        self.assertIn("Still closing", s.message)
        self.assertEqual((s.homes, s.pending), ({}, {}))
        # 終了済みは rotate しない(r か f を案内する)
        self.calls.clear()
        s.key_session("R", self.item(data.Row(session_id=ENDED, state="ended", has_note=True)))
        self.assertIsNone(s.modeler)
        self.assertEqual(self.calls, [])
        self.assertIn("Press r to resume", s.message)
        self.assertIn("f to fork", s.message)

    def test_not_for_plain_panes_or_project_rows(self):
        s = self.screen
        shell = data.Item("pane", ("pane", "%5"), group="hr", project=self.project,
                          pane=data.TmuxPane("x", 0, 0, "%5", "fish", self.root, True, 80, 24))
        for ch in ("f", "R"):
            s.key_session(ch, shell)
            self.assertEqual((s.modeler, s.message), (None, "Not a Claude Code session"))
            s.key_projects(ch, self.item(self.live()), [])
            self.assertEqual((s.modeler, s.message),
                             (None, "Press Enter to open the project, then %s on a session" % ch))
        self.assertEqual(self.calls, [])

    def test_help_lists_fork_and_rotate(self):
        parts = self.tui.help_parts(self.tui.SESSIONS, False, False)
        self.assertIn("f: fork", parts)
        self.assertIn("R: rotate", parts)


if __name__ == "__main__":
    unittest.main()
