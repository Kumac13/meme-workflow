"""Product CLI capabilities. Never invoke a model to probe support."""
import shutil
import subprocess

from . import claude, codex
from .. import reads

ADAPTERS = {"claude": claude, "codex": codex}


def output(*args, cwd=None):
    found = reads.answer(args[1:]) if args[0] == "tmux" else None
    if found is not None:
        return found.strip()
    try:
        proc = subprocess.run(args, capture_output=True, stdin=subprocess.DEVNULL,
                              timeout=8, text=True, errors="replace", cwd=cwd)
        if proc.returncode == 0:
            return proc.stdout.strip()
    except (OSError, subprocess.TimeoutExpired):
        pass
    return ""


def probe(name):
    adapter = ADAPTERS[name]
    path = shutil.which(name)
    help_text = output(path, *adapter.HELP) if path else ""
    return {
        "path": path,
        "version": output(path, "--version").split("\n")[0][:128] if path else "",
        "modes": [mode for mode, flags in adapter.REQUIRED.items()
                  if all(f in help_text for f in flags)],
        "resume": adapter.RESUME in help_text.replace(",", " ").split(),
    }


def failure(message):
    # Error payloads may include a prompt, token or request headers.
    message = str(message).lower()
    if any(s in message for s in ("auth", "401", "api key", "login", "log in", "sign in")):
        return "authentication"
    if any(s in message for s in ("limit", "quota", "429", "credit")):
        return "limit"
    if any(s in message for s in ("resume", "no conversation", "session not found")):
        return "resume_failed"
    return "provider_error"


class Response:
    def __init__(self):
        self.conversation = None
        self.text = None
        self.error = None
        self.complete = False

    def identify(self, value):
        if value:
            if not isinstance(value, str) or value.startswith("-") or len(value) > 200:
                raise ValueError("Invalid provider ID")
            if self.conversation and value != self.conversation:
                raise ValueError("Multiple conversations")
            self.conversation = value
