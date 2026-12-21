"""A single tmux pane owns exactly one dispatch and one subprocess group."""
import hashlib
import json
import os
import secrets
import signal
import subprocess
import sys
import threading

from . import providers, store, workers


def structured(text):
    if not isinstance(text, str):
        return {}
    try:
        value = json.loads(text)
    except ValueError:
        return {"result": text}
    if isinstance(value, dict) and ("result" in value or "question" in value):
        return value
    return {"result": text}


def finish(db, dispatch, response, code):
    with db:
        db.execute("BEGIN IMMEDIATE")
        row = workers.attempt(db, dispatch)
        if row["state"] not in workers.ACTIVE or row["pid"] != os.getpid():
            return
        error = response.error
        if row["state"] != "stopping" and workers.identity(row) != "running":
            error = "interrupted"
        elif row["provider_id"] and row["provider_id"] != response.conversation:
            error = error or "resume_failed"
        elif response.conversation:
            db.execute("UPDATE workers SET provider_id=? WHERE id=?",
                       (response.conversation, row["worker_id"]))
        elif not code and response.complete:
            error = error or "missing_provider_id"
        data = structured(row["report"] or response.text)
        result = data.get("result")
        question = row["question"] or data.get("question")
        if not isinstance(result, str) or not result.strip():
            result = None
        if not isinstance(question, str) or not question.strip():
            question = None
        if row["state"] == "stopping":
            state, error, result, question = "cancelled", None, None, None
        elif code or error or not response.complete or not (result or question):
            state = "interrupted" if error == "interrupted" else "failed"
            error = error or ("nonzero_exit" if code else "missing_result")
        else:
            state = "waiting_input" if question else "succeeded"
        db.execute("""UPDATE dispatches SET result=?,question=?,exit_code=?,token_hash=NULL
                      WHERE id=?""", (result, question, code, dispatch))
        if state in ("waiting_input", "succeeded") and isinstance(data.get("artifacts"), list):
            for artifact in data["artifacts"]:
                if isinstance(artifact, dict) and isinstance(artifact.get("ref"), str):
                    db.execute("INSERT INTO artifacts VALUES(?,?,?)",
                               (dispatch, artifact["ref"], str(artifact.get("version", ""))))
        workers.transition(db, row, state, error)
    print(state, error or "", flush=True)
    if result or question:
        print("".join(c for c in (question or result) if c.isprintable() or c == "\n"), flush=True)


def terminate(process):
    # Only a still-owned, unreaped process group. Never signal a PID from SQLite.
    if process.poll() is None:
        try:
            os.killpg(process.pid, signal.SIGTERM)
            try:
                process.wait(timeout=2)
            except subprocess.TimeoutExpired:
                os.killpg(process.pid, signal.SIGKILL)
                process.wait()
        except ProcessLookupError:
            pass


def execute(db, row, response, token, interrupted):
    adapter = providers.ADAPTERS[row["provider"]]
    args = adapter.command(row["mode"], row["model"], row["provider_id"])
    env = dict(os.environ, MEME_WORKFLOW_DISPATCH=row["id"], MEME_WORKFLOW_TOKEN=token)
    project = store.project_by_id(db, row["project_id"])
    if workers.check_directory(project, row["cwd"]) != (row["cwd"], row["checkout"]):
        response.error = "directory_changed"
        return None
    if row["mode"] not in providers.probe(row["provider"])["modes"]:
        response.error = "unsupported"
        return None
    with db:
        db.execute("BEGIN IMMEDIATE")
        current = workers.attempt(db, row["id"])
        if interrupted.is_set() or current["state"] != "running" or current["pid"] != os.getpid():
            response.error = "interrupted"
            return None
        process = subprocess.Popen(args, cwd=row["cwd"], env=env, stdin=subprocess.PIPE,
                                   stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True)
        db.execute("UPDATE dispatches SET child_pid=? WHERE id=?", (process.pid, row["id"]))
    diagnostics = []

    def stderr():
        for line in process.stderr:
            reason = providers.failure(line)
            if reason != "provider_error":
                diagnostics[:] = [reason]

    def write():
        try:
            with process.stdin:
                process.stdin.write(row["prompt"].encode())
        except BrokenPipeError:
            pass

    def read():
        for line in process.stdout:
            try:
                event = json.loads(line)
                adapter.consume(response, event)
                if event["type"] in ("thread.started", "turn.started", "assistant", "item.completed"):
                    print(event["type"], flush=True)
            except (ValueError, TypeError, KeyError, AttributeError):
                response.error = "invalid_output"

    threads = [threading.Thread(target=f, daemon=True) for f in (read, write, stderr)]
    try:
        for thread in threads:
            thread.start()
        while process.poll() is None:
            if interrupted.wait(0.15):
                response.error = "interrupted"
                break
            fresh = workers.attempt(db, row["id"])
            if fresh["state"] == "stopping" and fresh["pid"] == os.getpid():
                break
    finally:
        terminate(process)
    for thread in threads:
        thread.join(2)
        if thread.is_alive():
            response.error = "incomplete_stream"
    if diagnostics and (process.returncode or response.error):
        response.error = diagnostics[0]
    return process.returncode


def main(dispatch):
    db = store.connect()
    interrupted = threading.Event()
    for sig in (signal.SIGHUP, signal.SIGTERM, signal.SIGINT):
        signal.signal(sig, lambda *_: interrupted.set())
    pane = os.environ["TMUX_PANE"]
    token = secrets.token_hex(32)
    with db:
        db.execute("BEGIN IMMEDIATE")
        row = workers.attempt(db, dispatch)
        if row["state"] == "stopping" and not row["pid"]:
            workers.transition(db, row, "cancelled")
            return
        if row["state"] != "starting" or row["pid"]:
            return
        db.execute("UPDATE dispatches SET pid=?,pane=?,token_hash=? WHERE id=?",
                   (os.getpid(), pane, hashlib.sha256(token.encode()).hexdigest(), dispatch))
        if workers.identity(workers.attempt(db, dispatch)) != "running":
            workers.transition(db, row, "failed", "runner_identity")
            return
        workers.transition(db, row, "running")
    response = providers.Response()
    code = None
    try:
        providers.output("tmux", "set-option", "-p", "-t", pane, "@mw_dispatch", dispatch)
        providers.output("tmux", "set-option", "-p", "-t", pane, "remain-on-exit", "on")
        print(row["provider"], row["mode"], dispatch, flush=True)
        code = execute(db, row, response, token, interrupted)
    except (OSError, store.Error):
        response.error = "launch_failed"
    finally:
        finish(db, dispatch, response, code)


if __name__ == "__main__":
    main(sys.argv[1])
