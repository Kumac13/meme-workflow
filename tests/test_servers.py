"""server の登録、一覧の行、キー、CLI。本物の tmux で動かす流れは tests/e2e/flows/servers.py。"""
import contextlib
import curses
import io
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import threading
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
        self.replace(shells, "processes", return_value={})          # ペインの pid は偽物なので、実際のプロセスを見ない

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


REAL_PANES, REAL_TERMINATE = servers.server_panes, servers.terminate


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


def server(pid, name="api", **values):
    return data.Server("one", name, ["x"], "/", id=name, pid=pid, **dict(dict(state="running"), **values))


class Ports(unittest.TestCase):
    # 10 と 20 が server のペイン。30 は server ではないもの
    TABLE = {10: (1, "t1", "/bin/fish -l -i -c 'npm'"), 11: (10, "t1", "npm"), 12: (11, "t1", "node"),
             20: (1, "t2", "/bin/fish -l -i -c 'job'"), 21: (20, "t2", "job"), 30: (1, "t3", "node")}

    def listening(self, servers_, out="", table=TABLE, **run):
        with patch.object(shells, "processes", return_value=table), \
                patch.object(servers.subprocess, "run", **(run or dict(return_value=Mock(stdout=out, returncode=1)))) as self.run_:
            return servers.listening(servers_)

    def test_ports_of_the_whole_family(self):
        out = "p12\nf9\nn*:3001\nf10\nn[::1]:3000\nf11\nn127.0.0.1:3000\np30\nf5\nn*:3000\nf6\nn*:9999\n"
        self.assertEqual(self.listening([server(10), server(20, "job")], out), {10: [3000, 3001]})
        asked = self.run_.call_args.args[0]
        self.assertEqual(sorted(asked[asked.index("-p") + 1].split(",")), ["10", "11", "12", "20", "21"])
        self.assertIn("-a", asked)                                     # 無いと、-p のもの以外の待ち受けも出る

    def test_nothing_to_look_for(self):
        for found, table in (([], self.TABLE), ([server(10, state="stopped"), server(0)], self.TABLE), ([server(10)], {}),
                             ([server(99)], self.TABLE)):
            self.assertEqual(self.listening(found, "p10\nn*:3000\n", table), {})
            self.run_.assert_not_called()

    def test_lsof_missing_or_too_slow(self):
        for error in (FileNotFoundError("lsof"), subprocess.TimeoutExpired("lsof", 5)):
            self.assertEqual(self.listening([server(10)], side_effect=error), {})
        self.assertEqual(self.listening([server(10)], ""), {})

    @unittest.skipUnless(shutil.which("lsof") or os.path.exists("/usr/sbin/lsof"), "lsof がない")
    def test_real_processes(self):
        """子孫が IPv4 と IPv6 の同じ番号で待ち受ける。無関係なプロセスが待ち受けるものは出ない。"""
        code = ("import socket, time\nfour = socket.create_server(('127.0.0.1', 0))\nport = four.getsockname()[1]\n"
                "six = socket.create_server(('::1', port), family=socket.AF_INET6)\nmore = socket.create_server(('127.0.0.1', 0))\n"
                "print(port, more.getsockname()[1], flush=True)\ntime.sleep(60)")

        def begin(*command):
            process = subprocess.Popen(command, stdout=subprocess.PIPE, text=True, start_new_session=True)
            self.addCleanup(process.stdout.close)
            self.addCleanup(process.wait)
            self.addCleanup(os.killpg, process.pid, 9)
            return process
        mine = begin("/bin/sh", "-c", '"$0" -c "$1"; true', sys.executable, code)
        other = begin(sys.executable, "-c", code)
        quiet = begin("/bin/sh", "-c", "sleep 60; true")
        ports = sorted(map(int, mine.stdout.readline().split()))
        other.stdout.readline()
        self.assertEqual(servers.listening([server(mine.pid), server(quiet.pid, "job")]), {mine.pid: ports})

    def test_old_ports_do_not_stay(self):
        watch, found = servers.PortWatch(), []

        def filled(*args, **values):
            found[:] = [server(*args, **values)]
            watch.fill(found)
            return found[0].ports
        self.assertEqual(filled(10), [])                               # まだ調べていない
        with patch.object(servers, "listening", return_value={10: [3000]}) as look:
            watch.look()
            self.assertEqual(look.call_args.args[0], tuple(found))
        self.assertEqual(filled(10), [3000])
        self.assertEqual(filled(10, state="stopped"), [])
        self.assertEqual(filled(11), [])                               # 起動し直した
        with patch.object(servers.time, "monotonic", return_value=time.monotonic() + servers.PORTS_KEEP):
            self.assertEqual(filled(10), [])                           # 次の結果がなかなか来ない
        with patch.object(servers, "listening", side_effect=RuntimeError):
            watch.look()
        self.assertEqual(filled(10), [])

    def test_ports_give_way_to_state_and_time(self):
        def right(room, **values):
            item = data.Item("server", ("server", "x"), server=server(10, since_ms=(NOW - 7200) * 1000, **values))
            return data.item_parts(item, NOW, room)[1]
        self.assertEqual(right(30), "running  2h")
        self.assertEqual(right(30, ports=[3000]), ":3000  running  2h")
        self.assertEqual(right(None, ports=[3000, 3001]), ":3000,3001  running  2h")
        self.assertEqual((right(18, ports=[3000]), right(17, ports=[3000])), (":3000  running  2h", "running  2h"))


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

    def test_ports(self):
        def row(*keys):
            with patch.object(time, "time", return_value=NOW):
                self.screen.reload()
                return next(line for line in self.press(*keys).splitlines() if "one/api" in line)
        with patch.object(servers, "listening", return_value={70: [3000, 3001]}):
            row()
            self.screen.ports.look()
            self.assertEqual(row(), "   one/api" + " " * 16 + ":3000,3001  running  2h")
            self.window.size = (58, 28)                                # 収まらなければ、ポートだけを省く
            self.assertEqual(row(), "   one/api      running  2h")
            self.window.size = (58, 50)
            self.pane("one/api", pid="71")                             # 起動し直した。次に調べるまでは出さない
            self.assertEqual(row(), "   one/api" + " " * 28 + "running  2h")
            self.assertEqual(self.cli("list")["servers"][0]["ports"], [])
            self.pane("one/api")
            self.assertEqual([s["ports"] for s in self.cli("list")["servers"]], [[3000, 3001], []])
            items = tui.arrange([], [], data.load_projects()[0])[0]    # list と共用。ここでは調べない
            self.assertNotIn(":3000", "".join(map(data.format_item, items)))

    def test_slow_look_does_not_stop_keys(self):
        """ポートを調べ終わらない間も、一覧の読み直しとキー操作は進む。"""
        looking, done = threading.Event(), threading.Event()
        self.addCleanup(done.set)
        with patch.object(servers, "listening", side_effect=lambda _: looking.set() or done.wait(20) or {}):
            self.screen.ports.start()
            self.assertTrue(looking.wait(5))
            begun = time.monotonic()
            self.press("j", "k", "a", "a", "G", "k")
            self.assertLess(time.monotonic() - begun, 2)
            self.assertFalse(done.is_set())
            self.assertRegex(self.window.text, r"one/api +running")
            done.set()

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
        for key in "efmo":
            self.assertIn("Not available on a server", self.press(key))
        self.assertIn("Select a project", self.press("n"))
        self.assertIn("(servers) has no settings", self.press("q", "e"))

    def test_stopping(self):
        self.replace(servers, "stopping", side_effect=lambda server: server.title == "one/api")
        self.press("G", "k")
        self.assertRegex(self.window.text, r"one/api +stopping\n")
        for key in ("x", "r", "R"):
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


if __name__ == "__main__":
    unittest.main()
