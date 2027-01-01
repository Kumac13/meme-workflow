"""Claude Code print and interactive command lines."""
import json
import os
from pathlib import Path

from . import gtd

HELP = ["--help"]
RESUME = "--resume"
_COMMON = ["--print", "--output-format", "stream-json", "--verbose", "--permission-mode",
           "--model", "--tools", "--strict-mcp-config", "--disallowedTools"]
REQUIRED = {
    "read-only": _COMMON + ["--restricted", "dontAsk"],
    "inspect": _COMMON + ['"auto"', "--allowedTools", "--settings"],
    "edit": _COMMON + ['"auto"', "--allowedTools", "--settings"],
    "task": _COMMON + ["--restricted", "dontAsk", "--allowedTools", "--mcp-config"],
}
# meme-workflow report / ask を実行できる mode。ほかは最終応答で返す
REPORTS = ("inspect", "edit", "task")
_TOOLS = {"inspect": "Read,Glob,Grep,Bash", "edit": "Read,Glob,Grep,Edit,Write,Bash"}
# 担当への説明に入れる、道具の使い分け。その mode に無い道具は書かない
TOOL_HINTS = {
    "read-only": "ファイルを読むときは Read、探すときは Grep / Glob を使う。",
    "inspect": "ファイルを読むときは Read、探すときは Grep / Glob を使う。"
               "Bash は git・テスト・コマンドの実行に使い、cat / sed / heredoc などでファイルを読み書きしない。",
    "edit": "ファイルを読むときは Read、探すときは Grep / Glob、変えるときは Edit / Write を使う。"
            "Bash は git・テスト・コマンドの実行に使い、cat / sed / heredoc などでファイルを読み書きしない。",
    "task": "Bash で動かせるのは `meme-workflow skills get`、`meme-workflow report`、`meme-workflow ask`、`gh pr view` だけ。",
}
_REPORTING = ["Bash(meme-workflow report *)", "Bash(meme-workflow ask *)"]
_NO_MERGE = "Bash(gh pr merge *)"       # merge は、ユーザの許可を得た親だけが行う


def parent_argv(session_id, model, resume, extra_dirs):
    from .. import data
    args = ["claude", "--resume" if resume else "--session-id", session_id, *data.guide_args()]
    if model:
        args.extend(["--model", model])
    for path in extra_dirs:
        args.extend(["--add-dir", str(path)])
    return args


def task_server(cwd):
    """利用者が Claude Code に登録した meme-gtd の接続。リポジトリの .mcp.json は使わない。無ければ None。"""
    path = Path(os.getenv("CLAUDE_CONFIG_DIR") or "~").expanduser() / ".claude.json"
    try:
        settings = json.loads(path.read_text(encoding="utf-8"))
        projects = settings.get("projects") or {}
        scopes = [projects.get(str(p)) or {} for p in (Path(cwd), *Path(cwd).parents)] + [settings]
        servers = [(scope.get("mcpServers") or {}).get(gtd.SERVER) for scope in scopes]
    except (OSError, ValueError, AttributeError):
        return None
    return next((s for s in servers if isinstance(s, dict)), None)


def connect(mode, cwd, folder):
    """MCP の接続に使う引数と環境変数。接続の設定は秘密の値を含みうるので、引数ではなく folder のファイルで渡す。"""
    if mode != "task":
        return [], {}
    server = task_server(cwd)
    if server is None:
        raise OSError("meme-gtd is not configured")
    path = Path(folder) / "mcp.json"
    path.touch(0o600)
    path.write_text(json.dumps({"mcpServers": {gtd.SERVER: server}}), encoding="utf-8")
    return ["--mcp-config", str(path)], {}


def command(mode, model, connection=(), monitor=False, folder=None):
    from .. import data
    args = ["claude", "--print", "--verbose", "--output-format", "stream-json", "--strict-mcp-config", *connection]
    if mode == "task":
        # dontAsk は、--allowedTools に無いものをすべて拒否する
        args.extend(["--restricted", "--tools", "Read,Glob,Grep,Bash", "--permission-mode", "dontAsk",
                     "--disallowedTools", "mcp__%s__delete_*" % gtd.SERVER,
                     "--allowedTools", *("mcp__%s__%s" % (gtd.SERVER, tool) for tool in gtd.TOOLS),
                     "Bash(meme-workflow skills get *)", "Bash(gh pr view *)", *_REPORTING])
    else:
        args.extend(["--disallowedTools", "mcp__*", _NO_MERGE])
    if mode == "read-only":
        args.extend(["--restricted", "--tools", "Read,Glob,Grep", "--permission-mode", "dontAsk"])
    elif mode != "task":
        # acceptEdits は --print ではテストの実行も report も拒否する。auto は1つずつ判定して通す
        args.extend(["--tools", _TOOLS[mode], "--permission-mode", "auto", "--allowedTools", *_REPORTING])
    bash_guard = mode in _TOOLS       # シミュレータの直接の作成を断る hook
    if monitor or bash_guard:
        args.extend(["--settings", str(data.worker_settings(monitor, bash_guard, folder))])
    if model:
        args.extend(["--model", model])
    return args


def consume(response, event):
    from . import failure
    if event.get("parent_tool_use_id"):
        return
    if event["type"] in ("result", "system"):
        response.identify(event.get("session_id"))
    if event["type"] == "result":
        response.complete = True
        if event.get("is_error") or event.get("subtype", "success") != "success":
            response.error = failure(event)
        else:
            response.text = event.get("result")
    elif event["type"] == "error":
        response.error = failure(event)
