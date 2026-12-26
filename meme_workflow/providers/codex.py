"""Codex exec. Parent exec options (notably --sandbox) precede resume."""
HELP = ["exec", "--help"]
RESUME = "resume"
_COMMON = ["--json", "--model", "--sandbox", "--config"]
REQUIRED = {
    "read-only": _COMMON + ["read-only", "--ignore-user-config", "--ignore-rules"],
    "edit": _COMMON + ["workspace-write"],
}
# sandbox が作業ディレクトリの外(状態の DB)への書き込みを止めるので、結果は最終応答で返す。
# inspect(コマンドは動かし、ファイルは変えない)に当たる sandbox は無いので対応しない
REPORTS = ()
# ファイルの読み書きもシェルで行う製品なので、道具の使い分けは案内しない
TOOL_HINTS = {}


def command(mode, model, resume):
    args = ["codex", "exec", "--json", "--config", 'approval_policy="never"', "--sandbox"]
    if mode == "read-only":
        args.extend(["read-only", "--ignore-user-config", "--ignore-rules"])
    else:
        args.append("workspace-write")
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
