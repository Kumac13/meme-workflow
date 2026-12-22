#!/usr/bin/env bash
# Exercise the real curses UI from a private tmux control client (a1b5af0 contract).
set -euo pipefail
cd "$(dirname "$0")/.."
home="$(mktemp -d /tmp/mw-ui.XXXXXXXX)"
home="$(cd "$home" && pwd -P)"
python="$(command -v python3)"
mux="$(command -v tmux)"
cleanup() {
    "$mux" -S "$home/socket" -f /dev/null kill-server 2>/dev/null || true
    rm -rf "$home"
}
trap cleanup EXIT
mkdir -p "$home/bin" "$home/config/sessions" "$home/demo/src/lib" "$home/extra/docs"
cat >"$home/bin/tmux" <<'EOF'
#!/bin/sh
exec "$REAL_TMUX" -S "$HOME/socket" -f /dev/null "$@"
EOF
cat >"$home/bin/editor" <<'EOF'
#!/bin/sh
printf '\nEdited in fixture\n' >> "$1"
EOF
cat >"$home/bin/claude" <<'EOF'
#!/bin/sh
exec "$PYTHON" "$HOME/fixture.py" "$@"
EOF
cat >"$home/fixture.py" <<'PY'
import json, os, sys, uuid
from pathlib import Path

args = sys.argv[1:]
sid = args[args.index("--resume")+1] if "--resume" in args else str(uuid.uuid4())
row = dict(sessionId=sid, pid=os.getpid(), name="Demo CLI", cwd=os.getcwd(),
           tmux=os.environ["TMUX_PANE"], args=args)
path = Path.home() / "config/sessions" / (sid + ".json")
path.write_text(json.dumps(row))
print("Fixture ready", sid, flush=True)
for line in sys.stdin:
    if line.strip() == "/exit":
        break
    print("received:", line.strip(), flush=True)
PY
chmod +x "$home/bin/"*
env -i HOME="$home" SHELL=/bin/sh PATH="$home/bin:/usr/bin:/bin" REAL_TMUX="$mux" \
    LANG=en_US.UTF-8 TERM=xterm-256color PYTHON="$python" PYTHONPATH="$PWD" \
    EDITOR="$home/bin/editor" MEME_WORKFLOW_CLAUDE_HOME="$home/config" \
    "$python" - <<'PY'
import json, os, shlex, subprocess, sys, time
from pathlib import Path

home = Path.home()
config = home / "config/projects.json"
config.write_text(json.dumps(dict(version=1, projects=[
    dict(name="demo", root="~/demo", default_model="local", subdirs=["src"])])))
manager = "meme-workflow"


def tm(*args):
    return subprocess.check_output(["tmux", *args], text=True, cwd=home).strip()


def wait(check):
    end = time.monotonic() + 10
    while time.monotonic() < end:
        value = check()
        if value:
            return value
        time.sleep(.1)
    raise AssertionError("Timed out: " + str(check))


def pane_info(pane, field="session_name"):
    return tm("display-message", "-p", "-t", pane, "#{" + field + "}")


def expect(text, pane=None):
    wait(lambda: text in tm("capture-pane", "-p", "-t", pane or ui))


def key(*keys):
    tm("send-keys", "-t", ui, *keys)


def right():
    return tm("list-panes", "-t", manager, "-F", "#{pane_id}").splitlines()[-1]


def back():
    tm("select-pane", "-t", ui)
    wait(lambda: "keys go to the session" not in tm("capture-pane", "-p", "-t", ui))


def snapshot(label):
    print(label, flush=True)
    for pane in (ui, right()):
        print(pane, tm("capture-pane", "-p", "-t", pane), flush=True)


tm("new-session", "-d", "-s", "host", "-x", "160", "-y", "40", "/bin/sh")
tm("set-option", "-g", "default-command", "exec /bin/sh")
tm("set-option", "-g", "default-size", "160x40")
client = subprocess.Popen(["tmux", "-C", "attach-session", "-t", "host"],
                          stdin=subprocess.PIPE, stdout=subprocess.DEVNULL)
try:
    wait(lambda: tm("list-clients"))
    command = shlex.quote(sys.executable) + " -m meme_workflow"
    tm("send-keys", "-t", "host", command, "Enter")
    wait(lambda: manager in tm("list-sessions", "-F", "#{session_name}"))
    wait(lambda: len(tm("list-panes", "-t", manager).splitlines()) == 2)
    ui, placeholder = tm("list-panes", "-t", manager, "-F", "#{pane_id}").splitlines()
    expect("PROJECTS")
    wait(lambda: pane_info(ui, "pane_width") == "44")
    bindings = tm("list-keys", "-T", "root")
    for chord in ("C-q", "C-j", "C-k"):
        assert any(chord in line and manager in line for line in bindings.splitlines())
    tm("resize-window", "-t", manager, "-x", "208", "-y", "40")
    wait(lambda: pane_info(ui, "pane_width") == "52")

    key("N", "C-u", "~/extra", "Enter", "Enter", "Enter", "Enter", "doc", "Tab")
    expect("docs/_")
    snapshot("N: completed DIR")
    key("Enter", "Enter")
    expect('Added project "extra"')
    assert json.loads(config.read_text())["projects"][-1]["subdirs"] == ["docs"]
    key("g", "e", "Enter", "Enter", "Enter", "C-u", "src/l", "Tab")
    expect("src/lib/_")
    key("Enter", "Enter")
    expect('Saved project "demo"')
    assert not list((home / "config/sessions").glob("*.json"))

    key("n")
    expect("Dir:")
    key("2")
    expect("INPUT")
    first = right()
    expect("Fixture ready", first)
    record = next((home / "config/sessions").glob("*.json"))
    live = json.loads(record.read_text())
    assert live["cwd"] == str(home / "demo/src/lib")
    assert live["args"][:2] == ["--model", "local"]
    assert live["tmux"] == first and pane_info(placeholder) == "mw-demo"
    tm("send-keys", "-t", first, "ping", "Enter")
    expect("received: ping", first)
    expect("Demo CLI")
    snapshot("n: original pane accepts input")
    back()
    key("Enter")
    expect("SESSIONS")
    key("e")
    expect("Edited in fixture")
    note = home / "config/session-notes" / (live["sessionId"] + ".md")
    assert "Edited in fixture" in note.read_text()
    key("F11")
    wait(lambda: pane_info(first) == "mw-demo" and right() == placeholder)
    key("F12")
    wait(lambda: right() == first)
    key("m", "2")
    expect('Moved to "extra"')
    assert "project: extra" in note.read_text()
    key("m", "0")
    wait(lambda: "project: extra" not in note.read_text())
    key("x", "n")
    expect("Cancelled")
    tm("send-keys", "-t", first, "/exit", "Enter")
    expect("No Claude Code session")
    key("j")
    expect("Edited in fixture")
    key("r")
    expect("INPUT")
    resumed = right()
    assert resumed != first
    expect("Fixture ready", resumed)
    assert json.loads(record.read_text())["args"][:2] == ["--resume", live["sessionId"]]
    snapshot("r: same session and Note")
    back()
    key("g", "s", "1")
    expect("INPUT")
    shell = right()
    assert shell != resumed and pane_info(shell, "pane_current_path") == str(home / "demo")
    assert pane_info(resumed) == "mw-demo"
    back()
    key("Enter")
    expect("No Claude Code session")
    key("x", "y")
    wait(lambda: shell not in tm("list-panes", "-a", "-F", "#{pane_id}").splitlines())
    key("g", "j")
    wait(lambda: right() == resumed)
    key("o")
    wait(lambda: pane_info(resumed) == "mw-demo" and right() == placeholder)
    assert tm("list-clients", "-F", "#{session_name}") == "mw-demo"
    print("PASS: project, note, keys, input, resume and pane restoration")
except Exception:
    if "ui" in globals():
        snapshot("UI at failure")
    raise
finally:
    client.stdin.close()
    client.wait(timeout=5)
PY
