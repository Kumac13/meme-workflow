"""iOS の画面の確認を、1回の呼び出しで最後まで行う。

手順を1行に1つ書いて渡すと、シミュレーターの起動、build、導入、操作、撮影をまとめて行い、画面の文字と1枚にまとめた画像を返す。
  - 起動済みのシミュレーターと、ソースが同じなら build 済みのアプリを使い回す。起動と build は同時に進める
  - 操作は、起動したままの `axe serve` に送る。操作ごとにプロセスを起動しない
  - 決め打ちでは待たない。操作の後は画面が変わって落ち着くまで、要素は出るまで待つ。出なければ、その時の画面と理由を返して止まる
"""
import concurrent.futures
import contextlib
import fcntl
import filecmp
import hashlib
import json
import operator
import os
from pathlib import Path
import plistlib
import re
import select
import shlex
import shutil
import subprocess
import sys
import tempfile
import time

from . import store
from .store import Error

STEPS = """steps (one per line; # starts a comment):
  launch [ARG...]        start the app again with these arguments
  tap TEXT | X,Y         tap an element, after it appears and stops moving
  hold TEXT | X,Y        long press
  type TEXT              type into the focused field (any language)
  clear                  empty the focused field
  wait TEXT [SECONDS]    wait until the text is on the screen (default 5)
  gone TEXT [SECONDS]    wait until the text is no longer on the screen (default 5)
  scroll up|down [N]     move the content N times
  find TEXT              scroll down, then up, until the text is on the screen
  pull                   pull down to refresh
  shot NAME              save NAME.png, add it to the sheet, and print the text on the screen
  show                   print every element with its position
  ui OPTION VALUE        xcrun simctl ui (appearance, content_size, ...); restored at the end
  axe ARG...             any other axe input, such as: axe gesture pinch --scale 2
  sh COMMAND             run a shell command; UDID, APP_ID and OUT are set
TEXT is an exact label, value or identifier, or else a part of one. Quote it when it has spaces.
When several match, the one that is not covered is used; add #2 for the second in the order of show. Without launch, the steps continue from the current screen.
"""
WAIT = 5.0          # 要素が出るまで待つ秒数
REACT = 0.7         # 操作の後、画面が変わり始めるまで待つ秒数。変わらない操作もあるので、過ぎたら次へ進む
STILL = 1.5         # 画像が止まるのを待つ上限。回り続ける印や点滅するカーソルがあるときは、要素の位置で見分ける
CALM = 0.12         # 見て分かる動きがこの秒数無ければ、画面は止まっている
QUIET = 0.35        # 要素がこの秒数動かなければ、次の操作へ進む。画面の切り替えの間は、押しても届かない
SLOW = 0.15         # 操作1回がこの秒数を超えたら、次の確認の前に起動し直す。遅いまま流すより、起動の9秒の方が短い
COMMAND = 30        # simctl や sh の1つの上限
BOOT = 180
BUILD = 1800
FOUND = 80          # 画面の文字を返す数の上限
PLAIN = ("StaticText", "Group", "GenericElement", "Image", "Heading")     # 押すためのものではない種類
KEEP = 600          # ほかの担当が使った端末を、止まった所から続けるために空けておく秒数
SKIP = {".git", ".build", ".swiftpm", "build", "DerivedData", "node_modules", "xcuserdata", ".claude", ".DS_Store"}


def register(groups):
    import argparse
    p = groups.add_parser("screen", allow_abbrev=False, epilog=STEPS, formatter_class=argparse.RawDescriptionHelpFormatter,
                          help="run one iOS screen check: boot, build, operate and capture in a single call")
    p.add_argument("--file", required=True, help="steps to run; - reads standard input")
    p.add_argument("--project", help="an .xcodeproj or .xcworkspace to build when its source changed")
    p.add_argument("--scheme", help="the scheme to build (default: the name of the project)")
    p.add_argument("--app", help="a built .app for the simulator, instead of --project")
    p.add_argument("--device", help="simulator name or UDID (default: one that this command booted, or one that is shut down)")
    p.add_argument("--fresh", action="store_true", help="remove the app and its data before installing")
    p.add_argument("--out", help="folder for the images (default: a new temporary folder)")


# --- 手順

def parse(text):
    """[(行番号, 元の行, 名前, 引数)]。動かす前に、書き間違いを全部見つける。"""
    counts = dict(launch=(0, 99), tap=(1, 1), hold=(1, 1), type=(1, 1), clear=(0, 0), wait=(1, 2), gone=(1, 2),
                  scroll=(1, 2), find=(1, 1), pull=(0, 0), shot=(1, 1), show=(0, 0), ui=(2, 2), axe=(1, 99), sh=(1, 1))
    steps, bad = [], []
    for number, line in enumerate(text.splitlines(), 1):
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        name, _, rest = line.partition(" ")
        try:
            args = [rest.strip()] if name == "sh" and rest.strip() else shlex.split(rest)
            low, high = counts[name]
            if not low <= len(args) <= high:
                raise ValueError("wrong number of arguments (quote text that has spaces)")
            if name in ("wait", "gone") and len(args) == 2:
                args[1] = float(args[1])
            if name == "scroll":
                if args[0] not in ("up", "down"):
                    raise ValueError("use up or down")
                args[1:] = [int(a) for a in args[1:]]
            if name == "shot" and not re.fullmatch(r"[\w.-]+", args[0]):
                raise ValueError("use letters, digits, - and _ in the name")
        except KeyError:
            bad.append("line %d: unknown step: %s" % (number, name))
        except ValueError as e:
            bad.append("line %d: %s: %s" % (number, line, e))
        else:
            steps.append((number, line, name, args))
    if bad or not steps:
        raise ValueError("\n".join(bad or ["no steps"]) + "\n" + STEPS)
    return steps


def elements(tree):
    """画面の中にある、文字か識別子を持つ要素。"""
    found, screen = [], None

    def walk(node):
        nonlocal screen
        f = node.get("frame") or {}
        box = tuple(round(f.get(k) or 0) for k in ("x", "y", "width", "height"))
        if screen is None and box[2] and box[3]:
            screen = box
        x, y = box[0] + box[2] / 2, box[1] + box[3] / 2
        words = [str(node.get(k) or "") for k in ("AXLabel", "AXValue", "AXUniqueId")]
        if any(words) and screen and node.get("type") != "Application" and box[2] and box[3] \
                and screen[0] <= x < screen[0] + screen[2] and screen[1] <= y < screen[1] + screen[3]:
            found.append(dict(label=words[0], value=words[1], id=words[2], type=str(node.get("type") or ""),
                              enabled=node.get("enabled") is not False, box=box, at=(x, y)))
        for child in node.get("children") or []:
            walk(child)
    for node in tree if isinstance(tree, list) else [tree]:
        walk(node)
    return found


def matches(found, text):
    """text に当たる要素。完全に同じものがあればそれだけ、無ければ一部に含むもの。押せるものを先にする。#2 は、show の順の2番目だけ。"""
    text, nth = (m.group(1), int(m.group(2))) if (m := re.fullmatch(r"(.+)#(\d+)", text)) else (text, 0)
    keys = ("label", "value", "id")
    hits = [e for e in found if text in (e[k] for k in keys)] or [e for e in found if any(text in e[k] for k in keys)]
    if nth:
        return hits[nth - 1:nth]
    return sorted(hits, key=lambda e: e["type"] in PLAIN)


def words(found):
    """画面の文字を、上から順に、重なりを除いて並べる。"""
    out = []
    for e in found:
        if "scroll bar" in e["label"]:
            continue
        text = e["label"] or e["value"] or e["id"]
        if e["value"] and e["value"] != text:
            text += "=" + e["value"]
        text = text.replace("\n", " ")[:120] + ("" if e["enabled"] else " (disabled)")
        if text not in out:
            out.append(text)
    return " | ".join(out[:FOUND]) + (" | ... %d more" % (len(out) - FOUND) if len(out) > FOUND else "")


# --- シミュレーター

def call(*args, timeout=COMMAND, ok=False, **kwargs):
    try:
        r = subprocess.run(args, stdin=None if "input" in kwargs else subprocess.DEVNULL, stdout=subprocess.PIPE,
                           stderr=subprocess.STDOUT, text=True, errors="replace", timeout=timeout, **kwargs)
    except subprocess.TimeoutExpired:
        raise Error("screen_failed", "no answer in %ds: %s" % (timeout, shlex.join(args)[:200]))
    if r.returncode and not ok:
        raise Error("screen_failed", "%s\n%s" % (shlex.join(args)[:200], r.stdout.strip()[-3000:]))
    return r


def simctl(*args, **kwargs):
    return call("xcrun", "simctl", *args, **kwargs).stdout.strip()


def devices():
    r = subprocess.run(["xcrun", "simctl", "list", "devices", "available", "-j"], stdout=subprocess.PIPE, timeout=COMMAND, check=True)
    # 起動するたびに、その端末の launchd_sim が新しく始まる。始まった時刻と PID で、どの起動かを見分ける
    lines = call("ps", "-axww", "-o", "lstart=,pid=,command=").stdout.splitlines()
    started = [m.groups() for m in (re.match(r"(.{24,}?\d) +launchd_sim (.*)", line) for line in lines) if m]
    for runtime, items in json.loads(r.stdout)["devices"].items():
        m = re.search(r"\.iOS-(\d+)-(\d+)", runtime)
        for d in items if m else ():
            boot = next((when for when, path in started if d["udid"] in path), None)
            yield dict(d, version=(int(m[1]), int(m[2])), booted=d["state"] != "Shutdown", boot=boot)


def recall(folder, d):
    """この道具がその端末に残した覚え書き。その後に人が起動し直していれば、この道具が起動したものとは見ない。"""
    try:
        past = json.loads((folder / (d["udid"] + ".json")).read_text())
    except (OSError, ValueError):
        return {}
    return dict(past, ours=d["booted"] and bool(d["boot"]) and past.get("booted") == d["boot"])


def note(folder, d, **values):
    """覚え書きに書き足す。"""
    past = recall(folder, d)
    past.pop("ours", None)
    (folder / (d["udid"] + ".json")).write_text(json.dumps(dict(past, **values)))


def owner():
    return os.getenv("MEME_WORKFLOW_DISPATCH") or os.getenv("CLAUDE_CODE_SESSION_ID") or ""


def rank(d, past):
    """名指しが無いときに選ぶ順。小さいほど先。None は選ばない。"""
    if past.get("ours") and past.get("owner") == owner() and "iPhone" in d["deviceTypeIdentifier"]:
        return 0
    if not d["name"].startswith("iPhone") or "[mw:" in d["name"]:       # 別の名前のものは、誰かが目的を決めて作ったもの
        return None
    if d["booted"] and not past.get("ours"):
        return None                                             # 人が起動したもの。操作の途中かもしれない
    # ほかの担当が使ったばかりなら、止まった所から続けるかもしれないので後に回す
    return 2 if not d["booted"] else 3 if time.time() - past.get("used", 0) < KEEP else 1


@contextlib.contextmanager
def device(wanted, folder):
    """使うシミュレーターを1つ選び、終わるまで押さえる。xcodebuild や、ほかの確認が使っているものは選ばない。

    名指しが無ければ、この道具が起動したものか、止まっているものだけを使う。
    """
    found = list(devices())
    if wanted:
        found = [d for d in found if wanted in (d["udid"], d["name"])]
        order = {d["udid"]: not d["booted"] for d in found}
    else:
        order = {d["udid"]: rank(d, recall(folder, d)) for d in found}
        found = [d for d in found if order[d["udid"]] is not None]
    if not found:
        raise Error("not_found", "no such simulator: %s" % wanted if wanted else
                    "no iPhone simulator is free: the booted ones were started by someone else; name one with --device to use it")
    # 作って初めての起動は、2分ほどかかることがあるので、前に起動したことのあるものを先にする
    found.sort(key=lambda d: (bool(d.get("lastUsedAt")), d["version"], d.get("lastUsedAt") or ""), reverse=True)
    found.sort(key=lambda d: order[d["udid"]])
    # 呼び出し元のシェルの引数にも xcodebuild や UDID が入るので、xcodebuild 本体の引数だけを見る
    pids = call("pgrep", "-x", "xcodebuild", ok=True).stdout.split()
    running = call("ps", "-ww", "-o", "command=", "-p", ",".join(pids), ok=True).stdout.splitlines() if pids else []
    folder.mkdir(parents=True, exist_ok=True)
    for d in found:
        named = re.compile(r"name=%s(,|\s+-|\s*$)" % re.escape(d["name"]))
        if any(d["udid"] in line or named.search(line) for line in running):
            continue
        with open(folder / (d["udid"] + ".lock"), "w") as lock:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                continue
            yield d
            return
    raise Error("busy", "in use by xcodebuild or another check: %s" % ", ".join(sorted({d["name"] for d in found})), True)


def boot(d, folder, renew):
    """起動して待つ。前の確認で操作への反応が遅くなっていたら、起動し直す。

    シミュレーターは使い続けると描画が遅くなり、1回の操作が0.05秒から1秒まで延びる。起動し直すと戻る。
    止めるのは、この道具が起動したものだけ。renew は、いまの画面から続ける確認では偽。
    """
    past = recall(folder, d)
    if renew and past.get("ours") and past.get("input", 0) > SLOW:
        call("xcrun", "simctl", "shutdown", d["udid"], ok=True)
        d["booted"] = False
    if not d["booted"]:
        started = call("xcrun", "simctl", "boot", d["udid"], ok=True)     # 同時に誰かが起動していても、次で確かめる
        call("xcrun", "simctl", "bootstatus", d["udid"], timeout=BOOT)
        now = next(x for x in devices() if x["udid"] == d["udid"])
        note(folder, now, booted=None if started.returncode else now["boot"], input=0)


# --- build

def fingerprint(project):
    """build の結果を変えうるものの印。Project のフォルダは無視ファイルも含めて見て、外は git の状態で見る。"""
    h = hashlib.sha256()
    for folder, names, files in os.walk(project.parent):
        names[:] = sorted(n for n in names if n not in SKIP)
        for name in sorted(set(files) - SKIP):
            path = os.path.join(folder, name)
            with contextlib.suppress(FileNotFoundError):
                s = os.stat(path)
                h.update(("%s\0%d\0%d\n" % (path, s.st_size, s.st_mtime_ns)).encode())
    git = ["git", "-C", str(project.parent)]
    top = call(*git, "rev-parse", "--show-toplevel", ok=True)
    if not top.returncode:
        root = top.stdout.strip()
        h.update(call(*git, "rev-parse", "HEAD", ok=True).stdout.encode())
        h.update(call("git", "-C", root, "diff", "HEAD", "--no-ext-diff", "--binary", ok=True).stdout.encode())
        for name in call("git", "-C", root, "ls-files", "-o", "--exclude-standard", "-z").stdout.split("\0"):
            with contextlib.suppress(OSError):
                s = os.stat(os.path.join(root, name))
                h.update(("%s\0%d\0%d\n" % (name, s.st_size, s.st_mtime_ns)).encode())
    h.update(call("xcodebuild", "-version").stdout.encode())
    return h.hexdigest()


def prune(folder):
    """元の Project が無くなった build を消す。担当の worktree は自動で消えるので、残すとたまり続ける。"""
    for source in folder.glob("*/source"):
        if not Path(source.read_text()).exists():
            shutil.rmtree(source.parent, ignore_errors=True)


def build(project, scheme, folder):
    """(アプリ, build したか)。同じソースから作ったものがあれば、それを返す。"""
    prune(folder)
    here = folder / hashlib.sha256(("%s\0%s" % (project, scheme)).encode()).hexdigest()[:16]
    here.mkdir(parents=True, exist_ok=True)
    (here / "source").write_text(str(project))
    stamp = here / "built.json"
    with open(here / "lock", "w") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        mark = fingerprint(project)
        with contextlib.suppress(OSError, ValueError, KeyError):
            done = json.loads(stamp.read_text())
            if done["mark"] == mark and Path(done["app"]).is_dir():
                return Path(done["app"]), False
        stamp.unlink(missing_ok=True)
        r = call("xcodebuild", "build", "-workspace" if project.suffix == ".xcworkspace" else "-project", str(project),
                 "-scheme", scheme, "-configuration", "Debug", "-destination", "generic/platform=iOS Simulator",
                 "-derivedDataPath", str(here / "data"), "ONLY_ACTIVE_ARCH=YES", "ARCHS=" + os.uname().machine,
                 "COMPILER_INDEX_STORE_ENABLE=NO", timeout=BUILD, ok=True, cwd=project.parent)
        (here / "build.log").write_text(r.stdout)
        if r.returncode:
            errors = list(dict.fromkeys(line for line in r.stdout.splitlines() if "error:" in line))
            raise Error("screen_failed", "build failed (%s)\n%s" % (here / "build.log", "\n".join(errors[:20]) or r.stdout[-2000:]))
        apps = sorted((here / "data/Build/Products").glob("*-iphonesimulator/*.app"), key=lambda p: p.stat().st_mtime)
        if not apps:
            raise Error("screen_failed", "the scheme %s built no app (%s)" % (scheme, here / "build.log"))
        app = next((a for a in apps if a.stem == scheme), apps[-1])
        stamp.write_text(json.dumps(dict(mark=mark, app=str(app))))
        return app, True


def same(a, b):
    """2つのアプリの中身が同じか。"""
    def files(top):
        return {str(p.relative_to(top)) for p in top.rglob("*") if p.is_file()}
    names = files(a)
    return names == files(b) and not any(filecmp.cmpfiles(a, b, names, shallow=False)[1:])


def install(udid, app, bundle, fresh):
    """入れ直したら真。同じものが入っていれば、そのまま使う。"""
    if fresh:
        call("xcrun", "simctl", "uninstall", udid, bundle, ok=True)
    else:
        r = call("xcrun", "simctl", "get_app_container", udid, bundle, "app", ok=True)
        if not r.returncode and same(app, Path(r.stdout.strip())):
            return False
    simctl("install", udid, str(app), timeout=120)
    return True


# --- 操作

class Pixels:
    """2枚の画像が、見て分かるほど違うか。

    ばねの動きや光の消え際は、目に見えない差のまま0.5秒ほど続く。1画素も変わらなくなるのを待つと、その分だけ遅い。
    標準ライブラリでは PNG を速く読めないので、macOS の CoreGraphics で小さく描き直して比べる。
    """
    WIDTH, LIMIT = 180, 4                                       # 比べるときの幅と、同じと見なす差(255段階)

    def __init__(self):
        import ctypes as c
        self.c, pointer, size = c, c.c_void_p, c.c_size_t

        class Rect(c.Structure):
            _fields_ = [(name, c.c_double) for name in ("x", "y", "width", "height")]
        self.Rect = Rect
        for library, functions in (
                ("CoreFoundation", dict(CFDataCreate=(pointer, pointer, c.c_char_p, c.c_long), CFRelease=(None, pointer))),
                ("ImageIO", dict(CGImageSourceCreateWithData=(pointer, pointer, pointer),
                                 CGImageSourceCreateImageAtIndex=(pointer, pointer, size, pointer))),
                ("CoreGraphics", dict(CGImageGetWidth=(size, pointer), CGImageGetHeight=(size, pointer),
                                      CGColorSpaceCreateDeviceRGB=(pointer,), CGContextDrawImage=(None, pointer, Rect, pointer),
                                      CGBitmapContextCreate=(pointer, pointer, size, size, size, size, pointer, c.c_uint32)))):
            loaded = c.CDLL("/System/Library/Frameworks/%s.framework/%s" % (library, library))
            for name, (result, *arguments) in functions.items():
                function = getattr(loaded, name)
                function.restype, function.argtypes = result, arguments
                setattr(self, name, function)
        self.colors = self.CGColorSpaceCreateDeviceRGB()
        self.last = {}

    def small(self, png):
        if png not in self.last:
            data = self.CFDataCreate(None, png, len(png))
            source = self.CGImageSourceCreateWithData(data, None)
            image = self.CGImageSourceCreateImageAtIndex(source, 0, None)
            w = self.WIDTH
            h = self.CGImageGetHeight(image) * w // self.CGImageGetWidth(image)
            pixels = self.c.create_string_buffer(w * h * 4)
            context = self.CGBitmapContextCreate(pixels, w, h, 8, w * 4, self.colors, 5)     # 5 は RGB と、使わない1バイト
            self.CGContextDrawImage(context, self.Rect(0, 0, w, h), image)
            for item in (context, image, source, data):
                self.CFRelease(item)
            if len(self.last) > 3:
                self.last.pop(next(iter(self.last)))
            self.last[png] = pixels.raw
        return self.last[png]

    def __call__(self, a, b):
        if a == b:
            return True
        a, b = self.small(a), self.small(b)
        return len(a) == len(b) and max(map(abs, map(operator.sub, a, b))) <= self.LIMIT


def real_axe():
    """本物の axe。担当の PATH の先頭には、直接の操作を断る bin/axe がある。"""
    own = Path(__file__).resolve().parent / "bin"
    found = shutil.which("axe", path=os.pathsep.join(d for d in os.get_exec_path() if Path(d).resolve() != own))
    if not found:
        raise Error("unavailable", "axe is not installed (brew install cameroncooke/axe/axe)")
    return found


class Axe:
    """1台のシミュレーターにつないだままの axe。1行送ると、結果の JSON が1行返る。"""
    def __init__(self, udid):
        self.process = subprocess.Popen([real_axe(), "serve", "--udid", udid], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                        stderr=subprocess.DEVNULL)
        self.rest = b""
        self.read()                                             # つながったことを知らせる行

    def read(self, timeout=COMMAND):
        end = time.monotonic() + timeout
        while b"\n" not in self.rest:
            left = end - time.monotonic()
            if left <= 0 or not select.select([self.process.stdout], [], [], left)[0]:
                raise Error("screen_failed", "axe did not answer in %ds" % timeout)
            data = os.read(self.process.stdout.fileno(), 1 << 20)
            if not data:
                raise Error("screen_failed", "axe stopped; is the simulator still booted?")
            self.rest += data
        line, _, self.rest = self.rest.partition(b"\n")
        return json.loads(line)

    def __call__(self, *args):
        self.process.stdin.write((shlex.join(str(a) for a in args) + "\n").encode())
        self.process.stdin.flush()
        answer = self.read()
        if answer.get("error"):
            error = answer["error"]
            raise Error("screen_failed", "axe: " + str(error.get("message") if isinstance(error, dict) else error))
        data = answer.get("data")
        return data.get("result", data) if isinstance(data, dict) else data

    def close(self):
        self.process.kill()
        self.process.wait()
        self.process.stdin.close()
        self.process.stdout.close()


class Run:
    def __init__(self, axe, udid, bundle, out):
        self.axe, self.udid, self.bundle, self.out = axe, udid, bundle, out
        self.pid = self.before = self.size = self.steady = None
        self.alike = Pixels()
        self.shots, self.ui, self.styles, self.lines, self.inputs = [], {}, {}, [], []

    def look(self):
        if self.pid:
            try:
                os.kill(self.pid, 0)                            # シミュレーターのアプリは、この Mac のプロセス
            except ProcessLookupError:
                self.pid = None
                raise Error("screen_failed", "the app stopped (crash?); see ~/Library/Logs/DiagnosticReports")
        tree = self.axe("describe-ui", "--minimal-keys")
        if isinstance(tree, dict) and "children" not in tree:
            tree = next((v for v in tree.values() if isinstance(v, list)), [])
        root = (tree[0] if isinstance(tree, list) and tree else tree or {}).get("frame") or {}
        self.size = (root.get("width") or 390, root.get("height") or 844)
        return elements(tree)

    def picture(self, path=None):
        path = path or self.out / ".now.png"
        self.axe("screenshot", "--output", path)
        return path.read_bytes()

    def settled(self, still=False):
        """直前の操作で画面が変わり始めるのを待ち、落ち着いた画面の要素を返す。

        見分けのつかない画像が CALM の間続けば、止まっている。still でなければ、要素が QUIET の間そのままでもよい。
        スクロールの印やボタンの光は、押せるようになった後も1秒ほど動き続ける。
        """
        start, changed, same = time.monotonic(), self.before is None, None
        found, since = None, start
        if changed and self.steady and self.alike(self.picture(), self.steady[0]):
            return self.steady[1]                               # 前に落ち着いた時から変わっていない
        while (waited := time.monotonic() - start) < STILL:
            now = self.picture()
            changed = changed or now != self.before
            if same and self.alike(now, same):
                if time.monotonic() - calm > CALM and (changed or waited > REACT):
                    self.before, self.steady = None, (now, self.look())
                    return self.steady[1]
                continue                                        # 止まりかけている間は、画像だけを続けて見る
            same, calm = now, time.monotonic()
            if changed and not still:
                old, found = found, self.look()
                if found != old:
                    since = time.monotonic()
                elif time.monotonic() - since > QUIET:
                    self.before = None
                    return found
        self.before, found = None, self.look()
        for _ in range(5):
            last, found = found, self.look()
            if found == last:
                break
        return found

    def until(self, done, seconds, reason):
        """done が真になる画面を待つ。"""
        end, found = time.monotonic() + seconds, self.settled()
        while not done(found):
            if time.monotonic() > end:
                raise Error("screen_failed", reason)
            found = self.look()
            if done(found):
                found = self.settled()                          # 出た直後は、まだ動いていることがある
        return found

    def covered(self, element):
        """押す場所に、別の要素が重なっているか。0 なら見えている、1 なら分からない、2 なら重なっている。"""
        try:
            top = self.axe("describe-ui", "--point", "%g,%g" % element["at"])
        except Error:
            return 1
        top = (top[0] if isinstance(top, list) and top else top) or {}
        f, (x, y, w, h) = top.get("frame") or {}, element["box"]
        if top.get("AXLabel") == element["label"] or f and x - 2 <= f["x"] and y - 2 <= f["y"] \
                and f["x"] + f["width"] <= x + w + 2 and f["y"] + f["height"] <= y + h + 2:
            return 0
        return 1 if not f or (f["width"], f["height"]) == self.size else 2

    def front(self, hits):
        """同じ名前の要素から、押せるものを選ぶ。見えているものが無ければ、後から描かれた(手前の)もの。
        透けたバーは下の要素だと答えるので、重なっていると出ても押せることがある。"""
        ranks = [self.covered(e) for e in hits]
        best = [e for e, rank in zip(hits, ranks) if rank == min(ranks)]
        if min(ranks) == 0:
            return best[0]
        kind = [e for e in best if e["type"] not in PLAIN] or best
        return kind[-1]

    def point(self, text):
        if re.fullmatch(r"\d+(\.\d+)?,\d+(\.\d+)?", text):
            self.settled()
            return text.split(",")
        hits = matches(self.until(lambda f: matches(f, text), WAIT, "not on the screen after %gs: %s" % (WAIT, text)), text)
        hit = self.front(hits) if len(hits) > 1 else hits[0]
        if not hit["enabled"]:
            raise Error("screen_failed", "disabled: %s" % text)
        return ["%g" % v for v in hit["at"]]

    def act(self, *args):
        self.before, self.steady = self.picture(), None
        start = time.monotonic()
        try:
            self.axe(*args)
            self.inputs.append(time.monotonic() - start)
        except Error as e:
            # 混んでいる Mac では、届いたかどうか分からないと返ることがある。画面が変わっていれば届いている。送り直しはしない
            if "Read the screen" not in str(e):
                raise
            end = time.monotonic() + REACT
            while self.picture() == self.before:
                if time.monotonic() > end:
                    raise

    def swipe(self, start, end, seconds):
        w, h = self.size
        self.act("swipe", "--start-x", round(w / 2), "--start-y", round(h * start), "--end-x", round(w / 2), "--end-y", round(h * end),
                 "--duration", seconds)

    def capture(self, name):
        path = self.out / (name + ".png")
        self.picture(path)
        self.shots.append(path)

    # 手順の名前と同じメソッドを呼ぶ。返した文字は、その行の下に出す
    def launch(self, *args):
        out = simctl("launch", "--terminate-running-process", self.udid, self.bundle, *args)
        self.pid = int(out.rsplit(":", 1)[1])
        self.before = self.steady = None
        self.until(bool, 15, "the app showed nothing after launch")

    def tap(self, text):
        x, y = self.point(text)
        self.act("tap", "-x", x, "-y", y)

    def hold(self, text):
        x, y = self.point(text)
        self.act("tap", "-x", x, "-y", y, "--hold", 1)

    def type(self, text):
        self.settled()
        if text.isascii():
            self.act("type", text)
        else:                                                   # キーボードに無い文字は、貼り付ける
            simctl("pbcopy", self.udid, input=text)
            self.act("key-combo", "--modifiers", 227, "--key", 25)
            allow = [e for label in ("Allow Paste", "ペーストを許可") for e in matches(self.settled(), label)]
            if allow:                                           # 貼り付けてよいかを、アプリごとに聞かれることがある
                self.act("tap", "-x", "%g" % allow[0]["at"][0], "-y", "%g" % allow[0]["at"][1])

    def clear(self):
        self.settled()
        self.axe("key-combo", "--modifiers", 227, "--key", 4)
        self.act("key", 42)

    def wait(self, text, seconds=WAIT):
        self.until(lambda f: matches(f, text), seconds, "not on the screen after %gs: %s" % (seconds, text))

    def gone(self, text, seconds=WAIT):
        self.until(lambda f: not matches(f, text), seconds, "still on the screen after %gs: %s" % (seconds, text))

    def scroll(self, way, times=1):
        for _ in range(times):
            self.settled()
            self.swipe(*((0.75, 0.25) if way == "down" else (0.25, 0.75)), 0.3)

    def find(self, text):
        """見つかるまで下へ、端まで無ければ上へ動かす。流れている間も見るので、1回ごとに止まるのを待たない。"""
        found = self.settled()
        for start, end in ((0.85, 0.15), (0.15, 0.85)):
            for _ in range(40):
                if matches(found, text):
                    if matches(self.settled(), text):
                        return
                self.swipe(start, end, 0.1)
                self.before, last, found = None, found, self.look()
                if found == last and (found := self.settled()) == last:
                    break
        raise Error("screen_failed", "not found by scrolling to both ends: %s" % text)

    def pull(self):
        self.settled()
        self.swipe(0.3, 0.8, 0.5)

    def shot(self, name):
        found = self.settled(still=True)
        self.capture(name)
        return words(found)

    def show(self):
        return "\n".join("%s [%d,%d %dx%d] %s" % (e["type"], *e["box"], words([e])) for e in self.settled())

    def set_ui(self, option, value):
        self.settled()
        self.ui.setdefault(option, simctl("ui", self.udid, option))
        self.before, self.steady = self.picture(), None
        simctl("ui", self.udid, option, value)
        self.styles[option] = value

    def raw(self, *args):
        self.settled()
        self.act(*args)

    def sh(self, command):
        self.settled()
        r = call("/bin/sh", "-c", command, ok=True, env=dict(os.environ, MEME_WORKFLOW_SCREEN="1", UDID=self.udid, APP_ID=self.bundle, OUT=str(self.out)))
        if r.returncode:
            raise Error("screen_failed", "exit %d: %s" % (r.returncode, r.stdout.strip()[-1000:]))
        return r.stdout.strip()[-2000:]

    def steps(self, steps):
        for at, (number, line, name, args) in enumerate(steps):
            start = time.monotonic()
            try:
                note = getattr(self, dict(ui="set_ui", axe="raw").get(name, name))(*args)
                if at == len(steps) - 1:
                    self.settled()                              # 最後の操作で落ちたことも見逃さない
            except Error as e:
                self.lines.append("%5.1fs FAILED line %d: %s\n       %s" % (time.monotonic() - start, number, line, e))
                with contextlib.suppress(Error, OSError):
                    self.capture("failed")
                    self.lines.append("       on the screen: " + words(self.look()))
                rest = len(steps) - at - 1
                if rest:
                    self.lines.append("       not run: %d steps after line %d" % (rest, number))
                # 見た目は終わると元に戻すので、続きの先頭で付け直す
                again = ["ui %s %s" % item for item in self.styles.items()] + [step[1] for step in steps[at:]]
                (self.out / "rest.txt").write_text("\n".join(again) + "\n")
                return False
            self.lines.append("%5.1fs %s" % (time.monotonic() - start, line)
                              + "".join("\n       " + text for text in (note or "").splitlines()))
        return True

    def restore(self):
        for option, value in self.ui.items():
            with contextlib.suppress(Error):
                simctl("ui", self.udid, option, value)


SHEET = """
ObjC.import('AppKit');
function run(argv) {
  const out = argv.shift(), images = argv.map(p => $.NSImage.alloc.initWithContentsOfFile(p));
  const cols = Math.min(6, images.length), w = 260, label = 18, gap = 6;
  const heights = images.map(i => Math.round(w * i.size.height / i.size.width)), h = Math.max(...heights) + label;
  const W = cols * (w + gap) + gap, H = Math.ceil(images.length / cols) * (h + gap) + gap;
  const rep = $.NSBitmapImageRep.alloc.initWithBitmapDataPlanesPixelsWidePixelsHighBitsPerSampleSamplesPerPixelHasAlphaIsPlanarColorSpaceNameBytesPerRowBitsPerPixel(
    null, W, H, 8, 4, true, false, $.NSDeviceRGBColorSpace, 0, 0);
  $.NSGraphicsContext.setCurrentContext($.NSGraphicsContext.graphicsContextWithBitmapImageRep(rep));
  $.NSColor.lightGrayColor.setFill; $.NSRectFill($.NSMakeRect(0, 0, W, H));
  images.forEach((image, i) => {
    const x = gap + (i % cols) * (w + gap), top = H - gap - Math.floor(i / cols) * (h + gap);
    $(argv[i].split('/').pop().replace('.png', '')).drawAtPointWithAttributes($.NSMakePoint(x, top - label + 2), $());
    image.drawInRect($.NSMakeRect(x, top - label - heights[i], w, heights[i]));
  });
  rep.representationUsingTypeProperties($.NSBitmapImageFileTypePNG, $()).writeToFileAtomically(out, true);
}
"""


def sheet(shots, out):
    """撮った画像を1枚に並べる。1枚ずつ開くと、そのたびにモデルの往復が増える。"""
    path = out / "sheet.png"
    call("osascript", "-l", "JavaScript", "-e", SHEET, str(path), *map(str, shots))
    return path


def timed(work, *args):
    start = time.monotonic()
    return work(*args), time.monotonic() - start


def handle(args):
    began = time.monotonic()
    steps = parse(sys.stdin.read() if args.file == "-" else Path(args.file).read_text())
    if bool(args.project) == bool(args.app):
        raise ValueError("give either --project or --app")
    source = Path(args.project or args.app).expanduser().resolve()
    if not source.exists():
        raise ValueError("not found: %s" % source)
    real_axe()
    state = store.state_dir() / "screen"
    out = Path(args.out).expanduser().resolve() if args.out else Path(tempfile.mkdtemp(prefix="screen-", dir="/tmp"))
    out.mkdir(parents=True, exist_ok=True)
    with device(args.device, state / "devices") as d, concurrent.futures.ThreadPoolExecutor() as pool:
        booting = pool.submit(timed, boot, d, state / "devices", steps[0][2] == "launch")
        building = pool.submit(timed, build, source, args.scheme or source.stem, state / "builds") if args.project else None
        (app, built), build_time = building.result() if building else ((source, False), 0)
        boot_time = booting.result()[1]
        bundle = plistlib.loads((app / "Info.plist").read_bytes())["CFBundleIdentifier"]
        installed, install_time = timed(install, d["udid"], app, bundle, args.fresh)
        start = time.monotonic()
        axe = Axe(d["udid"])
        run = Run(axe, d["udid"], bundle, out)
        try:
            ok = run.steps(steps)
        finally:
            run.restore()
            axe.close()
            # 次の確認のために、使った会話と、操作1回にかかった秒数(中央値)を残す
            note(state / "devices", d, owner=owner(), used=time.time(),
                 **({"input": sorted(run.inputs)[len(run.inputs) // 2]} if run.inputs else {}))
            (out / ".now.png").unlink(missing_ok=True)
        operate_time = time.monotonic() - start
        image, sheet_time = timed(sheet, run.shots, out) if run.shots else (None, 0)
    seconds = dict(boot=boot_time, build=build_time, install=install_time, steps=operate_time, sheet=sheet_time,
                   total=time.monotonic() - began)
    text = "\n".join([
        "ok: all %d steps" % len(steps) if ok else "FAILED",
        "simulator: %s (iOS %d.%d, %s), left booted" % (d["name"], *d["version"], d["udid"]),
        "app: %s (%s, %s)" % (app, "built now" if built else "not rebuilt", "installed" if installed else "already installed"),
        "seconds: " + ", ".join("%s %.1f" % item for item in seconds.items()),
        *run.lines,
        *(["images: %s (each: %s/NAME.png)" % (image, out)] if image else [])]) + "\n"
    if not ok:
        raise Error("screen_failed", text + "the simulator is still on this screen; to go on from here, fix the first steps of %s and run:\n"
                    "  meme-workflow screen --app %s --device %s --file %s\n"
                    % (out / "rest.txt", shlex.quote(str(app)), d["udid"], shlex.quote(str(out / "rest.txt"))))
    return dict(text=text, seconds={k: round(v, 1) for k, v in seconds.items()}, udid=d["udid"], app=str(app), built=built,
                installed=installed, images=[str(p) for p in run.shots], sheet=str(image) if image else None)
