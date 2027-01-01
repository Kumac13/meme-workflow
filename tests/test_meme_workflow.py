import contextlib
import importlib.util
import io
import json
import os
import shlex
import subprocess
import sys
import tempfile
import time
import unittest
import unittest.mock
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


class Base(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.home = Path(self.tmp.name)
        # 親セッションや担当の中から試験を動かしても、その印や保存先を引き継がない
        for key in ("MEME_WORKFLOW_GUIDE", "MEME_WORKFLOW_PARENT_ID", "MEME_WORKFLOW_STATE_DIR", "CLAUDE_CODE_SESSION_ID",
                    "MEME_WORKFLOW_DISPATCH", "MEME_WORKFLOW_TOKEN"):
            os.environ.pop(key, None)
        env = unittest.mock.patch.dict(os.environ, PATH="/usr/bin:/bin")
        env.start()
        self.addCleanup(env.stop)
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

class NoteTest(Base):
    def test_ensure_note_creates_template_once(self):
        path = data.ensure_note(LIVE)
        self.assertEqual(path, self.home / "session-notes" / (LIVE + ".md"))
        self.assertEqual(data.parse_note(path.read_text(encoding="utf-8"))[0],
                         {"task": "", "status": ""})
        path.write_text("自分で書いた", encoding="utf-8")
        data.ensure_note(LIVE)
        self.assertEqual(path.read_text(encoding="utf-8"), "自分で書いた")


class NoteProjectTest(Base):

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


def pane(session, window, index, pane_id, command="fish", path="/w", attached=True, width=200):
    return data.TmuxPane(session, window, index, pane_id, command, path, attached, width, 50)


class WorkspaceTest(unittest.TestCase):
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

HR = data.Project("hr", "/w/hr", ["lookml"])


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


class ProjectsFileTest(Base):
    def write(self, text):
        (self.home / "projects.json").write_text(text, encoding="utf-8")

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


class ProjectAddTest(Base):
    def add(self, *args):
        import contextlib
        import io
        from meme_workflow import cli
        with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
            return cli.main(["project", "add"] + list(args))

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

    def test_add_does_not_overwrite_a_broken_file(self):
        a = self.home / "repo-a"
        a.mkdir()
        (self.home / "projects.json").write_text("{broken", encoding="utf-8")
        self.assertEqual(self.add(str(a)), 1)
        self.assertEqual((self.home / "projects.json").read_text(encoding="utf-8"), "{broken")


class HookTest(Base):
    SCRIPT = ROOT / "hooks" / "note-sync.py"

    @classmethod
    def setUpClass(cls):
        super().setUpClass()
        spec = importlib.util.spec_from_file_location("test_note_sync", cls.SCRIPT)
        cls.hook = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(cls.hook)

    def run_hook(self, payload):
        with unittest.mock.patch.object(sys, "stdin", io.StringIO(json.dumps(payload))), \
                contextlib.redirect_stdout(io.StringIO()) as out:
            self.assertEqual(self.hook.main(), 0)
        return out.getvalue()

    def spawn_hook(self, payload):
        """Claude Code や Codex と同じく、hook を別のプロセスで動かす。"""
        out = subprocess.run([sys.executable, str(self.SCRIPT)],
                             input=json.dumps(payload), capture_output=True, text=True,
                             env=dict(os.environ))
        self.assertEqual(out.returncode, 0, out.stderr)
        return out.stdout

    def path(self, sid=LIVE):
        return self.home / "session-notes" / (sid + ".md")

    def state(self, sid=LIVE):
        return (self.home / "session-notes" / ".state" / sid).read_text(encoding="utf-8")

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

    def test_creates_template_with_cwd_and_keeps_asking_until_filled(self):
        out = self.spawn_hook({"session_id": LIVE, "cwd": "/w/hr", "hook_event_name": "UserPromptSubmit"})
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


class HandoffTest(Base):
    """f(fork)と R(rotate)で起動する claude のコマンドと、最初の発言。"""

    def arguments(self, command):
        """組み立てた文字列の、`claude` より後の引数の並び。文字列は実行しない。"""
        guide, name, *args = shlex.split(command)
        self.assertEqual((guide, name), ("MEME_WORKFLOW_GUIDE=" + data.guide_env()["MEME_WORKFLOW_GUIDE"], "claude"))
        return args

    def test_command_quotes_prompt_safely(self):
        project = data.Project("p", "/w/p", ["/w/other dir"], default_model="fable")
        # 引用符・空白・シェルが解釈する記号を含む文。' で囲まれていれば、シェルは中を解釈しない
        prompt = "Note /w/it's \"here\" $(touch x) `touch x` ; touch x & を読む\t(task: #1)"
        command = data.claude_command(project, "/w/p", model="opus", prompt=prompt)
        self.assertNotIn("\n", command)
        self.assertIn(" claude " + shlex.quote(prompt) + " ", command)
        self.assertEqual(self.arguments(command), [prompt, *data.guide_args(), "--model", "opus", "--add-dir", "/w/other dir"])
        # prompt はオプションより前(--add-dir は後ろの引数をいくつでもディレクトリとして取る)
        self.assertEqual(self.arguments(data.claude_command(project, "/w/p", model="", prompt="続き")),
                         ["続き", *data.guide_args(), "--add-dir", "/w/other dir"])
        # 実際の引き継ぎの文(Note のパスに空白や引用符があっても壊れない)
        from unittest import mock
        odd = self.home / "it's a \"dir\""
        with mock.patch.dict(os.environ, {"MEME_WORKFLOW_CLAUDE_HOME": str(odd)}):
            row = data.Row(session_id=LIVE, state="idle", task="1099", has_note=True)
            text = data.handoff_prompt(row, "fork")
            self.assertIn(str(odd / "session-notes" / (LIVE + ".md")), text)
            self.assertEqual(self.arguments(data.claude_command(None, "", prompt=text)), [text, *data.guide_args()])


from test_original_tui import finish


class FakeSlot:
    """tmux に触らない、右の枠の代わり。"""
    ui = placeholder = borrowed = ""
    moved = False

    def ready(self):
        return False

    def show(self, pane_id, enter=False):
        self.borrowed = pane_id

    def focus(self):
        return True

    def focused(self):
        return False

    def restore(self):
        self.borrowed = ""


class HandoffKeysTest(Base):
    """f / R を押してから、モデルを選び、新しいセッションが起動するまでの画面の動き(tmux と curses には触らない)。"""

    @classmethod
    def setUpClass(cls):
        super().setUpClass()
        cls.dead = dead_pid()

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
        self.new_pane, self.close_ok = "%77", True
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
        finish(s)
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

    def test_rotate_closes_the_old_session_then_starts_fresh(self):
        s, row = self.screen, self.live(state="busy")
        s.key_session("R", self.item(row))
        self.assertEqual(s.modeler[0], "rotate")
        self.assertIn("Rotate", s.message)
        self.assertIn("(busy)", s.message)
        self.assertEqual(self.calls, [])
        s.handle_modeler("4")
        finish(s)
        self.assertEqual([c[0] for c in self.calls], ["close", "wait", "open"])     # 閉じてから起動する
        self.assertEqual(self.calls[:2], [("close", LIVE), ("wait", [self.dead])])
        _, group, cwd, command = self.calls[2]
        self.assertEqual((group, cwd), ("hr", os.path.join(self.root, "lookml")))
        self.assertEqual(command, data.claude_command(self.project, cwd, model="sonnet",
                                                      prompt=data.handoff_prompt(row, "rotate")))
        self.assertEqual((s.inner["hr"], s.slot.borrowed, s.level), (("pane", "%77"), "%77", self.tui.PANE))

    def test_rotate_records_which_session_it_continues(self):
        """元のセッションの worktree を、入れ替えた後も使っているものとして数えるため。"""
        from meme_workflow import store
        db = store.connect()
        self.addCleanup(db.close)
        s, row = self.screen, self.live()
        s.key_session("R", self.item(row))
        s.handle_modeler("1")
        finish(s)
        saved, = db.execute("SELECT id,source,pane,thread FROM handoffs").fetchall()
        self.assertEqual(tuple(saved)[1:], (LIVE, "%77", None))
        self.assertIn("--session-id " + saved["id"], self.opened()[0][3])

    def test_rotate_cancel_and_failures(self):
        s, row = self.screen, self.live()
        s.key_session("R", self.item(row))
        s.handle_modeler("\x1b")
        self.assertEqual((s.modeler, s.message, self.calls), (None, "Cancelled", []))
        # 閉じられなければ、新しいセッションは起動しない
        self.close_ok = False
        s.key_session("R", self.item(row))
        s.handle_modeler("1")
        finish(s)
        self.assertEqual([c[0] for c in self.calls], ["close"])
        self.assertIn("Could not close", s.message)
        # 終了シグナルは送れたが、待ってもプロセスが終わらないときも、起動しない(2つ同時に動かさない)
        self.close_ok = True
        self.calls.clear()
        s.key_session("R", self.item(self.live(pid=os.getpid())))
        s.handle_modeler("1")
        finish(s)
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


if __name__ == "__main__":
    unittest.main()
