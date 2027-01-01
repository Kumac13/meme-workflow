"""Usage signals and bounded, model-authored Notes for a running dispatch."""
import json
import os
import threading
from datetime import date, timedelta
from pathlib import Path
from uuid import UUID

from . import codex_threads, data, note
from .skills_cli import replace

TOKEN_LIMIT = 64_000
FALLBACK_TOOLS = 32
ROLLOUT_READ = 256 * 1024
CONTINUE = "continue"
CHECKPOINT = "checkpoint"
FIELDS = {
    "purpose": ("目的", 480), "instructions": ("守る指示と訂正", 1400),
    "done": ("完了", 850), "changes": ("変更箇所と外部操作の結果", 850),
    "verification": ("検証", 650), "remaining": ("残件", 600), "next": ("次の一手", 450),
}
REQUIRED = ("purpose", "instructions", "remaining", "next")
CLAUDE_TOOL_DETAIL = ("command", "description", "file_path", "notebook_path", "path", "pattern")
CODEX_TOOL_DETAIL = ("id", "type", "command", "status", "exit_code", "server", "tool", "query")
TOOLS = ("command_execution", "file_change", "mcp_tool_call", "web_search", "collab_tool_call", "tool_call")


def excerpt(value, limit):
    value = value.strip()
    if len(value) <= limit:
        return value
    mark = "\n…（中略）…\n"
    half = (limit - len(mark)) // 2
    return value[:half] + mark + value[-half:]


def checkpoint(text):
    if not isinstance(text, str) or len(text) > 64_000:
        return None, None
    text = text.strip()
    if text.startswith("```json\n") and text.endswith("\n```"):
        text = text[len("```json\n"):-len("\n```")]
    try:
        value = json.loads(text)
    except ValueError:
        return None, None
    if not isinstance(value, dict) or len(value) != 1:
        return None, None
    kind, fields = next(iter(value.items()))
    if kind not in ("worker_note", "worker_yield"):
        return None, None
    if (not isinstance(fields, dict) or set(fields) != FIELDS.keys()
            or not all(isinstance(field, str) for field in fields.values())
            or not all(fields[key].strip() for key in REQUIRED)):
        return kind, None
    return kind, {key: excerpt(fields[key], limit) for key, (_, limit) in FIELDS.items()}


def markdown(fields):
    return "\n\n".join("# %s\n%s" % (title, fields[key] or "なし")
                       for key, (title, _) in FIELDS.items()) + "\n"


def guidance(provider, status):
    example = json.dumps({key: title for key, (title, _) in FIELDS.items()}, ensure_ascii=False)
    feedback = ("ツールの一組が完了した後の hook が交代要求を伝える。" if provider == "claude" else
                "作業が続く場合、最初の実作業の区切り、大きな出力の後、または前回から道具を12件ほど使った区切りで "
                "`%s` を読む。読み取りのコマンドを次に使うなら、その出力と一緒に状態を読んでよい。"
                "`checkpoint` なら次の変更・外部操作を始めず交代する。" % status)
    return (
        "\n\n# 作業中の Note と交代\n\n"
        "まとまった作業が済むたび、特に書き込み・外部操作・検証の直後に、途中経過のテキストに "
        '`{"worker_note":%s}` だけを出して作業を続ける。前の Note を含む最新の状態に更新し、完了済みの操作と結果、再実行を避ける識別子を残す。'
        " runner が現在の依頼の Note に保存する。各値は短い文字列にし、ログや秘密値は写さない。\n"
        "%s 作業が終わったか親への質問があれば、通常どおり結果・質問を返して終了する。"
        "続きがあるときは、ツール・書き込み・外部操作の結果が確定してから、新しい操作を始めず "
        '`{"worker_yield":%s}` だけを最終応答にして終了する。続く会話が同じ依頼を引き継ぐ。'
        "出力の大きいコマンドや読み取りは範囲を区切り、書き込みや外部操作をバックグラウンドに残さない。"
    ) % (example, feedback, example)


def count(value):
    return value if type(value) is int and value >= 0 else 0


def for_display(payload, keys):
    return {key: value[:4000] if isinstance(value, str) else value
            for key, value in payload.items() if key in keys}


class Watch:
    def __init__(self, row, status, prompt, previous=None):
        self.row = row
        self.status = status
        self.lock = threading.Lock()
        self.trigger = None
        self.limit = TOKEN_LIMIT
        self.source = None
        self.measured = 0
        self.pending_bytes = len(prompt.encode("utf-8"))
        self.tool_calls = 0
        self.active_tools = set()
        self.background = False  # Claude may report a detached task with no confirmed exit.
        self.completed_work = False
        self.fields = previous
        self.note_failed = False
        self.signal_failed = False
        self.rollout = None
        self.rollout_size = 0
        self.offset = 0
        self.claude_message = None
        replace(status, (CONTINUE + "\n").encode())

    def check(self):
        if self.trigger:
            return
        estimate = (self.pending_bytes + 1) // 2
        if self.measured >= self.limit:
            self.trigger = (self.source, self.measured, self.limit)
        elif (self.measured or self.tool_calls) and self.measured + estimate >= self.limit:
            self.trigger = ("estimated_context", self.measured + estimate, self.limit)
        elif not self.measured and self.tool_calls >= FALLBACK_TOOLS:
            self.trigger = ("tool_calls_without_usage", self.tool_calls, FALLBACK_TOOLS)
        if self.trigger:
            try:
                replace(self.status, (CHECKPOINT + "\n").encode())
            except OSError:
                self.signal_failed = True

    def sample(self, source, used, window=0):
        if not used:
            return
        self.source, self.measured, self.pending_bytes = source, used, 0
        if window:
            self.limit = min(TOKEN_LIMIT, window * 55 // 100 or 1)

    def save(self, fields):
        if fields != self.fields or self.note_failed:
            try:
                note.save_worker(self.row["id"], self.row["cwd"], markdown(fields))
            except OSError:
                self.note_failed = True
                return
            self.fields, self.note_failed = fields, False

    def message(self, text):
        kind, fields = checkpoint(text)
        if kind == "worker_note" and fields:
            self.save(fields)
        return bool(kind)

    def event(self, event, raw):
        with self.lock:
            if self.row["provider"] == "claude":
                display = self.claude(event, raw)
            else:
                display = self.codex(event, raw)
            self.check()
            return display

    def claude(self, event, raw):
        if event.get("parent_tool_use_id") or event["type"] not in ("assistant", "user"):
            return None
        message = event["message"]
        assistant = event["type"] == "assistant"
        if assistant:
            usage = message.get("usage") or {}
            used = data._usage_tokens(usage) + count(usage.get("output_tokens"))
            if used and (message.get("id") != self.claude_message or not self.measured):
                self.sample("claude_usage", used)
                self.claude_message = message.get("id")
            elif used > self.measured:
                self.measured = used
            if not used:
                self.pending_bytes += len(raw)
        else:
            self.pending_bytes += len(raw)
        blocks = []
        for block in message.get("content") or []:
            if not isinstance(block, dict):
                continue
            kind = block.get("type")
            if assistant and kind == "tool_use":
                self.active_tools.add(block.get("id"))
                args = block.get("input") or {}
                blocks.append(dict(type=kind, id=block.get("id"), name=block.get("name"),
                                   input=for_display(args, CLAUDE_TOOL_DETAIL)))
            elif assistant and kind == "text" and not self.message(block.get("text")):
                blocks.append(dict(type=kind, text=(block.get("text") or "")[:4000]))
            elif not assistant and kind == "tool_result":
                self.active_tools.discard(block.get("tool_use_id"))
                self.tool_calls += 1
                self.completed_work |= not block.get("is_error")
                content = block.get("content")
                if isinstance(content, str):
                    self.background |= "Command running in background with ID " in content
                result = event.get("tool_use_result")
                if isinstance(result, dict):
                    self.background |= bool(result.get("backgroundTaskId"))
                blocks.append(dict(type=kind, tool_use_id=block.get("tool_use_id"), is_error=block.get("is_error")))
        return {"type": event["type"], "message": {"content": blocks}} if blocks else None

    def codex(self, event, raw):
        kind = event["type"]
        if kind not in ("item.started", "item.completed"):
            return None
        item = event["item"]
        tool = item["type"] in TOOLS
        if tool:
            item_id = item.get("id")
            status = item.get("status")
            command = item["type"] == "command_execution"
            if kind == "item.started":
                self.active_tools.add(item_id)
            else:
                self.tool_calls += 1
                self.pending_bytes += len(raw)
                exit_code = item.get("exit_code")
                if status == "in_progress" or (command and status != "declined" and type(exit_code) is not int):
                    self.active_tools.add(item_id)
                else:
                    self.active_tools.discard(item_id)
                    if command:
                        self.completed_work |= exit_code == 0 and str(self.status) not in (item.get("command") or "")
                    else:
                        self.completed_work |= item["type"] != "tool_call" and status not in ("declined", "failed")
        if item["type"] == "agent_message" and kind == "item.completed" and self.message(item.get("text")):
            self.pending_bytes += len(raw)
            return None
        if not tool and item["type"] != "agent_message":
            if item["type"] == "reasoning":
                self.pending_bytes += len(raw)
            return None
        if item["type"] == "agent_message":
            self.pending_bytes += len(raw)
        shown = for_display(item, CODEX_TOOL_DETAIL)
        if item["type"] == "agent_message":
            shown["text"] = (item.get("text") or "")[:4000]
        elif item["type"] == "file_change":
            shown["changes"] = [for_display(change, ("path",)) for change in item.get("changes") or []]
        return dict(type=kind, item=shown)

    def poll_rollout(self, conversation):
        """exec --json reports cumulative usage at turn exit. The rollout has per-request samples."""
        if not self.rollout:
            path = rollout_path(conversation)
            if not path:
                return
            self.rollout = Path(path)
        try:
            with self.rollout.open("rb") as file:
                size = file.seek(0, 2)
                if size < self.offset:
                    self.offset = 0
                if size == self.rollout_size:
                    return
                start = max(self.offset, size - ROLLOUT_READ)
                skipped = start > self.offset
                file.seek(start)
                chunk = file.read(size - start)
        except OSError:
            return
        self.rollout_size = size
        lines = chunk.split(b"\n")
        self.offset = size - len(lines.pop())
        if skipped:
            lines = lines[1:]
        with self.lock:
            for line in lines:
                if b'"token_count"' not in line and b'"task_started"' not in line:
                    continue
                try:
                    payload = json.loads(line)["payload"]
                    if payload["type"] == "token_count":
                        info = payload["info"] or {}
                        usage = info.get("last_token_usage") or {}
                        used = count(usage.get("input_tokens")) + count(usage.get("output_tokens"))
                        self.sample("codex_rollout", used, count(info.get("model_context_window")))
                        self.check()
                    elif payload["type"] == "task_started":
                        window = count(payload.get("model_context_window"))
                        if window:
                            self.limit = min(TOKEN_LIMIT, window * 55 // 100 or 1)
                except (ValueError, KeyError, TypeError, AttributeError):
                    continue
            self.check()


def rollout_path(conversation):
    # The provider uses CODEX_HOME or ~/.codex. Read on the runner side, outside the child tool sandbox.
    root = Path(os.environ.get("CODEX_HOME") or "~/.codex").expanduser()
    path = codex_threads.transcript_path(conversation, root=root)
    if path:
        return path
    try:
        if str(UUID(conversation)) != conversation:
            return None
    except ValueError:
        return None
    # A live rollout can exist before the state DB indexes it, or when the DB is unreadable.
    today = date.today()
    for day in (today, today - timedelta(days=1), today + timedelta(days=1)):
        folder = root / "sessions" / day.strftime("%Y/%m/%d")
        found = next(folder.glob("rollout-*-" + conversation + ".jsonl"), None)
        if found and found.is_file():
            return found
    return None
