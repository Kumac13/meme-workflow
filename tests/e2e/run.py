"""e2e を同時に動かす。

    bash tests/e2e.sh                全部を同時に
    bash tests/e2e.sh open launch    選んだものだけ
    bash tests/e2e.sh -v open        確認を1つずつ出す
    bash tests/e2e.sh --list         一覧

流れは flows/ に1本1ファイルで置く。ファイル名が名前、先頭の docstring の1行目が一覧に出る説明、run(w) が中身。
置くだけで集まる。1本ずつ独立していて、同時に動かせること。本物の tmux と画面を通さないと確かめられない流れだけを置き、
画面の細かい出し分けと入力の検査は、単体テスト(tests/test_*.py)で確かめる。
"""
import ast
import importlib.util
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time

import harness

FLOW_LIMIT = 50         # 1本の上限(秒)
HERE = Path(__file__).resolve().parent
FLOWS = {path.stem: path for path in sorted((HERE / "flows").glob("[!_]*.py"))}


def load(name):
    """流れのファイルを読む。名前は標準ライブラリ(signal など)と重なってもよい。"""
    spec = importlib.util.spec_from_file_location("flow_" + name, FLOWS[name])
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def child(name, verbose):
    """1本を動かして、終わったら片付ける。"""
    for number in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        signal.signal(number, harness.on_signal)
    world, code, started = None, 1, time.monotonic()
    try:
        world = harness.World(name, verbose)
        load(name).run(world)
        code = 0
    except harness.Stopped as stop:
        code = 128 + stop.args[0]
        print("中断: %s(確認の途中: %s)" % (name, world.label if world else ""), flush=True)
    except Exception as error:
        print("NG  %s: %s\n%s: %s" % (name, world.label if world else "", type(error).__name__, error))
        if world:
            try:
                print(world.pictures())
            except Exception as again:
                print("画面を取れない: %s" % again)
    finally:
        if world:
            world.close()
    if not code:
        print("OK  %-12s 確認 %d 件  %.1f 秒" % (name, world.passed, time.monotonic() - started))
    return code


def signal_group(process, number):
    try:
        os.killpg(process.pid, number)
    except (ProcessLookupError, PermissionError):
        pass


def main(names, verbose):
    started, running, failed = time.monotonic(), {}, []

    def stop(number, _):
        raise harness.Stopped(number)
    for number in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        signal.signal(number, stop)
    code = 0
    try:
        for name in names:
            # 端末の Ctrl-C は、ここだけが受けて、1本ずつに伝える
            out = tempfile.TemporaryFile("w+")
            running[name] = (subprocess.Popen([sys.executable, str(HERE / "run.py"), "--child", name] + ["-v"] * verbose, stdout=out, stderr=subprocess.STDOUT,
                                              stdin=subprocess.DEVNULL, start_new_session=True), out)
        while running:
            for name, (process, out) in list(running.items()):
                late = time.monotonic() - started > FLOW_LIMIT
                if process.poll() is None and late:
                    signal_group(process, signal.SIGTERM)
                    process.wait()
                    print("NG  %s: %d 秒で終わらない" % (name, FLOW_LIMIT))
                if process.poll() is not None:
                    out.seek(0)
                    print(out.read(), end="", flush=True)
                    if process.returncode:
                        failed.append(name)
                    del running[name]
            time.sleep(0.05)
    except harness.Stopped as stopped:
        code = 128 + stopped.args[0]
    finally:
        for number in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
            signal.signal(number, signal.SIG_IGN)
        for process, _ in running.values():
            signal_group(process, signal.SIGTERM)
        for process, _ in running.values():
            process.wait()
    if code:
        print("中断した")
    else:
        print("%s  %.1f 秒" % ("FAILED: " + " ".join(failed) if failed else "ALL OK", time.monotonic() - started))
    return code or int(bool(failed))


if __name__ == "__main__":
    arguments = sys.argv[1:]
    loud = "-v" in arguments
    arguments = [a for a in arguments if a != "-v"]
    if arguments[:1] == ["--child"]:
        sys.exit(child(arguments[1], loud))
    if arguments == ["--list"]:
        for flow, path in FLOWS.items():
            print("%-12s %s" % (flow, (ast.get_docstring(ast.parse(path.read_text(encoding="utf-8"))) or "").split("\n")[0]))
        sys.exit(0)
    unknown = [a for a in arguments if a not in FLOWS]
    if unknown:
        sys.exit("知らない名前: %s\n使えるもの: %s" % (" ".join(unknown), " ".join(FLOWS)))
    sys.exit(main(arguments or list(FLOWS), loud))
