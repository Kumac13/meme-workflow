"""Claude Code print and interactive command lines."""
HELP = ["--help"]
RESUME = "--resume"
_COMMON = ["--print", "--output-format", "stream-json", "--verbose", "--permission-mode",
           "--model", "--tools", "--strict-mcp-config", "--disallowedTools"]
REQUIRED = {
    "read-only": _COMMON + ["--restricted", "dontAsk"],
    "inspect": _COMMON + ['"auto"', "--allowedTools"],
    "edit": _COMMON + ['"auto"', "--allowedTools"],
}
# meme-workflow report / ask を実行できる mode。ほかは最終応答で返す
REPORTS = ("inspect", "edit")
_TOOLS = {"inspect": "Read,Glob,Grep,Bash", "edit": "Read,Glob,Grep,Edit,Write,Bash"}
# 担当への説明に入れる、道具の使い分け。その mode に無い道具は書かない
TOOL_HINTS = {
    "read-only": "ファイルを読むときは Read、探すときは Grep / Glob を使う。",
    "inspect": "ファイルを読むときは Read、探すときは Grep / Glob を使う。"
               "Bash は git・テスト・コマンドの実行に使い、cat / sed / heredoc などでファイルを読み書きしない。",
    "edit": "ファイルを読むときは Read、探すときは Grep / Glob、変えるときは Edit / Write を使う。"
            "Bash は git・テスト・コマンドの実行に使い、cat / sed / heredoc などでファイルを読み書きしない。",
}


def parent_argv(session_id, model, resume, extra_dirs):
    from .. import data
    args = ["claude", "--resume" if resume else "--session-id", session_id, *data.guide_args()]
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
        # acceptEdits は --print ではテストの実行も report も拒否する。auto は1つずつ判定して通す
        args.extend(["--tools", _TOOLS[mode], "--permission-mode", "auto",
                     "--allowedTools", "Bash(meme-workflow report *)", "Bash(meme-workflow ask *)"])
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
