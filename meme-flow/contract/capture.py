"""meme-workflow(Python)の、CLI と画面の形を採取する。meme-flow の操作感と CLI の形を、これと比べて合わせる。

    python3 meme-flow/contract/capture.py            # 採り直して、この隣の JSON に書く
    python3 meme-flow/contract/capture.py --check    # 書かずに、いまの JSON と同じかを確かめる

基準の commit を一時フォルダに取り出して動かす。HOME、設定、状態の置き場も一時フォルダ。
PATH には git と ps しか置かないので、tmux と製品の CLI は起動しない。利用者の環境変数は渡さない。
"""
import difflib
import functools
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

BASE = "24bcfbc"
HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
SID = "00000000-0000-4000-8000-000000000001"
NONE = "00000000-0000-4000-8000-00000000dead"


def environment(home: Path) -> dict:
    return dict(HOME=str(home), PATH=str(home / "bin"), LANG="en_US.UTF-8", TERM="xterm-256color", COLUMNS="100",
                PYTHONPATH=str(home / "source"), PYTHONDONTWRITEBYTECODE="1", MEME_WORKFLOW_CLAUDE_HOME=str(home / "config"))


def prepare(home: Path) -> None:
    for folder in ("bin", "source", "config/session-notes", "demo/client", "other"):
        (home / folder).mkdir(parents=True)
    for tool in ("git", "ps"):
        os.symlink(shutil.which(tool), home / "bin" / tool)
    packed = subprocess.run(["git", "-C", str(REPO), "archive", BASE, "meme_workflow", "skills", "skill-guides"],
                            capture_output=True, check=True).stdout
    with tarfile.open(fileobj=io.BytesIO(packed)) as tar:
        tar.extractall(home / "source")


# ---------- CLI ----------

def cli(home: Path, part: str) -> list:
    """(引数, 標準入力) を順に動かす。前の結果の ID は {context} のように使う。part ごとに、別のフォルダで動かせる。"""
    kept, out = {}, []

    def run(*args, keep=None, given=""):
        argv = [a.format(**kept) for a in args]
        done = subprocess.run([sys.executable, "-m", "meme_workflow", *argv], input=given, capture_output=True, text=True,
                              env=environment(home), cwd=str(home / "demo"), timeout=60)
        if keep:
            name, path = keep
            value = json.loads(done.stdout)["data"]
            for key in path.split("."):
                value = value[key]
            kept[name] = str(value)
        out.append(dict(args=list(args), stdin=given, exit=done.returncode, stdout=done.stdout, stderr=done.stderr))

    if part != "project":                                      # ほかの組が使う Project
        run("project", "add", str(home / "demo"), "--name", "demo")
        out.clear()
    if part == "project":
        run()                                                     # tmux の外
        run("--help")
        run("unknown")
        run("list")
        run("adopt", "--dry")
        run("adopt")
        run("path", SID)
        run("path", "x")
        run("--json")
        run("project", "--help")
        run("project", "add")
        run("project", "add", str(home / "missing"))
        run("project", "add", str(home / "demo"), "--name", "demo")
        run("project", "add", str(home / "demo"), "--name", "again")
        run("project", "add", str(home / "other"))
        run("project", "list", "--json")
        run("project", "list")
        run("project", "show", "demo", "--json")
        run("project", "show", "missing", "--json")
        run("project", "show", "missing")
        run("project", "show", "--json")
        run("project", "current", "--json")
        run("project", "assign", SID, "other")
        run("project", "assign", SID, "missing")
        run("project", "assign", "x")
        run("project", "clear", SID)
        run("list")
        run("session", "list", "--project", "demo", "--json")
        run("session", "show", NONE, "--json")
        run("session", "handoff", "--title", "t", "--prompt", "p", "--request-id", "r", "--json")
        run("parent", "open", "--project", "demo", "--json")
        run("parent", "open", "--json")
    elif part == "context":
        run("context", "create", "--project", "demo", "--title", "架空の話題", "--task", "7", "--json", keep=("context", "context_id"))
        run("context", "create", "--project", "demo", "--title", " ", "--json")
        run("context", "list", "--project", "demo", "--json")
        run("context", "append", "{context}", "--kind", "feedback", "--text", "架空の訂正", "--json", keep=("entry", "entry_id"))
        run("context", "append", "{context}", "--kind", "feedback", "--stdin", "--supersedes", "{entry}", "--json", given="直した文")
        run("context", "append", "{context}", "--kind", "feedback", "--text", " ", "--json")
        run("context", "append", "{context}", "--kind", "other", "--text", "x", "--json")
        run("context", "show", "{context}", "--json")
        run("context", "history", "{context}", "--after", "1", "--limit", "1", "--json")
        run("context", "history", "{context}", "--limit", "0", "--json")
        run("context", "show", NONE, "--json")
        run("events", "--context", "{context}", "--json")
        run("events", "--context", NONE, "--json")
        run("events", "--context", "{context}", "--after", "-1", "--json")
        run("events", "ack", "--context", "{context}", "--through", "9", "--json")
        run("events", "ack", "--context", "{context}", "--json")
        run("note", "show", "--session", SID, "--json")
        run("note", "show", "--session", SID)
        run("note", "write", "--text", "本文", "--json")
        run("note", "set", "--status", "x", "--json")
        run("worker", "start", "--context", NONE, "--cwd", str(home / "demo"), "--prompt", "p", "--request-id", "r", "--json")
        run("worker", "start", "--json")
        run("worker", "list", "--context", "{context}", "--json")
        for action in ("result", "stop"):
            run("worker", action, NONE, "--json")
        run("worker", "wait", NONE, "--timeout", "0", "--json")
        run("worker", "wait", NONE, "--timeout", "-1", "--json")
        run("worker", "send", NONE, "--prompt", "p", "--request-id", "r", "--json")
    else:
        run("server", "add", "api", "--project", "demo", "--port", "3000", "--json", "--", "node", "x.js", "--json")
        run("server", "add", "api", "--project", "demo", "--json", "--", "node")
        run("server", "add", "bad", "--project", "demo", "--json")
        run("server", "list", "--json")
        for action in ("start", "stop", "restart", "logs"):
            run("server", action, "demo/api", "--json")
        run("server", "start", "--json")
        run("server", "start", "--all", "--json")
        run("server", "remove", "demo/none", "--json")
        run("server", "remove", "demo/api", "--json")
        run("server", "autostart", "x", "--json")
        run("simulator", "create", "架空", "iPhone", "--json")
        run("simulator", "clone", "a", "b", "--json")
        run("report", "--file", "-", "--json", given="結果")
        run("ask", "--file", "-", "--json", given="問い")
        run("skills", "list", "--json")
        run("skills", "get", "missing", "--json")
        run("skills", "install", "--agent", "both", "--dry-run", "--json")
        run("doctor", "--json")
        run("reload", "--json")
        run("reload")
    return out


PARSER = """
import argparse, json, sys
from meme_workflow import cli
found = {}
def walk(parser, path):
    options = []
    for a in parser._actions:
        if isinstance(a, argparse._SubParsersAction):
            for name, child in a.choices.items():
                walk(child, path + [name])
        elif not isinstance(a, argparse._HelpAction):
            options.append(dict(name=(a.option_strings or [a.dest])[0], required=bool(a.required),
                                takes_value=a.nargs != 0, nargs=a.nargs if isinstance(a.nargs, (str, int)) else None,
                                choices=list(a.choices) if a.choices else None,
                                default=a.default if isinstance(a.default, (str, int, bool)) else None))
    if options or not any(isinstance(a, argparse._SubParsersAction) for a in parser._actions):
        found[" ".join(path)] = options
def parse_args(self, args=None, namespace=None):
    walk(self, [])
    print(json.dumps(found))
    raise SystemExit(0)
argparse.ArgumentParser.parse_args = parse_args
cli.workflow_cli(["reload"])
"""


def arguments(home: Path) -> dict:
    done = subprocess.run([sys.executable, "-c", PARSER], capture_output=True, text=True, check=True,
                          env=environment(home), cwd=str(home))
    return json.loads(done.stdout)


# ---------- 画面 ----------

def screens(home: Path) -> dict:
    """画面を、端末の代わりの行の並びへ描かせる。起動・エディタ・tmux は呼ばせない。このプロセスの環境を置き換えてから呼ぶ。"""
    import curses
    import time
    from unittest.mock import Mock, patch
    from meme_workflow import data, servers, sessions, tui, wake

    (home / "config/projects.json").write_text(json.dumps({"version": 1, "projects": [
        dict(name="main", root=str(home / "demo"), description="架空の仕事", default_model="demo", subdirs=["client"]),
        dict(name="other", root=str(home / "other"))]}))

    def busy(screen):
        return screen.work or screen.task or screen.next or screen.held or screen.due

    class Terminal:
        def __init__(self, size):
            self.size, self.screen = size, None

        def getmaxyx(self):
            return self.size

        def erase(self):
            self.lines = [""] * self.size[0]

        def addstr(self, y, x, value, attr):
            line = self.lines[y]
            cells = list(line) + [" "] * max(0, x - data.text_width(line))      # 全角は2桁。左に描いた文の後ろへ足す形だけを使う
            kept, used = [], 0
            for c in cells:
                if used + data.char_width(c) > x:
                    break
                kept.append(c)
                used += data.char_width(c)
            head = "".join(kept) + " " * (x - used)
            rest, used = "", 0
            for c in cells:
                if used >= x + data.text_width(value):
                    rest += c
                used += data.char_width(c)
            self.lines[y] = head + value + rest

        def refresh(self):
            self.text = [line.rstrip() for line in self.lines]

        def timeout(self, ms):
            pass

        def get_wch(self):
            try:
                return next(self.keys)
            except StopIteration:
                if not busy(self.screen):
                    raise
                time.sleep(0.001)
                raise curses.error("no input") from None

    now = int(time.time() * 1000)
    hour = now - 90 * 60 * 1000
    note = "---\ntask: 7\nstatus: 実装\ncwd: %s\n---\n# 目的\n架空の画面を直す\n# いまの状況\n" % (home / "demo")
    note += "".join("%d 行目\n" % i for i in range(1, 40))

    def rows():
        out = [data.Row(SID, "busy", name="架空の画面を直す", cwd=str(home / "demo"), pane="%1", since_ms=hour,
                        purpose="架空の画面を直す", task="7", status="実装", has_note=True, note_text=note,
                        subagents=[data.Subagent("helper", "helper detail", False, 0)]),
               data.Row(SID[:-1] + "2", "idle", name="Review", cwd=str(home / "demo/client"), pane="%2", since_ms=hour)]
        return out + [data.Row(SID[:-2] + "1%d" % i, "ended", name="Old %d" % i, cwd=str(home / "demo")) for i in range(5)]

    # server の状態は tmux から読むので、決まった答えにする
    served = [data.Server("main", "api", ["node", "x.js"], str(home / "demo"), id="s1", port=3000, state="stopped", exit_code=1, since_ms=hour)]

    def frame(size, keys):
        window = Terminal(size)
        panes = [data.TmuxPane("demo", 0, i, "%" + str(i), "claude", str(home / "demo"), False, 80, 24) for i in (1, 2)]
        never = Mock(side_effect=AssertionError("must not start anything"))
        with patch.object(data, "build_rows", side_effect=lambda *a: rows()), patch.object(servers, "shown", return_value=served), \
                patch.object(servers, "start", never), patch.object(servers, "request", never), patch.object(tui, "list_panes", return_value=panes), \
                patch.object(tui, "raw_panes", return_value=panes), patch.object(curses, "color_pair", return_value=0), \
                patch.object(tui, "tmux", return_value=""), patch.object(tui, "tmux_ok", return_value=True), \
                patch.object(tui, "edit_note"), patch.object(tui, "open_window", never), patch.object(wake, "ensure"), \
                patch.object(sessions, "open_parent", side_effect=ValueError("(opens a parent)")):
            screen = window.screen = tui.Screen(window)
            screen.slot = Mock(ui="%0", borrowed="")
            screen.slot.focused.return_value = False
            screen.launch = Mock(return_value="")
            window.keys = iter(keys)
            try:
                screen.run()
            except StopIteration:
                pass
            return dict(size=list(size), keys=[NAMES.get(k, k) for k in keys], level=tui.MODE[screen.level], project=screen.ws,
                        message=screen.message, view=screen.view(), lines=window.text)

    NAMES = {curses.KEY_UP: "Up", curses.KEY_DOWN: "Down", tui.NEXT_KEY: "C-j", tui.PREV_KEY: "C-k", "\n": "Enter", "\x1b": "Esc",
             "\x04": "C-d", "\x15": "C-u"}
    plain = ["j", "k", "g", "G", "J", "K", "\x04", "\x15", "h", "a", "n", "N", "p", "i", "\n", "e", "x", "r", "f", "R", "o", "m",
             "q", "\x1b", curses.KEY_DOWN, curses.KEY_UP, tui.NEXT_KEY, tui.PREV_KEY, "z"]
    at = {"project": [], "session": ["j"], "ended": ["j"] * 3, "server": ["G"], "empty project": ["G", "k", "k"]}
    size = (42, 72)

    def changes(before, key):
        """キーを押した後の、押す前から変わった行だけ。"""
        base, after = frame(size, before)["lines"], frame(size, before + [key])
        after["changed"] = {str(i): line for i, (old, line) in enumerate(zip(base, after.pop("lines"))) if old != line}
        return after
    return dict(
        frames=[frame(s, keys) for s in ((42, 72), (24, 53)) for keys in ([], ["j"], ["G"], ["j", "\n"])] + [frame((8, 20), [])],
        keys={name: [changes(before, key) for key in plain] for name, before in at.items()},
        confirm=[frame(size, ["j", "x", key]) for key in ("y", "n", "j")],
        constants=dict(mode={str(k): v for k, v in tui.MODE.items()}, tick_ms=tui.TICK_MS, moved_ms=tui.MOVED_MS,
                       reload_ticks=tui.RELOAD_TICKS, back_key=tui.BACK_KEY, kept=list(tui.KEPT),
                       list_width={str(w): data.list_width(w) for w in (80, 176, 200, 240, 288, 400)},
                       split_heights={str(h): list(data.split_heights(h)) for h in (5, 10, 20, 37, 100)},
                       help=dict(projects=tui.help_parts(tui.PROJECTS, False, False), sessions=tui.help_parts(tui.SESSIONS, False, False),
                                 server=tui.help_parts(tui.SESSIONS, False, False, server=True), inside=tui.inside_help())))


# ---------- 匿名化 ----------

def scrub(text: str, home: Path, seen: dict) -> str:
    """一時フォルダ、ID、日時、版を、決まった文字に替える。"""
    for path in sorted({str(home), str(home.resolve())}, key=len, reverse=True):
        text = text.replace(path, "<HOME>")
    text = text.replace(sys.executable, "<PYTHON>")
    fixed = (SID[:-2], NONE)

    def known(match):
        if match[0].startswith(fixed):
            return match[0]
        return seen.setdefault(match[0], "<ID%d>" % (len(seen) + 1))
    text = re.sub(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}", known, text)
    return re.sub(r"\d{4}-\d\d-\d\d[ T]\d\d:\d\d:\d\d", "<TIME>", text)


def drawn(home: Path) -> dict:
    """画面の分は、環境を分けた別のプロセスで描く。"""
    code = ("import sys, json; from pathlib import Path; sys.path.insert(0, %r); import capture; "
            "print(json.dumps(capture.screens(Path(%r))))" % (str(HERE), str(home)))
    done = subprocess.run([sys.executable, "-c", code], capture_output=True, text=True, env=environment(home), cwd=str(home))
    if done.returncode:
        raise RuntimeError(done.stderr)
    return json.loads(done.stdout)


JOBS = {"cli-args": arguments, "tui": drawn, **{"cli-" + part: functools.partial(cli, part=part) for part in ("project", "context", "other")}}


def capture(name: str) -> str:
    """1組を、専用の一時フォルダで採る。"""
    with tempfile.TemporaryDirectory() as temp:
        home = Path(temp).resolve() / "home"        # 画面にフォルダの名前が出るので、乱数の付かない名前にする
        prepare(home)
        text = json.dumps(dict(base=BASE, data=JOBS[name](home)), ensure_ascii=False, indent=1, sort_keys=True) + "\n"
        return scrub(text, home, {})


def main() -> int:
    check, wrong = sys.argv[1:] == ["--check"], False
    with ThreadPoolExecutor(len(JOBS)) as pool:          # 組どうしは何も共有しない
        for name, text in zip(JOBS, pool.map(capture, JOBS)):
            path = HERE / (name + ".json")
            if not check:
                path.write_text(text, encoding="utf-8")
                continue
            before = path.read_text(encoding="utf-8") if path.is_file() else ""
            changed = list(difflib.unified_diff(before.splitlines(), text.splitlines(), path.name, "now", lineterm="", n=1))
            wrong = wrong or bool(changed)
            print("\n".join(changed[:40]) if changed else path.name + " ok")
    return 1 if wrong else 0


if __name__ == "__main__":
    raise SystemExit(main())
