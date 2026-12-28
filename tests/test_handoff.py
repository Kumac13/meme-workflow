"""session handoff: 指示文の保存、起動の行、二重起動の防止、起動しなかったとき。tmux は隔離したものだけを使う。"""
import guard
import argparse
from contextlib import closing
import json
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import tempfile
import threading
import unittest
from unittest.mock import patch
from uuid import uuid4

from meme_workflow import cli, codex_threads, data, handoffs, sessions, store, tui, workers

CALLER = str(uuid4())
PROMPT = "目的: it's \"壊れない\" $(touch marker) `x` \\ ;\n\n# 事実\n" + "長い文。" * 3000 + "\n最後の行\n"


class Handoff(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(dir="/tmp")
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name).resolve()
        self.root, self.other, self.outside = self.home / "demo", self.home / "other", self.home / "out"
        self.sub, self.bin = self.root / "it's sub", self.home / "bin"
        for folder in (self.sub, self.other, self.outside, self.bin, self.home / "sessions"):
            folder.mkdir(parents=True)
        for name in ("claude", "tmux"):
            (self.bin / name).symlink_to("/usr/bin/true")
        env = patch.dict(os.environ, {
            "HOME": str(self.home), "MEME_WORKFLOW_CLAUDE_HOME": str(self.home), "PATH": "%s:/usr/bin:/bin" % self.bin,
            "CLAUDE_CODE_SESSION_ID": CALLER}, clear=True)
        env.start()
        self.addCleanup(env.stop)
        data.projects_path().write_text(json.dumps({"projects": [
            dict(name="demo", root=str(self.root), default_model="fable"), dict(name="other", root=str(self.other))]}))
        self.live(CALLER, self.sub)
        self.opened, self.starts = [], True

    def live(self, sid, cwd, **more):
        (self.home / "sessions" / (sid + ".json")).write_text(json.dumps(
            dict(dict(sessionId=sid, pid=os.getpid(), cwd=str(cwd), name="呼んだ側", status="idle"), **more)))

    def open_window(self, group, cwd, command="", product=""):
        """tui.open_window の代わり。starts が真なら、すぐにセッションとして登録する。"""
        self.opened.append((group, cwd, command))
        if self.starts and not product:
            words = shlex.split(command)
            self.live(words[words.index("--session-id") + 1], cwd)
        return "%7"

    def handoff(self, body=PROMPT, title="集計の直し", request="r1", **options):
        (self.home / "prompt").write_text(body, encoding="utf-8")
        args = argparse.Namespace(**dict(dict(title=title, prompt_file=str(self.home / "prompt"), project=None, cwd=None,
                                              model=None, request_id=request), **options))
        with patch.object(tui, "open_window", self.open_window), closing(store.connect()) as db:
            return handoffs.handoff(db, args)

    def fails(self, code, text="", **options):
        with self.assertRaises(store.Error) as caught:
            self.handoff(**options)
        self.assertEqual(caught.exception.code, code)
        self.assertIn(text, str(caught.exception))
        return caught.exception

    def rows(self):
        with closing(store.connect()) as db:
            return [dict(r) for r in db.execute("SELECT * FROM handoffs")]

    def test_saves_the_instructions_and_types_one_short_line(self):
        data.note_path(CALLER).parent.mkdir()
        data.note_path(CALLER).write_text("# 目的\n元の目的\n")
        result = self.handoff()
        path = store.state_dir() / "handoffs" / (result["session_id"] + ".md")
        self.assertEqual(result, dict(session_id=result["session_id"], title="集計の直し", project="demo", cwd=str(self.sub),
                                      model=None, pane="%7", state="started", source_session=CALLER, prompt_file=str(path)))
        text = path.read_text(encoding="utf-8")
        self.assertTrue(text.endswith("# 依頼\n\n" + PROMPT))
        head = text[:text.index("# 依頼")]
        for part in (CALLER, "元の目的", str(data.note_path(CALLER)), "ユーザへの報告と質問は、このセッションで直接行う"):
            self.assertIn(part, head)
        self.assertEqual((path.stat().st_mode & 0o777, path.parent.stat().st_mode & 0o777), (0o600, 0o700))
        (group, cwd, line), = self.opened
        self.assertEqual((group, cwd), ("demo", str(self.sub)))
        self.assertNotIn("\n", line)
        self.assertLess(len(line.encode()), 1024)           # 端末が1行として受け取れる長さ
        shown = subprocess.run(["/bin/sh", "-c", "claude() { printf '%s\\n' \"$@\"; }; " + line],
                               capture_output=True, text=True, cwd=self.home).stdout.splitlines()
        self.assertEqual(shown, ["引き継ぎ: %s を読んで、そこに書かれた依頼を始めてください" % path,
                                 "--session-id", result["session_id"], *data.guide_args(), "--model", "fable"])
        self.assertFalse((self.home / "marker").exists())

    def test_command_line(self):
        with patch.object(tui, "open_window", self.open_window), patch("builtins.print") as out:
            (self.home / "p").write_text("依頼")
            self.assertEqual(cli.main(["session", "handoff", "--title", "題", "--prompt-file", str(self.home / "p"), "--model",
                                       "opus", "--request-id", "x", "--json"]), 0)
            reply = json.loads(out.call_args[0][0])
            self.assertEqual((reply["ok"], reply["data"]["title"], reply["data"]["model"]), (True, "題", "opus"))
            self.assertIn("--model opus", self.opened[0][2])
            for missing in ("--title", "--prompt-file", "--request-id"):
                argv = ["session", "handoff", "--title", "t", "--prompt-file", str(self.home / "p"), "--request-id", "y"]
                at = argv.index(missing)
                self.assertEqual(cli.main(argv[:at] + argv[at + 2:] + ["--json"]), 2)
        self.assertEqual(len(self.opened), 1)

    def test_same_request_starts_once(self):
        first = self.handoff()
        self.assertEqual(self.handoff(), first)
        (self.home / "sessions" / (first["session_id"] + ".json")).unlink()
        self.assertEqual(self.handoff(), first)             # 終わった後でも、もう一度は起動しない
        self.fails("conflict", body="別の依頼")
        self.assertEqual(len(self.opened), 1)
        self.assertNotEqual(self.handoff(request="r2")["session_id"], first["session_id"])
        self.assertEqual(len(self.opened), 2)

    def test_simultaneous_requests_start_once(self):
        results, gate = [], threading.Barrier(4)
        (self.home / "prompt").write_text("依頼")
        args = argparse.Namespace(title="題", prompt_file=str(self.home / "prompt"), project=None, cwd=None, model=None,
                                  request_id="same")

        def call():
            gate.wait()
            with closing(store.connect()) as db:
                results.append(handoffs.handoff(db, args)["session_id"])
        with closing(store.connect()), patch.object(tui, "open_window", self.open_window):
            threads = [threading.Thread(target=call) for _ in range(4)]
            for t in threads:
                t.start()
            for t in threads:
                t.join(20)
        self.assertEqual((len(results), len(set(results)), len(self.opened)), (4, 1, 1))
        self.assertEqual([p.stem for p in (store.state_dir() / "handoffs").iterdir()], results[:1])

    def test_still_starting_then_registered(self):
        self.starts = False
        pane = lambda *a: "%7 1" if a[0] == "display-message" else "Do you trust this folder?\n"
        with patch.object(handoffs, "WAIT", 0), patch.object(sessions, "tmux", side_effect=pane) as tmux:
            error = self.fails("timeout", "Do you trust this folder?")
            self.assertTrue(error.retryable)
            self.assertNotIn("kill-pane", str(tmux.call_args_list))
            self.live(self.rows()[0]["id"], self.sub)
            self.assertEqual(self.handoff()["state"], "started")       # 同じ ID で、続きを待てる
        self.assertEqual(len(self.opened), 1)

    def test_window_could_not_be_opened(self):
        with patch.object(self, "open_window", return_value=""):
            self.assertTrue(self.fails("launch_failed", "mw-demo").retryable)
        self.assertEqual((self.rows(), list((store.state_dir() / "handoffs").iterdir())), ([], []))
        self.handoff()                                      # 何も起動していないので、同じ ID でやり直せる
        self.assertEqual(len(self.opened), 1)

    def test_invalid_input_starts_nothing(self):
        self.fails("not_found", project="missing")
        self.fails("invalid", "Directory not found", cwd=str(self.home / "missing"))
        self.fails("invalid", "Empty input", body=" \n")
        for options in (dict(title=" "), dict(request=" "), dict(model="--x"), dict(model="")):
            with self.subTest(options), self.assertRaises(ValueError):
                self.handoff(**options)
        with patch.dict(os.environ, MEME_WORKFLOW_DISPATCH="d"):
            self.fails("forbidden")
        with patch.dict(os.environ, PATH="/nonexistent"):
            self.fails("unavailable", "tmux")
        self.assertEqual((self.opened, self.rows()), ([], []))

    def test_untrusted_folder_is_not_passed(self):
        """信頼していないフォルダを渡すと、Claude Code が信頼するかを聞いて、始まらないまま止まる。"""
        def trust(text):
            (self.home / ".claude.json").write_text(text)

        def added(request):
            result = self.handoff(request=request, project="other")
            return ("--add-dir " + str(self.other) in self.opened[-1][2],
                    "%s は、ユーザがまだ信頼していない" % self.other in Path(result["prompt_file"]).read_text())
        self.assertEqual(added("none"), (False, True))      # 記録が無い
        trust("{broken")
        self.assertEqual(added("broken"), (False, True))
        trust(json.dumps(dict(projects={str(self.other): dict(hasTrustDialogAccepted=False)})))
        self.assertEqual(added("refused"), (False, True))
        trust(json.dumps(dict(projects={str(self.other): dict(hasTrustDialogAccepted=True)})))
        self.assertEqual(added("trusted"), (True, False))
        trust(json.dumps(dict(projects={str(self.home): dict(hasTrustDialogAccepted=True)})))
        self.assertEqual(added("above"), (True, False))     # 上のフォルダを信頼している
        (self.other / ".git").mkdir()
        self.assertEqual(added("nested"), (False, True))    # 上の信頼は、中の別のリポジトリには及ばない
        trust(json.dumps(dict(projects={str(self.other): dict(hasTrustDialogAccepted=True)})))
        self.assertEqual(added("repository"), (True, False))

    def test_project_and_directory(self):
        (self.home / ".claude.json").write_text(json.dumps(dict(projects={
            str(self.other): dict(hasTrustDialogAccepted=True)})))
        self.handoff(request="a", project="other")          # 場所は呼んだ側のまま。Note で other の下に出す
        self.assertEqual(self.opened[-1][:2], ("other", str(self.sub)))
        self.assertIn("--add-dir " + str(self.other), self.opened[-1][2])
        self.assertIn("project: other\n", data.note_path(self.rows()[-1]["id"]).read_text())
        result = self.handoff(request="b", project="other", cwd=str(self.other))
        self.assertEqual(self.opened[-1][:2], ("other", str(self.other)))
        self.assertFalse(data.note_path(result["session_id"]).exists())
        self.live(CALLER, self.outside)
        self.handoff(request="c")                           # Project の外
        self.assertEqual(self.opened[-1][:2], (data.OTHER, str(self.outside)))
        data.set_note_project(CALLER, "demo")
        self.handoff(request="d")                           # Note で Project に入っているセッション
        self.assertEqual(self.opened[-1][:2], ("demo", str(self.outside)))
        self.live(CALLER, self.home / "gone")
        self.handoff(request="e")                           # 場所が無くなっていれば Project のメインフォルダ
        self.assertEqual(self.opened[-1][:2], ("demo", str(self.root)))
        with closing(store.connect()) as db:                # 親として開かれたセッションは、その親の Project
            db.execute("""INSERT INTO parents(id,project_id,provider_id,cwd,selected,state)
                          VALUES('p',?,?,?,1,'idle')""", (store.project(db, "other")["id"], CALLER, str(self.other)))
        self.handoff(request="f")
        self.assertEqual(self.opened[-1][0], "other")
        del os.environ["CLAUDE_CODE_SESSION_ID"]
        with patch.object(os, "getcwd", return_value=str(self.root)):
            result = self.handoff(request="g")              # セッションの外から
        self.assertEqual((self.opened[-1][:2], result["source_session"]), (("demo", str(self.root)), None))
        self.assertIn("元のセッションは分からない", Path(result["prompt_file"]).read_text())

    def test_called_from_codex(self):
        """Codex の会話から呼ぶと Codex で始める。ID は起動してから分かる。Claude Code と同じ形で答える。"""
        codex, new = ("01a2b0b7-%s-72c3-9e4f-da849947025a" % n for n in ("224a", "224b"))
        del os.environ["CLAUDE_CODE_SESSION_ID"]
        self.fails("unavailable", "Executable not found: codex", **self.calling(codex))
        (self.bin / "codex").symlink_to("/usr/bin/true")
        (self.home / "codex/thread-writer-locks").mkdir(parents=True)
        (self.home / "codex/thread-writer-locks" / (new + ".lock")).touch()
        shown = iter(["zsh|", "codex|~", "codex|%s... | Working" % new[:29]])
        with patch.object(codex_threads, "tmux", side_effect=lambda *a: next(shown) if "%7" in a else ""), \
                patch.object(handoffs, "ended", return_value=""):
            result = self.handoff(model="gpt-6.2-sol", **self.calling(codex))
            again = self.handoff(model="gpt-6.2-sol", **self.calling(codex))
        self.assertEqual({k: result[k] for k in ("session_id", "state", "project", "cwd", "source_session")},
                         dict(session_id=new, state="started", project="(other)", cwd=str(self.other), source_session=codex))
        self.assertEqual((again, len(self.opened)), (result, 1))
        self.assertIn(codex, Path(result["prompt_file"]).read_text())
        name, prompt, *options = shlex.split(self.opened[0][2])
        self.assertEqual((name, prompt), ("codex", "引き継ぎ: %s を読んで、そこに書かれた依頼を始めてください" % result["prompt_file"]))
        self.assertEqual(options[-2:], ["--model", "gpt-6.2-sol"])
        with closing(store.connect()) as db:
            self.assertEqual(handoffs.titles(db), {new: "集計の直し"})

    def calling(self, sid):
        """Codex の会話 sid から呼ぶ。場所は other。"""
        os.environ.update(CODEX_SESSION_ID=sid, CODEX_THREAD_ID=sid)
        return dict(cwd=str(self.other))

    def listed(self):
        rows = data.build_rows()
        items, _, _, _, error = tui.arrange(rows, [], data.load_projects()[0])
        self.assertEqual(error, "")
        return {i.row.session_id: i for i in items if i.kind == "session"}, [i for i in items if i.kind == "sub"]

    def test_listed_as_an_ordinary_session(self):
        sid = self.handoff()["session_id"]
        found, subs = self.listed()
        self.assertEqual((found[sid].row.title, found[sid].group, subs), ("集計の直し", "demo", []))
        self.assertEqual(found[CALLER].row.title, "呼んだ側")
        note = data.ensure_note(sid, str(self.sub))
        self.assertEqual(self.listed()[0][sid].row.title, "集計の直し")      # 雛形のまま
        note.write_text("# 目的\n新しい目的\n")
        self.assertEqual(self.listed()[0][sid].row.title, "新しい目的")
        with closing(store.connect()) as db:
            self.assertEqual([s["role"] for s in sessions.list_sessions(db, "demo")], ["session"] * 2)
            for table in ("parents", "workers", "dispatches", "events"):      # 元の親を起こすものが無い
                self.assertEqual(db.execute("SELECT count(*) FROM " + table).fetchone()[0], 0)

    def test_table_is_added_to_an_existing_database(self):
        with closing(store.connect()) as db:
            db.execute("DROP TABLE handoffs")
        self.assertEqual(self.handoff()["state"], "started")

    def test_selection_stays_when_a_session_is_added(self):
        """行を選んでいないとき、作業中の親だけの Project に待機中のセッションが増えても、右の行は変わらない。"""
        def pane(number):
            return data.TmuxPane("mw-demo", number, 0, "%%%d" % number, "claude", str(self.root), False, 80, 24)
        self.live(CALLER, self.root, status="busy", tmux="x:@0.%1")
        with patch.object(tui, "list_panes", return_value=[pane(1), pane(2)]), patch.object(tui, "tmux", return_value=""):
            screen = tui.Screen(None)
            screen.reload()
            self.assertEqual((screen.ws, screen.inner, screen.target_pane()), ("demo", {}, "%1"))
            added = str(uuid4())
            self.live(added, self.root, tmux="x:@0.%2")
            screen.reload()
            self.assertEqual([c.row.session_id for c in screen.group()[1]], [added, CALLER])     # 並びは待機中が先
            self.assertEqual((screen.ws, screen.level, screen.target_pane()), ("demo", tui.PROJECTS, "%1"))
            (self.home / "sessions" / (CALLER + ".json")).unlink()
            screen.reload()
            self.assertEqual(screen.target_pane(), "%2")       # 見ていた行が無くなれば、残った行

    @unittest.skipUnless(shutil.which("tmux"), "needs tmux")
    def test_claude_that_does_not_start(self):
        """本物の tmux とシェルで。claude がすぐ終わる、窓が消える。いま居る窓は動かない。"""
        (self.bin / "tmux").unlink()
        (self.bin / "tmux").symlink_to(self.tmux_path)
        os.environ.update(TMUX_TMPDIR=str(self.home), SHELL="/bin/sh", TERM="xterm-256color", LANG="en_US.UTF-8")
        (self.home / ".profile").write_text("PATH='%s':/usr/bin:/bin\n" % self.bin + "claude() { echo LOGIN-EXPIRED; }\n")
        subprocess.run(["tmux", "-f", "/dev/null", "new-session", "-d", "-s", "mw-demo", "-x", "200", "-y", "40"], check=True)
        self.addCleanup(subprocess.run, ["tmux", "kill-server"], capture_output=True)

        def windows():
            return sessions.tmux("list-panes", "-s", "-t", "=mw-demo", "-F", "#{pane_id} #{window_active}")
        before = windows()
        real, seen = tui.open_window, []

        def opened(*args):
            seen.append(real(*args))
            self.assertIn(before.strip(), windows())           # 新しい窓へ移らない
            if gone:
                sessions.tmux("kill-pane", "-t", seen[-1])
            return seen[-1]
        self.open_window = opened
        with patch.object(sessions, "START_GRACE", 2):
            gone = False
            self.fails("launch_failed", "LOGIN-EXPIRED")
            self.assertEqual(windows(), before)                # シェルだけの窓を残さない
            self.fails("launch_failed", "Use a new request ID")
            gone = True
            self.fails("launch_failed", "The window closed", request="r2")
        self.assertEqual((len(seen), [r["state"] for r in self.rows()]), (2, ["failed"] * 2))

    tmux_path = shutil.which("tmux")


if __name__ == "__main__":
    unittest.main()
