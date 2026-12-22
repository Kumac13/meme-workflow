#!/bin/sh
# Drive the English project form through curses on a private tmux server.
set -eu
cd "$(dirname "$0")/.."
root=$(pwd -P)
python=$(command -v python3)
mux=$(command -v tmux)
home=$(mktemp -d /tmp/mw-project-ui.XXXXXXXX)
home=$(cd "$home" && pwd -P)
cleanup() {
    "$mux" -S "$home/socket" -f /dev/null kill-server 2>/dev/null || true
    rm -rf "$home"
}
trap cleanup EXIT
mkdir -p "$home/bin" "$home/config" "$home/demo/src" "$home/共有"
cat > "$home/bin/tmux" <<'WRAPPER'
#!/bin/sh
exec "$REAL_TMUX" -S "$HOME/socket" -f /dev/null "$@"
WRAPPER
chmod +x "$home/bin/tmux"

env -i HOME="$home" PATH="$home/bin:/usr/bin:/bin" SHELL=/bin/sh \
    LANG=en_US.UTF-8 TERM=xterm-256color REAL_TMUX="$mux" PYTHONPATH="$root" \
    MEME_WORKFLOW_CLAUDE_HOME="$home/config" "$python" - <<'PY'
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys
import time


def tmux(*args):
    return subprocess.check_output(["tmux", *args], text=True)


def wait_for(*needles):
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        frame = tmux("capture-pane", "-pt", "test:0.0")
        if all(text in frame for text in needles):
            return
        time.sleep(0.05)
    raise AssertionError(f"Missing {needles!r} from screen:\n{frame}")


def press(*keys):
    tmux("send-keys", "-t", "test:0.0", *keys)


def type_text(text):
    tmux("send-keys", "-lt", "test:0.0", text)


command = shlex.join([sys.executable, "-m", "meme_workflow", "ui"])
tmux("new-session", "-d", "-x", "44", "-y", "40", "-s", "test", command)
wait_for("N: new project")
press("N")
wait_for("PATH", "NAME", "DESC", "MODEL", "DIR")
press("C-u")
type_text("~/demo")
press("Enter", "C-u")
type_text("作業")
press("Enter")
type_text("日本語の説明")
press("Enter", "Enter")
type_text("src")
press("Enter")
type_text("~/共有")
press("Enter", "Enter")
wait_for('Added project "作業"', "root: ~/demo", "subdirs: src",
         "more dirs (claude --add-dir): ~/共有")
press("e")
wait_for("NAME", "作業_")
press("C-u")
type_text("Renamed")
press(*(["Enter"] * 6))
wait_for('Saved project "Renamed"', "日本語の説明")
config = Path(os.environ["MEME_WORKFLOW_CLAUDE_HOME"]) / "projects.json"
project, = json.loads(config.read_text())["projects"]
assert project["name"] == "Renamed"
assert project["subdirs"] == ["src", "~/共有"]
assert project["description"] == "日本語の説明"
print("PASS: English project registration, details and editing at 44 columns")
PY
