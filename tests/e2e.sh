#!/usr/bin/env bash
# The wrapper uses an absolute, private socket even for CLI subprocesses.
set -euo pipefail
cd "$(dirname "$0")/.."
tmp="$(mktemp -d /tmp/mw-e2e.XXXXXXXX)"
export HOME="$tmp" SHELL=/bin/sh MEME_WORKFLOW_CLAUDE_HOME="$tmp/config"
export MEME_WORKFLOW_STATE_DIR="$tmp/state" PYTHONPATH="$PWD"
unset TMUX TMUX_PANE MEME_WORKFLOW_PARENT_ID MEME_WORKFLOW_DISPATCH MEME_WORKFLOW_TOKEN
mkdir "$tmp/bin" "$tmp/project"
export REAL_TMUX="$(command -v tmux)" SOCKET="$tmp/socket"
cat > "$tmp/bin/tmux" <<'EOF'
#!/bin/sh
exec "$REAL_TMUX" -S "$SOCKET" -f /dev/null "$@"
EOF
cat > "$tmp/bin/claude" <<'EOF'
#!/usr/bin/env python3
import json, os, sys, time, uuid
from pathlib import Path
args = sys.argv[1:]
if "--help" in args:
    print("--print --output-format stream-json --verbose --permission-mode --model "
          "--tools --strict-mcp-config --disallowedTools --restricted dontAsk --resume --session-id")
elif "--version" in args:
    print("fixture")
elif "--print" in args:
    sys.stdin.read()
    print(json.dumps(dict(type="result", session_id=str(uuid.uuid4()), result="done")))
else:
    sid = args[1] if args and args[0] in ("--session-id", "--resume") else str(uuid.uuid4())
    sessions = Path(os.environ["MEME_WORKFLOW_CLAUDE_HOME"]) / "sessions"
    sessions.mkdir(parents=True, exist_ok=True)
    (sessions / (sid + ".json")).write_text(json.dumps(dict(
        sessionId=sid, pid=os.getpid(), cwd=os.getcwd(), tmux=os.environ["TMUX_PANE"])))
    print("Claude fixture", sid, args, flush=True)
    time.sleep(120)
EOF
chmod +x "$tmp/bin/"*
printf '#!/bin/sh\nexit 1\n' > "$tmp/bin/codex"
chmod +x "$tmp/bin/codex"
export PATH="$tmp/bin:$PATH"
trap 'tmux kill-server >/dev/null 2>&1 || true; rm -rf "$tmp"' EXIT
tmux new-session -d -s home -x 160 -y 42 /bin/sh
tmux set-option -g default-shell /bin/sh
tmux set-option -g default-command 'exec /bin/sh'
python3 -m meme_workflow project add "$tmp/project" --name demo
python3 - <<'PY'
import json, os, subprocess, sys, time
from pathlib import Path
from meme_workflow import tui, data


def cmd(*args, **env):
    out = subprocess.check_output([sys.executable, "-m", "meme_workflow", *args, "--json"],
                                  env=dict(os.environ, **env), input=b"fixture")
    return json.loads(out)["data"]


def until(check):
    for _ in range(100):
        result = check()
        if result:
            return result
        time.sleep(.1)
    raise AssertionError(check)


def pane_session(pane):
    return tui.tmux("display-message", "-p", "-t", pane, "#{session_name}").strip()


installed = cmd("skills", "install", "--agent", "both")["skills"]
assert len(installed) == 4
for item in installed:
    if item["skill"] == "meme-workflow-orchestration":
        entry = (Path(item["path"]) / "SKILL.md").read_text()
        for key, guide, operation in [("operations", "operations", "parent open"),
                                      ("orchestration", "context", "context append")]:
            assert f"skills get {key} --reference {guide}" in entry
            assert operation in cmd("skills", "get", key, "--reference", guide)
assert cmd("doctor")["providers"]["claude"]["path"] == str(Path(os.environ["HOME"]) / "bin/claude")
cid = cmd("context", "create", "--project", "demo", "--title", "Session management")["id"]
entry = cmd("context", "append", cid, "--kind", "question", "--stdin")
assert cmd("context", "show", cid)["entries"][0]["id"] == entry["id"]
create = ("parent", "open", "--project", "demo")
parent = cmd(*create, "--context", cid)
sid, pane = parent["provider_id"], parent["pane"]
until(lambda: cmd("session", "show", parent["id"])["state"] == "idle")
assert cid in data.note_path(sid).read_text()
assert cmd("project", "current", MEME_WORKFLOW_PARENT_ID=parent["id"])["context_id"] == cid
assert cmd(*create)["pane"] == pane
assert not tui.tmux("show-environment", "-t", "mw-demo", "MEME_WORKFLOW_PARENT_ID").strip()
other = cmd(*create, "--new")
assert other["pane"] != pane and cmd(*create)["id"] == other["id"]
assert pane_session(pane) == "mw-demo"
assert tui.tmux_ok("kill-pane", "-t", other["pane"])
until(lambda: cmd("session", "show", other["id"])["state"] == "ended")
reopened = cmd(*create)
assert reopened["provider_id"] == other["provider_id"]
until(lambda: "--resume" in tui.tmux("capture-pane", "-p", "-t", reopened["pane"]))

worker = cmd("worker", "start", "--context", cid, "--cwd", str(Path.home() / "project"),
             "--request-id", "first", "--prompt-file", "-", "--provider", "claude")
done = cmd("worker", "wait", worker["dispatch_id"], "--timeout", "10")
assert done["state"] == "succeeded", done
job = done["pane"]
origin = pane_session(job)
assert origin and origin != "mw-demo"
tui.open_manager()
slot = tui.Slot()
assert slot.ready()
tui.tmux("resize-window", "-t", slot.ui, "-x", "160", "-y", "42")
until(lambda: "Worker" in tui.tmux("capture-pane", "-p", "-t", slot.ui))
assert "Parent" in tui.tmux("capture-pane", "-p", "-t", slot.ui)
assert "unread" in tui.tmux("capture-pane", "-p", "-t", slot.ui)
tui.tmux("send-keys", "-t", slot.ui, "Enter", "j", "j")
until(lambda: "View only" in tui.tmux("capture-pane", "-p", "-t", slot.ui))
assert "x: close" not in tui.tmux("capture-pane", "-p", "-t", slot.ui)
screen = tui.Screen(None)
screen.reload()
assert screen.managed[job]["role"] == "worker" and screen.unread["demo"] > 0
assert screen.managed[pane]["role"] == "parent"
for target in (pane, job, pane):
    slot.show(target)
    assert pane_session(target) == tui.MANAGER
slot.restore()
assert pane_session(job) == origin and pane_session(pane) == "mw-demo"
assert cmd(*create)["id"] == other["id"]
before = cmd("events", "--context", cid)
assert before["events"]
screen = tui.Screen(None)
screen.reload()
assert cmd("events", "--context", cid) == before
assert cmd("events", "ack", "--context", cid, "--through", str(before["events"][-1]["id"]))["ack"]
screen.reload()
assert screen.unread["demo"] == 0
ws = screen.group("demo")[0]
screen.start(ws, True)
legacy = screen.target_pane()
until(lambda: any(row.pane == legacy for row in data.build_rows()))
screen.slot.restore()
assert pane_session(legacy) == "mw-demo"
print("OK: skills, CLI, TUI, parent reuse/new/resume, Worker swap/restore, inbox persistence, n")
PY
