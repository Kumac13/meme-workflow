"""一覧の1回の見直しで使う tmux の読み取りを、1回の起動にまとめる。

tmux を起動している間、一覧はキーを受け取れない。前の同じ見直しで使った読み取りを、最初にまとめて行い、答えを渡す。
答えの無いもの(初めてのもの、対象が無くなったもの)は、呼んだ側がその場で読む。
読み取り以外のコマンドを送ったら、残りの答えは古いので捨てる。答えを渡すのは、together の中の、そのスレッドだけ。
別のスレッドで先に fetch した答えは、together に渡せば使える。
"""
import subprocess
import threading
import uuid
from contextlib import contextmanager

MARK = "mw-" + uuid.uuid4().hex      # 答えの区切り
_used = {}                           # 見直しの名前 → 前の回に使った読み取り
_now = threading.local()             # answers: {引数: 答え} / used: この回に使った読み取り


def is_read(args) -> bool:
    return ";" not in args and (args[:1] in (("list-panes",), ("list-keys",), ("show-options",))
                                or args[:2] == ("display-message", "-p"))


def expect(name, commands) -> None:
    """見直し name で最初に使う読み取りを、前の回が無くても1回にまとめられるよう、先に決めておく。"""
    _used[name] = tuple(commands)


def answer(args):
    """まとめて読んだ答え。無ければ None。tmux を起動する前に、いつも呼ぶ。"""
    answers = getattr(_now, "answers", None)
    if answers is None:
        return None
    if not is_read(args):
        answers.clear()
        return None
    _now.used[args] = None
    return answers.get(args)


def forget(args=None) -> None:
    """残りの答え(args があれば、その読み取りの答えだけ)を捨てる。右のペインや居場所を変える直前の確認は、その場で読む。"""
    answers = getattr(_now, "answers", None)
    if answers and args is None:
        answers.clear()
    elif answers:
        answers.pop(args, None)


def fetch(name) -> dict:
    """前の同じ見直しで使った読み取りを、まとめて行った答え。"""
    known = _used.get(name, ())
    answers = {}
    if known:
        command = [arg for args in known for arg in (*args, ";", "display-message", "-p", MARK, ";")][:-1]
        try:
            out = subprocess.run(["tmux", *command], capture_output=True, text=True, errors="replace", timeout=5).stdout
        except (OSError, subprocess.SubprocessError):
            out = ""
        # 失敗したコマンドから後は、tmux が行わない。区切りまで届いたものだけを使う
        answers = dict(zip(known, out.split(MARK + "\n")[:-1]))
    return answers


@contextmanager
def together(name, answers=None, keep=False):
    """answers は、先に fetch した答え。keep なら、この回に使わなくても、答えの出た読み取りを次の回もまとめて読む。"""
    answers = fetch(name) if answers is None else answers
    before = getattr(_now, "answers", None), getattr(_now, "used", None)      # 中で重ねて使えば、終わったら外の答えに戻す
    _now.answers, _now.used = answers, dict.fromkeys(answers) if keep else {}
    try:
        yield
    finally:
        _used[name] = tuple(_now.used)
        _now.answers, _now.used = before
