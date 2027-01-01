#!/usr/bin/env python3
"""親に許可・禁止する操作を、道具の実行前に判定する PreToolUse の hook。

data.guide_args() が --settings で渡す設定から、`python3 -I` で単体で動く。担当や、meme-workflow を通さずに
開いた会話では動かない。標準ライブラリだけを使い、ほかのモジュールを import しない。
`--codex` を付けると Codex 用に動く(judge_codex)。こちらは利用者が登録し、Codex のすべての会話に効く。
`--worker` を付けると Claude の担当用に動き、シミュレータの直接の作成だけを断る(data.worker_settings)。

- シェル   : meme-workflow・git・gh だけを通す。つないだコマンドは1つずつ見る。解釈できない形は止める
- 閲覧     : 文書、Note、保存された出力は通す。ほかは、担当の報告・変更の差分・ユーザの発言に出てきたものだけ通す
- 検索と編集: 止める
- main に入る操作: 何をどこに入れ、何が変わるかを示して、ユーザに確認する。示せなければ、確認を出さずに止める
- 元に戻せない操作: 何が消えるかを示して、ユーザに確認する

サブエージェントの呼び出し(agent_id あり)には、確認だけをかける。担当を起動できない間の代わりに使うため。
シェルの完全な隔離ではない。許可したコマンド自身の機能による抜け道は残る。
"""
import ast
import json
import os
import re
import shlex
import sqlite3
import subprocess
import sys
import time
import unicodedata
from pathlib import Path
from urllib.parse import unquote

DELEGATE = "コードの変更は担当に渡す(meme-workflow worker start / worker send)。"
NO_SEARCH = "親は検索しない。調査は担当に渡す(meme-workflow worker start / worker send)。"
NO_READ = ("親が開けるのは、文書、Note、保存された出力と、担当の報告・変更の差分・ユーザの発言に出てきたファイルだけ。"
           "%s はどれにも出ていない。自分で調べず、担当に確かめさせる(meme-workflow worker send)。")
SHELL = "親のシェルで動かせるのは meme-workflow・git・gh だけ。"


class Unclear(Exception):
    """コマンドを確実には解釈できない。"""


class Denied(Exception):
    pass


# ---------- シェルのコマンドを分ける ----------

class Command:
    def __init__(self):
        self.words, self.stdin, self.after = [], None, ""        # after は、後ろに続く区切り(&& や ; など)


HEREDOC = "長い文は引用符付きの heredoc で標準入力に渡す(例: git commit -F - <<'EOF'、gh pr create --body-file - <<'EOF')。"
_EXPANDS = re.compile(r"[A-Za-z0-9_{(@*#?$!'\"-]")


def split(text):
    """つないだコマンドを1つずつに分ける。展開が起きる形など、実際に動くものを決められなければ Unclear。"""
    commands, current, word, target, waiting = [], Command(), None, None, []
    i, size = 0, len(text)

    def end_word():
        nonlocal word, target
        if word is None:
            return
        value, word = "".join(word), None
        if target is None:
            current.words.append(value)
        elif target == "text":
            current.stdin = value
        elif not (value == "/dev/null" or (target == "fd" and re.fullmatch(r"\d+|-", value))):
            raise Unclear("ファイルへのリダイレクトはできない。" + HEREDOC)
        target = None

    def end_command():
        nonlocal current
        end_word()
        if target is not None:
            raise Unclear("リダイレクトの先が無い。")
        if current.words:
            commands.append(current)
        elif current.stdin is not None:
            raise Unclear("コマンドの無い入力。")
        current = Command()

    while i < size:
        c, following = text[i], text[i + 1:i + 2]
        if c == "\\":
            if following != "\n":
                word = (word or []) + [following]
            i += 2
        elif c == "'":
            close = text.find("'", i + 1)
            if close < 0:
                raise Unclear("引用符が閉じていない。")
            word = (word or []) + [text[i + 1:close]]
            i = close + 1
        elif c == '"':
            word = word or []
            i += 1
            while True:
                if i >= size:
                    raise Unclear("引用符が閉じていない。")
                c, following = text[i], text[i + 1:i + 2]
                if c == '"':
                    break
                if c == "`" or (c == "$" and _EXPANDS.match(following) and following != '"'):
                    raise Unclear("変数やコマンドの置き換えは使えない。" + HEREDOC)
                if c == "\\" and following and following in '$`"\\\n':
                    word.append("" if following == "\n" else following)
                    i += 2
                else:
                    word.append(c)
                    i += 1
            i += 1
        elif c == "`" or (c == "$" and _EXPANDS.match(following)):
            raise Unclear("変数やコマンドの置き換えは使えない。" + HEREDOC)
        elif c in "()":
            raise Unclear("( ) は使えない。文字として渡すなら引用符で囲む。")
        elif c in "*?[":
            raise Unclear("引用符の無い * ? [ は使えない。文字として渡すなら引用符で囲む。")
        elif c == "{" and re.match(r"\{[^\s{}]*(,|\.\.)[^\s{}]*\}", text[i:]):
            raise Unclear("{ } の展開は使えない。文字として渡すなら引用符で囲む。")
        elif c == "~" and word is None:
            if following and following not in "/ \t\n;&|":
                raise Unclear("~ の後の名前は使えない。")
            word = [os.path.expanduser("~")]
            i += 1
        elif c == "=" and word is None and following.strip():
            raise Unclear("= で始まる語は使えない。文字として渡すなら引用符で囲む。")
        elif c == "#" and word is None:
            close = text.find("\n", i)
            i = size if close < 0 else close
        elif c in " \t":
            end_word()
            i += 1
        elif c in "<>" or text.startswith("&>", i):
            if word is not None and "".join(word).isdigit():
                word = None                     # 2>&1 の 2
            end_word()
            if target is not None:
                raise Unclear("リダイレクトの先が無い。")
            op = re.match(r"<<<|<<-|<<|&>>|&>|>>|>&|<&|>\||<>|[<>]", text[i:]).group()
            i += len(op)
            if op in ("<<", "<<-"):
                found = re.match(r"[ \t]*(?:'([^'\n]+)'|\"([^\"\n$`\\]+)\"|\\(\w+))(?=[\s;&|<>]|$)", text[i:])
                if not found:
                    raise Unclear("heredoc の区切りは <<'EOF' のように引用符で囲む。")
                waiting.append((next(filter(None, found.groups())), op == "<<-", current))
                i += found.end()
            else:
                target = {"<<<": "text", ">&": "fd", "<&": "fd"}.get(op, "file")
        elif c in ";&|\n":
            end_command()
            i += 1
            if c == "\n" and waiting:
                for name, strip, owner in waiting:
                    body = []
                    while True:
                        if i >= size:
                            raise Unclear("heredoc が閉じていない。")
                        close = text.find("\n", i)
                        close = size if close < 0 else close
                        line = text[i:close]
                        i = close + 1
                        line = line.lstrip("\t") if strip else line
                        if line == name:
                            break
                        body.append(line)
                    owner.stdin = "\n".join(body)
                waiting = []
        else:
            word = (word or []) + [c]
            i += 1
    if waiting:
        raise Unclear("heredoc が閉じていない。")
    end_command()
    return commands


def loose(text, nested=False):
    """実際に動く git と gh を、変数や制御構文を含む形からも拾う。(語, 標準入力, 前置きの無い形か) のリスト。

    引数の中の文字列は、sh -c と eval に渡すもののほかは読まない(検索やメッセージの文を、コマンドと間違えない)。
    """
    return [item for step in steps(text, nested) if step not in ("(", ")") for item in unwrap(step[0].words, step[0].stdin, step[1])]


def steps(text, nested):
    """動く順の (コマンド, 前置きの無い形か)。サブシェルと $( ) の出入りには "(" と ")" を入れる。"""
    found, size = [], len(text)

    def run(i, closer):
        current, word, target, waiting = Command(), None, None, []

        def end_word():
            nonlocal word, target
            if word is not None:
                if target is None:
                    current.words.append("".join(word))
                elif target == "text":
                    current.stdin = "".join(word)
                word = target = None

        def end_command(after=""):
            nonlocal current
            end_word()
            current.after = after
            found.append((current, closer is None and not nested))       # 標準入力は、この後の heredoc で入る
            current = Command()

        def within(i, closer):
            found.append("(")
            i = run(i, closer)
            found.append(")")
            return i

        while i < size:
            c, following = text[i], text[i + 1:i + 2]
            if c == closer:
                end_command()
                return i + 1
            if c == "\\":
                if following != "\n":
                    word = (word or []) + [following]
                i += 2
            elif c == "'":
                close = text.find("'", i + 1)
                close = size if close < 0 else close
                word = (word or []) + [text[i + 1:close]]
                i = close + 1
            elif c == '"':
                word, i = word or [], i + 1
                while i < size and text[i] != '"':
                    if text[i] == "\\":
                        word.append(text[i + 1:i + 2])
                        i += 2
                    elif text.startswith("$(", i) or text[i] == "`":
                        word.append("$")
                        i = within(i + 2, ")") if text[i] == "$" else within(i + 1, "`")
                    else:
                        word.append(text[i])
                        i += 1
                i += 1
            elif text.startswith(("$(", "<(", ">("), i) or c == "`":
                word = (word or []) + ["$"]
                i = within(i + 1, "`") if c == "`" else within(i + 2, ")")
            elif c in "()":                     # ( … ) と、case の )
                end_command(c)
                i = within(i + 1, ")") if c == "(" else i + 1
            elif c == "#" and word is None:
                close = text.find("\n", i)
                i = size if close < 0 else close
            elif c in " \t":
                end_word()
                i += 1
            elif c in "<>" or text.startswith("&>", i):
                if word is not None and "".join(word).isdigit():
                    word = None
                end_word()
                op = re.match(r"<<<|<<-|<<|&>>|&>|>>|>&|<&|>\||<>|[<>]", text[i:]).group()
                i += len(op)
                name = op in ("<<", "<<-") and re.match(r"[ \t]*(?:'([^'\n]+)'|\"([^\"\n]+)\"|\\?([^\s;&|<>()]+))", text[i:])
                if name:
                    waiting.append((next(filter(None, name.groups())), op == "<<-", current))
                    i += name.end()
                else:
                    target = "text" if op == "<<<" else "file"
            elif c in ";&|\n":
                op = re.match(r"&&|\|\||.", text[i:], re.S).group()
                end_command(op)
                i += len(op)
                while c == "\n" and waiting:
                    name, strip, owner = waiting.pop(0)
                    body = []
                    while i < size:
                        close = text.find("\n", i)
                        close = size if close < 0 else close
                        line = text[i:close].lstrip("\t") if strip else text[i:close]
                        i = close + 1
                        if line == name:
                            break
                        body.append(line)
                    owner.stdin = "\n".join(body)
            else:
                word = (word or []) + [c]
                i += 1
        end_command()
        return i

    run(0, None)
    return found


_KEYWORDS = {"if", "then", "elif", "else", "while", "until", "do", "!", "{", "time"}
_SHELLS = {"sh", "bash", "zsh", "dash", "ksh", "fish"}
_WRAPPERS = {"command", "builtin", "exec", "nohup", "sudo", "env", "nice", "xargs", "timeout", "gtimeout", "caffeinate", "setsid", "find"}


def unwrap(words, stdin, bare_form, inner=lambda text, shell: loose(text, True)):
    """前置きや、別のシェルに渡す文の中から、git と gh を取り出す。文は inner(文, 別のシェルか) で読む。"""
    while words and (words[0] in _KEYWORDS or re.match(r"[A-Za-z_]\w*=", words[0])):
        words, bare_form = words[1:], False
    if words and os.path.basename(words[0]) in _WRAPPERS:
        at = next((i for i, w in enumerate(words) if i and os.path.basename(w) in _SHELLS | {"git", "gh", "eval"}), None)
        words, bare_form = words[at:] if at else [], False
    name = os.path.basename(words[0]) if words else ""
    if name in ("git", "gh"):
        return [([name, *words[1:]], stdin, bare_form and name == words[0])]
    if name == "eval":
        return inner(" ".join(words[1:]), False)
    if name in _SHELLS:
        at = next((i for i, w in enumerate(words) if re.fullmatch(r"-[A-Za-z]*c", w)), None)
        return inner((words[at + 1:] or [""])[0] if at else stdin or "", True)
    return []


SIMULATOR = ("シミュレータは simctl で直接作らない。会話が終わっても残るため。代わりに "
             "`meme-workflow simulator create 名前 機種 [OS]` か `meme-workflow simulator clone 元 新しい名前` を使う。"
             "同じく UDID だけが標準出力に出るので、以後は UDID で指定する。")
_READERS = {"grep", "egrep", "fgrep", "rg", "ag", "echo", "printf", "sed", "awk", "cat", "git", "gh"}


def makes_simulator(text):
    """実際に動く simctl create / clone があるか。引数の中の文字列は、sh -c と eval に渡すもののほかは読まない。"""
    for step in steps(text, True):
        if step in ("(", ")"):
            continue
        words = step[0].words
        while words and (words[0] in _KEYWORDS or re.match(r"[A-Za-z_]\w*=", words[0])):
            words = words[1:]
        names = [os.path.basename(w) for w in words]
        if names and names[0] in _WRAPPERS:
            at = next((i for i, name in enumerate(names) if i and name in _SHELLS | _READERS | {"xcrun", "simctl", "eval"}), len(words))
            words, names = words[at:], names[at:]
        if not words:
            continue
        if names[0] == "eval" or names[0] in _SHELLS:
            at = next((i for i, w in enumerate(words) if re.fullmatch(r"-[A-Za-z]*c", w)), None)
            inner = " ".join(words[1:]) if names[0] == "eval" else (words[at + 1:] or [""])[0] if at else step[0].stdin or ""
            if makes_simulator(inner):
                return True
        if names[0] in ("xcrun", "simctl"):
            called = positional(words[names[0] == "xcrun":], ("--sdk", "-sdk", "--toolchain", "-toolchain", "--set"))
            if os.path.basename("".join(called[:1])) == "simctl" and called[1:2] in (["create"], ["clone"]) and \
                    not {"-f", "--find", "-find"} & set(words):
                return True
    return False


def judge_worker(payload):
    """Claude の担当で断る理由。無ければ None。親向けの制限は掛けない。"""
    text = (payload.get("tool_input") or {}).get("command")
    return SIMULATOR if payload.get("tool_name") == "Bash" and isinstance(text, str) and makes_simulator(text) else None


# 値を付けても別のものを動かさない環境変数。ほかは git や gh の動きを変えられるので通さない
_ENV = re.compile(r"(GIT_EDITOR|GIT_SEQUENCE_EDITOR|GIT_PAGER|GH_PAGER|PAGER)=(true|cat|:|)$")


def bare(command):
    words = list(command.words)
    while words and _ENV.match(words[0]):
        words.pop(0)
    return words


# ---------- 引数の見方 ----------

def options(args):
    return args[:args.index("--")] if "--" in args else args


def has(args, *names):
    """長いオプションがあるか。git は区別できる所までの省略(--forc)を受けるので、それも数える。"""
    given = [a.partition("=")[0] for a in options(args) if a.startswith("--")]
    return any(len(g) > 2 and name.startswith(g) for g in given for name in names)


def short(args, letters, valued=""):
    """1文字のオプションがあるか。valued は値を取る文字で、その後ろは値として読まない。"""
    for arg in options(args):
        if re.match(r"-[A-Za-z0-9]", arg):
            for c in arg[1:]:
                if c in letters:
                    return True
                if c in valued:
                    break
    return False


def created(args, letters, *longs):
    """作るブランチの名前を取るオプションの (オプション, 名前)。-B 名前、-B名前、--force-create=名前 のどれでもよい。"""
    args = options(args)
    for i, arg in enumerate(args):
        following = "".join(args[i + 1:i + 2])
        name, sep, value = arg.partition("=")
        for long in longs:
            if len(name) > 4 and long.startswith(name):
                return long, value if sep else following
        if re.match(r"-[A-Za-z]", arg):
            for at, c in enumerate(arg[1:], 2):
                if c in letters:
                    return c, arg[at:] or following
    return "", ""


def positional(args, valued=()):
    """オプションとその値を除いた引数。-- の後は、すべてそのまま入る。"""
    found, skip = [], False
    for i, arg in enumerate(args):
        if skip:
            skip = False
        elif arg == "--":
            return found + args[i + 1:]
        elif arg.startswith("-") and arg != "-":
            skip = arg in valued
        else:
            found.append(arg)
    return found


# ---------- git ----------

class Place:
    """git を動かす場所。つないだコマンドの中でブランチを移ったら、その先を覚える。"""

    def __init__(self, cwd):
        self.cwd, self.moved = cwd, {}

    def ask(self, folder, *args):
        try:
            out = subprocess.run(["git", "-C", folder, *args], capture_output=True, text=True, timeout=5,
                                 stdin=subprocess.DEVNULL, errors="replace")
        except (OSError, subprocess.SubprocessError):
            return None
        return out.stdout.strip() if out.returncode == 0 else None

    def branch(self, folder):
        """いまのブランチ。どのブランチでもなければ DETACHED、決められなければ None。"""
        if folder in self.moved:
            return self.moved[folder]
        name = self.ask(folder, "symbolic-ref", "--short", "-q", "HEAD")
        return name or (DETACHED if self.ask(folder, "rev-parse", "--verify", "-q", "HEAD") else None)

    def defaults(self, folder):
        name = self.ask(folder, "symbolic-ref", "--short", "-q", "refs/remotes/origin/HEAD") or ""
        return {"main", "master", name.partition("/")[2]} - {""}

    def on_default(self, folder):
        """main にいるか、いないと言い切れない。"""
        branch = self.branch(folder)
        return branch is None or branch in self.defaults(folder)

    def commit(self, folder, name):
        return self.ask(folder, "rev-parse", "--verify", "-q", name + "^{commit}")

    def remote_only(self, folder, name):
        """origin/名前 だけがあり、checkout 名前 で手元に作られるか。"""
        return bool(self.ask(folder, "for-each-ref", "refs/remotes/*/" + name)) if re.fullmatch(r"[\w./-]+", name) else False

    def inside(self, folder, name):
        """name のコミットが、もう main に入っているか。手元か origin の main から見る。"""
        if re.fullmatch(r"(HEAD|@)([~^]\d*)*", name) or name in ("@{u}", "@{upstream}"):
            return True                         # main にいるときの、main 自身の履歴
        if name == "FETCH_HEAD":
            return False                        # 続けて動かす fetch で変わる
        defaults = self.defaults(folder)
        return re.sub(r"^(refs/)?((heads|remotes)/)?((origin|upstream)/)?", "", name) in defaults or any(
            self.ask(folder, "merge-base", "--is-ancestor", name, base + d) is not None
            for d in defaults for base in ("refs/remotes/origin/", "refs/heads/"))

    def move(self, folder, sub, args):
        """ブランチを移るコマンドなら、続くコマンドのために移る先を覚える。"""
        if sub == "rebase":
            names = positional(args, REBASE_VALUED)
            if len(names) == 2:
                self.moved[folder] = names[1]
            return
        _, name = created(args, *(("bB", "--orphan") if sub == "checkout" else ("cC", "--create", "--force-create", "--orphan")))
        names = positional(options(args), ("--conflict",))
        if name:
            self.moved[folder] = name
        elif has(args, "--detach") or short(args, "d"):
            self.moved[folder] = DETACHED
        elif has(args, "--track") or short(args, "t") or len(names) != 1 or names[0] == "-" or "@{" in names[0]:
            if names:
                self.moved[folder] = None
        elif names[0] not in ("HEAD", "@"):
            is_branch = self.ask(folder, "show-ref", "--verify", "-q", "refs/heads/" + names[0]) is not None
            self.moved[folder] = DETACHED if not is_branch and self.commit(folder, names[0]) else names[0]


DETACHED = "(detached)"
REBASE_VALUED = ("--onto", "-s", "-X", "-x", "--strategy", "--strategy-option", "--exec")

# 中身を見るだけか、履歴を扱うもの。ここに無いものは、何を動かすか決められないので止める
GIT = set("""status log diff show branch tag add commit push fetch pull merge rebase cherry-pick revert stash checkout switch
restore reset clean worktree remote rev-parse rev-list merge-base describe for-each-ref show-ref symbolic-ref update-ref name-rev
shortlog reflog ls-remote cherry range-diff whatchanged diff-tree diff-index diff-files config submodule clone init blame annotate
cat-file count-objects version help fsck gc prune notes show-branch check-ignore check-attr check-ref-format format-patch
request-pull sparse-checkout var""".split())
GIT_EDITS = set("apply am rm mv checkout-index update-index read-tree hash-object fast-import merge-file merge-index "
                "commit-tree mktree replace filter-branch".split())
GIT_SEARCH = {"grep", "ls-files", "ls-tree"}
GIT_DIFFS = {"log", "diff", "show", "stash", "diff-tree", "diff-index", "diff-files", "range-diff", "whatchanged", "format-patch"}
_CONFIG = re.compile(r"(user\.(name|email)|core\.quotepath|color\..+|advice\..+)=|core\.editor=(true|:)$", re.I)


def git_parts(words, place):
    """(場所, サブコマンド, 引数, 止める理由)。"""
    args, folder, problem = words[1:], place.cwd, None
    while args and args[0].startswith("-"):
        if args[0] == "-C" and len(args) > 1:
            folder, args = os.path.join(folder, args[1]), args[2:]
        elif args[0] == "-c" and len(args) > 1:
            if not _CONFIG.match(args[1]):
                problem = "git -c は、別のコマンドを動かせる設定があるので使わない。"
            args = args[2:]
        elif args[0] in ("--no-pager", "-P", "--no-optional-locks", "--literal-pathspecs", "--version", "--help", "-h", "-v"):
            args = args[1:]
        else:
            problem = "git の %s は使わない。場所は git -C で指定する。" % args[0].partition("=")[0]
            args = args[2 if args[0] in ("--git-dir", "--work-tree", "--namespace", "--config-env") else 1:]
    return os.path.normpath(folder), args[0] if args else "help", args[1:], problem


def short_ref(name):
    return re.sub(r"^(refs/)?heads/", "", name)


REWRITES, ENTERS = "main のブランチの書き換え", "main に別のブランチを入れる操作(git %s)"
TO_MAIN, ALL_BRANCHES = "main への直接 push", "すべてのブランチの push(main を含む)"
PR_MERGE, API_MERGE = "PR の merge", "GitHub 上の merge・main の書き換え"
API_LOSS, SYNC = "GitHub 上の書き換え・削除", "main への取り込み(gh repo sync)"
OPAQUE = "中身を確かめられない GitHub の操作"


def enters(reason):
    """main に入る操作か。入るかどうかを決められないものも含む。ほかの理由は、元に戻せない操作。"""
    return reason.startswith((REWRITES, ENTERS.partition("(")[0], TO_MAIN, ALL_BRANCHES, "まとめての push", "push(",
                              PR_MERGE, API_MERGE, SYNC, OPAQUE))


def git_asks(place, folder, sub, args):
    """main に入るか、元に戻せない操作なら、その名前。違えば None。main に入る方を先に見る。"""
    names, defaults = positional(args), place.defaults(folder)
    if sub == "push":
        return push_asks(place, folder, args)
    if sub in ("fetch", "pull"):
        for ref in names[1:]:
            source, sep, target = ref.lstrip("+").partition(":")
            if sep and short_ref(target) in defaults and short_ref(source) != short_ref(target):
                return ENTERS % sub
    if sub in ("merge", "pull", "rebase", "cherry-pick", "reset") and entering(place, folder, sub, args):
        return ENTERS % sub
    if sub == "reset" and has(args, "--hard", "--merge"):
        return "作業中の変更を捨てる操作(git reset)"
    if sub == "clean" and not (has(args, "--dry-run") or short(args, "n", "e")):
        return "作業中の変更やファイルを捨てる操作(git clean)"
    if sub == "restore" and (not (has(args, "--staged") or short(args, "S", "s")) or has(args, "--worktree") or short(args, "W", "s")):
        return "作業中の変更やファイルを捨てる操作(git restore)"      # --staged だけなら、作業中のファイルは変わらない
    if sub == "stash" and names[:1] in (["drop"], ["clear"]):
        return "stash の削除"
    if sub == "checkout":
        return checkout_asks(place, folder, args)
    if sub == "switch":
        if remakes_default(place, folder, args, "C", "--force-create"):
            return REWRITES
        if has(args, "--force", "--discard-changes") or short(args, "f", "cC"):
            return "作業中の変更を捨てる操作(git switch)"
    elif sub == "worktree" and names[:1] == ["add"] and remakes_default(place, folder, args, "B"):
        return REWRITES
    elif sub == "submodule" and names[:1] in (["update"], ["deinit"], ["checkout"]) and (has(args, "--force") or short(args, "f")):
        return "作業中の変更を捨てる操作(git submodule)"
    elif sub == "worktree" and names[:1] == ["remove"] and (has(args, "--force") or short(args, "f")):
        return "worktree の変更ごとの削除"
    elif sub == "update-ref" or (sub == "symbolic-ref" and (len(names) > 1 or has(args, "--delete") or short(args, "d"))):
        main = names and (short_ref(names[0]) in defaults or (sub == "update-ref" and names[0] in ("HEAD", "@") and place.on_default(folder)))
        removes = has(args, "--delete") or short(args, "d")
        return REWRITES if has(args, "--stdin") or (main and not removes) else "ブランチの指す先の書き換え"
    elif sub in ("gc", "prune") and (sub == "prune" or has(args, "--prune")) or \
            (sub == "reflog" and names[:1] in (["expire"], ["delete"])):
        return "戻すための記録の削除"
    elif sub == "branch" and (has(args, "--force", "--delete", "--move", "--copy") or short(args, "fdDmMcC", "u")):
        moves, removes = has(args, "--move", "--copy") or short(args, "mMcC", "u"), has(args, "--delete") or short(args, "dD", "u")
        renames = len(names) == 1 and (has(args, "--move") or short(args, "mM", "u"))        # いまのブランチの改名
        if not removes and names and names[-1 if moves else 0] in defaults:
            return REWRITES
        if defaults & set(names) or (renames and place.branch(folder) in defaults):
            return "main のブランチの削除・改名"
    return None


PUSH_VALUED = ("-o", "--push-option", "--repo")


def push_asks(place, folder, args):
    defaults, names = place.defaults(folder), positional(args, PUSH_VALUED)
    refs = names if has(args, "--repo") else names[1:]
    removes = has(args, "--delete") or short(args, "d", "o")
    if has(args, "--all", "--branches", "--mirror"):
        return ALL_BRANCHES
    if any("*" in ref for ref in refs):
        return "まとめての push(main を含みうる)"
    targets = [short_ref(ref.lstrip("+").rpartition(":")[2]) for ref in refs if not removes and not ref.startswith(":")]
    if not removes and (not refs or {"HEAD", "@"} & set(targets)):
        branch = place.branch(folder)
        if branch is None:
            return "push(いまのブランチを確かめられない)"
        targets.append(branch)
    if not refs and not removes:
        if place.ask(folder, "config", "--get-regexp", r"^remote\..*\.(push|mirror)$") or \
                place.ask(folder, "config", "--get", "push.default") == "matching":
            return "push(行き先が git の設定で決まる)"
        targets.append((place.ask(folder, "rev-parse", "--abbrev-ref", "@{push}") or "").partition("/")[2])
    if defaults & set(targets):
        return TO_MAIN
    if has(args, "--force", "--force-with-lease") or short(args, "f", "o") or any(ref.startswith("+") for ref in refs):
        return "強制 push"
    if removes or has(args, "--prune") or any(ref.startswith(":") for ref in refs):
        return "リモートのブランチの削除"
    return None


def remakes_default(place, folder, args, letter, *longs):
    """既にあるブランチを作り直すオプション(-B など)で、main の指す先を変えるか。"""
    return short_ref(created(args, letter, *longs)[1]) in place.defaults(folder)


def checkout_asks(place, folder, args):
    discard = "作業中の変更を捨てる操作(git checkout)"
    if remakes_default(place, folder, args, "B"):
        return REWRITES
    if has(args, "--force", "--patch", "--pathspec-from-file") or short(args, "fp", "bB"):
        return discard
    if has(args, "--orphan", "--detach", "--track") or short(args, "bBdt"):
        return None
    names = positional(options(args), ("--conflict",))
    if len(names) > 1 or args[len(options(args)) + 1:]:
        return discard                          # REV パス、-- パス
    # ブランチやコミットとして読めないものは、パスとして扱われる('*.py' や ':/' も)
    if names and names[0] != "-" and place.commit(folder, names[0]) is None and not place.remote_only(folder, names[0]):
        return discard
    return None


def entering(place, folder, sub, args):
    """main に入れるもののうち、まだ入っていないものの名前。main にいるときの、いまのブランチを動かす操作をまとめて見る。"""
    names = positional(options(args) if sub == "reset" else args, {
        "rebase": REBASE_VALUED, "cherry-pick": ("-m", "--mainline", "-s", "-X", "--strategy", "--strategy-option", "--cleanup"),
    }.get(sub, ("-m", "-F", "-s", "-X", "--strategy", "--strategy-option", "--file", "--into-name")))
    if sub == "rebase":
        onto = next((a.partition("=")[2] or "".join(args[i + 1:i + 2]) for i, a in enumerate(args) if a.partition("=")[0] == "--onto"), "")
        if len(names) > 1 or (names and has(args, "--root")):        # 最後の名前は、移ってから付け替えるブランチ
            if short_ref(names.pop()) not in place.defaults(folder):
                return []
        elif not place.on_default(folder):
            return []
        names += [onto] if onto else []
    elif not place.on_default(folder):
        return []
    elif sub == "pull":
        return [name for name in names[1:] if short_ref(name) not in place.defaults(folder)]
    elif sub == "reset":
        names = [n for n in names[:1] if place.commit(folder, n)]           # ほかはパス
    return [name for name in names if not place.inside(folder, name)]


def git_denies(place, folder, sub, args, files):
    """親が動かしてはいけない git なら Denied。"""
    if sub in GIT_SEARCH:
        raise Denied("git %s は検索に当たる。%s" % (sub, NO_SEARCH))
    if sub in GIT_EDITS:
        raise Denied("git %s はファイルの中身を変える。%s" % (sub, DELEGATE))
    if sub not in GIT:
        raise Denied("git %s は親の範囲か判定できない。別名は使わず、必要なら担当に渡す。" % sub)
    if has(args, "--upload-pack", "--receive-pack", "--exec") or (sub == "rebase" and short(args, "x")) or \
            (sub in ("clone", "init") and (has(args, "--template", "--config") or short(args, "uc", "bo"))) or \
            (sub == "submodule" and "foreach" in args):
        raise Denied("git を通して別のコマンドを動かす形は使えない。" + SHELL)
    if sub == "config" and not (has(args, "--get", "--get-all", "--get-regexp", "--list") or short(args, "l")
                                or args[:1] in (["get"], ["list"]) or len(positional(args)) < 2):
        raise Denied("git の設定の変更は、別のコマンドを動かせる項目があるので親は行わない。担当に渡す。")
    if sub in GIT_DIFFS and (sub != "stash" or args[:1] == ["show"]):
        if any(re.match(r"-[SG]", a) for a in options(args)) or has(args, "--find-object"):
            raise Denied("git %s の -S / -G は検索に当たる。%s" % (sub, NO_SEARCH))
        if has(args, "--output") or (sub == "format-patch" and not has(args, "--stdout")):
            raise Denied("git の出力をファイルに書かない。標準出力で読む。")
        if has(args, "--no-index"):
            raise Denied("git diff --no-index は差分ではなくファイルの閲覧に当たる。" + NO_READ % "対象")
    if sub == "diff":
        top = place.ask(folder, "rev-parse", "--show-toplevel") or folder
        for name in positional(args):
            path = os.path.realpath(os.path.join(folder, name))
            if os.path.isfile(path) and not path.startswith(os.path.realpath(top) + os.sep):
                raise Denied(NO_READ % name)
    if sub in ("blame", "annotate"):
        names = positional(args, ("-L", "-S", "--contents", "--ignore-rev", "--ignore-revs-file", "--since"))
        if has(args, "--contents") or not names:
            raise Denied(NO_READ % "対象")
        files.check(os.path.join(folder, names[-1]))
    if sub == "show" or (sub == "cat-file" and not short(args, "tse")):
        if has(args, "--batch", "--batch-check", "--batch-command"):
            raise Denied("git cat-file --batch は使わない。1つずつ git show で読む。")
        for name in positional(options(args)):
            kind = place.ask(folder, "cat-file", "-t", name)
            if kind == "tree":
                raise Denied("ファイルの一覧は検索に当たる。" + NO_SEARCH)
            stage = re.match(r":[0-3]:(?=.)|[^:]*:(?=[^/])", name)
            if stage:
                path = name[stage.end():]
                base = folder if re.match(r"\.\.?/", path) else place.ask(folder, "rev-parse", "--show-toplevel") or folder
                files.check(os.path.normpath(os.path.join(base, path)))
            elif kind == "blob":
                raise Denied("ファイルは REV:パス の形で指定する。")


# ---------- gh ----------

GH = set("pr issue repo run workflow release label api search auth status gist project ruleset cache browse org secret variable "
         "attestation version help".split())
_API_VALUED = {"X": "method", "f": "field", "F": "field", "H": "header", "q": "", "t": "", "p": ""}
_API_LONG = {"--method": "method", "--raw-field": "field", "--field": "field", "--header": "header", "--input": "input",
             "--jq": "", "--template": "", "--cache": "", "--hostname": "", "--preview": ""}
_MERGES = re.compile(r"\b(mergePullRequest|mergeBranch|enqueuePullRequest|enablePullRequestAutoMerge|updateRefs?|delete[A-Z]\w*)\b")


def gh_words(args):
    return positional(args, ("-R", "--repo", "--hostname"))


def api_call(args):
    """gh api の引数を読む。method は大文字、endpoint は repos/… の形にそろえる。"""
    call, names, i = dict(method="", field=[], header=[], input=None), [], 0
    args = args[args.index("api") + 1:]

    def put(kind, value):
        if kind in ("field", "header"):
            call[kind].append(value)
        elif kind:
            call[kind] = value

    while i < len(args):
        arg = args[i]
        i += 1
        if arg.startswith("--") and len(arg) > 2:
            name, sep, value = arg.partition("=")
            if name in _API_LONG:
                if not sep:
                    value, i = "".join(args[i:i + 1]), i + 1
                put(_API_LONG[name], value)
        elif arg.startswith("-") and len(arg) > 1 and arg != "--":
            for at, c in enumerate(arg[1:], 2):
                if c in _API_VALUED:
                    value = arg[at:].lstrip("=")
                    if not value:
                        value, i = "".join(args[i:i + 1]), i + 1
                    put(_API_VALUED[c], value)
                    break
        elif arg != "--":
            names.append(arg)
    path = unquote(re.sub(r"^https?://[^/]+/(api/v3/)?", "", names[0] if names else "").partition("?")[0])
    call["endpoint"] = "/".join(p for p in path.split("/") if p not in ("", "."))
    call["method"] = call["method"].upper() or ("POST" if call["field"] or call["input"] else "GET")
    return call


def graphql_text(call, stdin):
    """GraphQL の本文。ファイルから読む形などで分からなければ None。"""
    texts = list(call["field"])
    if any(re.match(r"\w+=@(?!-$)", t) for t in texts) or call["input"] not in (None, "-"):
        return None
    if call["input"] == "-" or any(t.endswith("=@-") for t in texts):
        if stdin is None:
            return None
        texts.append(stdin)
    return "\n".join(texts)


def gh_asks(args, stdin):
    words = gh_words(args)
    group, action = (words + ["", ""])[:2]
    if merging(args):
        return None if "--disable-auto" in (merge_call(args) or [()])[0] else PR_MERGE
    if (group, action) == ("pr", "close") and (has(args, "--delete-branch") or short(args, "d", "cR")):
        return "リモートのブランチの削除"
    if (group, action) == ("pr", "checkout") and (has(args, "--force") or short(args, "f", "bR")):
        return "手元のブランチの変更を捨てる操作(gh pr checkout)"
    if (group, action) == ("repo", "sync"):
        branch = created(args, "b", "--branch")[1]
        return "ブランチを上書きしうる操作(gh repo sync)" if branch and branch not in ("main", "master") else SYNC
    target = words[2:3] if action in ("deploy-key", "autolink") else [action]
    if group != "search" and any(re.search(r"(^|-)delete(-|$)", w) for w in target):
        return "GitHub 上の削除(gh %s)" % " ".join(words[:3])
    if group != "api":
        return None
    call = api_call(args)
    if call["endpoint"] == "graphql":
        text = graphql_text(call, stdin)
        if text is None:
            return OPAQUE
        found = _MERGES.findall(text) if "mutation" in text else []
        return (API_LOSS if all(name.startswith("delete") for name in found) else API_MERGE) if found else None
    if call["method"] in ("GET", "HEAD") and not any("method-override" in h.lower() for h in call["header"]):
        return None
    if re.search(r"/(merge|merges|merge-async|merge-upstream|merge-queue)(/|$)", call["endpoint"]) or call["method"] == "GET":
        return API_MERGE
    ref = re.search(r"/git/refs/(.+)", call["endpoint"])
    if call["method"] == "DELETE" or (ref and call["method"] != "POST"):
        return API_MERGE if ref and call["method"] != "DELETE" and short_ref(ref.group(1)) in ("main", "master") else API_LOSS
    return None


METHODS = {"--merge": "PR のコミットをそのまま残し、まとめるコミットを1つ足す(merge)", "--squash": "PR のコミットを1つにまとめて入れる(squash)",
           "--rebase": "PR のコミットを main の先に並べ直して入れる(rebase)"}
_MERGE_VALUED = {"-b": "--body", "-F": "--body-file", "-t": "--subject", "-A": "--author-email", "-R": "--repo", "": "--match-head-commit"}
_MERGE_SHORT = {**_MERGE_VALUED, "-m": "--merge", "-s": "--squash", "-r": "--rebase", "-d": "--delete-branch"}
_MERGE_LONG = {*_MERGE_SHORT.values(), "--auto", "--admin", "--disable-auto"}


def merging(args):
    """gh pr merge か。gh は、オプションを merge の前に書いても受け付ける。"""
    return positional(args, {*_MERGE_VALUED, *_MERGE_VALUED.values()})[:2] == ["pr", "merge"]


def merge_call(args):
    """gh pr merge の (オプションと値, 対象)。値を、本物のオプションや対象と取り違えない。gh と同じに読めると言えない書き方なら None。"""
    given, names, rest = {}, [], list(args)
    while rest:
        arg = rest.pop(0)
        if arg == "--":
            names, rest = names + rest, []
        elif not arg.startswith("-"):
            names.append(arg)
        while arg.startswith("-") and arg != "--":
            if arg.startswith("--"):
                name, sep, value = arg.partition("=")
                arg = ""
            else:                               # -sd や -b文 のように、つないだ1文字のオプション
                name, value = _MERGE_SHORT.get(arg[:2]), arg[2:]
                sep = value and name in _MERGE_VALUED.values()
                arg, value = "" if sep or not value else "-" + value, value.removeprefix("=")
            valued = name in _MERGE_VALUED.values()
            if name not in _MERGE_LONG or name in given or (sep and not valued) or (valued and not sep and not rest):
                return None
            given[name] = (value if sep else rest.pop(0)) if valued else ""
    return given, names[2:]


def merge_target(args):
    """gh pr merge に書かれた (PR の URL, 番号, 版, オプション)。対象と版を1つに決められない書き方なら Denied。"""
    given, names = merge_call(args) or ({}, [])
    sha, url = given.get("--match-head-commit", ""), names[0].rstrip("/") if len(names) == 1 else ""
    if not re.fullmatch(r"[0-9a-fA-F]{40}", sha) or not re.fullmatch(r"https://[^/\s]+/[^/\s]+/[^/\s]+/pull/\d+", url) or \
            "--auto" in given or len(given.keys() & METHODS) != 1:
        raise Denied("この書き方では、どの PR のどの版を merge するかを決められないので、実行していない。次の形で、1つだけを実行する: "
                     "gh pr merge PRの完全なURL --match-head-commit 完全なSHA --merge。--auto は使わない。"
                     "--merge は、依頼や Project の決まりがあれば --squash か --rebase にする。")
    return url, int(url.rpartition("/")[2]), sha.lower(), given


def gh_denies(args, stdin, files):
    words = gh_words(args)
    group, action = (words + ["", ""])[:2]
    if group and group not in GH:
        raise Denied("gh %s は親の範囲か判定できない。別名や拡張は使わず、必要なら担当に渡す。" % group)
    if (group, action) == ("search", "code"):
        raise Denied("gh search code は検索に当たる。" + NO_SEARCH)
    if group == "repo" and action.startswith("read-"):
        if action != "read-file" or has(args, "--output") or len(words) < 3:
            raise Denied("ファイルの一覧と書き出しはしない。" + NO_SEARCH)
        files.check("/" + words[2].lstrip("/"))
    if group != "api":
        return
    call = api_call(args)
    path, reads = call["endpoint"], call["method"] in ("GET", "HEAD")
    if path == "graphql":
        text = graphql_text(call, stdin)
        if text is None:
            raise Denied("GraphQL の本文をファイルから渡さない。--input - <<'EOF' か -f query='…' で渡す。")
        if "createCommitOnBranch" in text:
            raise Denied(DELEGATE)
        if re.search(r"\bBlob\b|\bobject\s*\(|\bfile\s*\(", text):
            raise Denied("ファイルは gh api repos/OWNER/REPO/contents/パス で1つずつ読む。" + NO_READ % "対象")
        return
    if path.startswith("search/code"):
        raise Denied("GitHub のコードの検索。" + NO_SEARCH)
    found = re.match(r"(?:repos/[^/]+/[^/]+|repositories/\d+)/(contents|git/(?:blobs|trees|commits|tags)|tarball|zipball)(?:/(.*))?$", path)
    if not found:
        return
    kind, rest = found.groups()
    if not reads:
        raise Denied("GitHub 上のファイルの変更。" + DELEGATE)
    if kind == "contents" and rest:
        files.check("/" + rest)
    elif kind not in ("git/commits", "git/tags"):
        raise Denied("ファイルの一覧やまとめての取得は検索に当たる。" + NO_SEARCH)


# ---------- 開いてよいファイル ----------

_DOCUMENT = re.compile(r"\.(md|markdown|mdx|rst|adoc|org|txt|pdf|docx)$|^(README|LICENSE|NOTICE|CHANGELOG|CONTRIBUTING|AUTHORS)$", re.I)
_NOT_DOCUMENT = re.compile(r"^(requirements.*|constraints.*|CMakeLists|robots)\.txt$", re.I)
_WORKTREE = re.compile(r"/\.claude/worktrees/[^/\s]+")
# パスの始まりの直前。差分の a/ b/、./、--stat の省略 .../ は読み飛ばす
_START = re.compile(r"(?:^|[^A-Za-z0-9_./~+%-])(?:(?:\.{1,3}/)+|[ab]/)?$")


def mentions(text, path):
    """文の中に、このファイルを指すパスがあるか。末尾の一部(workers.py や src/workers.py)でもよい。"""
    text, path = _WORKTREE.sub("", text), _WORKTREE.sub("", path)
    home = os.path.expanduser("~")
    parts = path.strip("/").split("/")
    forms = [path] + (["~" + path[len(home):]] if path.startswith(home + "/") else [])
    for form in forms + ["/".join(parts[i:]) for i in range(len(parts))]:
        at = text.find(form)
        while at >= 0:
            if not re.match(r"[A-Za-z0-9_-]|[./][A-Za-z0-9_]", text[at + len(form):][:2]) and _START.search(text[max(0, at - 16):at]):
                return True
            at = text.find(form, at + 1)
    return False


class Files:
    """この会話で、親が開いてよいファイルを決める。"""

    def __init__(self, payload):
        self.session = str(payload.get("session_id") or "")
        self.transcript = str(payload.get("transcript_path") or "")

    def check(self, path):
        if not self.allowed(path):
            raise Denied(NO_READ % path)

    def allowed(self, path):
        real = os.path.realpath(path)
        names = {os.path.basename(path), os.path.basename(real)}        # リンクの名前だけでは決めない
        if all(_DOCUMENT.search(n) and not _NOT_DOCUMENT.match(n) for n in names) or self.saved(real):
            return True
        for wait in (0, 1):                     # 会話記録は少し遅れて書かれる
            time.sleep(wait)
            if any(mentions(text, p) for text in self.sources(os.path.basename(path)) for p in {path, real}):
                return True
        return False

    def saved(self, path):
        """長すぎて保存された出力と、裏で動かしたコマンドの出力か。"""
        saved = os.path.realpath(self.transcript[:-len(".jsonl")]) if self.transcript.endswith(".jsonl") else ""
        return bool(saved and path.startswith(saved + "/tool-results/")) or bool(self.session and re.search(
            r"/claude-\d+/[^/]+/%s/tasks/[^/]+\.output$" % re.escape(self.session), path))

    def sources(self, name):
        """name が出てくる、担当の報告・差分・ユーザの発言。"""
        found, results, reports = [], {}, set()
        key = name.encode()
        lines = []
        try:
            with open(self.transcript, "rb") as f:
                for raw in f:
                    if key in raw or b"persisted-output" in raw or b'"tool_use"' in raw:
                        lines.append(raw)
        except OSError:
            pass
        calls = {}
        for raw in lines:
            try:
                row = json.loads(raw)
            except ValueError:
                continue
            if not isinstance(row, dict) or row.get("isSidechain"):
                continue
            content = (row.get("message") or {}).get("content")
            blocks = [b for b in content if isinstance(b, dict)] if isinstance(content, list) else []
            if row.get("type") == "assistant":
                for b in blocks:
                    if b.get("type") == "tool_use":
                        calls[b.get("id")] = (b.get("name"), b.get("input") or {})
            elif row.get("type") == "user":
                found += said(row, content, blocks)
                for b in blocks:
                    if b.get("type") == "tool_result":
                        results[b.get("tool_use_id")] = flat(b.get("content"))
            elif row.get("type") == "attachment":
                queued = row.get("attachment") or {}
                if queued.get("type") == "queued_command" and kind_of(queued) in ("human", "task-notification"):
                    found.append(flat(queued.get("prompt")))
        for call, (tool, given) in calls.items():
            if tool in ("Bash", "Monitor"):
                ids, diff = evidence(str(given.get("command") or ""))
                reports |= ids
                if diff and call in results:
                    found.append(whole(results[call]))
            elif tool in ("Agent", "Task") and call in results:
                found.append(whole(results[call]))
        return found + self.reports(reports)

    def reports(self, ids):
        """この会話が頼んだ担当と、worker result で読んだ担当の報告。"""
        home = os.environ.get("MEME_WORKFLOW_CLAUDE_HOME")
        folder = os.environ.get("MEME_WORKFLOW_STATE_DIR") or (
            os.path.join(home, "state") if home else "~/.local/state/meme-workflow")
        path = Path(folder).expanduser() / "workflow.db"
        if not path.is_file():
            return []
        db = sqlite3.connect(str(path), timeout=2)
        try:
            marks = ",".join("?" * len(ids))
            where = "FROM dispatches d WHERE d.parent_session=? OR d.id IN (%s)" % marks
            rows = db.execute("SELECT result, question " + where, (self.session, *ids)).fetchall()
            refs = db.execute("SELECT ref FROM artifacts WHERE dispatch_id IN (SELECT d.id %s)" % where, (self.session, *ids))
            return [str(value) for row in rows for value in row if value] + [str(r[0]) for r in refs]
        except sqlite3.Error:
            return []
        finally:
            db.close()


def flat(content):
    if isinstance(content, list):
        return "\n".join(str(b.get("text") or "") for b in content if isinstance(b, dict))
    return content if isinstance(content, str) else ""


def kind_of(row):
    return row["origin"].get("kind") if isinstance(row.get("origin"), dict) else None


def said(row, content, blocks):
    """ユーザの発言。質問への回答と、貼られた画像の場所も含む。別の会話からのメッセージは含まない。"""
    texts = [content] if isinstance(content, str) else [str(b.get("text") or "") for b in blocks if b.get("type") == "text"]
    if kind_of(row) in ("human", "task-notification"):          # task-notification は、裏のサブエージェントの報告
        return texts
    result = row.get("toolUseResult")
    if isinstance(result, dict) and isinstance(result.get("answers"), dict):
        return [flat(v) or str(v) for v in result["answers"].values()]
    return [t for t in texts if t.startswith("[Image: source:")]


def whole(text):
    """長すぎて保存された出力なら、保存先の全文。"""
    saved = re.search(r"<persisted-output>.*?saved to: ([^\n]+/tool-results/[^\n]+)", text, re.S)
    if saved:
        try:
            with open(saved.group(1).strip(), encoding="utf-8", errors="replace") as f:
                return f.read(8 << 20)
        except OSError:
            pass
    return text


# 差分と一緒に動かしてよいもの。ファイルの中身や、ほかの人が書いた文を出さない
QUIET = set("fetch add commit push pull merge rebase checkout switch rev-parse rev-list merge-base branch worktree remote".split())
_PR_TEXT = {"title", "body", "comments", "reviews", "latestReviews", "closingIssuesReferences"}


def evidence(text):
    """このコマンドで読んだ担当の試行の ID と、出力が変更の差分か。

    差分のほかに動かしたものがあっても、出力にファイルの中身などが混ざらないものだけなら、差分とみなす。
    """
    try:
        commands = split(text)
    except Unclear:
        return set(), False
    ids, diffs = set(), []
    for command in commands:
        words = bare(command)
        kind = "other"
        if words[:2] == ["meme-workflow", "worker"]:
            if words[2:3] in (["result"], ["wait"]):
                ids |= {w for w in words[3:] if re.fullmatch(r"[0-9a-f-]{36}", w)}
            kind = "quiet"
        elif words[:1] == ["git"]:
            _, sub, args, _ = git_parts(words, Place("/"))
            if sub in GIT_DIFFS | {"status"} and not (sub == "show" and any(":" in a for a in positional(options(args)))):
                kind = "diff"
            elif sub in QUIET:
                kind = "quiet"
        elif words[:1] == ["gh"]:
            names = gh_words(words[1:])
            fields = set(created(words[1:], "", "--json")[1].split(","))
            if names[:2] == ["pr", "diff"] or (names[:2] == ["pr", "view"] and "files" in fields and not fields & _PR_TEXT) or (
                    names[:1] == ["api"] and re.search(r"/pulls/\d+/files|/compare/|/commits/[^/]+$", api_call(words[1:])["endpoint"])):
                kind = "diff"
            elif names[:2] in (["pr", "create"], ["pr", "edit"], ["pr", "checks"]):
                kind = "quiet"
        diffs.append(kind)
    return ids, "diff" in diffs and "other" not in diffs


# ---------- main に入る操作の説明 ----------
#
# 読むのは、経緯を覚えていない人。何をどこに入れるか、何が変わるか、許可と拒否の結果、量と戻し方、版の順に書く。
# 何が変わるかを示せないときは、承認を出さずに Denied にする。

def visible(text):
    """画面の表示を変える文字(制御文字、エスケープ、書字方向など)を除く。"""
    text = re.sub(r"\x1b\[[0-9;?]*[ -/]*[@-~]", "", str(text)).replace("\r\n", "\n").replace("\t", " ")
    return "".join(c for c in text if c == "\n" or unicodedata.category(c) not in ("Cc", "Cf", "Cs", "Zl", "Zp"))


def one_line(text, limit=80):
    text = " ".join(visible(text).split())
    return text if len(text) <= limit else text[:limit] + "…"


_CODE, _OMITTED = re.compile(r"^[ \t]*(```|~~~).*?(?:^[ \t]*\1[ \t]*$|\Z)", re.M | re.S), "(コードの例は省略)"
_SIGNATURE = re.compile(r"\W*(co-authored-by:|signed-off-by:|generated (with|by)\b|https://claude\.ai/\S+$)", re.I)
_TELLS, _TELLS_NOT = re.compile(r"変更|変え|変わ|\bchang|\bwhat\b", re.I), re.compile(r"ない|なかった|なぜ|理由|\bnot\b|\bwhy\b", re.I)
_TAGS = re.compile(r"</?(details|summary|br|b|i|p|div|span|img|a|sub|sup|ul|ol|li|h\d|table|tr|td|th|kbd|code|pre)\b[^>]*>", re.I)


def unmarked(line):
    """Markdown の1行を、記号の無い文にする。箇条書きの - と字下げは残す。"""
    if re.fullmatch(r"[\s|:-]*|[\s*_]*", line) or _SIGNATURE.match(line):
        return ""                               # 区切り線、表の罫線、署名
    line = re.sub(r"^(\s*>)+\s?", "", line)
    line = re.sub(r"^(\s*)[*+]\s+", r"\1- ", line)
    line = re.sub(r"^(\s*- )\[([ xX])\]", lambda m: m.group(1) + ("(未)" if m.group(2) == " " else "(済)"), line)
    if line.strip().startswith("|"):
        line = " / ".join(cell.strip() for cell in line.strip().strip("|").split("|"))
    line = re.sub(r"!?\[([^\]]*)\]\([^)]*\)", r"\1", line)
    parts = re.split(r"(`[^`]+`)", line)        # コードの中の * や < は、記号ではない
    parts[::2] = [re.sub(r"(?<![\w*])\*(?=\S)([^*]+)\*(?!\w)", r"\1", re.sub(r"\*\*|~~", "", _TAGS.sub("", part))) for part in parts[::2]]
    line = "".join(parts).replace("`", "").rstrip()
    return ("  " if line[:1] == " " else "") + line.strip()


def told_changes(body):
    """PR の本文のうち、何が変わるかを述べた行。変更を述べた節を先に見て、無ければ本文の先頭から。説明が無ければ空。"""
    text = _CODE.sub(_OMITTED, re.sub(r"<!--.*?(-->|\Z)", "", visible(body or ""), flags=re.S))
    rows = []                                   # (見出しの深さ。見出しでなければ 0, 文)
    for line in text.split("\n"):
        heading = re.match(r" {0,3}(#{1,6})\s+(.*?)[\s#]*$", line)
        rows.append((len(heading.group(1)), unmarked(heading.group(2))) if heading else (0, unmarked(line)))
    parts = [rows]
    for at, (level, title) in reversed(list(enumerate(rows))):
        if level and _TELLS.search(title) and not _TELLS_NOT.search(title):
            end = next((i for i in range(at + 1, len(rows)) if 0 < rows[i][0] <= level), len(rows))
            parts.insert(0, rows[at + 1:end])
    for part in parts:
        words = "".join(line for level, line in part if not level and line != _OMITTED)
        if len(re.findall(r"\w", re.sub(r"https?://\S+", "", words))) >= 10:       # 「なし」や「Closes #1」だけでは、説明にならない
            return [line + ":" if level else line for level, line in part if line]
    return []


def block(lines, source, whole):
    """人が書いた文を、仕組みが書いた文と見分けられるように、> を付けて並べる。長ければ切り、切ったことを書く。"""
    kept = [line for line in lines if len(lines) <= 8 and sum(map(len, lines)) <= 400 or not line.startswith(" ")] or lines
    shown = []
    for line in kept[:8]:
        if shown and sum(map(len, shown)) + len(line) > 400:
            break
        shown.append(line if len(line) <= 160 else line[:160] + "…")
    rest = "" if shown == lines else "\n(長いので一部だけです。%s)" % whole
    return "%s:\n%s%s" % (source, "\n".join("> " + line for line in shown), rest)


def amount(files, added, removed):
    return "%s ファイル(%s 行を追加、%s 行を削除)" % (files, added, removed)


def listing(lines, unit, limit=5):
    lines = [one_line(line) for line in lines]
    rest = " ほか %d %s" % (len(lines) - limit, unit) if len(lines) > limit else ""
    return "%d %s(%s%s)" % (len(lines), unit, "、".join(lines[:limit]), rest)


def gh_json(args, cwd):
    """gh の応答。取れなければ None。Codex の hook は 10 秒で打ち切られるので、その前に諦める。"""
    try:
        out = subprocess.run(["gh", *args], cwd=cwd if os.path.isdir(cwd or "") else None, capture_output=True, text=True, timeout=5,
                             stdin=subprocess.DEVNULL, errors="replace")
        return json.loads(out.stdout) if out.returncode == 0 else None
    except (OSError, subprocess.SubprocessError, ValueError):
        return None


def pr_text(words, cwd):
    """gh pr merge の説明。GitHub の今の状態と合わないか、何が変わるかを示せなければ Denied。"""
    url, number, sha, given = merge_target(words[1:])
    pr = gh_json(["pr", "view", url, "--json", "number,title,body,state,headRefOid,headRefName,baseRefName,changedFiles,additions,deletions,commits"], cwd)
    if not isinstance(pr, dict) or not pr.get("headRefOid") or not pr.get("baseRefName"):
        raise Denied("PR の情報を GitHub から取れず、何が変わるかをユーザに示せないので、承認を求めずに止めた(%s)。"
                     "gh pr view で状態を確かめ、取れるようになってから、同じコマンドを実行する。" % url)
    if pr.get("state") != "OPEN":
        raise Denied("PR #%d は OPEN でない(%s)ので merge しない。" % (number, pr.get("state")))
    if pr["headRefOid"].lower() != sha or pr.get("number") != number:
        raise Denied("PR #%d の今の版は %s で、指定された %s と違うので merge しない。新しい版の動作確認からやり直す。" % (number, pr["headRefOid"], sha))
    changes = told_changes(pr.get("body"))
    if not changes:
        raise Denied("PR #%d の本文に、何が変わるかの説明が無いので、承認を求めずに止めた。説明の無い承認画面を、ユーザに見せないため。"
                     "本文に「## 何を変えたか」の節を作り、入れると何がどう変わるかを、経緯を知らない人に分かる短い日本語で書く"
                     "(gh pr edit %s --body '本文'。本文は丸ごと置き換わるので、今の本文も残して渡す)。"
                     "書いたら、同じ merge のコマンドを実行する。書く作業をユーザに頼まない。" % (number, url))
    into, commits = pr["baseRefName"], len(pr.get("commits") or [])
    more = "GitHub にある %s ブランチは消えます。" % pr.get("headRefName") if "--delete-branch" in given else ""
    more += "ブランチの保護の決まりを、管理者の権限で越えます。" if "--admin" in given else ""
    return "\n".join([
        "PR #%d「%s」を、GitHub の %s の %s に入れます。" % (number, one_line(pr.get("title") or "", 120), "/".join(url.split("/")[3:5]), into), "",
        block(changes, "何が変わるか(PR の本文から抜き出した、PR を書いた人の文)", "全文は、下の URL の PR にあります。"), "",
        "許可すると: この変更がすぐに %s に入り、PR は merge 済みになります。%s" % (into, more),
        "拒否すると: 何も変わりません。PR は開いたまま残ります。", "",
        "変更の量: %s、コミット %s 個" % (amount(pr.get("changedFiles"), pr.get("additions"), pr.get("deletions")), commits if commits < 100 else "100 以上"),
        "入れ方: " + next(METHODS[name] for name in METHODS if name in given),
        "戻し方: 自動では戻りません。戻すには、この変更を打ち消す PR を作って %s に入れます。" % into, "",
        "PR: " + url, "入れる版(コミット): " + sha])


def git_text(words, place, reason):
    """手元の git で main に入れる操作の説明。版と行き先を1つに決められないか、何が変わるかを示せなければ Denied。"""
    folder, sub, args, _ = git_parts(words, place)
    names, defaults, force = positional(args), place.defaults(folder), False
    if sub == "push":
        names = positional(args, PUSH_VALUED)
        if reason != TO_MAIN or has(args, "--repo", "--tags", "--follow-tags") or len(names) != 2:
            raise Denied("%sは、版と行き先を1つに決められないので実行しない。main のほかへ送るなら git push origin ブランチ、"
                         "main へ送るなら git push origin 名前:main の形で、1つだけ送る。" % reason)
        source, _, target = names[1].lstrip("+").partition(":")
        force = names[1].startswith("+") or has(args, "--force", "--force-with-lease") or short(args, "f", "o")
        target = short_ref(target or source)
        target = place.branch(folder) if target in ("HEAD", "@") else target
        found, base = [source], "refs/remotes/%s/%s" % (names[0], target)
        link = re.sub(r"//[^/@]*@", "//", place.ask(folder, "remote", "get-url", "--push", names[0]) or names[0])
        where = "%s の %s" % (link, target)
    elif sub in ("pull", "fetch") or has(args, "--stdin"):
        raise Denied("%sは、入る版を前もって決められないので実行しない。先に git fetch だけを行い、手元の main で "
                     "git merge --ff-only 名前 を実行する。" % reason)
    else:
        target = next((n for n in map(short_ref, names[-1:]) if sub in ("rebase", "branch") and n in defaults), "") or \
            short_ref(created(args, "BC", "--force-create")[1])
        if reason != REWRITES:
            found = entering(place, folder, sub, args)
        elif sub in ("update-ref", "symbolic-ref"):
            target, found = short_ref(names[0]), names[1:2]
        elif sub == "branch":
            moves = has(args, "--move", "--copy") or short(args, "mMcC", "u")
            target, found = short_ref(names[-1 if moves else 0]), names[:-1] if moves else names[1:2]
        else:
            found = positional(options(args), ("-B", "-C", "--force-create", "--conflict", "--reason"))[2 if sub == "worktree" else 0:][:1]
        target = target if target in defaults else place.branch(folder)
        found, base, where = found or ["HEAD"], "refs/heads/%s" % target, "手元の %s(%s)" % (target, folder)
    shas = [place.commit(folder, name) for name in found]
    if not target or None in shas:
        raise Denied("%sは、入る版か行き先を決められないので実行しない。動かす場所と、入れるブランチかコミットの SHA を、名前で1つずつ書く。" % reason)

    def log(*revisions):
        out = place.ask(folder, "log", "--format=%s", *revisions)
        return None if out is None else ["- " + one_line(line, 120) for line in out.splitlines()]
    known = place.commit(folder, base)
    new = log("--no-walk", *shas) if sub == "cherry-pick" else log(*shas, "^" + known) if known else None
    lost = log(known, *["^" + sha for sha in shas]) if known and (force or sub == "reset" or reason == REWRITES) else []
    if new is None or lost is None:
        raise Denied("%sで何が変わるかを、ユーザに示せないので、承認を求めずに止めた。%s の今の位置が手元に無い。"
                     "git fetch origin を実行してから、送り先を origin と名前で書いて、もう一度実行する。" % (reason, where))
    size = place.ask(folder, "diff", "--shortstat", known + "..." + shas[0]) if len(shas) == 1 and sub != "cherry-pick" else None
    counts = [(re.search(r"(\d+) " + unit, size or "") or ["", "0"])[1] for unit in ("file", "insertion", "deletion")]
    whole = "全部は git log で見られます。"
    facts = [block(new, "何が変わるか(新しく入るコミット %d 個の件名。コミットを書いた人の文)" % len(new), whole) if new else
             "何が変わるか: 新しく入るコミットはありません。"]
    facts += [block(lost, "%s から消えるコミット %d 個の件名" % (target, len(lost)), whole)] if lost else []
    pushed = sub == "push"
    facts += ["", "許可すると: %s が、すぐにこの内容になります。%s" % (("送り先の " if pushed else "手元の ") + target, (
        "送り先だけにあるコミットは消えます。" if force else "") if pushed else "この操作だけでは、GitHub には送られません。"),
              "拒否すると: 何も変わりません。", "",
              "変更の量: " + ("分かりません" if size is None else amount(*counts) if size else "ファイルの変更はありません"),
              "戻し方: " + ("自動では戻りません。戻すには、この変更を打ち消すコミットを作って %s に入れます。" % target if pushed else
                         "GitHub に送る前なら、git reset で、下の「今の版」に戻せます。送った後は、この変更を打ち消すコミットが要ります。"), "",
              "入れる版(コミット): " + "、".join(shas), "今の版(コミット): " + known, "コマンド: " + one_line(shlex.join(words), 300)]
    shown = [place.branch(folder) or name if name in ("HEAD", "@") else name for name in found]
    return "%s を、%s に入れます。\n\n%s" % ("、".join(one_line(name, 60) for name in shown), where, "\n".join(facts))


ALONE = "%sは、main に入る操作なので、ほかのコマンドとつながず、1つだけで実行する。"


def entry_text(words, place, reason):
    """main に入る操作の、ユーザに見せる説明。示せなければ Denied。"""
    if words[0] == "git":
        return git_text(words, place, reason)
    if reason == PR_MERGE:
        return pr_text(words, place.cwd)
    raise Denied("%sは、どの版が入り、何が変わるかをユーザに示せないので、承認を求めずに止めた。" % reason + (
        "手元の main の更新は git pull --ff-only で行う。" if reason == SYNC else
        "PR にして、gh pr merge PRの完全なURL --match-head-commit 完全なSHA --merge を使う。"))


# ---------- 元に戻せない操作の説明 ----------

UNKNOWN_LOSS = "分かりません"


def explain(words, stdin, place, reason):
    """承認画面に出す、対象と、消えるものと、戻し方。"""
    if words[0] == "git":
        target, lost, back = git_loss(words, place)
    else:
        target, lost, back = gh_loss(words, place)
    return "%s\n対象: %s\n消えるもの: %s\n戻し方: %s" % (reason, target, lost, back)


def git_loss(words, place):
    folder, sub, args, _ = git_parts(words, place)
    names, at = positional(args), "(%s)" % folder

    def ask(*command):
        out = place.ask(folder, *command)
        return None if out is None else out.splitlines()

    def show(lines, unit, none):
        return UNKNOWN_LOSS if lines is None else listing(lines, unit) if lines else none

    def edits(*paths, base=("HEAD",)):
        found = ask("diff", "--name-only", *base, "--", *paths)
        return show(found, "ファイル", "変更のあるファイルは見つかりません") + ("の、commit していない変更" if found else "")
    gone = "commit も stash もしていない変更は、戻せません。"
    if sub == "push":
        names = positional(args, PUSH_VALUED)
        refs, remote = (names, "") if has(args, "--repo") else (names[1:], names[0] if names else "origin")
        branches = [short_ref(r.lstrip("+").rpartition(":")[2]) for r in refs] or [place.branch(folder)]
        branches = [place.branch(folder) if b in ("HEAD", "@") else b for b in branches]
        lost, tips = [], []
        for ref, branch in zip(refs or ["HEAD"], branches):
            old = place.commit(folder, "refs/remotes/%s/%s" % (remote, branch))
            if has(args, "--delete", "--prune") or short(args, "d", "o") or ref.startswith(":"):
                mains = [m for m in ("refs/remotes/%s/%s" % (remote, d) for d in sorted(place.defaults(folder))) if place.commit(folder, m)]
                commits = ask("log", "--format=%h %s", old, *["^" + m for m in mains]) if old else None
                lost.append("%s のブランチ。main に無いコミットは %s" % (branch, show(commits, "個", "ありません")))
            else:
                new = place.commit(folder, ref.lstrip("+").partition(":")[0] or "HEAD")
                commits = ask("log", "--format=%h %s", old, "^" + new) if old and new else None
                lost.append("%s から、送る版に無いコミット %s" % (branch, show(commits, "個", "はありません")))
            tips.append("%s の先端は %s" % (branch, old or UNKNOWN_LOSS))
        return "%s の %s" % (remote or "リモート", "、".join(map(str, branches))), "。".join(lost) + "(最後に fetch した時点の情報)", \
            "消した後も、前の先端の SHA があれば push し直せます。" + "、".join(tips)
    if sub == "reset":
        rev = next(iter(names), "HEAD")
        return "%s を %s に戻す %s" % (place.branch(folder) or "いまのブランチ", rev, at), "%s。ブランチから外れるコミットは %s" % (
            edits(), show(ask("log", "--format=%h %s", rev + "..HEAD"), "個", "ありません")), \
            gone + "外れたコミットは、前の版 %s から戻せます。" % (place.commit(folder, "HEAD") or UNKNOWN_LOSS)
    if sub == "clean":
        known = all(re.fullmatch(r"-[dfxXq]+|--force|--quiet", a) for a in options(args) if a.startswith("-"))
        found = ask("clean", "--dry-run", *[a for a in args if a != "--quiet" and not re.fullmatch(r"-[a-zA-Z]*q[a-zA-Z]*", a)]) if known else None
        return "追跡していないファイル " + at, show(found and [re.sub(r"^Would (remove|skip repository) ", "", f) for f in found], "個", "見つかりません"), \
            "git に記録が無いので、戻せません。"
    if sub in ("restore", "checkout", "switch"):
        after = args[len(options(args)) + 1:]
        names = positional(options(args), ("--conflict", "-s", "--source"))
        whole_tree = sub == "switch" or (sub == "checkout" and (has(args, "--force") or short(args, "f", "bB")) and not after and len(names) < 2)
        if whole_tree or has(args, "--patch", "--pathspec-from-file") or short(args, "p", "sbB"):
            return "%s すべてのファイル" % at, edits(), gone
        if sub == "checkout" and not after and len(names) > 1:
            names = names[1:]
        paths = after or names
        plain_restore = sub == "restore" and not has(args, "--source", "--staged") and not short(args, "sS")
        return "%s %s" % ("、".join(paths) or "パスが無い", at), edits(*paths, base=() if plain_restore else ("HEAD",)), gone
    if sub == "stash":
        every = ask("stash", "list", "--format=%gd %s")
        if names[:1] == ["clear"]:
            return "すべての stash " + at, show(every, "個", "ありません"), "一覧から消えるので、戻すのは難しくなります。"
        name = (names[1:] or ["0"])[0]
        name = "stash@{%s}" % name if name.isdigit() else name
        title = next((line for line in every or [] if line.startswith(name + " ")), "")
        return "%s %s" % (title or name, at), show(ask("stash", "show", "--name-only", name) if title else None, "ファイル", "変更はありません") + (
            "の変更" if title else "(この stash は見つかりません)"), "消した後も、しばらくは次の SHA から戻せる場合があります: %s" % (
            place.commit(folder, name) or UNKNOWN_LOSS)
    if sub == "worktree":
        path = os.path.normpath(os.path.join(folder, os.path.expanduser("".join(names[1:2]))))
        found = place.ask(path, "status", "--porcelain")
        return "%s(ブランチ %s)" % (path, place.branch(path) or UNKNOWN_LOSS), "このフォルダと、%s" % (
            "commit していない変更(%s)" % UNKNOWN_LOSS if found is None else
            "commit していない変更 " + show([line.strip().partition(" ")[2].strip() for line in found.splitlines()], "ファイル", "はありません")), \
            gone + "commit したものはブランチに残ります。"
    if sub == "submodule":
        return "、".join(names[1:]) or "すべての submodule", "submodule の中の、commit していない変更。どのファイルかは分かりません", gone
    if sub == "branch":
        name = names[0] if names else place.branch(folder)
        return "%s %s" % (name, at), "この名前のブランチ。先端は %s" % (place.commit(folder, str(name)) or UNKNOWN_LOSS), "先端の SHA から作り直せます。"
    if sub in ("update-ref", "symbolic-ref"):
        return "%s %s" % (names[0] if names else UNKNOWN_LOSS, at), "今の指す先 %s。新しい指す先は %s" % (
            place.commit(folder, names[0]) or UNKNOWN_LOSS if names else UNKNOWN_LOSS, "".join(names[1:2]) or "ありません(消します)"), "今の指す先を、もう一度指定すると戻ります。"
    return "%s %s" % (shlex.join(words), at), "ブランチから外れたコミットを戻すための記録。どのコミットかは分かりません", "戻せません。"


def gh_loss(words, place):
    args = words[1:]
    names = gh_words(args)
    if names[:2] == ["pr", "close"]:
        where = [w for option in [created(args, "R", "--repo")[1]] if option for w in ("--repo", option)]
        pr = gh_json(["pr", "view", *names[2:3], *where, "--json", "number,title,headRefName,headRefOid"], place.cwd) or {}
        return "PR %s「%s」を閉じ、ブランチを消す" % ("#%s" % pr["number"] if pr else "".join(names[2:3]), one_line(pr.get("title") or UNKNOWN_LOSS)), \
            "%s のブランチ。先端は %s" % (pr.get("headRefName") or "head(名前は分かりません)", pr.get("headRefOid") or UNKNOWN_LOSS), "先端の SHA があれば、push し直せます。"
    if names[:2] == ["pr", "checkout"]:
        return "手元のブランチ(%s)" % place.cwd, "手元だけにあるコミット。どれかは分かりません", "reflog に残っていれば戻せます。"
    call = api_call(args) if names[:1] == ["api"] else None
    target = "%s %s" % (call["method"], call["endpoint"]) if call else shlex.join(words)
    return one_line(target, 200), "GitHub 上の、この対象。中身は分かりません", "戻せるかは分かりません。"


# ---------- 判定 ----------

def asks(words, stdin, place):
    if words[0] == "git":
        folder, sub, args, _ = git_parts(words, place)
        reason = git_asks(place, folder, sub, args)
        if sub in ("checkout", "switch", "rebase"):
            place.move(folder, sub, args)
        return reason
    if words[:3] == ["gh", "pr", "checkout"]:
        place.moved[place.cwd] = None
    return gh_asks(words[1:], stdin)


def judge_shell(payload, text):
    try:
        commands = split(text)
    except Unclear as e:
        raise Denied("このコマンドは解釈できないので動かさない。%s%s" % (e, SHELL))
    place, files, reasons = Place(str(payload.get("cwd") or os.getcwd())), Files(payload), []
    for command in commands:
        words = bare(command)
        name = words[0] if words else ""
        if name == "meme-workflow":
            continue
        if name == "git":
            folder, sub, args, problem = git_parts(words, place)
            if problem:
                raise Denied(problem)
            git_denies(place, folder, sub, args, files)
        elif name == "gh":
            gh_denies(words[1:], command.stdin, files)
        else:
            hint = {"cd": "場所は git -C、gh -R、--cwd で指定する。"}.get(
                name, "環境変数の前置きを外す。" if "=" in name else "ほかの作業は担当に渡す(meme-workflow worker start / worker send)。")
            raise Denied("%s は動かせない。%s%s" % (name[:40] or "空のコマンド", SHELL, hint))
        reason = asks(words, command.stdin, place)
        if reason and enters(reason):
            if len(commands) > 1:
                raise Denied(ALONE % reason)
            return entry_text(words, place, reason)
        if reason:
            reasons.append(explain(words, command.stdin, place, reason))
    return approval_of(reasons, len(commands))


def approval_of(reasons, count):
    """元に戻せない操作の承認画面の文。1回の許可で全部が動くので、つないだものはすべて見せる。"""
    if not reasons:
        return None
    note = "つないだコマンドなので、先に動くものの結果で、消えるものは変わりえます。\n" if count > 1 else ""
    return "元に戻せない操作です。\n\n%s\n\n%sやめるとき: この画面で拒否を選びます。何も変わりません。" % ("\n\n".join(reasons), note)


def scan(payload, text):
    """サブエージェントのシェルから、確認の要る操作だけを探す。止めるのは、main に入る操作の説明を作れないときだけ。"""
    place = Place(str(payload.get("cwd") or os.getcwd()))
    moved = re.match(r"\s*cd\s+([^\s;&|$`'\"]+)\s*(?:&&|;|\n)", text)
    if moved:
        place.cwd = os.path.normpath(os.path.join(place.cwd, os.path.expanduser(moved.group(1))))
    reasons, found = [], loose(text)
    for words, stdin, _ in found:
        reason = asks(words, stdin, place)
        if reason and enters(reason):
            if len(found) > 1:
                raise Denied(ALONE % reason)
            return entry_text(words, place, reason)
        if reason:
            reasons.append(explain(words, stdin, place, reason))
    return approval_of(reasons, len(found))


def judge(payload):
    """(allow / ask / deny / None, 理由)。None は、ふだんの権限の判定に任せる。"""
    tool, given = str(payload.get("tool_name") or ""), payload.get("tool_input")
    given = given if isinstance(given, dict) else {}
    helper, command = bool(payload.get("agent_id")), given.get("command")
    try:
        if tool in ("Bash", "Monitor"):
            if not isinstance(command, str):
                return None, ""                 # Monitor の WebSocket
            reason = scan(payload, command) if helper else judge_shell(payload, command)
            if reason:
                return "ask", reason
            return (None, "") if helper else ("allow", "")
        if helper:
            return None, ""
        if tool == "Read":
            path = os.path.expanduser(str(given.get("file_path") or ""))
            Files(payload).check(os.path.normpath(os.path.join(str(payload.get("cwd") or ""), path)))
            return "allow", ""
        if tool in ("Grep", "Glob", "LSP"):
            raise Denied(NO_SEARCH)
        if tool in ("Edit", "Write", "MultiEdit", "NotebookEdit"):
            raise Denied("親はファイルを直接書かない。Note は meme-workflow note write / note set で書く。" + DELEGATE)
    except Denied as e:
        return "deny", str(e)
    return None, ""


# ---------- Codex ----------
#
# Codex の承認は rules(codex_parent.rules)が出す。rules は前方一致で、書き方を変えたものには一致しない。
# この hook は、許可が要る操作のうち、rules が承認を出さない書き方を断り、出す書き方を案内する。
# Codex の hook は ask を受け付けず、返すとそのまま実行される。必ず deny を使う。
#
# 承認の画面には hook の文を出せない。main に入る操作を親から求めるときは、説明が会話に出ていなければ承認に進めない。
# ユーザが merge を指示したときは、説明を求めずに承認に進める(unexplained)。

RULES = Path(__file__).resolve().parent.parent / "rules" / "meme-workflow.rules"      # skills install が、2つを並べて置く
# (理由に含まれる語, 案内する形)。どれも、そのまま打てば rules の prompt に一致する(試験で全部を確かめる)
_FORMS = ((PR_MERGE, ["gh pr merge URL --match-head-commit SHA --merge"]), (API_MERGE, ["gh pr merge URL --match-head-commit SHA --merge"]),
          (TO_MAIN, ["git push origin main"]), ("main に別のブランチ", ["git merge --ff-only ブランチ"]),
          (API_LOSS, ["git push origin --delete ブランチ", "git push --force origin ブランチ"]), ("強制 push", ["git push --force origin ブランチ"]),
          ("リモートのブランチの削除", ["git push origin --delete ブランチ"]), ("git reset", ["git reset --hard コミット"]), ("git clean", ["git clean -f"]),
          ("git restore", ["git restore -- パス"]), ("stash", ["git stash drop 番号"]), ("git checkout", ["git checkout -- パス", "git checkout -f ブランチ"]),
          ("git switch", ["git checkout -f ブランチ"]), ("gh pr checkout", ["git checkout -f ブランチ"]),
          ("git submodule", ["git submodule update --force", "git submodule deinit --force パス"]),
          ("worktree", ["git worktree remove --force パス"]), ("main のブランチの削除", ["git update-ref -d refs/heads/ブランチ"]),
          ("書き換え", ["git update-ref refs/heads/ブランチ コミット"]), ("記録", ["git reflog expire --all", "git reflog delete 'HEAD@{番号}'", "git gc --prune=now"]),
          ("gh repo sync", ["gh repo sync リポジトリ --branch ブランチ"]))
LEAD = "この後に、実行してよいかを選ぶ承認画面が出ます。その画面には説明が出ないので、先にここに書きます。\n\n"
SAY = """ユーザが merge を指示していないのに、main に入る操作の説明が会話に出ていないので、実行していない。Codex の承認画面には説明を出せないので、先に会話で読めるようにする。
次の2本の線の間の文を、一字も変えず、省かず、自分の発言として会話に出す。続けて、同じコマンドだけを実行する。ほかの質問は挟まない。拒否されたら、やり直さずに止める。
----------
%s
----------"""
UNSEEN = "この会話(codex exec かサブエージェント)の発言は、ユーザの画面に出ないので、main に入る操作の説明を示せない。実行せず、親に報告する。"


# ユーザの発言の1つの文から、main に入れる指示と、止める指示を読む。どちらとも言えない文(質問、報告、仮定)は、前の指示を変えない。
# 指示を読み落としても、説明が1回出るだけで済む。指示でないものを指示と読むと、説明なしで承認を求めてしまうので、迷う形は入れない
_ENTER = r"(?:(?:マ|ま|(?<!リ)ア)ー[ジじ]|merge|(?:main|master)\s*(?:に|へ)\s*(?:push|プッシュ|反映))\s*[をもはで]?\s*"
_STOP = re.compile(_ENTER + r"(?:し(?:ないで|ないこと|ないよう|ちゃ|ては|なくて|てほしくない|て欲しくない)|す(?:るな(?!ら)|んな)|待|まって|まだ|やめ|止め|禁止|不要|後で|あとで|だめ|ダメ|駄目)"
                   r"|(?:don'?t|do not|never|not)\s+merge", re.I)
_GO = re.compile(_ENTER + r"(?:しろ|しとけ|しといて|せよ|しなさい|しましょう|しよう|やって|やれ|お願い|おねがい|頼|たのむ|よろしく"
                 r"|して(?!い?[なるたま]|あ[るっ]|は|も(?:いい|良い|よい)|(?:いい|良い|よい|大丈夫)(?:です)?か|何|どう|(?:ほし|欲し)くな|くれな(?!い[?？か])))"
                 r"|^\s*(?:(?:please|ok|okay|yes|now|just|go ahead and)[\s,]+)*merge\b(?!\s+(?:conflict|commit))", re.I)
_BARE = re.compile(r"^.{0,20}(?:マージ|(?<![a-z])merge)$", re.I)
_SAID_IF = re.compile(r"(?:って|と)(?:言った|いった|言われた)(?:ら|とき|時|場合)")
_MANY = re.compile(r"全部|ぜんぶ|すべて|全て|全PR|両方|どっちも|まとめて|[2-9２-９二三四五][つ件個本]|\b(?:all|both)\b", re.I)


def ordered(text):
    """main に入れる指示なら True、止める指示なら False、どちらでもなければ None。1つの発言に両方あれば、後のほう。"""
    text, found = re.sub(r"```.*?(?:```|\Z)|「[^」]*」|`[^`\n]*`|^\s*>.*$", " ", text, flags=re.S | re.M), None
    for part in re.findall(r"[^。！!\n、,?？]+[?？]?", text):
        part = part.strip()
        if _SAID_IF.search(part) or (part[-1:] in ("?", "？") and not re.search(r"くれ|もらえ|くださ", part)):
            continue
        if _STOP.search(part):
            found = False
        elif _GO.search(part) or _BARE.search(part):
            found = True
    return found


def typed(content):
    """Codex の記録の user の発言のうち、ユーザが打った文。AGENTS.md や環境の情報も user として記録されるので除く。"""
    parts = [str(b.get("text") or "") for b in content if isinstance(b, dict)] if isinstance(content, list) else [flat(content)]
    parts = [part for part in parts if not re.match(r"\s*(?:<[a-zA-Z_]|# AGENTS\.md instructions)", part)]
    return re.split(r"## My request for Codex:?", "\n".join(parts))[-1].strip()


def entry_key(text):
    """main に入れるコマンドの対象。PR の番号か、手元の git なら "git"。そうでなければ None。"""
    text = re.sub(r"[\\\"',\[\]]+", " ", text)
    merge = re.search(r"\bpr\s+merge\b.*?/pull/(\d+)", text, re.S)
    return merge.group(1) if merge else "git" if re.search(r"\bgit\s+(?:merge\s+--ff-only|push\s[^;&|]*\b(?:main|master)\b)", text) else None


def covers(order, tries, latest, key):
    """指示 order が、対象 key を指すか。番号が無ければ、指示の後に最初に実行しようとした対象だけを指す。次の PR に使い回さない。"""
    if key in re.findall(r"(?:#|/pull/|PR\s*)(\d+)", order, re.I):
        return True
    if re.search(r"(?:PR\s*#?|プルリク\s*#?|/pull/)\d+", order, re.I):
        return False
    return not tries or key == tries[0] or bool(_MANY.search(order)) and (latest or key in tries)


def unexplained(payload, key, explain_it):
    """main に入る操作を止める理由。次のどちらかなら None。
    - ユーザが、この対象を main に入れるように指示している。説明は求めない
    - 親が、説明を全部、1つの発言として会話に出している。空白と改行の違いは見ない"""
    text = None
    for wait in (0, 1):                         # 会話の記録は少し遅れて書かれる
        time.sleep(wait)
        order, tries, latest, spoken = None, [], False, []
        try:
            with open(str(payload.get("transcript_path") or ""), "rb") as f:
                for raw in f:
                    if not re.search(rb'"session_meta"|"assistant"|"user"|_call"', raw):
                        continue
                    try:
                        row = json.loads(raw)
                    except ValueError:
                        continue
                    p = row.get("payload") if isinstance(row, dict) and isinstance(row.get("payload"), dict) else {}
                    if row.get("type") == "session_meta" and p.get("source") not in ("cli", "vscode"):
                        return UNSEEN
                    if row.get("type") != "response_item":
                        continue
                    if p.get("type") in ("function_call", "custom_tool_call", "local_shell_call"):
                        tried = entry_key(json.dumps([p.get("arguments"), p.get("input"), p.get("action")], ensure_ascii=False))
                        tries += [tried] if tried else []
                    elif p.get("type") == "message" and p.get("role") == "assistant":
                        spoken.append("".join(flat(p.get("content")).split()))
                    elif p.get("type") == "message" and p.get("role") == "user":
                        words = typed(p.get("content"))
                        if words:
                            told, latest = ordered(words), False
                            if told is not None:
                                order, tries, latest = words if told else None, [], True
        except OSError:
            pass
        if order and covers(order, tries, latest, key):
            return None
        if text is None:
            text = LEAD + explain_it()
        if any("".join(text.split()) in said_it for said_it in spoken):
            return None
    return SAY % text


QUOTES ="HEAD~1 や stash@{0} のように ~ ^ { } を含む値は、'HEAD~1' と引用符で囲む。"


def rules_of(path):
    """rules のファイルの [(語の並び, 決定)]。読めなければ空(承認が出ると言えないので、許可が要る操作は断る)。"""
    try:
        calls = [n.value for n in ast.parse(Path(path).read_text(encoding="utf-8")).body]
        given = [{k.arg: ast.literal_eval(k.value) for k in call.keywords} for call in calls]
        return [(rule["pattern"], rule["decision"]) for rule in given]
    except (OSError, ValueError, SyntaxError, AttributeError, KeyError):
        return []


def decided(words, rules, decision):
    return any(kind == decision and len(words) >= len(pattern) and all(
        word == want or (isinstance(want, list) and word in want) for word, want in zip(words, pattern)) for pattern, kind in rules)


def plain(text):
    """Codex が1つずつのコマンドに分けて、rules と照合できる形か。リダイレクト、heredoc、変数などがあると、全体が1つとして扱われる。"""
    rest = re.sub(r"'[^']*'|\"(?:[^\"$`\\]|\\(?![$`\"\\\n]))*\"", "x", text)
    return bool(re.fullmatch(r"[\w\s./:@%+,=;|&-]*", rest)) and not re.search(r"(?<!&)&(?!&)|(?:^|\s)=", rest)


UNKNOWN = "/dev/null"                           # 決められない場所。git は動かないので、ブランチは None になる
_BLOCKS = dict.fromkeys("if while until for case select {".split(), 1)
_BLOCKS.update(dict.fromkeys("fi done esac }".split(), -1))


class Walk(Place):
    """cd などを追って、git が動きうる場所をすべて覚える。here のどれか1つでも main なら、main とみなす。"""

    def __init__(self, cwd, cdpath=False):
        super().__init__(cwd)
        self.here, self.skipped = {cwd}, set()  # skipped は、&& の途中の cd が動かなかったときの場所
        self.link, self.depth, self.outer, self.tops, self.cdpath = "", 0, [], {}, cdpath

    def top(self, folder):
        """同じ作業ツリーの中なら、どのフォルダからでも、移ったブランチを見つけられるようにする。"""
        if folder not in self.tops:
            self.tops[folder] = self.ask(folder, "rev-parse", "--show-toplevel") or folder
        return self.tops[folder]

    def branch(self, folder):
        return super().branch(self.top(folder))

    def move(self, folder, sub, args):
        top = self.top(folder)
        super().move(top, sub, args)
        # 変数で渡した名前は、main かもしれない。-b と -c は新しく作るので、main ではない
        if "$" in (self.moved.get(top) or "") and not created(args, "bc", "--create", "--orphan")[0]:
            self.moved[top] = None

    def enter(self):
        self.outer.append((self.here, self.skipped, self.link, self.depth))
        self.here, self.skipped, self.link, self.depth = set(self.here), set(self.skipped), "", 0

    def leave(self):
        self.here, self.skipped, _, self.depth = self.outer.pop()
        self.link = ")"

    def target(self, folder, words):
        """cd の移動先。変数、cd -、popd などは決められない。"""
        args = [w for w in words[1:] if not re.fullmatch(r"-[LPe]+|--", w)]
        name = os.path.expanduser(args[0] if args else "~")
        if words[0] == "popd" or len(args) > 1 or (words[0] == "pushd" and not args) or re.search(r"[$*?\[{]|^[-+~]", name) or \
                (not os.path.isabs(name) and (folder == UNKNOWN or self.cdpath)):
            return UNKNOWN
        path = os.path.join(folder, name)
        return os.path.realpath(path) if "-P" in words else os.path.normpath(path)

    def follow(self, words, after):
        """1つのコマンドが終わった後の場所。cd が動かないこともありうるなら、元の場所も残す。"""
        if not words and self.link in ("&&", "||", "|") and after in ("\n", "("):
            return                              # && の後の改行は、続き
        while words and (words[0] in _KEYWORDS or words[0] in _BLOCKS):
            self.depth, words = max(0, self.depth + _BLOCKS.get(words[0], 0)), words[1:]
        while words and (words[0] in ("command", "builtin") or re.match(r"[A-Za-z_]\w*=", words[0])):
            words = words[1:]
        if words and words[0] in ("cd", "chdir", "pushd", "popd"):
            targets = {self.target(folder, words) for folder in self.here}
            if self.link in ("||", "|") or after in ("|", "&"):
                self.here = self.here | targets
            else:
                if self.link == "&&" or self.depth or not all(map(os.path.isdir, targets)):
                    self.skipped = self.skipped | self.here
                self.here = targets
        if after != "&&":
            self.here, self.skipped = self.here | self.skipped, set()
        self.link = after


def walk(text, place, nested=False):
    """loose と同じものを1つずつ返す。返した時点で、place.here はそのコマンドが動く場所になっている。"""
    def inner(text, shell):
        if shell:
            place.enter()
        yield from walk(text, place, True)
        if shell:
            place.leave()

    for step in steps(text, nested):
        if step == "(":
            place.enter()
        elif step == ")":
            place.leave()
        else:
            command, bare_form = step
            words, here = command.words, place.here
            if any(re.match(r"GIT_(DIR|WORK_TREE)=", w) for w in words):
                place.here = here = {UNKNOWN}
            names = [os.path.basename(w) for w in words]
            stop = next((i for i, name in enumerate(names) if name in _SHELLS | {"git", "gh"}), 0)
            folder = "env" in names[:stop] and created(words[names.index("env") + 1:stop], "C", "--chdir")[1]
            if folder:
                place.here = {place.target(old, ["cd", folder]) for old in here}
            yield from unwrap(words, command.stdin, bare_form, inner)
            if folder:
                place.here = here
            place.follow(words, command.after)


def unsure_reset(words, place):
    """場所を決められず、パスかコミットかも決められない名前に reset するか。"""
    folder, sub, args, _ = git_parts(words, place) if words[0] == "git" else ("", "", [], None)
    names = positional(options(args))
    return ENTERS % sub if sub == "reset" and len(names) == 1 and place.branch(folder) is None and not place.inside(folder, names[0]) else None


def left_to_codex(words, stdin, place, reason, rules):
    """Claude の親では確認を出すが、Codex では断らず、ふだんの承認に任せるもの。断ると、動かす道が無くなる。"""
    if words[0] == "git":
        folder, sub, args, _ = git_parts(words, place)
        if sub == "push":                       # 試すだけの push と、タグだけの push
            return has(args, "--dry-run") or short(args, "n", "o") or (
                has(args, "--tags") and reason.startswith(("push(", "main への")) and len(positional(args, ("-o", "--push-option"))) < 2)
        if sub != "checkout" or has(args, "--force", "--patch", "--pathspec-from-file") or short(args, "fp", "bB") or created(args, "B")[0]:
            return False
        names, paths = positional(options(args), ("--conflict",)), args[len(options(args)) + 1:]
        if has(args, "--ours", "--theirs"):     # 衝突の解決。衝突していないファイルでは、変更を捨てる
            return all(os.path.isfile(os.path.join(folder, n)) and place.ask(folder, "ls-files", "-u", "--", n) for n in names + paths)
        # 変数と、そこに無い名前(この前の fetch や clone で届くブランチなど)は、パスと言い切れない
        return len(names) == 1 and not paths and ("$" in names[0] or not (
            re.search(r"[*?\[{]|^:", names[0]) or os.path.lexists(os.path.join(folder, names[0]))))
    if words[1:2] == ["api"] or "api" in gh_words(words[1:])[:1]:
        call = api_call(words[1:])
        if call["endpoint"] == "graphql":
            found = _MERGES.findall(graphql_text(call, stdin) or "")
            return bool(found) and not any(re.match(r"(?!delete)|delete(Ref|Branch|Repository)", name) for name in found)
        # DELETE は、ref とブランチ(リポジトリごとの削除を含む)だけを断る。コメントやラベルの削除は止めない
        return call["method"] == "DELETE" and not re.search(
            r"/git/refs(/|$)|/branches/|^repos/[^/]+/[^/]+$|/(merge|merges|merge-async|merge-upstream|merge-queue)(/|$)", call["endpoint"])
    return bool(rules) and reason.startswith("GitHub 上の削除") and not decided(["gh", *gh_words(words[1:])], rules, "prompt")


def advice(words, place, reason, rules):
    """断った後に、何を打てばよいか。"""
    if not rules:
        return ("承認の規則(rules/meme-workflow.rules)が入っていないので、ユーザの承認が出ない。この操作はせず、"
                "meme-workflow の README の「Codex の hook の登録」の続きをユーザに頼む。")
    endpoint = api_call(words[1:])["endpoint"] if words[0] == "gh" and "api" in words else ""
    where = "場所は -C や cd でなく作業フォルダ(workdir)で指定し、リダイレクト・heredoc・変数を使わない。" + ("-R は最後に書く。" if words[0] == "gh" else QUOTES)
    if reason.startswith(("push(", "main に別の")) and place.branch(git_parts(words, place)[0]) is None:
        return "動かす場所のブランチを確かめられない。cd も -C も使わず、作業フォルダ(workdir)を指定して、同じ git のコマンドだけを実行する。"
    if reason.startswith(("push(", "まとめての", ALL_BRANCHES)):
        return "行き先のブランチを名前で書く: git push origin ブランチ。" + where
    if reason.startswith("中身を"):
        return "本文をファイルでなく引数で渡す: gh api graphql -f query='…'。"
    if "/branches/" in endpoint:
        return "ブランチの保護の設定を消す操作には、承認の出る形が無い。ユーザに GitHub の画面で行ってもらう。"
    if reason == SYNC:
        return "手元の main の更新は git pull --ff-only で行う。" + where
    forms = next((forms for key, forms in _FORMS if key in reason), None)
    if re.fullmatch(r"repos/[^/]+/[^/]+", endpoint):
        forms = ["gh repo delete リポジトリ"]
    return "この書き方では、ユーザの承認が出ない。次の形で、1つだけを実行する: %s。%s" % (
        " / ".join(forms or ["gh %s 名前" % " ".join(gh_words(words[1:])[:2])]), where)


def judge_codex(payload, rules):
    """断る理由。無ければ None(Codex の rules と承認に任せる)。"""
    text = (payload.get("tool_input") or {}).get("command")
    if payload.get("tool_name") != "Bash" or not isinstance(text, str):
        return None
    if makes_simulator(text):
        return SIMULATOR
    place, readable = Walk(str(payload.get("cwd") or os.getcwd()), "CDPATH" in text), plain(text)
    alone = sum(step not in ("(", ")") and bool(step[0].words) for step in steps(text, False)) == 1
    for words, stdin, bare_form in walk(text, place):
        matched = readable and bare_form
        prompts = matched and decided(words, rules, "prompt")
        moved, after = dict(place.moved), {}
        for folder in sorted(place.here):
            place.cwd, place.moved = folder, dict(moved)
            if any(w.partition("=")[0] == "--git-dir" for w in words[1:]):
                place.cwd = UNKNOWN
            reason = asks(words, stdin, place) or unsure_reset(words, place)
            after.update((k, v) for k, v in place.moved.items() if k not in moved or moved[k] != v)
            if not reason or left_to_codex(words, stdin, place, reason, rules):
                continue
            if not prompts:
                return "%s。%s" % (reason, advice(words, place, reason, rules))
            if enters(reason):
                def explain_it():
                    if not alone:
                        raise Denied(ALONE % reason)
                    return entry_text(words, place, reason)
                try:
                    key = str(merge_target(words[1:])[1]) if reason == PR_MERGE else "git"
                    problem = unexplained(payload, key, explain_it)
                except Denied as e:
                    problem = str(e)
                if problem:
                    return problem
        place.moved = {**moved, **after}
        if matched and words[0] == "git" and decided(words, rules, "allow"):
            _, sub, args, _ = git_parts(words, place)
            if has(args, "--upload-pack", "--receive-pack", "--exec") or (sub == "rebase" and short(args, "x", "sXC")) or \
                    (sub in GIT_DIFFS and has(args, "--output")):
                return ("git %s は承認なしでサンドボックスの外で動くので、別のコマンドを動かすオプションや、"
                        "ファイルに書き出すオプションは使えない。外して実行する。" % sub)
    return None


def codex(payload_text, path):
    try:
        reason = judge_codex(json.loads(payload_text), rules_of(path))
    except Exception as e:                      # git と gh のほかは、判定の失敗で止めない
        reason = "操作の判定に失敗した(%s: %s)。ユーザに伝える。" % (type(e).__name__, e) if re.search(r"\b(git|gh)\b", payload_text) else None
    return ("deny", reason) if reason else (None, "")


# ---------- 起動 ----------

# どのモードでも確認が出るように、hook とは別に規則でも持つ。hook は書き方の違いまで見る。
# hook が確認なしで通すもの(git clean -n、git restore --staged)に一致するものは入れない
ASK = ["gh pr merge *", "git push --force*", "git push -f *", "git push * --force*", "git push * -f", "git push * +*",
       "git push --delete *", "git push -d *", "git push * --delete *", "git push * :*", "git push * main", "git push * master",
       "git push *:main", "git push *:master", "git reset --hard*", "git reset * --hard*", "git restore .", "git restore -- *",
       "git clean -f*", "git clean --force*", "git stash drop *", "git stash clear *", "git checkout -- *", "git checkout * -- *"]


def settings(script=__file__):
    """Claude Code の親にだけ --settings で渡す設定。script は、この hook の置き場所。"""
    hook = {"type": "command", "command": sys.executable, "args": ["-I", str(Path(script).resolve())],
            "timeout": 30, "onFailure": "block"}
    # env は、この設定で開いた会話かを hooks/note-sync.py が見分けるため
    return {"env": {"MEME_WORKFLOW_GUARD": "1"}, "permissions": {"allow": ["mcp__meme-gtd__*"], "ask": ["Bash(%s)" % a for a in ASK]},
            "hooks": {"PreToolUse": [{"matcher": "Bash|Monitor|Read|Grep|Glob|LSP|Edit|Write|MultiEdit|NotebookEdit",
                                      "hooks": [hook]}]}}


def worker_settings(script=__file__, monitor=False, bash_guard=True):
    """Claude の担当に --settings で渡す設定。"""
    hook = {"type": "command", "command": sys.executable, "args": ["-I", str(Path(script).resolve()), "--worker"], "timeout": 10}
    hooks = {"PreToolUse": [{"matcher": "Bash", "hooks": [hook]}]} if bash_guard else {}
    settings = {"hooks": hooks}
    if monitor:
        hooks["PostToolBatch"] = [{"hooks": [dict(hook, args=[*hook["args"][:-1], "--worker-context"])]}]
        settings["bashOutputMaxChars"] = 12000
    return settings


def worker_context():
    """Read the runner's signal after a whole tool batch, without granting tools or permission."""
    while sys.stdin.buffer.read(65536):
        pass
    path = os.getenv("MEME_WORKFLOW_CONTEXT_STATUS")
    try:
        if not path or Path(path).read_text(encoding="utf-8").strip() != "checkpoint":
            return
    except OSError:
        return
    print(json.dumps({"hookSpecificOutput": {"hookEventName": "PostToolBatch", "additionalContext":
          "meme-workflow が交代を要求しました。完了の報告や質問があれば優先してください。残件があれば"
          "完了済みの操作と結果を Note に含め、依頼にある worker_yield を最終応答にしてください。"}}, ensure_ascii=False))


def main(argv=()):
    if argv[:1] == ["--worker-context"]:
        return worker_context()
    if argv[:1] == ["--codex"]:
        decision, reason = codex(sys.stdin.read(), argv[1] if argv[1:] else RULES)
    elif argv[:1] == ["--worker"]:
        try:
            reason = judge_worker(json.load(sys.stdin))
        except Exception:                       # 判定の失敗で、担当の作業を止めない
            reason = None
        decision = "deny" if reason else None
    else:
        try:
            decision, reason = judge(json.load(sys.stdin))
        except Exception as e:                  # 判定できないものを素通りさせない
            decision, reason = "deny", "親の操作の判定に失敗した(%s: %s)。ユーザに伝える。" % (type(e).__name__, e)
    if decision:
        print(json.dumps({"hookSpecificOutput": {"hookEventName": "PreToolUse", "permissionDecision": decision,
                                                 "permissionDecisionReason": "[meme-workflow] " + reason if reason else ""}},
                         ensure_ascii=False))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
