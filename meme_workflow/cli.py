from __future__ import annotations

import os
import sys

from . import data

USAGE = """Usage:
  meme-workflow               open the manager (a tmux session named meme-workflow)
  meme-workflow list          print projects and their Claude Code sessions as text
  meme-workflow project add MAIN_FOLDER [--name NAME]
                              register one main folder for the project in projects.json
                              press e in PROJECTS to add optional subfolders
  meme-workflow project assign SESSION_ID PROJECT
                              show a session under a project (writes project: to its note)
  meme-workflow project clear SESSION_ID
                              remove that override (the session's directory decides again)
  meme-workflow adopt         rename number-only tmux sessions after their directory
  meme-workflow adopt --dry   show the new names without renaming
  meme-workflow path ID       print the note path for a Claude Code session ID
"""


WORKFLOW_USAGE = """
Additional commands (use --json for machine-readable output):
  meme-workflow project list | show NAME | current
  meme-workflow parent open --project NAME [--context ID] [--new]
  meme-workflow context create | list | show | history | append
  meme-workflow note show [--session ID]
  meme-workflow note write --file FILE | --text TEXT, or set  [--task N] [--status STATUS] [--worktree NAME]
                              write this session's note; refused if it changed after you read it
  meme-workflow session list | show
  meme-workflow session handoff --title TITLE --prompt-file FILE --request-id ID
                              start a new session on the instructions in FILE
  meme-workflow worker start | list | result | wait | send | stop
  meme-workflow server add NAME --project PROJECT [--cwd DIR] [--port N] -- COMMAND...
                              register a server; it is not started
  meme-workflow server list
  meme-workflow server start | stop | restart | logs | remove PROJECT/NAME
  meme-workflow server start --all
                              start the stopped servers you did not stop yourself
  meme-workflow server autostart install | remove
                              do that when you log in to macOS
  meme-workflow simulator create NAME DEVICE_TYPE [RUNTIME]
  meme-workflow simulator clone SOURCE NEW_NAME
                              make an iOS simulator owned by this session and print its UDID;
                              it is deleted after the session ends
  meme-workflow report --file FILE
  meme-workflow ask --file FILE
  meme-workflow events [ack] --context ID
  meme-workflow skills list | get | install
  meme-workflow doctor
  meme-workflow reload        restart the manager list in place
Use --help after an additional command for its options.
"""


def print_list() -> None:
    from .tui import Slot, arrange, list_panes
    projects, warnings = data.load_projects()
    for w in warnings:
        sys.stderr.write("meme-workflow: %s\n" % w)
    items, *_, error = arrange(data.build_rows(True), list_panes(Slot()), projects, all_ended=True)
    if error:
        sys.stderr.write("meme-workflow: %s\n" % error)
    for item in items:
        line = data.format_item(item)
        if item.kind == "session":
            line += "  [" + item.row.session_id + "]"
        print(line)


def parse_project_add(args: list):
    """`project add` の引数を (パス, 名前) にする。形が合わなければ None。"""
    path, name = None, ""
    i = 0
    while i < len(args):
        if args[i] == "--name":
            if i + 1 >= len(args) or not args[i + 1].strip():
                return None
            name = args[i + 1]
            i += 2
        elif args[i].startswith("--name="):
            name = args[i][len("--name="):]
            if not name.strip():
                return None
            i += 1
        elif path is None and not args[i].startswith("--"):
            path = args[i]
            i += 1
        else:
            return None
    return (path, name) if path else None


def project_add(args: list) -> int:
    parsed = parse_project_add(args)
    if parsed is None:
        sys.stderr.write(USAGE)
        return 2
    try:
        project = data.add_project(parsed[0], parsed[1])
    except ValueError as e:
        sys.stderr.write("meme-workflow: %s\n" % e)
        return 1
    print('Added project "%s" (%s) to %s' % (project.name, data.short_path(project.root), data.projects_path()))
    return 0


def project_assign(args: list, clear: bool = False) -> int:
    """`project assign SESSION_ID PROJECT` / `project clear SESSION_ID`(`assign SESSION_ID --clear` も同じ)。"""
    if not clear and "--clear" in args:
        args, clear = [a for a in args if a != "--clear"], True
    if len(args) != (1 if clear else 2) or not data.SESSION_ID_RE.match(args[0]):
        sys.stderr.write(USAGE)
        return 2
    session_id, name = args[0], (None if clear else args[1])
    from .tui import Slot, arrange, list_panes
    projects, warnings = data.load_projects()
    for w in warnings:
        sys.stderr.write("meme-workflow: %s\n" % w)
    # 稼働中か Note のあるセッションなら、その cwd を使う(新しく作る Note の cwd: と、cwd だけで足りるかの判定)
    rows = data.build_rows()
    listed = arrange(list(rows), list_panes(Slot()), projects)[1]       # Codex の会話も入る
    cwd = next(("" if r.launched else r.cwd for r in listed + rows if r.session_id == session_id), "")
    try:
        written = data.assign_project(session_id, name, projects, cwd)
    except ValueError as e:
        sys.stderr.write("meme-workflow: %s\n" % e)
        return 1
    except OSError as e:
        sys.stderr.write("meme-workflow: cannot write the note (%s)\n" % (e.strerror or e))
        return 1
    if written:
        print('Session %s is now shown under "%s"' % (session_id, written))
    elif name:
        print('Session %s is already under "%s" by its directory; no override is needed' % (session_id, name))
    else:
        print("Removed the project override of session %s" % session_id)
    return 0


def main(argv=None) -> int:
    argv = sys.argv[1:] if argv is None else argv
    if argv[:2] == ["project", "add"]:
        return project_add(argv[2:])
    if argv[:2] == ["project", "assign"]:
        return project_assign(argv[2:])
    if argv[:2] == ["project", "clear"]:
        return project_assign(argv[2:], clear=True)
    if argv in (["--help"], ["-h"], ["project", "--help"], ["project", "-h"]):
        sys.stderr.write(USAGE + WORKFLOW_USAGE)
        return 2
    if argv and argv[0] in {"context", "parent", "session", "worker", "note", "server", "simulator", "report", "ask", "events",
                            "skills", "doctor", "reload", "--json"}:
        return workflow_cli(argv)
    if len(argv) > 1 and argv[0] == "project" and argv[1] in {"list", "show", "current", "--json"}:
        return workflow_cli(argv)
    from . import tui
    if not argv:
        if not os.environ.get("TMUX"):
            sys.stderr.write("meme-workflow: run this inside tmux\n")
            return 1
        return 0 if tui.open_manager() else 1
    if argv == ["ui"]:
        tui.main()
        return 0
    if argv == ["placeholder"]:
        tui.placeholder()
        return 0
    if argv == ["list"]:
        print_list()
        return 0
    if argv == ["adopt", "--dry"]:
        panes = [p for p in tui.raw_panes() if p.session != tui.MANAGER]
        for old, new in data.adopt_plan(panes, data.build_rows()):
            print("%s -> %s" % (old, new))
        return 0
    if argv == ["adopt"]:
        for old, new in tui.adopt():
            print("%s -> %s" % (old, new))
        return 0
    if argv[0] == "path" and len(argv) == 2 and data.SESSION_ID_RE.match(argv[1]):
        print(data.note_path(argv[1]))
        return 0
    sys.stderr.write(USAGE)
    return 2


def workflow_cli(argv):
    import argparse
    import json
    import sqlite3
    from contextlib import closing
    from . import journal, note, servers, sessions, simulators, skills_cli, workers, store

    class Parser(argparse.ArgumentParser):
        def error(self, message):
            raise ValueError(message)

    parser = Parser(prog="meme-workflow", allow_abbrev=False)
    groups = parser.add_subparsers(dest="command", required=True)
    groups.add_parser("reload", help="restart the manager list in place")
    journal.register(groups)
    workers.register(groups)
    skills_cli.register(groups)
    note.register(groups)
    servers.register(groups)
    simulators.register(groups)
    run = []
    if argv[:2] == ["server", "add"] and "--" in argv:
        at = argv.index("--")
        argv, run = argv[:at], argv[at + 1:]      # -- の後は server のコマンド。--json があっても、そのまま渡す
    as_json = "--json" in argv
    try:
        args = parser.parse_args([a for a in argv if a != "--json"])
        if args.command == "reload":
            from .tui import reload_manager
            result = reload_manager()
        elif args.command == "server":
            args.run = run
            result = servers.handle(args)
        elif args.command == "simulator":
            result = simulators.handle(args)
        elif args.command == "note":
            result = note.handle(args)
            if args.action == "show" and not as_json:
                result = result["text"]
        elif args.command == "skills":
            result = skills_cli.handle(args)
        elif args.command in ("project", "context", "events", "session", "parent"):
            dispatch = {"project": journal.projects, "context": journal.contexts, "events": journal.events,
                        "session": sessions.handle, "parent": sessions.handle}
            with closing(store.connect()) as db:
                result = dispatch[args.command](db, args)
        else:
            result = workers.handle(args)
        if as_json:
            print(json.dumps(dict(v=1, ok=True, data=result), ensure_ascii=False))
        elif isinstance(result, str):
            sys.stdout.write(result)
        else:
            print(json.dumps(result, ensure_ascii=False, indent=2))
        return 0
    except (store.Error, ValueError, OverflowError, OSError, sqlite3.Error) as e:
        code = e.code if isinstance(e, store.Error) else (
            "invalid_input" if isinstance(e, (ValueError, OverflowError)) else "unavailable")
        if as_json:
            error = dict(code=code, message=str(e), retryable=getattr(e, "retryable", False))
            print(json.dumps(dict(v=1, ok=False, error=error), ensure_ascii=False))
        else:
            print("meme-workflow:", e, file=sys.stderr)
        return 2 if code in ("invalid_input", "invalid", "usage") else 1
