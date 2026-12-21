"""Claude Code print and interactive command lines."""
HELP = ["--help"]
RESUME = "--resume"
_COMMON = ["--print", "--output-format", "stream-json", "--verbose", "--permission-mode",
           "--model", "--tools", "--strict-mcp-config", "--disallowedTools"]
REQUIRED = {
    "read-only": _COMMON + ["--restricted", "dontAsk"],
    "edit": _COMMON + ["acceptEdits"],
}


def parent_argv(session_id, model, resume, extra_dirs):
    args = ["claude", "--resume" if resume else "--session-id", session_id]
    if model:
        args.extend(["--model", model])
    for path in extra_dirs:
        args.extend(["--add-dir", str(path)])
    return args


def command(mode, model, resume):
    args = ["claude", "--print", "--verbose", "--output-format", "stream-json",
            "--strict-mcp-config", "--disallowedTools", "mcp__*"]
    if mode == "read-only":
        args.extend(["--restricted", "--tools", "Read,Glob,Grep", "--permission-mode", "dontAsk"])
    else:
        args.extend(["--tools", "Read,Glob,Grep,Edit,Write,Bash", "--permission-mode", "acceptEdits"])
    if model:
        args.extend(["--model", model])
    if resume:
        args.extend(["--resume", resume])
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
