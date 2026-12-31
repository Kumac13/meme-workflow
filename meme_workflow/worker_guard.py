#!/usr/bin/env python3
"""担当のコマンドを、実行前に判定する PreToolUse の hook。runner が起動した担当だけで動く。

runner(limits.py)が、この試行だけのフォルダにこのファイルの写しと state.json を置く。Claude の担当には
--settings で渡し、Codex の担当では、登録済みの hook(parent_guard.py --codex)が MEME_WORKFLOW_LIMITS から読む。
標準ライブラリだけを使い、ほかのモジュールを import しない。判定に失敗したら止めない。

ここで見るのは文字列と、呼ばれるスクリプトの中身。見落としたものは、limits.py が子プロセスを見て止める。
"""
import json
import os
import plistlib
import re
import sys
import time
from pathlib import Path

SCREEN = 300            # 1回の作業で、画面の確認に使える秒数。続けて呼ぶときの、合間のモデルの時間も含む
SLEEP = 60              # 固定の sleep の上限(秒)

REST = "ここまでの結果と、残りを報告して終える。"
USED = "画面の確認に使える時間(操作の合間も含めて、1回の作業で合計%d分)を使い切った。%s" % (SCREEN // 60, REST)
INSPECT = "ファイルを変えない担当は、画面の操作と撮影を行わない(ユーザの発言が求めたときだけ、親が --user-said を付けて起動する)。" + REST
WIDER = "%sは、依頼の範囲を広げるので行わない(ユーザの発言が求めたときだけ、親が --user-said を付けて起動する)。今の条件での結果を報告する。"
SECOND = WIDER % "2台目以降のシミュレーターや機種での確認"
LOOK = WIDER % "配色や文字の大きさの切り替え"
WAIT = "%d秒を超える固定の sleep は使わない。待つ相手のコマンドを背景で動かし、完了の通知で待つ。" % SLEEP

# simctl と devicectl のうち、画面を動かさないもの。テストの準備や片付けでも使う
SIMCTL_QUIET = set("list help delete shutdown runtime get_app_container listapps appinfo getenv spawn diagnose logverbose pair unpair".split())
# スクリプトの中では、語の並びだけの一覧と区別するため、動かすと分かっているものだけを見る
SIMCTL_SCREEN = "boot|bootstatus|install|uninstall|launch|terminate|openurl|io|ui|status_bar|create|clone|erase|addmedia|push|privacy|location|keyboard"
DEVICE_SCREEN = {"install", "uninstall", "process", "orientation", "notification"}
AXE = set("tap swipe type describe-ui screenshot gesture button key key-sequence key-combo touch rotate batch drag slider stream-video record-video".split())
_LAUNCH = re.compile(r"\b(?:chromium|firefox|webkit|puppeteer|browserType)\s*\.\s*(?:launch|connect)|\bwebdriver\.\w+\(")
_CODE_SIM = re.compile(r"\bsimctl['\"]?[\s,'\"\]+]+(?:--set[\s,'\"]+[^\s,'\"]+[\s,'\"]+)?(?:%s)\b" % SIMCTL_SCREEN)
_CODE_AXE = re.compile(r"\baxe['\"]?[\s,'\"]+(?:%s)\b|['\"]axe['\"]\s*,\s*(?:\*|[a-zA-Z_])" % "|".join(sorted(AXE)))
_UI_TEST = re.compile(r"UITests?\b|XCUI|harness", re.I)
UDID = re.compile(r"\b[0-9A-F]{8}(?:-[0-9A-F]{4}){3}-[0-9A-F]{12}\b", re.I)

_KEYWORDS = {"if", "then", "elif", "else", "while", "until", "do", "!", "{", "time"}
_WRAPPERS = {"command", "builtin", "exec", "nohup", "sudo", "env", "nice", "timeout", "gtimeout", "caffeinate", "setsid", "xcrun",
             "xargs", "npx", "bunx", "stdbuf", "arch"}
_SHELLS = {"sh", "bash", "zsh", "dash", "ksh"}
_CODE = re.compile(r"(?:python[\d.]*|node|ruby|deno|bun|tsx|osascript|swift|perl)$", re.I)
_SCRIPT = re.compile(r"\.(?:py|sh|bash|zsh|mjs|cjs|js|ts|rb|swift|applescript)$")
_WORK = {"xcodebuild", "vitest", "tsc", "pytest", "swift-build", "swift-test", "swift-frontend", "swiftc", "xctest", "eslint", "gradle"}


# ---------- コマンドの文 ----------

def commands(text):
    """シェルの文を [(語の並び, 標準入力に渡す文)] に分ける。$( ) と ` ` の中のコマンドも、続けて並べる。"""
    found, inner, words, word, quoted = [], [], [], [], False
    heredocs, i, n = [], 0, len(text)

    def end_word():
        nonlocal word, quoted
        if word or quoted:
            words.append("".join(word))
        word, quoted = [], False

    def end():
        nonlocal words
        end_word()
        if words:
            found.append([words, ""])
        words = []

    def closing(at):
        """$( の中身の終わり。引用符の中の括弧は数えない。"""
        depth, mark = 1, ""
        while at < n:
            c = text[at]
            if c == "\\" and mark != "'":
                at += 1
            elif mark:
                mark = "" if c == mark else mark
            elif c in "'\"":
                mark = c
            elif c in "()":
                depth += 1 if c == "(" else -1
                if not depth:
                    return at
            at += 1
        return n

    double = False
    while i < n:
        c = text[i]
        if c == "\\":
            if text[i + 1:i + 2] != "\n":
                word.append(text[i + 1:i + 2])
            i += 2
        elif text.startswith("$(", i) and not text.startswith("$((", i):
            stop = closing(i + 2)
            inner.append(text[i + 2:stop])
            word.append(text[i:stop + 1])
            i = stop + 1
        elif c == "`":
            stop = text.find("`", i + 1)
            stop = n if stop < 0 else stop
            inner.append(text[i + 1:stop])
            word.append(text[i:stop + 1])
            i = stop + 1
        elif c == '"':
            double, quoted, i = not double, True, i + 1
        elif double:
            word.append(c)
            i += 1
        elif c == "'":
            stop = text.find("'", i + 1)
            stop = n if stop < 0 else stop
            word.append(text[i + 1:stop])
            quoted, i = True, stop + 1
        elif c == "#" and not word and not quoted:
            stop = text.find("\n", i)
            i = n if stop < 0 else stop
        elif text.startswith("<<", i) and not text.startswith("<<<", i):
            mark = re.match(r"<<-?\s*(['\"]?)([\w.-]+)\1", text[i:i + 80])
            if mark:
                end_word()
                heredocs.append((mark.group(2), len(found)))
                i += mark.end()
            else:
                i += 2
        elif c == "\n":
            end()
            i += 1
            for tag, owner in heredocs:
                stop = re.compile(r"^\s*%s[ \t]*$" % re.escape(tag), re.M).search(text, i)
                body = text[i:stop.start() if stop else n]
                if owner < len(found):
                    found[owner][1] += body
                i = min(n, stop.end() + 1) if stop else n
            heredocs = []
        elif c in ";|&()":
            if c == "&" and (text[i - 1:i] in ("<", ">") or text[i + 1:i + 2] == ">"):      # 2>&1 と &>
                word.append(c)
            else:
                end()
            i += 1
        elif c in " \t\r":
            end_word()
            i += 1
        else:
            word.append(c)
            i += 1
    end()
    for part in inner:
        found += commands(part)
    return found


def value(word, known):
    """それまでに文の中で決めた変数を入れる。分からないものは、そのまま残す。"""
    return re.sub(r"\$(?:\{(\w+)\}|(\w+))", lambda m: known.get(m.group(1) or m.group(2), m.group()), word)


def bare(words, known):
    """前に付いた代入、制御の語、別のコマンドを動かすコマンドを外す。"""
    words = list(words)
    while words:
        assigned = re.match(r"(\w+)=(.*)$", words[0], re.S)
        name = os.path.basename(words[0])
        if assigned:
            known[assigned.group(1)] = value(assigned.group(2), known)
            words.pop(0)
        elif name in ("export", "local", "readonly") or name in _KEYWORDS:
            words.pop(0)
        elif name in ("pnpm", "npm", "yarn") and "exec" in words[1:5]:
            words = words[words.index("exec") + 1:]
            while words and words[0].startswith("-"):
                words.pop(0)
        elif name in _WRAPPERS:
            words.pop(0)
            while words and (words[0].startswith("-") or re.match(r"[\d.]+[smh]?$", words[0])):
                flag = words.pop(0)
                if flag in ("-n", "-I", "-u", "-s", "-k", "--sdk", "-sdk", "-P", "-L") and words:
                    words.pop(0)
        else:
            break
    return [value(word, known) for word in words]


class Found:
    def __init__(self):
        self.screen, self.work, self.look, self.sleep = False, False, False, 0.0
        self.devices, self.created = [], 0          # devices は、同じものを指しうる ID の集合の並び

    def use(self, name):
        ids = resolve(name)
        if ids and not any(ids & other for other in self.devices):
            self.devices.append(ids)


_NAMES = None


def resolve(name):
    """シミュレーターの ID か名前から、当てはまる ID の集合。決められないものは空。"""
    global _NAMES
    if not name or "$" in name or "`" in name or name.startswith("-") or name in ("booted", "all"):
        return frozenset()
    if UDID.fullmatch(name):
        return frozenset([name.upper()])
    if _NAMES is None:
        _NAMES = {}
        for path in Path("~/Library/Developer/CoreSimulator/Devices").expanduser().glob("*/device.plist"):
            try:
                _NAMES.setdefault(plistlib.loads(path.read_bytes()).get("name"), set()).add(path.parent.name.upper())
            except Exception:
                continue
    return frozenset(_NAMES.get(name, ()))


def option(args, *names):
    for i, arg in enumerate(args):
        if arg in names and i + 1 < len(args):
            return args[i + 1]
        for name in names:
            if arg.startswith(name + "="):
                return arg[len(name) + 1:]
    return ""


def program(words, found, stdin="", source=None):
    """1つのコマンド(またはプロセスの引数)を、画面の道具・テストやビルド・そのほかに分ける。

    source は、xcodebuild が動かすテストの中身を探す関数。プロセスを見るときは渡さない。
    """
    name, args = os.path.basename(words[0]), words[1:]
    if name == "simctl":
        while args and args[0].startswith("-"):
            args = args[2 if args[0] == "--set" else 1:]
        if args and args[0] not in SIMCTL_QUIET:
            found.screen = True
            if args[0] in ("create", "clone"):
                found.created += 1
            else:
                found.use(next((a for a in args[1:] if not a.startswith("-")), ""))
            if args[0] == "ui" and len(args) > 3 and args[2] in ("appearance", "content_size", "increase_contrast"):
                found.look = True
    elif name == "axe":
        if args and args[0] in AXE:
            found.screen = True
            found.use(option(args, "--udid"))
    elif name == "devicectl":
        found.screen = found.screen or args[:1] == ["device"] and args[1:2] != [] and args[1] in DEVICE_SCREEN
    elif name in ("idb", "cliclick", "screencapture", "agent-browser"):
        found.screen = True
    elif name == "open":
        found.screen = found.screen or any("Simulator" in a for a in args)
    elif name == "osascript":
        found.screen = found.screen or bool(re.search(r"System Events|Simulator", " ".join(args) + stdin))
    elif name == "playwright" or any(re.search(r"/playwright(?:-core)?(?:/test)?/cli\.js$|/\.bin/playwright$", w) for w in words[:3]):
        found.screen = found.screen or "--list" not in args and any(
            a in ("test", "screenshot", "open", "codegen", "pdf") for a in args)
    elif re.search(r"/ms-playwright/|headless_shell$|Google Chrome for Testing", words[0]):
        found.screen = True
    elif name == "xcodebuild":
        found.work = True
        named = " ".join([option(args, "-scheme"), option(args, "-project"), option(args, "-xctestrun"),
                          *(a for a in args if a.startswith("-only-testing"))])
        if {"test", "test-without-building"} & set(args) and (_UI_TEST.search(named) or source and source(option(args, "-project"))):
            found.screen, found.work = True, False
            for part in re.findall(r"(?:id|name)=([^,]+)", option(args, "-destination")):
                found.use(part)
    elif name in _WORK or name == "swift" and args[:1] in (["test"], ["build"]) or any(
            re.search(r"/(?:vitest|typescript|eslint|next)/\S+$|/\.bin/(?:vitest|tsc|eslint|next)$", w) for w in words[:3]) or \
            re.match(r"python", name, re.I) and args[:1] == ["-m"] and args[1:2] in (["unittest"], ["pytest"]):
        found.work = True


def code(text, found):
    """シェルではないスクリプトの中身。"""
    if _LAUNCH.search(text) or _CODE_AXE.search(text) or _CODE_SIM.search(text):
        found.screen = True
        for udid in UDID.findall(text):
            found.use(udid)
    if re.search(r"simctl.{0,60}\bappearance['\"\s,]+(?:dark|light)", text) or \
            len(set(re.findall(r"colorScheme['\"]?\s*:\s*['\"](dark|light)", text))) > 1:
        found.look = True
    for seconds in re.findall(r"\btime\.sleep\(\s*([\d.]+)\s*\)", text):
        found.sleep = max(found.sleep, float(seconds.strip(".") or 0))


def drives_screen(project, cwd, written):
    """作業フォルダの外に自分で作った Xcode の project のテストが、画面を動かすか。Project のテストは、名前だけで決める。"""
    if any("XCUIApplication" in body for body in written.values()):
        return True
    folder = Path(os.path.join(cwd or "/", project)).parent
    if not project or "$" in project or not folder.is_dir() or os.path.realpath(folder).startswith(os.path.realpath(cwd or "/") + os.sep):
        return False
    found = [path for pattern in ("*.swift", "*/*.swift") for path in folder.glob(pattern)][:40]
    return any("XCUIApplication" in (read_script(str(path), cwd) or "") for path in found)


def seconds_of(args):
    total = 0.0
    for arg in args:
        part = re.fullmatch(r"([\d.]+)([smhd]?)", arg)
        if part and re.search(r"\d", part.group(1)):
            total += float(part.group(1)) * {"m": 60, "h": 3600, "d": 86400}.get(part.group(2), 1)
    return total


def read_script(path, cwd):
    path = os.path.join(cwd or "/", os.path.expanduser(path))
    try:
        if "shell-snapshots" not in path and os.path.isfile(path) and os.path.getsize(path) < 300_000:
            with open(path, encoding="utf-8", errors="replace") as f:
                return f.read()
    except (OSError, ValueError):
        pass
    return None


def look(text, cwd="", read=read_script, found=None, known=None, depth=0):
    """コマンドの文が何をするか。呼ばれるスクリプトの中身も、2段まで読む。"""
    found, known = found or Found(), {} if known is None else known
    written, waited, steps = {}, 0.0, [(bare(words, known), stdin) for words, stdin in commands(text)]
    for at, (words, stdin) in enumerate(steps):
        if not words:
            continue
        name, args = os.path.basename(words[0]), words[1:]
        if name in ("cat", "tee") and stdin:        # この文の中で書いて、この文の中で動かすスクリプト
            for word in args:
                target = word.lstrip(">")
                if target and not target.startswith("-"):
                    written[os.path.basename(target)] = stdin
            continue
        if name == "cd" and args:
            cwd = os.path.join(cwd, os.path.expanduser(args[0]))
        if name == "sleep":
            # ( sleep 300; kill PID ) & は、待つためではなく、止めるための時計
            after = steps[at + 1][0][:1] if at + 1 < len(steps) else []
            waited += 0 if after in (["kill"], ["pkill"]) else seconds_of(args)
            found.sleep = max(found.sleep, waited)
            continue
        waited = 0.0
        if name == "find" and any(a in ("-exec", "-execdir") for a in args):
            program(args[next(i for i, a in enumerate(args) if a in ("-exec", "-execdir")) + 1:] or ["find"], found)
            continue
        program(words, found, stdin, lambda project: drives_screen(project, cwd, written))
        if depth >= 3:
            continue
        shell, runs_code = name in _SHELLS, _CODE.match(name)
        if name == "eval":
            look(" ".join(args), cwd, read, found, known, depth + 1)
        elif shell or runs_code or name in ("source", ".") or _SCRIPT.search(words[0]):
            flags = [i for i, a in enumerate(args) if re.fullmatch(r"-[a-z]*c" if shell else r"-c|-e|--eval|-p", a)]
            body = args[flags[0] + 1] if flags and flags[0] + 1 < len(args) else None
            if body is not None:
                look(body, cwd, read, found, dict(known), depth + 1) if shell else code(body, found)
                continue
            path = words[0] if _SCRIPT.search(words[0]) else next((a for a in args if _SCRIPT.search(a) or shell and not a.startswith("-")), "")
            if name in ("source", ".") and args:
                path = args[0]
            body = stdin if stdin and not path else written.get(os.path.basename(path)) if path else None
            if body is None and path:
                body = read(path, cwd)
            if body:
                if shell or name in ("source", ".") or re.search(r"\.(?:sh|bash|zsh)$", path) or body[:40].startswith(("#!/bin/", "#!/usr/bin/env bash")):
                    look(body, cwd, read, found, dict(known), depth + 1)
                else:
                    code(body, found)
    return found


# ---------- 判定 ----------

def captured(path, cwd, state):
    """この作業で画面の道具を使い始めた後に作られた画像か。渡された見本などは含めない。"""
    try:
        return bool(state.get("first") and re.search(r"\.(?:png|jpe?g|gif|webp|heic|tiff?)$", path, re.I) and
                    os.path.getmtime(os.path.join(cwd or "/", path)) >= int(state["first"]))
    except OSError:
        return False


def spent(state):
    """上限に達したか。画面の道具が終わってからの、まだ数えていない時間も足す。"""
    return state.get("used", 0) + (max(0.0, time.time() - state["since"]) if state.get("since") else 0) >= SCREEN


def problem(found, state):
    """この文を断る理由。無ければ None。state は、runner が書いた今の状態。"""
    if found.sleep > SLEEP:
        return WAIT
    if not found.screen:
        return None
    if banned(state):
        return INSPECT
    if spent(state):
        return USED
    if state.get("asked"):
        return None
    if found.look:
        return LOOK
    return SECOND if wider(found, state.get("device")) else None


def banned(state):
    return state.get("mode") != "edit" and not state.get("asked")


def wider(found, first):
    """最初に使ったシミュレーターのほかも使うか。"""
    first = frozenset(first or ())
    others = [ids for ids in found.devices if not first or not ids & first]
    return len(others) + found.created > (0 if first else 1)


def judge(payload, state):
    given = payload.get("tool_input") or {}
    if payload.get("tool_name") == "Read":
        return USED if captured(str(given.get("file_path") or ""), str(payload.get("cwd") or ""), state) and spent(state) else None
    text = given.get("command")
    if payload.get("tool_name") != "Bash" or not isinstance(text, str):
        return None
    return problem(look(text, str(payload.get("cwd") or "")), state)


def notices(folder):
    """止めたことのうち、コマンドの出力に書けなかった分。渡したら消す。"""
    lines = []
    for path in sorted(Path(folder).glob("notice-*.txt")):
        try:
            text = path.read_text(encoding="utf-8")
            path.unlink()
            lines.append(text)
        except OSError:
            continue
    return "\n".join(lines)


def run(payload, folder):
    """hook の応答。何も言うことがなければ None。"""
    state = json.loads((Path(folder) / "state.json").read_text(encoding="utf-8"))
    reason, told = judge(payload, state), notices(folder)
    if not reason and not told:
        return None
    answer = {"hookEventName": "PreToolUse"}
    if reason:
        answer.update(permissionDecision="deny", permissionDecisionReason="[meme-workflow] " + "\n".join(filter(None, (reason, told))))
    else:
        answer.update(additionalContext=told)
    return {"hookSpecificOutput": answer}


if __name__ == "__main__":
    try:
        answered = run(json.load(sys.stdin), Path(__file__).resolve().parent)
        if answered:
            print(json.dumps(answered, ensure_ascii=False))
    except Exception:           # 判定できなくても、担当の作業は止めない。上限は runner も見ている
        pass
