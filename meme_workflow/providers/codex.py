"""Codex exec. Parent exec options (notably --sandbox) precede resume."""
import json
import re

from .. import codex_threads
from . import gtd

HELP = ["exec", "--help"]
RESUME = "resume"
_COMMON = ["--json", "--model", "--sandbox", "--config"]
REQUIRED = {
    "read-only": _COMMON + ["read-only", "--ignore-user-config", "--ignore-rules"],
    "edit": _COMMON + ["workspace-write"],
    "task": _COMMON + ["--enable", "--disable", "--ignore-user-config", "--ignore-rules"],
}
# sandbox が作業ディレクトリの外(状態の DB)への書き込みを止めるので、結果は最終応答で返す。
# inspect(コマンドは動かし、ファイルは変えない)に当たる sandbox は無いので対応しない
REPORTS = ()
# ファイルの読み書きもシェルで行う製品なので、道具の使い分けは案内しない
TOOL_HINTS = {}
# ペインの題に会話の ID と状態を出す。codex_threads.read_title が読む
TITLE = 'tui.terminal_title=["thread-id","run-state","activity"]'


def parent_access():
    """親の権限。ファイルは書けず、サンドボックスの外で動かすものは人が承認する。

    読むだけのサンドボックスはどのフォルダも読めるので、--add-dir は渡さない(併用すると Codex が起動しない)。
    """
    args = ["--sandbox", "read-only", "--ask-for-approval", "on-request", "-c", 'approvals_reviewer="user"']
    try:
        config = (codex_threads.home() / "config.toml").read_text(encoding="utf-8")
    except (OSError, ValueError):
        config = ""
    # 登録の無いサーバーに設定だけを渡すと、Codex が起動しない
    if re.search(r'^\s*\[mcp_servers\."?%s"?\]' % re.escape(gtd.SERVER), config, re.M):
        args.extend(["-c", 'mcp_servers.%s.default_tools_approval_mode="approve"' % gtd.SERVER])
    return args


def parent_argv(session_id, model):
    """対話の Codex CLI。session_id があれば、その会話を再開する。"""
    args = ["codex", *(["resume", session_id] if session_id else []), "-c", TITLE, *parent_access()]
    if model:
        args.extend(["--model", model])
    return args


# ChatGPT の連携(apps)と plugins も MCP のツールを足すので、Task の担当でだけ止める。ほかの担当は Codex の設定のまま動かす
_NO_PLUGINS = ["--disable", "apps", "--disable", "plugins"]
# Task の担当は、ファイルを読むだけで、通信は PR の照会先だけ。proxy が無いと domains は効かず、
# 手元の meme-gtd の API を直接呼べてしまう
_TASK_ACCESS = ["--enable", "network_proxy", "--config", 'default_permissions="meme-workflow-task"',
                "--config", 'permissions.meme-workflow-task.extends=":read-only"',
                "--config", "permissions.meme-workflow-task.network.enabled=true",
                "--config", 'permissions.meme-workflow-task.network.domains={"api.github.com"="allow"}']


def _mcp(cwd, *args):
    from . import output
    try:
        return json.loads(output("codex", *_NO_PLUGINS, "mcp", *args, "--json", cwd=cwd))
    except ValueError:
        return None


def task_server(cwd):
    """利用者が Codex に登録した meme-gtd の接続。無ければ None。"""
    server = _mcp(cwd, "get", gtd.SERVER)
    transport = server.get("transport") if isinstance(server, dict) and server.get("enabled", True) else None
    return transport if isinstance(transport, dict) and (transport.get("command") or transport.get("url")) else None


def connect(mode, cwd, folder):
    """MCP の接続に使う引数と環境変数。env とヘッダーの値は秘密を含みうるので、引数には出さない。"""
    if mode != "task":
        return [], {}
    server = task_server(cwd)
    if server is None:
        raise OSError("meme-gtd is not configured")
    env = dict(server.get("env") or {})
    values = {key: server[key] for key in ("command", "args", "cwd", "url", "bearer_token_env_var") if server.get(key)}
    if server.get("command"):
        values["env_vars"] = [v for v in server.get("env_vars") or [] if isinstance(v, str)] + list(env)
    headers = dict(server.get("env_http_headers") or {})
    for i, (name, value) in enumerate((server.get("http_headers") or {}).items()):
        headers[name] = "MEME_WORKFLOW_GTD_HEADER_%d" % i
        env[headers[name]] = value
    values.update(enabled_tools=list(gtd.TOOLS), default_tools_approval_mode="approve")
    args = [a for key, value in values.items()
            for a in ("--config", "mcp_servers.%s.%s=%s" % (gtd.SERVER, key, json.dumps(value)))]
    for name, variable in headers.items():
        args.extend(["--config", "mcp_servers.%s.env_http_headers.%s=%s" % (gtd.SERVER, name, json.dumps(variable))])
    return args, env


def guard(folder):
    """判定は、利用者が登録した hook(parent_guard.py --codex)が、環境変数の MEME_WORKFLOW_LIMITS を見て行う。"""
    return []


def command(mode, model, resume, connection=()):
    args = ["codex", "exec", "--json", "--config", 'approval_policy="never"']
    if mode == "task":
        args.extend([*_NO_PLUGINS, *connection, "--ignore-user-config", "--ignore-rules", *_TASK_ACCESS])
    elif mode == "read-only":
        args.extend(["--sandbox", "read-only", "--ignore-user-config", "--ignore-rules"])
    else:
        args.extend(["--sandbox", "workspace-write"])
    if model:
        args.extend(["--model", model])
    if resume:
        args.extend(["resume", resume])
    return args + ["-"]


def consume(response, event):
    from . import failure
    kind = event["type"]
    if kind == "thread.started":
        response.identify(event["thread_id"])
    elif kind == "item.completed":
        item = event["item"]
        if item["type"] == "agent_message":
            response.text = item["text"]
    elif kind == "turn.completed":
        response.complete = True
    elif kind in ("turn.failed", "error"):
        response.error = failure(event)
