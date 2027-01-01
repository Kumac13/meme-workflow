"""A provider CLI substitute that waits for the live runner's checkpoint signal."""
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
import time


def emit(event):
    print(json.dumps(event, ensure_ascii=False), flush=True)


def wait_for(condition):
    until = time.monotonic() + 5
    while time.monotonic() < until:
        if condition():
            return
        time.sleep(0.02)
    raise RuntimeError("The runner did not send the expected signal")


def section(prompt, title):
    return prompt.split("\n# " + title + "\n", 1)[1].split("\n\n#", 1)[0].strip()


def main():
    cli = Path(__file__)
    fixture = json.loads(cli.with_suffix(".fixture").read_text())
    folder = Path(fixture["folder"])
    step = len(list(folder.glob("prompt-*.json")))
    provider = cli.name
    sid = fixture["ids"][step]
    prompt = sys.stdin.read()
    status = Path(os.environ["MEME_WORKFLOW_CONTEXT_STATUS"])
    note = Path(fixture["note"])
    (folder / ("prompt-%d.json" % step)).write_text(json.dumps(dict(
        argv=sys.argv, cwd=os.getcwd(), prompt=prompt, dispatch=os.getenv("MEME_WORKFLOW_DISPATCH"),
        token=os.getenv("MEME_WORKFLOW_TOKEN"), pid=os.getpid())))
    claude = provider == "claude"
    if claude:
        emit(dict(type="system", subtype="init", session_id=sid))
    else:
        emit(dict(type="thread.started", thread_id=sid))
        emit(dict(type="turn.started"))

    def message(value, usage=None):
        body = json.dumps(value, ensure_ascii=False)
        if claude:
            emit(dict(type="assistant", session_id=sid, message=dict(id="msg_note", role="assistant",
                      usage=usage or {}, content=[dict(type="text", text=body)]), parent_tool_use_id=None))
        else:
            emit(dict(type="item.completed", item=dict(id="msg_note", type="agent_message", text=body)))

    def start_tool(command):
        if claude:
            emit(dict(type="assistant", session_id=sid, message=dict(id="msg_tool", role="assistant",
                      usage=dict(input_tokens=17, cache_creation_input_tokens=123,
                                 cache_read_input_tokens=65000, output_tokens=45),
                      content=[dict(type="tool_use", id="toolu_01", name="Bash", input=dict(command=command))])))
        else:
            emit(dict(type="item.started", item=dict(id="item_1", type="command_execution", status="in_progress",
                      command=command, aggregated_output="")))

    def finish_tool(command, background=False):
        if claude:
            emit(dict(type="user", session_id=sid, tool_use_result={"backgroundTaskId": "test"} if background else {},
                      message=dict(role="user", content=[
                          dict(type="tool_result", tool_use_id="toolu_01", content="x" * 32000)])))
            settings = json.loads(Path(sys.argv[sys.argv.index("--settings") + 1]).read_text())
            hook = settings["hooks"]["PostToolBatch"][0]["hooks"][0]
            called = subprocess.run([hook["command"], *hook["args"]], check=True, capture_output=True,
                                    input=b'{"hook_event_name":"PostToolBatch","tool_calls":[]}')
            assert "worker_yield" in json.loads(called.stdout)["hookSpecificOutput"]["additionalContext"]
        else:
            emit(dict(type="item.completed", item=dict(id="item_1", type="command_execution", status="completed",
                      command=command, aggregated_output="x" * 32000, exit_code=None if background else 0)))

    status_now = status.read_text().strip()
    assert status_now == "continue", status_now
    if step:
        old = json.loads((folder / ("prompt-%d.json" % (step - 1))).read_text())["pid"]
        try:
            os.kill(old, 0)
        except ProcessLookupError:
            pass
        else:
            raise RuntimeError("The previous worker is still running")
        assert (folder / "builds").read_text() == "v1\n"
        assert (folder / "operations").read_text() == "77\n"
        assert (folder / "write-closed").exists()
        persisted = note.read_text()
        for title, evidence in (("完了", "ビルド済み v1"), ("変更箇所と外部操作の結果", "operation=77"),
                                ("検証", "対象テスト 3 OK")):
            assert evidence in section(persisted, title) and evidence in section(prompt, title)

    scenario = fixture["scenario"]
    fields = dict(purpose="全処理を1回ずつ終える", instructions="訂正後の条件 version B を守る",
                  done="ビルド済み v1、外部操作を完了", changes="file.txt v1 と operation=77",
                  verification="対象テスト 3 OK", remaining="最後の照合", next="結果だけ照合する")
    if scenario == "correction":
        fields.update(instructions="端末Aに配布する\n署名条件を維持する",
                      remaining="端末Aに配布する\n配布結果を照合する", next="端末Aに配布する")
    worker_result = dict(result="全処理完了", artifacts=[dict(ref="file.txt", version="v1")])
    answer = worker_result
    exit_code = 0
    preflight = "操作前の確認完了"
    rotate = scenario != "short" and (step == 0 or scenario in ("repeat", "stall") or
                                      (scenario == "long" and step < 6))
    if rotate:
        if step == 0:
            message(dict(worker_note={**fields, "done": preflight}))
            wait_for(lambda: note.is_file() and preflight in note.read_text())
            start_tool("operation")
        elif scenario != "stall":
            start_tool("next-step")
        if not claude:
            rollout = Path(fixture["rollouts"][step])
            with rollout.open("w") as file:
                file.write(json.dumps(dict(type="event_msg", payload=dict(type="token_count", info=dict(
                    last_token_usage=dict(input_tokens=65500, cached_input_tokens=64123, output_tokens=312),
                    total_token_usage=dict(input_tokens=788000), model_context_window=475000)))) + "\n")
        elif scenario == "stall" and step:
            message(dict(worker_note=fields), dict(input_tokens=65000))
        if scenario == "stop":
            wait_for(lambda: status.read_text().strip() == "checkpoint")
            (folder / "can-stop").touch()
            time.sleep(5)
            raise RuntimeError("The runner did not stop")
        if not step:
            (folder / "builds").write_text("v1\n")
            with (folder / "operations").open("a") as file:
                file.write("7")
                file.flush()
                wait_for(lambda: status.read_text().strip() == "checkpoint")
                if scenario == "correction":
                    (folder / "writing").touch()
                    wait_for(lambda: (folder / "corrected").exists())
                file.write("7\n")
            (folder / "write-closed").touch()
            if scenario != "busy":
                finish_tool("operation", background=scenario == "background")
        else:
            wait_for(lambda: status.read_text().strip() == "checkpoint")
            if scenario == "stall":
                fields["verification"] += " (報告 %d)" % step
            else:
                if scenario == "long":
                    assert section(prompt, "次の一手") == "工程 %d" % step
                    with (folder / "stages").open("a") as file:
                        file.write("%d\n" % step)
                finish_tool("next-step")
        if scenario == "long":
            fields["done"] += "、工程 %d まで完了" % step
            fields["next"] = "工程 %d" % (step + 1)
        if scenario == "question":
            answer = dict(question="どの版を使いますか")
        elif scenario == "failure":
            answer = dict(worker_yield=fields)
            exit_code = 1
        elif scenario == "no-yield":
            answer = dict(worker_note=fields)
        elif scenario == "invalid":
            answer = dict(worker_yield={"remaining": "最後の照合"})
        elif scenario != "complete":
            answer = dict(worker_yield=fields)
    elif scenario == "correction":
        assert "署名条件を維持する" in section(prompt, "守る指示と訂正")
        assert "配布結果を照合する" in section(prompt, "残件")
        assert "端末Aに配布する" not in prompt
        assert "端末Bに配布する" in section(prompt, "話題で明示された訂正")
        (folder / "deployments").write_text("B v1 署名あり\n")
        message(dict(worker_note={**fields, "done": fields["done"] + "、B に配布して照合完了",
                                  "instructions": "端末Bに配布する\n署名条件を維持する", "remaining": "なし", "next": "なし"}))
    elif scenario == "long":
        assert section(prompt, "次の一手") == "工程 6"
        with (folder / "stages").open("a") as file:
            file.write("6\n")
    elif step:
        assert section(prompt, "残件") == "最後の照合"
        assert section(prompt, "次の一手") == "結果だけ照合する"
        (folder / "remaining").write_text("最後の照合 v1\n")
        message(dict(worker_note={**fields, "done": fields["done"] + "、最後の照合も完了",
                                  "remaining": "なし", "next": "なし"}))

    if claude:
        emit(dict(type="result", subtype="success", is_error=False, session_id=sid,
                  result=json.dumps(answer, ensure_ascii=False)))
    else:
        message(answer)
        emit(dict(type="turn.completed", usage=dict(input_tokens=888000, cached_input_tokens=733000, output_tokens=500)))
    return exit_code


if __name__ == "__main__":
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    sys.exit(main())
