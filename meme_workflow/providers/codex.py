"""Codex exec. Parent exec options (notably --sandbox) precede resume."""
import json
import re

from . import gtd

HELP = ["exec", "--help"]
RESUME = "resume"
_COMMON = ["--json", "--model", "--sandbox", "--config", "--disable"]
REQUIRED = {
    "read-only": _COMMON + ["read-only", "--ignore-user-config", "--ignore-rules"],
    "edit": _COMMON + ["workspace-write"],
    "task": _COMMON + ["--enable", "--ignore-user-config", "--ignore-rules"],
}
# sandbox が作業ディレクトリの外(状態の DB)への書き込みを止めるので、結果は最終応答で返す。
# inspect(コマンドは動かし、ファイルは変えない)に当たる sandbox は無いので対応しない
REPORTS = ()
# ファイルの読み書きもシェルで行う製品なので、道具の使い分けは案内しない
TOOL_HINTS = {}
# ペインの題に会話の ID と状態を出す。codex_threads.read_title が読む
TITLE = 'tui.terminal_title=["thread-id","run-state","activity"]'


def parent_argv(session_id, model, extra_dirs):
    """対話の Codex CLI。session_id があれば、その会話を再開する。"""
    args = ["codex", *(["resume", session_id] if session_id else []), "-c", TITLE]
    if model:
        args.extend(["--model", model])
    for path in extra_dirs:
        args.extend(["--add-dir", str(path)])
    return args


# ChatGPT の連携(apps)と plugins も MCP のツールを足すので、担当では使わない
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
    if mode == "read-only":                                    # --ignore-user-config で、登録した MCP も読まない
        return [], {}
    if mode == "edit":                                         # 利用者の設定を読むので、登録した MCP を1つずつ止める
        servers = _mcp(cwd, "list")
        if not isinstance(servers, list) or not all(re.fullmatch(r"[\w-]+", s["name"]) for s in servers):
            raise OSError("cannot list MCP servers")
        return [a for s in servers for a in ("--config", "mcp_servers.%s.enabled=false" % s["name"])], {}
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


def command(mode, model, resume, connection=()):
    args = ["codex", "exec", "--json", "--config", 'approval_policy="never"', *_NO_PLUGINS, *connection]
    if mode == "task":
        args.extend(["--ignore-user-config", "--ignore-rules", *_TASK_ACCESS])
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
