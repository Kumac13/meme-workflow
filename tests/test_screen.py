"""iOS の画面の確認。シミュレーター、xcodebuild、axe は動かさず、画面は決めた順に変わる代役で返す。"""
import os
from pathlib import Path
import subprocess
import tempfile
import time
import unittest
from unittest.mock import patch

from meme_workflow import runner, screen
from meme_workflow.store import Error


def page(*labels, disabled=()):
    items = [dict(type="Button", AXLabel=label, enabled=label not in disabled, frame=dict(x=10, y=100 + 50 * i, width=100, height=40))
             for i, label in enumerate(labels)]
    return [dict(type="Application", AXLabel="App", frame=dict(x=0, y=0, width=400, height=800), children=items)]


class Phone:
    """axe の代役。tap した要素の名前で、次に見える画面を順に出す。"""
    def __init__(self, first, after):
        self.queue, self.after, self.log = [first], after, []
        self.unsure = False

    def __call__(self, name, *args):
        if name in ("describe-ui", "screenshot"):
            now = self.queue.pop(0) if len(self.queue) > 1 else self.queue[0]
            return now if name == "describe-ui" else Path(args[1]).write_text(repr(now))
        self.log.append((name, *args))
        if name == "tap":
            hit = next(n["AXLabel"] for n in self.queue[0][0]["children"] if n["frame"]["y"] + 20 == float(args[3]))
            self.queue = list(self.after.get(hit, self.queue))
            if self.unsure:
                raise Error("screen_failed", "axe: Input stopped. Some input may have been sent. Read the screen before trying again.")


class Steps(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.out = Path(temp.name)
        for name, value in (("WAIT", 0.2), ("REACT", 0.2), ("CALM", 0), ("Pixels", lambda: lambda a, b: a == b)):
            change = patch.object(screen, name, value)
            change.start()
            self.addCleanup(change.stop)

    def run_steps(self, phone, text):
        run = screen.Run(phone, "UDID", "app", self.out)
        return run.steps(screen.parse(text)), "\n".join(run.lines)

    def test_waits_for_the_next_screen_without_a_fixed_delay(self):
        # Next は前の画面にもある。画面が変わる前に押すと、同じ画面で2回押してしまう
        old, moving, new = page("Next"), page("Next", "Loading"), page("Title", "Next", "Done")
        phone = Phone(old, {"Next": [old, old, moving, new]})
        ok, text = self.run_steps(phone, "tap Next\ntap Done\nshot end")
        self.assertTrue(ok, text)
        self.assertEqual([a[4] for a in phone.log], ["120", "220"])
        self.assertIn("Title | Next | Done", text)

    def test_failure_returns_the_screen_the_reason_and_what_was_not_run(self):
        ok, text = self.run_steps(Phone(page("Home", "Send", disabled=["Send"]), {}), "tap Send\nshot a\nshot b")
        self.assertFalse(ok)
        for part in ("line 1: tap Send", "disabled: Send", "Home | Send (disabled)", "not run: 2 steps"):
            self.assertIn(part, text)
        self.assertTrue((self.out / "failed.png").exists())
        self.assertEqual((self.out / "rest.txt").read_text(), "tap Send\nshot a\nshot b\n")
        self.assertIn("not on the screen", self.run_steps(Phone(page("Home"), {}), "wait Missing 0.1")[1])

    def test_input_of_unknown_outcome_is_judged_by_the_screen_and_never_sent_twice(self):
        for after, expected in ((dict(Go=[page("Done")]), True), ({}, False)):
            phone = Phone(page("Go"), after)
            phone.unsure = True
            self.assertEqual((self.run_steps(phone, "tap Go")[0], len(phone.log)), (expected, 1))

    def test_of_two_with_the_same_name_the_one_in_front_is_tapped(self):
        # 裏に隠れたメニューと、透けたタブバー。どちらを調べても、間にある写真だと返る
        phone = Phone(page("List", "Photo", "List"), {})
        look, photo = phone.__call__, dict(AXLabel="Photo", frame=dict(x=0, y=0, width=300, height=300))
        self.run_steps(lambda name, *args: photo if "--point" in args else look(name, *args), "tap List")
        self.assertEqual(phone.log[0][4], "220")

    def test_every_mistake_is_reported_before_anything_runs(self):
        with self.assertRaises(ValueError) as e:
            screen.parse('tap two words\nfly\nshot a/b\nwait x soon')
        for number in range(1, 5):
            self.assertIn("line %d:" % number, str(e.exception))


class Reuse(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.home = Path(temp.name).resolve()

    def test_builds_again_only_when_a_source_changed(self):
        project = self.home / "ios/Demo.xcodeproj"
        project.mkdir(parents=True)
        (project.parent / "Local.xcconfig").write_text("A = 1")
        built = []

        def call(*args, **kwargs):
            if args[:2] == ("xcodebuild", "build"):
                built.append(args)
                (Path(args[args.index("-derivedDataPath") + 1]) / "Build/Products/Debug-iphonesimulator/Demo.app").mkdir(parents=True, exist_ok=True)
            return subprocess.CompletedProcess(args, args[0] == "git", "", "")
        with patch.object(screen, "call", call):
            results = [screen.build(project, "Demo", self.home / "builds")[1] for _ in range(2)]
            (project.parent / "Local.xcconfig").write_text("A = 22")
            results.append(screen.build(project, "Demo", self.home / "builds")[1])
        self.assertEqual((results, len(built)), ([True, False, True], 2))

    def simulators(self, *items):
        change = patch.object(screen, "devices", side_effect=lambda: [dict(d, version=(27, 0), deviceTypeIdentifier="SimDeviceType.iPhone") for d in items])
        change.start()
        self.addCleanup(change.stop)

    def chosen(self, wanted=None, running=""):
        def call(*args, **kwargs):
            return subprocess.CompletedProcess(args, 0, running if args[0] == "ps" else "1", "")
        with patch.object(screen, "call", call), screen.device(wanted, self.home) as d:
            return d["udid"]

    def test_leaves_the_simulators_of_others_alone(self):
        mine = dict(udid="udid-M", name="iPhone 17e", booted=True, boot="10:00")
        person = dict(udid="udid-P", name="iPhone 17", booted=True, boot="11:00")
        off = dict(udid="udid-O", name="iPhone Air", booted=False, boot="09:00")
        other = dict(udid="udid-S", name="iPhone 17 [mw:dispatch:1]", booted=False, boot="12:00")
        self.simulators(person, other, off, mine)
        self.assertEqual(self.chosen(), "udid-O")                        # M もまだ、この道具が起動したと分かっていない
        screen.note(self.home, mine, booted="10:00", owner=screen.owner())
        self.assertEqual(self.chosen(), "udid-M")
        self.assertEqual(self.chosen(running="xcodebuild test -destination platform=iOS Simulator,name=iPhone 17e -quiet\n"), "udid-O")
        self.assertEqual(self.chosen("iPhone 17"), "udid-P")             # 名指しなら、人が起動したものも使う
        mine["boot"] = "13:00"                              # 人が起動し直した
        self.assertEqual(self.chosen(), "udid-O")
        off["booted"] = True
        with self.assertRaises(Error) as e:
            self.chosen()
        self.assertEqual(e.exception.code, "not_found")

    def test_a_screen_another_worker_may_go_on_from_is_kept(self):
        mine = dict(udid="udid-M", name="iPhone 17e", booted=True, boot="10:00")
        self.simulators(mine, dict(udid="udid-O", name="iPhone Air", booted=False, boot=None))
        for used, expected in ((time.time(), "udid-O"), (time.time() - screen.KEEP - 1, "udid-M")):
            screen.note(self.home, mine, booted="10:00", owner="another", used=used)
            self.assertEqual(self.chosen(), expected)

    def test_restarts_a_slowed_simulator_only_if_it_started_it(self):
        d, calls = dict(udid="A", name="iPhone", booted=True, boot="1"), []
        self.simulators(d)

        def call(*args, **kwargs):
            calls.append(args[2])
            return subprocess.CompletedProcess(args, 0, "", "")
        with patch.object(screen, "call", call):
            for booted, renew, expected in ((True, True, []),                           # 人が起動したもの
                                            (False, True, ["boot", "bootstatus"]),
                                            (True, True, ["shutdown", "boot", "bootstatus"]),
                                            (True, False, [])):                         # いまの画面から続ける
                calls.clear()
                d["booted"] = booted
                screen.boot(dict(d), self.home, renew)
                self.assertEqual(calls, expected)
                d["booted"] = True
                screen.note(self.home, d, input=0.9)


class Wrapper(unittest.TestCase):
    """担当の PATH の先頭に置く axe。本物の代わりに、受け取った引数を出すだけのファイルを後ろに置く。"""
    def test_operations_are_refused_outside_screen(self):
        with tempfile.TemporaryDirectory() as folder:
            real = Path(folder) / "axe"

            def run(*args, **env):
                path = os.pathsep.join((runner.BIN, folder, "/usr/bin", "/bin"))
                return subprocess.run(["axe", *args], capture_output=True, text=True, timeout=10, env=dict(env, PATH=path))
            self.assertEqual((run("tap").returncode, run("tap").stderr), (127, "axe: command not found\n"))
            with patch.dict(os.environ, PATH=runner.BIN), self.assertRaises(Error):
                screen.real_axe()                                   # 包みだけでは、入っているとは見ない
            real.write_text('#!/bin/sh\necho "real $*"; exit 3\n')
            real.chmod(0o700)
            refused = run("tap", "--label", "OK")
            self.assertEqual((refused.returncode, refused.stdout), (1, ""))
            self.assertIn("meme-workflow screen --project", refused.stderr)
            for args, env in ((["tap", "a b"], dict(MEME_WORKFLOW_SCREEN="1")), (["tap", "--help"], {}), (["list-simulators"], {})):
                done = run(*args, **env)
                self.assertEqual((done.returncode, done.stdout), (3, "real %s\n" % " ".join(args)))
            with patch.dict(os.environ, PATH=os.pathsep.join((runner.BIN, folder))):
                self.assertEqual(screen.real_axe(), str(real))
