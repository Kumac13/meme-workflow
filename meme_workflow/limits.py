"""担当が動かすコマンドの上限。runner の中のスレッドで動き、担当の子プロセスを1秒ごとに見て止める。

- 画面の確認に使った時間を数え、合計が上限に達したら止める。数えるのは、画面の道具と分かった呼び出しが動いている間と、
  画面の道具が続けて呼ばれたときの、合間のモデルの時間。呼び出しの中でテストやビルドだけが動いている間は数えない
- どのコマンドも、背景で動かしたものも、上限の分数で止める
- 止めるのは、この担当のコマンドから生まれたと確かめたプロセスだけ

実行前の拒否は worker_guard.py が行う。こちらは、そこで見落としたもの(スクリプトの中の操作など)と、動いている途中のものを受け持つ。
"""
import contextlib
import json
import os
import re
import shutil
import signal
import subprocess
import tempfile
import threading
import time
from collections import namedtuple
from pathlib import Path

from . import store, view, worker_guard

MINUTES = 5             # 1つのコマンドの上限(分)。projects.json の worker.command_minutes で変えられる
EVERY = 1.0             # プロセスを見る間隔(秒)
GRACE = 2.0             # SIGTERM の後、SIGKILL まで待つ秒数
STOPPED = "\n[meme-workflow] このコマンドを%s止めた(出力はここまで)。%s\n"
LONG = "1つのコマンドは%g分まで。同じものをそのまま流し直さず、範囲を絞るか、ここまでの結果を報告する。"
# 画面を動かすテストは、名前では分からないことがある
INSPECT = worker_guard.INSPECT + "テストは、画面を動かすものを除いて流す。"
# Codex の画面の操作は、コマンドではなく、この MCP サーバーで動く
CONTROL = re.compile(r"/node_repl(?:\s|$)|SkyComputerUse|computer-use")
# 担当が呼んだ meme-workflow が、裏に残すもの
_OURS = re.compile(r"-m meme_workflow\.")

_BROWSER = re.compile(r"/(?:(?! -| /).)*?(?:/ms-playwright/|/puppeteer/|headless_shell|Google Chrome|Chromium|firefox)", re.I)
# 引数の並びを空白で分けるので、空白のある場所に置かれた Xcode でも名前が取れるようにする
_TOOL = re.compile(r"^/.*?/(simctl|devicectl|xcodebuild|xctest|axe)(?=\s|$)")

Process = namedtuple("Process", "pid parent group started args")


def table():
    """動いているプロセス。{pid: Process}"""
    text = subprocess.run(["/bin/ps", "-axwwo", "pid=,ppid=,pgid=,lstart=,args="], capture_output=True, timeout=10,
                          stdin=subprocess.DEVNULL, env={"LC_CTYPE": "UTF-8", "LC_TIME": "C"}).stdout.decode("utf-8", "replace")
    found = {}
    for line in text.splitlines():
        part = line.split(None, 8)
        if len(part) == 9 and part[0].isdigit():
            found[int(part[0])] = Process(int(part[0]), int(part[1]), int(part[2]), " ".join(part[3:8]),
                                          part[8].replace("\\012", "\n").replace("\\011", "\t"))      # ps は改行をこう書く
    return found


def output_file(pid):
    """Claude Code が、コマンドの出力を集めるファイル。分からなければ空。"""
    text = subprocess.run(["/usr/sbin/lsof", "-a", "-p", str(pid), "-d", "1", "-Fn"], capture_output=True, timeout=5,
                          stdin=subprocess.DEVNULL).stdout.decode("utf-8", "replace")
    found = re.search(r"^n(/.*/tasks/[^/\n]+\.output)$", text, re.M)
    return found.group(1) if found else ""


def allowed_minutes(project):
    value = (project.get("worker") or {}).get("command_minutes", MINUTES)
    if type(value) not in (int, float) or not 0 < value <= 24 * 60:
        raise store.Error("invalid", "worker.command_minutes must be a positive number of minutes")
    return value


class Command:
    """担当が動かした1つのコマンドと、そこから生まれたプロセス。"""

    def __init__(self, process, now):
        self.pid, self.since, self.members = process.pid, now, {process.pid: process}
        self.seen = {process.pid: process.started}          # これまでに見た、このコマンドのプロセス
        self.screen = self.live = self.working = False      # 画面の道具か / いま画面の道具が動いているか / テストやビルドが動いているか
        self.devices, self.stopped = [], None

    def counts(self):
        return self.screen and (self.live or not self.working)


class Limits:
    def __init__(self, folder, provider, mode, asked, minutes, pid, cwd="", clock=time.monotonic,
                 processes=table, kill=os.kill, output=output_file, wall=time.time):
        self.folder, self.provider, self.seconds = Path(folder), provider, minutes * 60
        self.pid, self.cwd, self.clock, self.processes, self.kill, self.output = pid, cwd, clock, processes, kill, output
        self.wall = wall
        # first は、最初に画面の道具を使った時刻。since は、画面の道具が終わってモデルに戻った時刻。次の呼び出しを判定する hook が、それからの時間も足す
        self.state = dict(mode=mode, asked=bool(asked), used=0.0, device=None, since=None, first=None)
        self.gap = None                     # 画面の道具が終わってからの、まだ数えていない秒数。画面の確認の続きでなければ None
        self.commands, self.services, self.known = {}, {}, set()
        self.calls = {}                     # 動いている呼び出し。{id: 画面の道具なら Found、そうでなければ None}
        self.shells = set()                 # calls のうち、シェルのコマンド
        self.control = set()                # 動いている、Codex の画面の操作
        self.asked_at = None                # Codex が最後にコマンドを動かしていた時刻
        self.last, self.told, self.lock = clock(), 0, threading.Lock()
        self.save()

    def save(self):
        draft = self.folder / "state.json.new"
        draft.write_text(json.dumps(self.state), encoding="utf-8")
        os.replace(draft, self.folder / "state.json")
        self.written = int(self.state["used"])

    # ---------- 時間 ----------

    def counting(self):
        shown = [c for c in self.commands.values() if c.screen and not c.stopped]
        # 出力の記録では画面の道具だが、プロセスをまだ見ていないもの
        unseen = not shown and any(self.calls.get(id) for id in self.shells)
        # 画像を開く Read は、並べて頼んだテストの終わりを待つことがある。ほかの呼び出しが動いている間は数えない
        unseen = unseen or bool(self.calls) and all(self.calls.values())
        return bool(self.control) or unseen or any(c.counts() for c in shown)

    def advance(self):
        """前に見たときからの時間を、画面の道具が動いていれば足す。動いていなければ、合間の時間として取っておく。"""
        now = self.clock()
        if self.counting():
            self.state["used"] += max(0.0, now - self.last)
        elif self.gap is not None:
            self.gap += max(0.0, now - self.last)
        self.last = now

    def between(self, gap):
        """合間の時間を取り始める(0)か、やめる(None)。"""
        self.gap = gap
        self.state["since"] = None if gap is None else self.wall()
        self.save()

    # ---------- 担当の出力 ----------

    def event(self, event):
        """担当の CLI が出した記録。呼び出しの始まりと終わりを見る。"""
        with self.lock:
            self.advance()
            for id, found in self.started(event):
                self.calls[id] = found if found.screen else None
                if found.screen:
                    self.state["first"] = self.state["first"] or self.wall()
                    self.state["used"] += self.gap or 0.0
                if self.gap is not None:
                    self.between(None)
            if self.shells:
                self.asked_at = self.last
            for id, ran in self.ended(event):
                self.shells.discard(id)
                if id not in self.calls:
                    continue
                found = self.calls.pop(id)
                if found and ran and found.devices:
                    self.uses(found.devices[0])
                if not self.calls and (found or self.gap is not None):
                    self.between(0.0 if found else None)

    def shell(self, id, text):
        self.shells.add(id)
        return id, worker_guard.look(text, self.cwd)

    def started(self, event):
        """始まった呼び出しの (id, 何をするか)。"""
        item, other, screen = event.get("item") or {}, worker_guard.Found(), worker_guard.Found()
        screen.screen = True
        if event.get("type") == "assistant" and not event.get("parent_tool_use_id"):
            for block in (event.get("message") or {}).get("content") or []:
                if isinstance(block, dict) and block.get("type") == "tool_use":
                    given = block.get("input") or {}
                    if block.get("name") == "Bash":
                        yield self.shell(block.get("id"), str(given.get("command") or ""))
                    else:
                        seen = block.get("name") == "Read" and worker_guard.captured(str(given.get("file_path") or ""), self.cwd, self.state)
                        yield block.get("id"), screen if seen else other
        elif event.get("type") == "item.started" and item.get("type") == "command_execution":
            yield self.shell(item.get("id"), view.unwrap(str(item.get("command") or "")))
        elif event.get("type") == "item.started" and item.get("type") == "mcp_tool_call":
            drives = re.search(r"node_repl|computer|browser", str(item.get("server")))
            if drives:
                self.control.add(item.get("id"))
            yield item.get("id"), screen if drives else other
        elif event.get("type") in ("item.started", "item.completed") and item.get("type") in ("file_change", "web_search"):
            if item.get("id") not in self.calls:        # 終わりの記録しか出ないこともある
                yield item.get("id"), other

    def ended(self, event):
        item = event.get("item") or {}
        if event.get("type") == "user" and isinstance((event.get("message") or {}).get("content"), list):
            for block in event["message"]["content"]:
                if isinstance(block, dict) and block.get("type") == "tool_result":
                    yield block.get("tool_use_id"), not block.get("is_error")
        elif event.get("type") == "item.completed":
            self.control.discard(item.get("id"))
            yield item.get("id"), item.get("status") != "declined"

    def uses(self, ids):
        """最初に使ったシミュレーターを覚える。"""
        if not self.state["device"]:
            self.state["device"] = sorted(ids)
            self.save()

    # ---------- プロセス ----------

    def agent(self, rows):
        """担当の CLI 自身。前に付けたコマンドがあれば、その子をたどる。"""
        here = rows.get(self.pid)
        while here and os.path.basename(here.args.split(" ")[0]).partition(".")[0] != self.provider:
            children = [p for p in rows.values() if p.parent == here.pid]
            here = next((p for p in children if re.match(r"(?:\S*/)?%s(?:\.\w+)?(?:\s|$)" % self.provider, p.args)),
                        children[0] if len(children) == 1 else None)
        return here

    def is_command(self, process, now):
        """担当が頼んだコマンドか。CLI が自分のために動かすものと、MCP サーバーは含めない。

        Codex では引数で見分けられないので、コマンドを動かしている間に現れた子だけにする。MCP サーバーはその前からいる。
        """
        if self.provider == "claude":
            return "/shell-snapshots/" in process.args or "__CLAUDE_CODE_DID_NOT_RUN" in process.args
        asked = self.shells or self.asked_at is not None and now - self.asked_at <= 2 * EVERY
        return bool(asked) and not CONTROL.search(process.args) and not re.match(r"\S*codex", process.args)

    def follow(self, rows, now):
        """コマンドと、そこから生まれたプロセスを集め直す。親が先に終わっても、一度見たものは見失わない。"""
        agent = self.agent(rows)
        for process in rows.values() if agent else ():
            if process.parent != agent.pid or (process.pid, process.started) in self.known:
                continue
            self.known.add((process.pid, process.started))
            if self.is_command(process, now):
                self.commands[process.pid] = Command(process, now)
            elif self.provider == "codex":
                self.services[process.pid] = process
        children = {}
        for process in rows.values():
            children.setdefault(process.parent, []).append(process)
        for command in list(self.commands.values()):
            def ours(pid):
                return pid in rows and rows[pid].started == command.seen.get(pid)
            # プロセスグループは、このコマンドのプロセスが作ったものだけ。番号が別のプロセスに使い回されていれば使わない
            groups = {pid for pid in command.seen if pid not in rows or ours(pid)}
            waiting = [p for p in rows.values() if ours(p.pid) or p.group in groups]
            command.members = {}
            while waiting:
                process = waiting.pop()
                if process.pid <= 1 or process.pid in command.members or _OURS.search(process.args) or \
                        agent and process.pid in (agent.pid, self.pid):
                    continue
                command.members[process.pid] = process
                command.seen[process.pid] = process.started
                waiting += children.get(process.pid, [])
            for pid in [pid for pid in command.seen if pid not in rows and pid != command.pid and not any(
                    p.group == pid for p in command.members.values())]:
                del command.seen[pid]
            if not command.members:
                del self.commands[command.pid]

    def classify(self, command, rows):
        """プロセスの引数から、画面の道具と、テストやビルドを見分ける。"""
        found = worker_guard.Found()
        for process in command.members.values():
            if process.pid != command.pid or self.provider == "codex":
                words = _TOOL.sub(r"\1", process.args).split() or [""]
                found.screen = found.screen or bool(_BROWSER.match(process.args))
                if os.path.basename(words[0]) not in ("sh", "bash", "zsh", "fish"):
                    worker_guard.program([w for w in words if w != "xcrun"] or ["xcrun"], found)
        tested = " ".join(p.args for p in command.members.values() if "xcodebuild" in p.args)
        used = set(worker_guard.UDID.findall(tested)).union(*(
            worker_guard.resolve(name) for name in re.findall(r"\bname=([^,]+?)(?=,|\s+-|\s+[a-z]|$)", tested)))
        for process in rows.values() if used else ():           # 画面を動かすテストは、シミュレーターの中で動く
            device = re.search(r"/CoreSimulator/Devices/([0-9A-F-]{36})/.*-Runner\.app/", process.args)
            if device and device.group(1) in used:
                found.screen = True
                found.use(device.group(1))
        command.live, command.working = found.screen, found.work
        command.screen = command.screen or found.screen
        command.devices = found.devices
        return found

    def tick(self):
        """1回分。見て、数えて、止める。"""
        with self.lock:
            rows = self.processes()
            self.advance()
            now = self.last
            fresh = set(self.commands)
            self.follow(rows, now)
            for command in list(self.commands.values()):
                if command.pid not in fresh:
                    # 起動の引数にコマンドの文が残るのは Claude Code だけ。Codex では、始まった順に対応させる
                    text = command.members[command.pid].args if command.pid in command.members else ""
                    command.screen = worker_guard.look(text, self.cwd).screen or (
                        any(self.calls.get(id) for id in self.shells) and not any(c.screen for c in self.commands.values()))
                if command.stopped:
                    self.finish(command, now)
                    continue
                found = self.classify(command, rows)
                reason = self.reason(command, found, now)
                if reason:
                    self.stop(command, reason, now)
                elif found.devices:
                    self.uses(found.devices[0])
            if self.control and (self.state["used"] >= worker_guard.SCREEN or worker_guard.banned(self.state)):
                self.cut_control(rows)
            if int(self.state["used"]) != self.written:
                self.save()

    def reason(self, command, found, now):
        if now - command.since >= self.seconds:
            return LONG % (self.seconds / 60)
        if not command.counts():
            return None
        if worker_guard.banned(self.state):
            return INSPECT
        if self.state["used"] >= worker_guard.SCREEN:
            return worker_guard.USED
        if not self.state["asked"] and worker_guard.wider(found, self.state["device"]):
            return worker_guard.SECOND
        return None

    # ---------- 止める ----------

    def stop(self, command, reason, now):
        command.stopped = now
        self.tell(command, STOPPED % ("" if reason in (INSPECT, worker_guard.SECOND) else "上限で", reason))
        self.signal(command, signal.SIGTERM)

    def finish(self, command, now):
        if now - command.stopped >= GRACE:
            self.signal(command, signal.SIGKILL)

    def signal(self, command, number):
        """members は、直前に見たプロセスの表と、始まった時刻まで一致したものだけ。"""
        for pid in list(command.members):
            with contextlib.suppress(OSError):
                self.kill(pid, number)

    def tell(self, command, text):
        """止めた理由を担当に返す。コマンドの出力に足せなければ、次のコマンドのときに hook が渡す。"""
        path = ""
        with contextlib.suppress(OSError, subprocess.SubprocessError):
            path = self.output(command.pid) if command.pid in command.members else ""
        try:
            if path:
                with os.fdopen(os.open(path, os.O_WRONLY | os.O_APPEND | os.O_NOFOLLOW), "a", encoding="utf-8") as f:
                    f.write(text)
                return
        except OSError:
            pass
        self.told += 1
        (self.folder / ("notice-%03d.txt" % self.told)).write_text(text.strip(), encoding="utf-8")

    def cut_control(self, rows):
        """Codex の画面の操作は、コマンドの hook を通らない。操作を受け持つ、この担当の MCP サーバーを止める。"""
        reason = INSPECT if worker_guard.banned(self.state) else worker_guard.USED
        for pid, old in list(self.services.items()):
            if CONTROL.search(old.args) and pid in rows and rows[pid].started == old.started:
                with contextlib.suppress(OSError):
                    self.kill(pid, signal.SIGTERM)
                del self.services[pid]
        self.control.clear()
        self.told += 1
        (self.folder / ("notice-%03d.txt" % self.told)).write_text(reason, encoding="utf-8")


class Off:
    """上限を用意できなかったとき。担当の作業は、上限なしで続ける。"""

    def event(self, event):
        pass


@contextlib.contextmanager
def folder(dispatch):
    """この試行だけのフォルダ。Codex の担当のサンドボックスから書けない場所に置く。作れなければ None。"""
    base, path = store.state_dir() / "limits", None
    try:
        base.mkdir(mode=0o700, parents=True, exist_ok=True)
        path = tempfile.mkdtemp(prefix=dispatch[:8] + "-", dir=base)
        shutil.copyfile(worker_guard.__file__, os.path.join(path, "guard.py"))
    except OSError:
        pass
    try:
        yield path
    finally:
        if path:
            shutil.rmtree(path, ignore_errors=True)


@contextlib.contextmanager
def watching(path, *args):
    """担当が動いている間、上限を見張る。失敗しても担当は止めない。"""
    done, watched = threading.Event(), None
    if path:
        with contextlib.suppress(Exception):
            watched = Limits(path, *args)

    def loop():
        while not done.wait(EVERY):
            with contextlib.suppress(Exception):
                watched.tick()

    thread = threading.Thread(target=loop, daemon=True)
    if watched:
        thread.start()
    try:
        yield watched or Off()
    finally:
        done.set()
        if watched:
            thread.join(3)
