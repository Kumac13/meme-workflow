"""担当を動かす tmux のペイン(mw-job-…)に出す文面。管理画面には出さない。何を頼まれ、いま何をしていて、どうなったかを読めるようにする。

ツールの出力の中身は、秘密が混ざりうるので出さない。表示の失敗で、担当の作業と結果の記録は止めない。
"""
import json
import os
import queue
import re
import shlex
import threading
import time
import unicodedata
from datetime import datetime

from . import data

HOLD = 1.0              # 最後の文章が結果と同じなら二重に出さないため、次のイベントを待つ秒数
DETAIL = 70             # ツールの行の、内容の桁数。時刻と種類を足しても90桁に収まる
MODES = {
    "read-only": "調査(ファイルを読むだけ)",
    "inspect": "調査・検証(ファイルは変更しない)",
    "edit": "実装(ファイルを変更する)",
    "task": "Task の確認・更新(meme-gtd だけを使う)",
}
STATES = {"succeeded": "完了", "waiting_input": "質問", "failed": "失敗", "cancelled": "停止", "interrupted": "停止"}
# workers.HINTS に無い失敗の理由と、その次にすること
REASONS = {
    "provider_error": "担当の CLI がエラーを返した。",
    "invalid_output": "担当の CLI の出力を読み取れなかった。",
    "incomplete_stream": "担当の CLI の出力が途中で切れた。",
    "nonzero_exit": "担当の CLI が異常終了した。",
    "missing_result": "担当が結果を返さずに終わった。",
    "missing_provider_id": "会話の ID を受け取れなかった。",
    "invalid_checkpoint": "交代に使える Note と会話の終了を確認できなかった。",
    "note_write_failed": "担当の Note を保存できなかった。",
    "context_monitor_failed": "担当に交代の合図を渡せなかった。",
    "checkpoint_busy": "交代前のツールまたはプロセスの完了を確認できなかった。",
    "checkpoint_no_progress": "交代に必要な新しい進捗を Note で確認できなかった。",
    "session_reused": "担当の CLI が、前の試行と同じ会話の ID を返した。",
    "unsupported": "担当の CLI が、この権限での起動に対応していない。",
    "directory_changed": "作業ディレクトリが、依頼したときから変わっている。",
    "interrupted": "担当が途中で終わった。",
}
NEXT = "親が、変更が途中で残っていないかを担当に確かめさせてから、依頼を出し直す。"
ESCAPE = re.compile(
    r"(?:\x1b[\]PX^_]|[\x90\x98\x9d-\x9f])[^\x07\x1b\x9c\n]*(?:\x07|\x1b\\|\x9c)?"     # OSC などの文字列
    r"|(?:\x1b\[|\x9b)[0-?]*[ -/]*[@-~]"                                              # 色やカーソルの移動
    r"|\x1b[ -/]*[0-~]")


def clean(text):
    """制御文字とエスケープ列を取り除く。改行は残し、タブは空白にする。"""
    text = ESCAPE.sub("", str(text)).replace("\r\n", "\n")
    text = re.sub("[\r\u2028\u2029]", "\n", text).replace("\t", "    ")
    return "".join(c for c in text
                   if c in "\n\u200d" or unicodedata.category(c) not in ("Cc", "Cf", "Cs"))


def line_of(text):
    return " ".join(clean(text).split())


def structured(text):
    if not isinstance(text, str):
        return {}
    try:
        value = json.loads(text)
    except ValueError:
        return {"result": text}
    if isinstance(value, dict) and ("result" in value or "question" in value):
        return value
    return {"result": text}


def first_line(text):
    return next((line for line in map(line_of, clean(text).split("\n")) if line), "")


def duration(seconds):
    minutes, seconds = divmod(int(seconds), 60)
    hours, minutes = divmod(minutes, 60)
    return ("%d時間%02d分%02d秒" % (hours, minutes, seconds) if hours
            else "%d分%02d秒" % (minutes, seconds) if minutes else "%d秒" % seconds)


class View:
    """イベントを読める文にして書き出す。"""

    def __init__(self, out, now=datetime.now, clock=time.monotonic):
        self.out, self.now, self.clock = out, now, clock
        self.started = clock()
        self.cwd = ""
        self.pending = None         # まだ出していない、いちばん新しい文章
        self.tools = {}             # {ツールの ID: 出した行の内容}
        self.spaced = False         # 直前が空行

    def write(self, *lines):
        self.out.write("\n".join(lines) + "\n")
        self.out.flush()

    def rule(self, text):
        self.write("", "── %s %s" % (text, "─" * max(0, 56 - data.text_width(text))), "")
        self.spaced = True

    # ---------- 始まりと終わり ----------

    def head(self, title, mode, prompt, dispatch, cwd):
        self.cwd = cwd
        self.write(line_of(title), "",
                   "状態  作業中(終わると、いちばん下に結果が出る)",
                   "権限  " + MODES.get(mode, "不明"),
                   "開始  " + self.now().strftime("%Y-%m-%d %H:%M"))
        self.rule("依頼")
        small = ("\x1b[2m", "\x1b[0m") if self.out.isatty() else ("", "")
        self.write(clean(prompt).strip("\n"), "", "%sID %s%s" % (small[0], dispatch, small[1]))
        self.rule("作業")

    def end(self, state, error=None, text=None, hint=None):
        body = clean(text or "").strip()
        if self.pending == body:
            self.pending = None
        self.flush()
        self.rule("%s  所要 %s" % (STATES.get(state, "終了"), duration(self.clock() - self.started)))
        if state in ("failed", "interrupted"):
            if not hint:
                self.write("理由  " + REASONS.get(error, "原因を特定できなかった。"))
            self.write("次にすること  " + (hint or NEXT))
            if body:
                self.write("")
        if body:
            self.write(body)

    # ---------- 作業中 ----------

    def flush(self):
        text, self.pending = self.pending, None
        if text:
            self.write(*([] if self.spaced else [""]), text, "")
            self.spaced = True

    def say(self, text):
        self.flush()
        if not isinstance(text, str):
            return
        try:
            if isinstance(json.loads(text), dict):
                return              # 構造化した最終応答。中の結果か質問を end で出す
        except ValueError:
            pass
        self.pending = clean(text).strip() or None

    def tool(self, id, kind, detail):
        if id is not None and id in self.tools:
            return
        self.flush()
        line = kind + ("  " + detail if detail else "")
        self.tools[id] = line
        self.stamp(line)

    def failed(self, id):
        line = self.tools.get(id)
        if line:
            self.flush()
            self.stamp("失敗  " + line)

    def stamp(self, line):
        self.spaced = False
        self.write(self.now().strftime("%H:%M") + "  " + line)

    def path(self, value):
        value = line_of(value or "")
        if self.cwd and value.startswith(self.cwd.rstrip("/") + "/"):
            value = os.path.relpath(value, self.cwd)
        return data.clip(value[::-1], DETAIL)[::-1]         # ファイル名の側を残す

    def event(self, provider, event):
        if isinstance(event, dict):
            (self.codex if provider == "codex" else self.claude)(event)

    def claude(self, event):
        if event.get("parent_tool_use_id") or event.get("type") not in ("assistant", "user"):
            return
        content = (event.get("message") or {}).get("content")
        for block in content if isinstance(content, list) else []:
            kind = block.get("type")
            if event["type"] == "user":
                if kind == "tool_result" and block.get("is_error"):
                    self.failed(block.get("tool_use_id"))
            elif kind == "text":
                self.say(block.get("text"))
            elif kind == "tool_use":
                self.tool(block.get("id"), *self.claude_tool(str(block.get("name")), block.get("input")))

    def claude_tool(self, name, args):
        args = args if isinstance(args, dict) else {}
        if name == "Bash":
            return "コマンド", data.clip(line_of(args.get("description") or "")
                                     or first_line(args.get("command") or ""), DETAIL)
        if name == "Read":
            return "読む", self.path(args.get("file_path"))
        if name in ("Edit", "Write", "NotebookEdit"):
            return "変更", self.path(args.get("file_path") or args.get("notebook_path"))
        if name in ("Grep", "Glob"):
            where = self.path(args["path"]) if args.get("path") else ""
            return "探す", data.clip(line_of(args.get("pattern") or "") + (" (%s)" % where if where else ""), DETAIL)
        return "ツール", data.clip(line_of(name), DETAIL)

    def codex(self, event):
        item = event.get("item")
        if event.get("type") not in ("item.started", "item.completed") or not isinstance(item, dict):
            return
        id, kind = item.get("id"), item.get("type")
        done = event["type"] == "item.completed"
        if kind == "agent_message":
            if done:
                self.say(item.get("text"))
            return
        if kind == "command_execution":
            self.tool(id, "コマンド", data.clip(first_line(unwrap(str(item.get("command") or ""))), DETAIL))
        elif kind == "file_change":
            paths = [self.path(c.get("path")) for c in item.get("changes") or []]
            more = " ほか%d件" % (len(paths) - 1) if len(paths) > 1 else ""
            self.tool(id, "変更", (paths[0] if paths else "") + more)
        elif kind == "mcp_tool_call":
            self.tool(id, "ツール", data.clip(line_of("%s %s" % (item.get("server"), item.get("tool"))), DETAIL))
        elif kind == "web_search":
            self.tool(id, "ウェブ検索", data.clip(line_of(item.get("query") or ""), DETAIL))
        else:
            return
        if done and (item.get("status") in ("failed", "declined") or item.get("exit_code")):
            self.failed(id)


def unwrap(command):
    """Codex が付ける `/bin/zsh -lc '…'` を外す。"""
    try:
        parts = shlex.split(command)
    except ValueError:
        return command
    return parts[2] if len(parts) == 3 and parts[1] in ("-c", "-lc") else command


class Screen(threading.Thread):
    """表示だけを行うスレッド。端末が詰まっても、View が失敗しても、呼び出した側は待たない。"""

    def __init__(self, view):
        super().__init__(daemon=True)
        self.view, self.queue = view, queue.Queue()

    def show(self, action, *args):
        self.queue.put((action, args))

    def run(self):
        while True:
            try:
                action, args = self.queue.get(timeout=HOLD)
            except queue.Empty:
                action, args = "flush", ()
            if action is None:
                return
            try:
                getattr(self.view, action)(*args)
            except Exception:
                pass

    def close(self, timeout=5):
        self.show(None)
        if self.is_alive():
            self.join(timeout)
