#!/usr/bin/env bash
set -euo pipefail

BIN=${1:-"$PWD/.venv/bin/meme-workflow"}
PYTHON=${PYTHON:-python3}
T=$(mktemp -d /tmp/mw-src.XXXXXX)
export HOME="$T/home" MEME_WORKFLOW_CLAUDE_HOME="$T/home/.claude"
unset TMUX TMUX_PANE
mkdir -p "$MEME_WORKFLOW_CLAUDE_HOME" "$T/primary/relative" "$T/external"
S() { tmux -S "$T/sock" -f /dev/null "$@"; }
cleanup() { S kill-server 2>/dev/null || true; rm -rf "$T"; }
trap cleanup EXIT

S new-session -d -s start -x 180 -y 48 -c "$HOME" 'sleep 120'
S set -g default-shell /bin/sh
S respawn-pane -k -t start "'$BIN'; sleep 120"
UI=
for ((i = 0; i < 40; i++)); do
    UI=$(S show-options -v -t '=meme-workflow:' @mw_ui 2>/dev/null) && break
    sleep 0.1
done
if [[ -z "$UI" ]]; then
    S capture-pane -p -t start >&2
    exit 1
fi
screen() { S capture-pane -p -t "$UI"; }
expect() {
    for ((i = 0; i < 40; i++)); do
        if screen | grep -F -- "$1" >/dev/null; then return; fi
        sleep 0.1
    done
    printf 'Missing from manager screen: %s\n' "$1" >&2
    screen >&2
    return 1
}
key() { S send-keys -t "$UI" "$@"; }
type_text() { S send-keys -t "$UI" -l "$1"; }

expect PROJECTS
key N
expect 'Create project'
expect '_ Defaults to the primary folder name'
expect 'Primary (one required)'
expect 'Additional folders (optional)'
key Enter
type_text "$T/primary"
key C-g
expect 'Added project "primary"'
expect 'Source folders'

check_config() {
    "$PYTHON" - "$MEME_WORKFLOW_CLAUDE_HOME/projects.json" "$T" "$@" <<'PY'
import json
from pathlib import Path
import sys

config, root, *folders = sys.argv[1:]
[project] = json.loads(Path(config).read_text())["projects"]
assert project["name"] == "primary", project
assert Path(project["root"]).resolve() == (Path(root) / "primary").resolve(), project
assert project.get("subdirs", []) == folders, project
PY
}
check_config
key e
expect 'Edit project'
key Enter Enter
type_text relative
key Enter
type_text "$T/external"
key C-g
expect 'Saved project "primary"'
expect relative
expect "$T/external"
check_config relative "$T/external"

screen | "$PYTHON" -c '
import sys
screen = sys.stdin.read()
labels = ("Project name", "primary", "Source folders", "Primary (one required)",
          "/primary", "Additional folders (optional)", "relative", "/external")
offset = 0
for label in labels:
    offset = screen.index(label, offset) + len(label)
'
printf 'Source folders smoke test passed\n'
