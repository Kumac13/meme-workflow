"""テストが本物の claude / codex を起動できないよう、macOS の sandbox-exec の中でテストを始め直す。

import した時点で効く。discover は、このフォルダ(パッケージ)を test_*.py より先に必ず読む。1ファイルを直接流しても
効くよう、test_*.py は `import guard` を書く(1つでも無ければ始めない)。効かせられないときは、テストを始めずに終わる。
"""
import ctypes
import json
import os
from pathlib import Path
import re
import sys

TESTS = Path(__file__).resolve().parents[1]
STARTED = "MEME_WORKFLOW_TEST_GUARD"
TEMP = r"^/private/(tmp|var/folders)/"          # 代役の置き場
NAMES = r"/([Cc]laude|[Cc]odex)(\.exe|\.js)?$"  # 一時フォルダの外では、この名前のものを実行できない
# sandbox の外にいるもの(launchd、アプリ)に起動を頼む道
OUTSIDE = ("/usr/bin/open", "/bin/launchctl")


def real():
    """いまの PATH から見つかる本物の、リンク先の実体。名前が claude / codex でなくても止めるため、流すたびに求める。"""
    found = {os.path.realpath(os.path.join(place, name)) for place in os.environ.get("PATH", "").split(":") if place
             for name in ("claude", "codex") if os.path.exists(os.path.join(place, name))}
    return sorted(path for path in found if not re.match(TEMP, path))


def profile():
    def text(value):
        return json.dumps(value, ensure_ascii=False)
    paths = " ".join("(literal %s)" % text(path) for path in (*real(), *OUTSIDE))
    user = os.environ.get("TMUX", "").split(",")[0]
    return "\n".join((
        "(version 1)", "(allow default)",
        # ps は setuid なので、sandbox の中のままでは動かない
        '(allow process-exec (with no-sandbox) (literal "/bin/ps"))',
        '(deny process-exec* (require-all (regex #"%s") (require-not (regex #"%s"))))' % (NAMES, TEMP),
        "(deny process-exec* %s)" % paths,
        # 普段の tmux server は sandbox の外にいる。つなげると、そこで起動できてしまう
        '(deny network-outbound (require-all (regex #"^/private/tmp/tmux-[0-9]+/") (require-not (regex #"/mw-test-[^/]*$"))))',
        "(deny network-outbound (literal %s))" % text(os.path.realpath(user)) if user else ""))


def denied(path):
    """このプロセスから path を実行できないか。実行はせずに、OS の判定だけを聞く。"""
    check = ctypes.CDLL(None).sandbox_check
    check.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int]
    by_path, quiet = 1, 0x40000000
    return check(os.getpid(), b"process-exec*", by_path | quiet, ctypes.c_char_p(os.fsencode(path))) == 1


def arguments():
    if hasattr(sys, "orig_argv"):
        return sys.orig_argv[1:]
    count, values = ctypes.c_int(), ctypes.POINTER(ctypes.c_wchar_p)()      # Python 3.9
    ctypes.pythonapi.Py_GetArgcArgv(ctypes.byref(count), ctypes.byref(values))
    return values[1:count.value]


def start():
    bare = [path.name for path in sorted(TESTS.glob("test_*.py"))
            if not re.search(r"^import guard$", path.read_text(encoding="utf-8"), re.M)]
    if bare:
        raise RuntimeError("`import guard` が無い: " + " ".join(bare))
    if all(map(denied, (*real(), *OUTSIDE, "/claude", "/codex"))):
        return                                  # もう中にいる(テストの子プロセスなど)
    if os.environ.get(STARTED):
        raise RuntimeError("sandbox-exec を通しても、本物の claude / codex を拒否できない")
    os.environ[STARTED] = "1"
    sys.stdout.flush()
    # 別の sandbox の中では入れ子にできず、sandbox-exec が失敗して終わる
    os.execv("/usr/bin/sandbox-exec", ["sandbox-exec", "-p", profile(), sys.executable, *arguments()])


try:
    start()
except BaseException as error:                  # unittest は import の失敗を1件の失敗として続けるので、ここで終わる
    os.write(2, ("テストを始めない(tests/guard): %s: %s\n" % (type(error).__name__, error)).encode())
    os._exit(2)
