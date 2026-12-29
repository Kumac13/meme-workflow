"""server の登録、一覧の行、キー、CLI。本物の tmux で動かす流れは tests/e2e/flows/servers.py。"""
import contextlib
import curses
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
import unittest
from contextlib import closing
from unittest.mock import Mock, patch

from meme_workflow import cli, data, servers, shells, store, tui

from test_original_tui import Terminal

NOW = 1_800_000_000


class Base(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name).resolve()
        env = patch.dict(os.environ, dict(HOME=str(self.home), PATH=str(self.home), MEME_WORKFLOW_CLAUDE_HOME=str(self.home)),
                         clear=True)
        env.start()
        self.addCleanup(env.stop)
        data.normalize_dir.cache_clear()
        self.addCleanup(data.normalize_dir.cache_clear)
        for name in ("one/sub", "two"):
            (self.home / name).mkdir(parents=True)
        self.config = self.home / "projects.json"
        self.config.write_text(json.dumps(dict(version=1, extra="top", projects=[
            dict(name="one", root="~/one", custom=[1]), dict(name="two", root="~/two")])))
        self.panes = {}
        self.replace(servers, "server_panes", side_effect=lambda: self.panes)

    def replace(self, obj, name, **kwargs):
        p = patch.object(obj, name, **kwargs)
        self.addCleanup(p.stop)
        return p.start()

    def cli(self, *args, status=0):
        """(--json の data か error)"""
        out = io.StringIO()
        at = args.index("--") if "--" in args else len(args)
        with contextlib.redirect_stdout(out):
            self.assertEqual(cli.main(["server", *args[:at], "--json", *args[at:]]), status, out.getvalue())
        return json.loads(out.getvalue())["error" if status else "data"]

    def add(self, name="api", project="one", *options):
        return self.cli("add", name, "--project", project, *options, "--", "node", "x.js")

    def pane(self, title, pane="%7", **values):
        """title の server のペインがある状態にする。"""
        with closing(store.connect()) as db:
            id = servers.find(db, title).id
        self.panes[id] = dict(dict(mw_server=id, id=pane, pid="70", dead="0", status="", signal="", dead_at="",
                                   started_at=str(NOW - 7200), stopped=""), **values)

    def keep(self, title):
        return next(s["keep_running"] for s in self.cli("list")["servers"] if s["server"] == title)


class Registration(Base):
    def test_add_and_remove_keep_other_settings(self):
        before = json.loads(self.config.read_text())
        added = self.cli("add", "api", "--project", "one", "--", "env", "A=b c", "npm", "run", "dev", "--", "--json")
        self.assertEqual((added["server"], added["state"], added["keep_running"], added["cwd"], added["pane"]),
                         ("one/api", "stopped", False, str(self.home / "one"), None))
        self.add("web", "one", "--cwd", str(self.home / "one/sub"))
        saved = json.loads(self.config.read_text())
        entries = saved["projects"][0].pop("servers")
        self.assertEqual(len({e.pop("id") for e in entries}), 2)
        self.assertEqual(entries, [
            dict(name="api", command=["env", "A=b c", "npm", "run", "dev", "--", "--json"]),
            dict(name="web", command=["node", "x.js"], cwd="~/one/sub")])
        self.assertEqual(saved, before)
        data.update_project("one", str(self.home / "one"), "renamed")          # 画面の e で直しても残る
        self.assertEqual([s["server"] for s in self.cli("list")["servers"]], ["renamed/api", "renamed/web"])
        self.assertEqual(self.cli("remove", "renamed/api"), dict(server="renamed/api", removed=True))
        self.cli("remove", "renamed/web")
        before["projects"][0]["name"] = "renamed"
        self.assertEqual(json.loads(self.config.read_text()), before)

    def test_rejected_input_writes_nothing(self):
        self.add()
        text = self.config.read_text()
        for name in ("", "a/b", "a b", "a\n", "api"):
            self.assertEqual(self.cli("add", name, "--project", "one", "--", "true", status=2)["code"], "invalid_input", name)
        self.cli("add", "new", "--project", "one", status=2)
        self.cli("add", "new", "--project", "one", "--", status=2)
        self.cli("add", "new", "--project", "one", "--cwd", str(self.home / "none"), "--", "true", status=2)
        self.assertEqual(self.cli("add", "new", "--project", "none", "--", "true", status=1)["code"], "not_found")
        for args in (("start",), ("start", "one/api", "--all")):
            self.assertEqual(self.cli(*args, status=2)["code"], "invalid_input")
        for action in ("start", "stop", "restart", "logs", "remove"):
            self.assertEqual(self.cli(action, "one/none", status=1)["code"], "not_found")
        self.assertEqual(self.config.read_text(), text)
        self.add("api", "two")                       # 別の Project なら同じ名前を使える

    def test_broken_entries_are_warned_and_skipped(self):
        raw = json.loads(self.config.read_text())
        good = dict(name="ok", command=["true"], cwd="sub")
        raw["projects"][0]["servers"] = [good, good, dict(name="a/b", command=["x"]), dict(name="c", command="x"),
                                         dict(name="d", command=[]), 5]
        raw["projects"][1]["servers"] = "x"
        raw["projects"].append(dict(name="(servers)", root="~/two"))
        self.config.write_text(json.dumps(raw))
        projects, warnings = data.load_projects()
        self.assertEqual([(s.title, s.folder) for p in projects for s in p.servers], [("one/ok", str(self.home / "one/sub"))])
        self.assertEqual(len(warnings), 7, warnings)
        with self.assertRaises(ValueError):
            data.add_project(str(self.home), "(servers)")

    def test_port(self):
        self.assertEqual(self.add("api", "one", "--port", "3000")["port"], 3000)
        self.assertIsNone(self.add("web")["port"])
        text = self.config.read_text()
        entries = json.loads(text)["projects"][0]["servers"]
        self.assertEqual([e.get("port", "none") for e in entries], [3000, "none"])
        for port in ("0", "65536", "-1", "x"):
            self.assertEqual(self.cli("add", "new", "--project", "one", "--port", port, "--", "true", status=2)["code"],
                             "invalid_input", port)
        self.assertEqual(self.config.read_text(), text)
        data.update_project("one", str(self.home / "one"), "renamed")
        self.assertEqual([s["port"] for s in self.cli("list")["servers"]], [3000, None])

    def test_broken_port_is_warned_and_only_the_number_is_dropped(self):
        raw = json.loads(self.config.read_text())
        ports = [1, 65535, None, 0, 65536, "3000", 3000.0, True, [3000]]
        raw["projects"][0]["servers"] = [dict(name="s%d" % i, command=["true"], port=p) for i, p in enumerate(ports)]
        self.config.write_text(json.dumps(raw))
        projects, warnings = data.load_projects()
        self.assertEqual([s.port for s in projects[0].servers], [1, 65535] + [None] * 7)
        self.assertEqual(warnings, ['projects.json: port of server "one/s%d" is not 1-65535, ignored' % i for i in range(3, 9)])

    def test_project_commands_do_not_show_servers(self):
        self.add()
        with closing(store.connect()) as db:
            self.assertNotIn("servers", store.project(db, "one"))


class State(Base):
    def test_state_exit_code_and_time(self):
        self.add()
        self.pane("one/api")
        for change, state, code, left, right in (
                ({}, "running", None, NOW - 7200, "running  2h"),
                (dict(dead="1", pid="", status="3", dead_at=str(NOW - 120)), "stopped", 3, NOW - 120, "stopped (exit 3)  2m"),
                (dict(dead="1", status="0", dead_at=str(NOW - 120)), "stopped", 0, NOW - 120, "stopped (exit 0)  2m"),
                (dict(dead="1", signal="kill", dead_at=str(NOW - 120)), "stopped", 137, NOW - 120, "stopped (exit 137)  2m"),
                (dict(dead="1", signal="9", dead_at=str(NOW - 120)), "stopped", 137, NOW - 120, "stopped (exit 137)  2m"),
                (dict(dead="1", status="143", stopped="1", dead_at=str(NOW - 120)), "stopped", None, NOW - 120, "stopped  2m"),
                # 止めるのに失敗した後で終わったもの。送ったシグナルによる終わり方でなければ、自分から落ちた
                (dict(dead="1", status="7", stopped="late", dead_at=str(NOW - 120)), "stopped", 7, NOW - 120, "stopped (exit 7)  2m"),
                (dict(dead="1", status="143", stopped="late", dead_at=str(NOW - 120)), "stopped", None, NOW - 120, "stopped  2m"),
                (dict(dead="1", signal="term", stopped="late", dead_at=str(NOW - 120)), "stopped", None, NOW - 120, "stopped  2m"),
                (dict(dead="1", status="0", stopped="late", dead_at=str(NOW - 120)), "stopped", None, NOW - 120, "stopped  2m")):
            with self.subTest(right):
                self.pane("one/api", **change)
                server, = servers.shown(data.load_projects()[0])
                self.assertEqual((server.state, server.exit_code, server.since_ms), (state, code, left * 1000))
                item = data.Item("server", ("server", server.id), server=server)
                self.assertEqual(data.item_parts(item, NOW), ("one/api", right))
                server.port = 3000                # どの状態でも出る。収まらなければ、ポートのほうを省く
                full = ":3000  " + right
                self.assertEqual([data.item_parts(item, NOW, room)[1] for room in (None, len(full), len(full) - 1)],
                                 [full, full, right])
        self.panes.clear()
        server, = servers.shown(data.load_projects()[0])
        self.assertEqual((server.state, server.exit_code, server.since_ms), ("stopped", None, 0))

    def test_group_comes_last_and_hides_the_pane(self):
        self.add()
        self.add("web", "two")
        self.pane("one/api")
        projects = data.load_projects()[0]
        panes = [data.TmuxPane("x", 0, i, "%" + str(i), "node", str(self.home / "one"), False, 80, 24) for i in (6, 7)]
        with patch.object(tui, "side_panes", return_value=(set(), {})):
            items = tui.arrange([], panes, projects, plain=True)[0]
            self.assertEqual([(i.kind, i.group, i.pane and i.pane.pane_id) for i in items], [
                ("project", "one", None), ("pane", "one", "%6"), ("project", "two", None),
                ("project", "(servers)", None), ("server", "(servers)", "%7"), ("server", "(servers)", None)])
            self.assertEqual(data.project_summary(items[4:]), ("1 stopped", None))
            self.assertEqual(data.project_summary(items[4:5]), ("", None))
            self.cli("remove", "two/web")
            with patch.object(servers, "server_panes", side_effect=store.Error("unavailable", "NO-TMUX")):
                self.assertEqual(tui.arrange([], [], data.load_projects()[0])[4], "NO-TMUX")

    def test_dead_shell_pane_is_not_an_idle_shell(self):
        with patch.object(tui, "tmux", return_value="%7\t\tfish\tserver\n"), patch.object(shells, "processes", return_value={}):
            self.assertEqual(tui.idle_panes(), {})

    def test_unreadable_tmux_is_not_taken_as_stopped(self):
        for code, err, ok in ((1, "no server running on /x", True), (1, "error connecting to /x (No such file or directory)", True),
                              (1, "error connecting to /x (Permission denied)", False)):
            with patch.object(servers.subprocess, "run", return_value=Mock(returncode=code, stderr=err, stdout="")):
                if ok:
                    self.assertEqual(REAL_PANES(), {})
                else:
                    self.assertRaises(store.Error, REAL_PANES)
        with patch.object(servers.subprocess, "run", side_effect=subprocess.TimeoutExpired("tmux", 5)):
            self.assertRaises(store.Error, REAL_PANES)


REAL_PANES, REAL_TERMINATE, REAL_LAUNCH = servers.server_panes, servers.terminate, servers.launch


class Operation(Base):
    def setUp(self):
        super().setUp()
        self.add()
        self.add("web", "two")
        self.add("job", "two")
        self.calls = []

        def launch(db, server):
            self.calls.append(("launch", server.title))
            servers.remember(db, server, True)
            self.pane(server.title, "%" + str(len(self.calls)))
        self.launch = self.replace(servers, "launch", side_effect=launch)
        self.end = self.replace(servers, "terminate", side_effect=lambda server: (
            self.calls.append(("terminate", server.title)), self.pane(server.title, dead="1", stopped="1")))

    def test_start_stop_restart_and_what_to_keep(self):
        self.assertFalse(self.keep("one/api"))
        self.assertEqual(self.cli("start", "one/api")["state"], "running")
        self.cli("start", "one/api")                                   # 動いていれば、二つは起動しない
        self.assertEqual((self.calls, self.keep("one/api")), ([("launch", "one/api")], True))
        self.assertEqual(self.cli("remove", "one/api", status=1)["code"], "busy")
        self.assertEqual(self.cli("stop", "one/api")["state"], "stopped")
        self.assertFalse(self.keep("one/api"))
        self.calls.clear()
        self.cli("restart", "one/api")
        self.cli("restart", "one/api")
        self.assertEqual([c[0] for c in self.calls], ["launch", "terminate", "launch"])
        self.assertTrue(self.keep("one/api"))
        data.update_project("one", str(self.home / "one"), "renamed")   # 名前を変えても、同じ server のまま
        self.assertEqual((self.cli("list")["servers"][0]["state"], self.keep("renamed/api")), ("running", True))

    def test_moving_a_project_keeps_its_servers(self):
        """Project のフォルダ・名前・両方のどれを変えても、動いている server と「動かしておくもの」の対応が切れない。"""
        self.cli("start", "one/api")
        name = "one"
        for folder, new in (("two/moved", "one"), ("two/moved", "named"), ("one", "both")):
            with self.subTest(folder=folder, name=new):
                (self.home / folder).mkdir(exist_ok=True)
                pane = self.cli("list")["servers"][0]["pane"]
                data.update_project(name, str(self.home / folder), new)
                name, title = new, new + "/api"
                now = next(s for s in self.cli("list")["servers"] if s["server"] == title)
                self.assertEqual((now["state"], now["pane"], now["keep_running"], now["cwd"]),
                                 ("running", pane, True, str(self.home / folder)))
                self.calls.clear()
                self.cli("start", title)                                   # 二つは起動しない
                self.assertEqual(self.calls, [])
                self.cli("restart", title)
                self.assertEqual(self.calls, [("terminate", title), ("launch", title)])
                self.cli("stop", title)
                self.assertFalse(self.keep(title))
                self.cli("start", title)
        self.panes.clear()                                                 # マシンを再起動した
        self.assertEqual([s["server"] for s in self.cli("start", "--all")["servers"]], ["both/api"])

    def test_servers_written_by_hand(self):
        """id の無いものと、写して id が重なったものも、別々の server として動かせる。"""
        raw = json.loads(self.config.read_text())
        entry = raw["projects"][0]["servers"][0]
        raw["projects"][0]["servers"] = [entry, dict(name="hand", command=["true"], note="mine"), dict(entry, name="copy")]
        self.config.write_text(json.dumps(raw))
        self.cli("start", "one/api")
        self.assertEqual([(s["server"], s["state"]) for s in self.cli("list")["servers"][:3]],
                         [("one/api", "running"), ("one/hand", "stopped"), ("one/copy", "stopped")])
        self.cli("start", "one/hand")
        self.cli("start", "one/copy")
        listed = self.cli("list")["servers"][:3]
        self.assertEqual(([s["state"] for s in listed], len({s["pane"] for s in listed})), (["running"] * 3, 3))
        saved = json.loads(self.config.read_text())["projects"][0]["servers"]
        self.assertEqual((len({s["id"] for s in saved}), saved[0], saved[1]["note"]), (3, entry, "mine"))

    def test_restart_does_not_start_what_has_not_ended(self):
        self.cli("start", "one/api")
        self.end.side_effect = store.Error("timeout", "did not end", True)
        self.calls.clear()
        error = self.cli("restart", "one/api", status=1)
        self.assertEqual((error["code"], error["message"], self.calls), ("timeout", "Not restarted: did not end", []))
        error = self.cli("stop", "one/api", status=1)
        self.assertEqual((error["code"], error["message"]), ("timeout", "Not stopped: did not end"))
        self.end.side_effect = None                                    # 止めた後に、起動できない
        self.launch.side_effect = store.Error("launch_failed", "Could not start")
        self.assertEqual(self.cli("restart", "one/api", status=1)["message"], "Not restarted: Could not start")

    def test_restart_goes_on_when_processes_are_unreadable_for_a_while(self):
        """終了シグナルを送った後に ps が一時的に読めなくても、終わるのを見届けて、起動し直す。"""
        self.cli("start", "one/api")
        self.calls.clear()
        self.end.side_effect = REAL_TERMINATE
        running, ended = {70: (1, "t1", "npm")}, {1: (0, "?", "launchd")}
        tables = iter([running, {}, {}, running, {}, ended])
        with patch.object(shells, "processes", side_effect=lambda: next(tables)), patch.object(servers.os, "kill") as kill, \
                patch.object(servers, "tmux", return_value="1"), patch.object(servers.time, "sleep"):
            self.assertEqual(self.cli("restart", "one/api")["state"], "running")
        self.assertEqual((kill.call_count, self.calls), (1, [("launch", "one/api")]))

    def test_only_one_operation_at_a_time_while_stopping(self):
        self.cli("start", "one/api")
        self.cli("start", "two/web")
        during = []

        def terminate(server):
            with closing(store.connect()) as db:
                during.append([(s["state"], s["keep_running"]) for s in self.cli("list")["servers"][:2]])
                for again in (lambda: servers.start(db, "one/api", wait=False), lambda: servers.request(db, "stop", "one/api"),
                              lambda: servers.request(db, "restart", "one/api")):
                    with self.assertRaises(store.Error) as e:
                        again()
                    self.assertEqual((e.exception.code, str(e.exception)), ("stopping", '"one/api" is already stopping'))
                servers.restart(db, "two/web") if server.title == "one/api" else None      # ほかの server は、待たずに操作できる
            self.pane(server.title, dead="1", stopped="1")
        self.end.side_effect = terminate
        self.calls.clear()
        self.assertEqual(self.cli("stop", "one/api")["state"], "stopped")
        self.assertEqual(during[0], [("stopping", False), ("running", True)])
        self.assertEqual((self.calls, self.cli("list")["servers"][1]["state"]), ([("launch", "two/web")], "running"))

    def test_waiting_behind_the_list(self):
        """一覧からの操作は、ロックごと裏の処理に渡す。その処理が居なくなれば、stopping のまま残らない。"""
        self.cli("start", "one/api")
        self.cli("stop", "one/api")
        said = self.replace(servers, "tmux")
        with closing(store.connect()) as db, patch.object(servers.subprocess, "Popen") as popen:
            self.assertEqual(servers.request(db, "restart", "one/api"), 'Restarted "one/api"')      # 待つ必要が無い
            popen.assert_not_called()
            held = []
            popen.side_effect = lambda *args, pass_fds, **_: held.append(os.dup(pass_fds[0]))
            self.assertEqual(servers.request(db, "restart", "one/api"), "")
            self.assertEqual(servers.find(db, "one/api").state, "stopping")
            os.close(held.pop())                                       # 裏の処理が途中で居なくなった
            self.assertEqual(servers.find(db, "one/api").state, "running")
            servers.request(db, "restart", "one/api")
            id = servers.find(db, "one/api").id
            self.calls.clear()
            data.update_project("one", str(self.home / "one"), "renamed")
            servers.background("restart", id, held.pop())
            self.assertEqual(self.calls, [("terminate", "renamed/api"), ("launch", "renamed/api")])
            self.assertEqual(json.loads(said.call_args.args[-1]), [True, 'Restarted "renamed/api"'])
            self.end.side_effect = store.Error("timeout", "did not end", True)
            servers.request(db, "restart", "renamed/api")
            servers.background("restart", id, held.pop())
            self.assertEqual(json.loads(said.call_args.args[-1]), [False, "Not restarted: did not end"])
            with patch.object(servers, "server_panes", side_effect=store.Error("unavailable", "NO-TMUX")):
                servers.background("stop", id, os.open(os.devnull, os.O_RDONLY))
                self.assertEqual(json.loads(said.call_args.args[-1]), [False, "Not stopped: NO-TMUX"])
            self.assertEqual((servers.find(db, "renamed/api").state, self.keep("renamed/api")), ("running", True))

    def test_start_all_starts_only_what_should_be_running(self):
        for title in ("two/web", "one/api", "two/job"):
            self.cli("start", title)
        self.cli("stop", "two/web")
        self.panes.clear()                                             # マシンを再起動した
        self.calls.clear()
        self.assertEqual([s["server"] for s in self.cli("start", "--all")["servers"]], ["one/api", "two/job"])
        self.assertEqual(self.calls, [("launch", "one/api"), ("launch", "two/job")])
        self.assertEqual(self.cli("start", "--all")["servers"], [])
        # 起動できないものがあっても、残りは起動する
        self.panes.clear()
        self.launch.side_effect = lambda db, s: self.calls.append(s.title) or (_ for _ in ()).throw(store.Error("invalid", s.title))
        self.assertEqual(self.cli("start", "--all", status=1)["message"], "one/api; two/job")

    def test_not_in_a_worktree(self):
        """リンク worktree では、登録も起動もしない。手で書いた登録は警告して残し、止める・消すはできる。"""
        tree, mark = self.home / "one/.claude/worktrees/fix", self.home / "one/.git/worktrees/fix"
        for folder in (tree / "sub", mark):
            folder.mkdir(parents=True)
        (mark / "commondir").write_text("../..\n")
        (tree / ".git").write_text("gitdir: %s\n" % mark)
        def refusal(folder):
            return "Servers do not run in a worktree (%s). Use the main checkout: %s" % (folder, self.home / "one")
        text = self.config.read_text()
        for folder in (tree, tree / "sub"):
            error = self.cli("add", "new", "--project", "one", "--cwd", str(folder), "--", "true", status=2)
            self.assertEqual((error["code"], error["message"]), ("invalid", refusal(folder)))
        self.assertEqual(self.config.read_text(), text)
        (self.home / "one/.git/config").write_text("[core]\n\tbare = true\n")
        self.assertEqual(data.server_refusal(str(tree / "sub")), "")      # 本体の checkout が無い
        (self.home / "one/.git/config").write_text("[core]\n\tbare = false\n")
        self.cli("start", "one/api")
        self.cli("start", "two/web")
        raw = json.loads(text)                                         # 起動した後で、手で書き換えた
        raw["projects"][0]["servers"][0]["cwd"] = str(tree)
        raw["projects"].append(dict(name="tree", root=str(tree)))      # Project のフォルダが worktree
        self.config.write_text(json.dumps(raw))
        self.assertEqual(data.load_projects()[1], ['projects.json: server "one/api": ' + refusal(tree)])
        self.assertEqual(self.cli("add", "new", "--project", "tree", "--", "true", status=2)["message"], refusal(tree))
        self.calls.clear()
        self.assertEqual(self.cli("restart", "one/api", status=2)["message"], "Not restarted: " + refusal(tree))
        self.assertEqual(self.calls, [])                               # 断るときは、止めもしない
        self.panes.clear()                                             # マシンを再起動した
        self.launch.side_effect = REAL_LAUNCH
        with patch.object(servers, "tmux", return_value="%9"), patch.object(servers, "tmux_ok") as ok:
            self.assertEqual(self.cli("start", "--all", status=1)["message"], refusal(tree))
            self.assertEqual([c.args[c.args.index("-c") + 1] for c in ok.call_args_list if c.args[0] == "respawn-pane"],
                             [str(self.home / "two")])                 # 残りは起動する
            ok.reset_mock()
            self.assertEqual(self.cli("start", "one/api", status=2)["message"], refusal(tree))
            ok.assert_not_called()
        self.pane("one/api")                                           # 前から動いているもの
        self.assertEqual(self.cli("stop", "one/api")["state"], "stopped")
        with patch.object(servers, "tmux"):
            self.cli("remove", "one/api")

    def test_registering_again_forgets_the_old_one(self):
        self.cli("start", "one/api")
        self.panes.clear()
        raw = json.loads(self.config.read_text())
        del raw["projects"][0]["servers"]
        self.config.write_text(json.dumps(raw))
        self.add()
        self.assertFalse(self.keep("one/api"))


class Process(unittest.TestCase):
    def test_shell_line_passes_arguments_as_they_are(self):
        args = ["a b", "it's", "back\\slash", "end\\", "two\\\\", "$HOME", '"q"', "*", ""]
        for shell in filter(None, (shutil.which("fish"), "/bin/bash", "/bin/zsh")):
            if os.path.exists(shell):
                with tempfile.TemporaryDirectory() as home, self.subTest(shell):
                    out = subprocess.run(servers.shell_argv(shell, ["/usr/bin/printf", "%s|", *args]), capture_output=True, text=True,
                                         env=dict(HOME=home, PATH="/usr/bin:/bin", TERM="xterm"), stdin=subprocess.DEVNULL, timeout=20,
                                         start_new_session=True)
                    self.assertIn("|".join(args) + "|", out.stdout)

    def terminate(self, tables, dead="1"):
        """プロセスの表を順に見せて、送ったシグナルを返す。"""
        server, sent, last = data.Server("p", "s", ["x"], "/", pane="%1", pid=10), [], tables[-1]
        tables = iter(tables)
        with patch.object(shells, "processes", side_effect=lambda: next(tables, last)), \
                patch.object(servers.os, "kill", side_effect=lambda pid, _: sent.append(pid)), \
                patch.object(servers, "tmux", return_value=dead) as tmux, patch.object(servers.time, "sleep"), \
                patch.object(servers, "STOP_WAIT", 0.05):
            try:
                servers.terminate(server)
            finally:
                self.tmux = tmux
        return sent

    def test_signals_the_whole_family_but_not_the_wrapping_shell(self):
        wrap, npm, node = (1, "t1", "/bin/fish -l -i -c 'npm'"), (10, "t1", "npm"), (11, "t1", "node")
        other = {5: (1, "t2", "node")}
        self.assertEqual(sorted(self.terminate([{**other, 10: wrap, 11: npm, 12: node}, other])), [11, 12])
        # exec で置き換わっていれば、ペインのプロセスが server
        self.assertEqual(sorted(self.terminate([{**other, 10: (1, "t1", "npm"), 11: (10, "t1", "node")}, other])), [10, 11])
        # シェルが設定を読んでいる途中なら、後から始まった server にも送る。後始末のために始めたものには送らない
        self.assertEqual(self.terminate([{10: wrap}, {10: wrap, 11: npm}, {10: wrap, 11: npm, 12: node}, other]), [10, 11])

    def test_waits_for_every_process_and_reports_what_is_left(self):
        left = {12: (1, "?", "node")}
        with self.assertRaises(store.Error) as e:
            self.terminate([{10: (1, "t1", "/bin/sh -l -i -c x"), 12: (10, "t1", "node")}, left])
        self.assertEqual((e.exception.code, "pid 12" in str(e.exception)), ("timeout", True))
        def marks():
            return [c.args[-1] for c in self.tmux.call_args_list if "@mw_server_stopped" in c.args]
        self.assertEqual(marks(), ["late"])
        saved = next(c.args[-1] for c in self.tmux.call_args_list if "@mw_server_left" in c.args)
        # 途中で失敗しても、居なくなっても、終わるのを見届けるまでは「止めた」とは書かない
        self.terminate([{10: (1, "t1", "npm")}, {1: (0, "?", "launchd")}])
        self.assertEqual(marks(), ["late", "1"])
        self.assertEqual(self.terminate([{}, {10: (1, "t1", "npm")}, {}, {1: (0, "?", "launchd")}]), [10])      # 一時的に読めない
        self.assertEqual(marks(), ["late", "1"])
        with self.assertRaises(store.Error) as e:                      # 期限まで読めない
            self.terminate([{10: (1, "t1", "npm")}, {}])
        self.assertEqual((str(e.exception), marks()), ("Could not read the process list", ["late"]))
        # 期限を過ぎてから初めて読めたら、シグナルを送らない。送ってすぐ諦めると、止まったまま起動し直されない
        with patch.object(shells, "processes", return_value={10: (1, "t1", "npm")}), patch.object(servers, "STOP_WAIT", 0), \
                patch.object(servers, "tmux", return_value="0"), patch.object(servers.os, "kill") as kill:
            self.assertRaises(store.Error, servers.terminate, data.Server("p", "s", ["x"], "/", pane="%1", pid=10))
        kill.assert_not_called()
        for table, alive in ((left, [12]), ({12: (1, "?", "another")}, []), ({1: (0, "?", "launchd")}, [])):
            with patch.object(servers, "tmux", return_value=saved), patch.object(shells, "processes", return_value=table):
                self.assertEqual(servers.leftover("%1"), alive)
                if alive:            # 残っている間は、起動しない
                    with self.assertRaises(store.Error) as e:
                        servers.launch(None, data.Server("p", "s", ["x"], "/", pane="%1"))
                    self.assertEqual(e.exception.code, "busy")


class Keys(Base):
    def setUp(self):
        super().setUp()
        self.add()
        self.add("web", "two")
        self.pane("one/api")
        self.replace(data, "build_rows", return_value=[])
        self.replace(tui, "list_panes", return_value=[
            data.TmuxPane("x", 0, 0, "%7", "node", str(self.home / "one"), False, 80, 24)])
        self.replace(curses, "color_pair", return_value=0)
        self.replace(tui, "tmux", return_value="")
        self.replace(tui, "tmux_ok", return_value=True)
        self.replace(servers, "start", side_effect=lambda db, title, wait: self.act("start", title) or Mock(title=title))
        self.replace(servers, "request", side_effect=lambda db, action, title: self.act(action, title))
        self.said = self.replace(servers, "take_said", return_value=[])
        self.done, self.answer = [], ""
        self.window = Terminal()
        self.window.size = (58, 50)
        self.screen = tui.Screen(self.window)
        self.screen.slot = Mock(ui="%0", borrowed="")
        self.screen.slot.focused.return_value = False

    def press(self, *keys):
        self.window.keys = iter(keys)
        with self.assertRaises(StopIteration):
            self.screen.run()
        return self.window.text

    def act(self, action, title):
        self.done.append((action, title))
        if isinstance(self.answer, Exception):
            raise self.answer
        return self.answer

    def called(self):
        done, self.done = self.done, []
        return done

    def test_rows(self):
        with patch.object(time, "time", return_value=NOW):
            lines = self.press("j", "j").splitlines()
        self.assertEqual(lines[2:5], [" (servers)" + " " * 30 + "1 stopped", "   one/api" + " " * 28 + "running  2h",
                                      "   two/web" + " " * 28 + "stopped"])
        self.assertIn("# (servers)", self.window.text)
        self.assertIn("servers: 1 running, 1 stopped", self.window.text)
        for part in tui.help_parts(tui.SESSIONS, False, False, server=True):
            self.assertIn(part, self.press(*([] if self.screen.level == tui.SESSIONS else ["\n"])))

    def test_port(self):
        """動いているものと止まっているものの、同じ位置に出る。狭ければ、状態と経過を残して省く。"""
        raw = json.loads(self.config.read_text())
        for project, port in zip(raw["projects"], (3000, 4000)):
            project["servers"][0]["port"] = port
        self.config.write_text(json.dumps(raw))
        self.pane("two/web", "%8", dead="1", status="3", dead_at=str(NOW - 120))
        for width, api, web in ((50, " " * 21 + ":3000  running  2h", " " * 12 + ":4000  stopped (exit 3)  2m"),
                                (37, " " * 8 + ":3000  running  2h", " " * 6 + "stopped (exit 3)  2m")):
            self.window.size = (58, width)
            with patch.object(time, "time", return_value=NOW), self.subTest(width):
                lines = self.press("j").splitlines()
                self.assertEqual(lines[3:5], ["   one/api" + api, "   two/web" + web])

    def test_keys(self):
        self.press("G", "k")                                          # one/api(動いている)
        self.assertEqual(self.screen.target_pane(), "%7")
        self.assertIn('Stop server "one/api"? (y/n)', self.press("x"))
        self.assertIn("Cancelled", self.press("n"))
        self.assertIn("Only stopped servers can be started", self.press("r"))
        self.assertEqual(self.called(), [])
        self.press("x", "y")
        self.assertEqual(self.called(), [("stop", "one/api")])
        self.assertIn('Restart server "one/api"? (y/n)', self.press("R"))
        self.press("y")
        self.assertEqual(self.called(), [("restart", "one/api")])
        self.answer = store.Error("busy", "NOT-NOW")
        self.assertIn("NOT-NOW", self.press("R", "y"))
        self.called()
        self.answer = ""
        self.press("\n")
        self.assertEqual((self.screen.level, self.screen.slot.show.call_args.args), (tui.PANE, ("%7",)))
        self.assertIn("keys do not reach the server", self.window.text)
        self.press("G")                                                # two/web(止まっていて、ペインが無い)
        self.assertEqual(self.screen.target_pane(), "")
        self.assertIn("Server has already stopped", self.press("x"))
        self.assertIn("Press r to start", self.press("\n"))
        self.assertIn('Started "two/web"', self.press("r"))
        self.assertEqual(self.called(), [("start", "two/web")])
        with closing(store.connect()) as db:                           # 動かしておくものなのに、落ちている
            servers.remember(db, servers.find(db, "two/web"), True)
        self.assertIn('Stop server "two/web"? (y/n)', self.press("x"))
        self.answer = 'Stopped "two/web"'                              # 待つ必要が無ければ、すぐ知らせが返る
        self.assertIn('Stopped "two/web"', self.press("y"))
        self.assertEqual(self.called(), [("stop", "two/web")])
        for key in "fmo":
            self.assertIn("Not available on a server", self.press(key))
        self.assertIn("(servers) has no settings", self.press("q", "e"))

    def test_stopping(self):
        self.replace(servers, "stopping", side_effect=lambda server: server.title == "one/api")
        self.press("G", "k")
        self.assertRegex(self.window.text, r"one/api +stopping\n")
        for key in ("x", "e", "r", "R"):
            text = self.press("j", "k", key)
            self.assertIn('"one/api" is already stopping', text)
            self.assertNotIn("(y/n)", text)
        self.assertEqual(self.called(), [])
        self.assertIn("servers: 1 running, 1 stopped", self.press("q"))      # 終わるまでは、止まったほうに数えない

    def test_results_from_behind(self):
        """裏で待った結果の知らせ。失敗を優先し、問いの途中では出さず、右に居る利用者にも見せる。"""
        self.press("G", "k")
        self.said.return_value = [[False, "NOT-ENDED"], [True, "STOPPED"]]
        with patch.object(tui, "notify") as notify:
            self.press("R")
            self.screen.hear()
            self.assertEqual((self.said.call_count, "Restart server" in self.screen.message), (0, True))
            self.press("n")
            self.screen.hear()
            self.assertEqual((self.screen.message, notify.call_count), ("NOT-ENDED", 0))
            self.screen.slot.focused.return_value = True
            self.screen.hear()
            notify.assert_called_once_with("NOT-ENDED")


class Form(Keys):
    """画面からの追加(n)と編集(e)。"""
    test_rows = test_keys = test_stopping = test_results_from_behind = None

    def saved(self):
        """{Project の名前: 登録の並び}"""
        return {p["name"]: p.get("servers", []) for p in json.loads(self.config.read_text())["projects"]}

    def fill(self, *values):
        """欄を順に、消してから打つ。None なら触らない。最後の Enter で保存する。"""
        return self.press(*(key for v in values for key in (*(() if v is None else ("\x15", *v)), "\n")))

    def test_heading_is_always_shown(self):
        for title in ("one/api", "two/web"):
            self.panes.clear()
            self.cli("remove", title)
        self.assertIn("\n (servers)\n", self.press("G"))
        for part in ("n: new server", "servers: 0 running, 0 stopped", "# (servers)"):
            self.assertIn(part, self.window.text)
        self.assertNotIn("new claude", self.window.text)
        self.assertIn(tui.NO_SERVERS, self.press("\n"))
        self.press("g")
        self.screen.level = tui.SESSIONS                               # C-j で、行の無い (servers) に来たとき
        text = self.press(tui.PREV_KEY)
        self.assertEqual(self.screen.ws, "(servers)")
        self.assertIn(tui.NO_SERVERS, text)
        self.assertIn("Create server", self.press("n"))
        self.press("\x1b")
        self.config.write_text('{"projects": []}')
        self.assertIn("(servers)", self.press("G"))
        self.assertIn("No projects. Press N to add one", self.press("n"))
        self.assertIsNone(self.screen.adder)

    def test_add(self):
        before = self.saved()
        text = self.press("G", "n")
        for part in ("Create server", "Name         _ Required", "Project      Required", "Command      Required",
                     "Folder       Defaults to the primary folder", "Up/Down: move  Tab: complete  C-u: clear", "Enter: next  Esc: cancel"):
            self.assertIn(part, text)
        self.assertNotIn("blank folder", text)
        self.assertIn("Cancelled", self.press("m", "\x1b"))
        self.assertEqual(self.saved(), before)
        self.press("n", *"mcp", "\n", "\t")
        self.assertIn("one  two", self.window.text)                    # 候補
        self.assertIn("No matching project", self.press("x", "\t"))
        self.assertIn("Project      one_", self.press("\x7f", "o", "\t"))
        self.press("\n", *"env A=1 node 'a b.js'", "\n")
        self.assertIn("Enter: save", self.window.text)
        self.assertIn("Folder       sub/_", self.press("s", "\t"))
        self.assertIn('Added server "one/mcp"', self.press("\n"))
        added = self.saved()["one"][-1]
        self.assertTrue(added.pop("id"))
        self.assertEqual(added, dict(name="mcp", command=["env", "A=1", "node", "a b.js"], cwd="~/one/sub"))
        self.assertEqual((self.screen.current().server.title, self.screen.level, self.called()), ("one/mcp", tui.SESSIONS, []))
        self.assertFalse(self.keep("one/mcp"))
        self.press("n")
        self.fill("dir", "two", "true", "")                            # メインフォルダなら、cwd を書かない
        self.assertEqual({**self.saved()["two"][-1], "id": ""}, dict(id="", name="dir", command=["true"]))

    def test_rejected_input_keeps_the_form(self):
        text = self.config.read_text()
        good = ("new", "one", "true", "")
        for at, value, reason in (
                (0, "", "cannot be used as a server name"), (0, "a b", "cannot be used as a server name"),
                (0, "api", 'a server named "one/api" already exists'), (1, "", 'no project named ""'), (1, "on", 'no project named "on"'),
                (2, "", "Enter a command"), (2, "''", "Enter a command"), (2, "node 'x", "No closing quotation"),
                (2, "a && b", "Use sh -c '...' for && and pipes"), (2, "a|b", "Use sh -c '...' for && and pipes"),
                (2, "a > log", "Use sh -c"), (2, "a; b", "Use sh -c"), (2, "a $(b)", "Use sh -c"), (3, "none", "not a directory: none")):
            with self.subTest(value=value, reason=reason):
                values = list(good)
                values[at] = value
                self.press("G", "n")
                shown = " ".join(self.fill(*values).split())
                self.assertIn("Could not add: ", shown)
                self.assertIn("".join(reason.split()), "".join(shown.split()))      # 幅で折り返す
                self.assertEqual((self.screen.adder["field"], self.screen.adder["values"]), (at, values))
                self.press("\x1b")
        self.assertEqual(self.config.read_text(), text)

    def test_not_in_a_worktree_from_the_form(self):
        tree, mark = self.home / "one/.claude/worktrees/fix", self.home / "one/.git/worktrees/fix"
        for folder in (tree / "sub", mark):
            folder.mkdir(parents=True)
        (mark / "commondir").write_text("../..\n")
        (tree / ".git").write_text("gitdir: %s\n" % mark)
        raw = json.loads(self.config.read_text())
        raw["projects"].append(dict(name="tree", root=str(tree)))      # Project のフォルダが worktree
        self.config.write_text(json.dumps(raw))
        text = self.config.read_text()
        for keys, values, folder, shown in (
                (("G", "n"), ("new", "one", "true", str(tree / "sub")), tree / "sub", "Could not add: "),
                (("G", "n"), ("new", "tree", "true", ""), tree, "Could not add: "),
                (("G", "k", "e"), (None, None, None, str(tree)), tree, "Could not save: ")):
            with self.subTest(keys=keys, values=values):
                self.press(*keys)
                message = "".join(self.fill(*values).split())          # 幅で折り返す
                self.assertIn("".join((shown + data.server_refusal(str(folder))).split()), message)
                self.assertEqual(self.screen.adder["field"], tui.S_FOLDER)
                self.press("\x1b")
        self.assertEqual(self.config.read_text(), text)

    def test_narrow_and_low_screens(self):
        for size in ((58, 44), (24, 44), (10, 24)):
            self.window.size = size
            self.press("G", "n")
            text = self.fill("api", "one", "node " + "長い" * 40 + " last", "")
            with self.subTest(size=size):
                self.assertTrue(all(data.text_width(line) < size[1] for line in text.splitlines()), text)
                self.assertIn("api_", text)
                self.assertIn("Enter: next", text)
                self.assertIn("one/api", text)
                if size[1] == 44:
                    self.assertIn("alreadyexists", "".join(text.split()))
                    self.assertIn("い last\n", text)
            self.press("\x1b")

    def test_edit_keeps_the_server_running(self):
        self.press("G", "k", "e")
        id = self.saved()["one"][0]["id"]
        for part in ("Edit server", "Name         api_", "Project      one", "Command      node x.js", "Folder       Defaults"):
            self.assertIn(part, self.window.text)
        self.assertIn('Saved server "one/new"', self.fill("new", None, None, None))      # 名前だけなら、起動し直さなくてよい
        for change, title in (((None, None, "node y.js", None), "one/new"), ((None, None, None, "sub"), "one/new"),
                              ((None, "two", None, None), "two/new")):
            self.press("e")
            self.assertIn('Saved. Press R to apply to "%s"' % title, self.fill(*change))
            now = self.screen.current().server
            self.assertEqual((now.title, now.id, now.state, now.pane), (title, id, "running", "%7"))
        self.assertEqual(self.called(), [])
        self.assertEqual((self.saved()["one"], self.saved()["two"][1]),
                         ([], dict(id=id, name="new", command=["node", "y.js"], cwd="~/one/sub")))
        self.press("R", "y")
        self.assertEqual(self.called(), [("restart", "two/new")])
        self.press("e")
        self.fill(None, None, None, "")
        self.assertNotIn("cwd", self.saved()["two"][1])
        text = self.config.read_text()
        self.press("e")
        self.assertIn("Could not save: ", self.fill("web", None, None, None))      # 移した先に、同じ名前がある
        self.press("\x1b")
        self.press("e")
        with patch.object(servers, "stopping", return_value=True), patch.object(servers, "take", return_value=False), \
                patch.object(servers.os, "pread", return_value=b"s"):              # 開いている間に、止め始めた
            self.assertIn("already stopping", self.fill("other", None, None, None))
        self.press("\x1b")
        self.assertEqual(self.config.read_text(), text)
        self.panes.clear()
        self.press("e")
        self.assertIn('Saved server "two/new"', self.fill(None, None, "true", None))      # 止まっていれば、R を案内しない

    def test_saving_unchanged_keeps_the_registration(self):
        raw = json.loads(self.config.read_text())
        commands = [["env", "A=b c", "it's", '"q"', "日本語 の引数", "", "back\\slash", "$HOME", "*", "#x"],
                    ["sh", "-c", "a && b | c > 'd e'; echo \"$X\""], ["sh", "-c", "one\ntwo\tthree"], ["&&"], ["a;b", "(c)"]]
        for i, command in enumerate(commands):
            self.cli("add", "s%d" % i, "--project", "two", "--", *command)
        raw = json.loads(self.config.read_text())
        raw["projects"][0]["servers"][0].update(cwd="sub", note="mine", port=3000)
        raw["projects"][1]["servers"][0]["cwd"] = str(self.home / "one/sub") + "/"
        self.config.write_text(json.dumps(raw))
        self.press("G")
        for _ in range(len(commands) + 2):
            title = self.screen.current().server.title
            self.press("e")
            self.assertIn('Saved server "%s"' % title, self.fill(None, None, None, None))
            self.assertEqual(json.loads(self.config.read_text()), raw, title)
            self.press("k")

    def test_other_keys_while_editing(self):
        self.press("G", "e", "n", "q", "\t")
        self.assertEqual(self.screen.adder["values"][0], "webnq")
        self.press(curses.KEY_DOWN, "\x15", curses.KEY_DOWN, curses.KEY_DOWN, "\t")
        self.assertIn("Set the Project first", self.window.text)
        self.press(curses.KEY_DOWN, curses.KEY_UP)
        self.assertEqual(self.screen.adder["field"], tui.S_COMMAND)
        with patch.object(tui, "take_requests", return_value=[]), patch.object(tui, "notify") as notify:
            self.press(tui.OPEN_KEY)
            notify.assert_called_once_with("Editing a server. Press Esc first")


if __name__ == "__main__":
    unittest.main()
