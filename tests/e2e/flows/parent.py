"""親を開く(p)・開き直す・担当が親の下に並ぶ
担当の CLI を実際に動かす確認は、tests/test_workers.py と tests/test_wake.py にある。
"""
import json
import uuid

from harness import GUIDE, ctrl

# 担当の試行を1つ、動いている状態で置く。ペインと印は、runner が付けるものと同じ形にする
SEED = """
import sys
from contextlib import closing
from meme_workflow import store, workers
context, parent, cwd, dispatch, pane, pid = sys.argv[1:]
with closing(store.connect()) as db, db:
    db.execute("BEGIN IMMEDIATE")
    project = store.project(db, "demo")["id"]
    db.execute("INSERT INTO workers(id,context_id,project_id,cwd,provider,mode) VALUES('w',?,?,?,'claude','read-only')",
               (context, project, cwd))
    db.execute("INSERT INTO dispatches(id,worker_id,context_id,request_id,digest,prompt,history_seq,state,pane,pid,"
               "parent_session,title) VALUES(?,'w',?,'1','d','work',0,'starting',?,?,?,'Check the job')",
               (dispatch, context, pane, int(pid), parent))
    workers.transition(db, workers.attempt(db, dispatch), "running")
"""
FINISH = """
import sys
from contextlib import closing
from meme_workflow import store, workers
with closing(store.connect()) as db, db:
    db.execute("BEGIN IMMEDIATE")
    workers.transition(db, workers.attempt(db, sys.argv[1]), "succeeded")
"""


def run(w):
    w.start()
    project = w.home / "project"
    project.mkdir()
    (w.config / "projects.json").write_text(json.dumps(dict(projects=[dict(name="demo", root=str(project))])))
    doctor = w.cli("doctor")
    w.until("doctor が、この環境の claude と状態の置き場を指す", lambda: doctor["providers"]["claude"]["path"]
            == str(w.home / "bin/claude") and doctor["state_dir"] == str(w.config / "state"), doctor)
    w.open("開いただけでは、セッションを作らない", level="PROJECTS", list=" demo", borrowed="")
    w.keys("p")
    call = w.launched("p: シェルが親の起動の行を受け取る", 1)
    first = next(s for s in w.cli("session", "list", "--project", "demo")["sessions"] if s["role"] == "parent")
    w.until("セッション ID・親としての指示・親の印が付く",
            lambda: call["args"][:3] == ["--session-id", first["provider_id"], "--append-system-prompt-file"]
            and call["args"][3].endswith(GUIDE) and call["parent"] == first["id"] and call["guide"]
            and call["cwd"] == str(project), call)
    w.expect("親を右に出して、中に入る", inside=True, right="CLAUDE-READY 1", homes={w.placeholder: "mw-demo"}, list="Parent ")
    w.until("親の印は、その窓のほかのシェルに残さない",
            lambda: not w.tmux("show-environment", "-t", "mw-demo", "MEME_WORKFLOW_PARENT_ID", check=False))
    w.keys(ctrl("q"))
    w.expect("C-q: 一覧へ", inside=False)
    w.keys("p")
    w.expect("p: 開いている親に戻る", inside=True, borrowed=call["pane"])
    w.until("2つ目は起動しない", lambda: len(w.launches()) == 1)
    w.keys(ctrl("q"))

    context = w.cli("context", "create", "--project", "demo", "--title", "話題")["id"]
    opened = w.cli("parent", "open", "--project", "demo", "--context", context)
    w.until("話題を渡しても同じ親。Note に話題の ID が入る", lambda: opened["pane"] == call["pane"]
            and context in w.note_file(first["provider_id"]).read_text(), opened)
    current = w.cli("project", "current", MEME_WORKFLOW_PARENT_ID=first["id"])
    w.until("親の中の project current は、その親の Project と話題を返す",
            lambda: (current["name"], current["context_id"]) == ("demo", context), current)
    job, name = str(uuid.uuid4()), "mw-job-"
    pane, pid = w.tmux("new-session", "-d", "-s", name + job, "-P", "-F", "#{pane_id} #{pane_pid}",
                       "exec /bin/sleep 300 # meme_workflow.runner " + job).split()
    w.tmux("set-option", "-p", "-t", pane, "@mw_dispatch", job)
    w.python(SEED, context, first["provider_id"], project, job, pane, pid)
    w.expect("担当は、起動した親の下に並ぶ。親は待っている表示になる",
             list=("└ Check the job", "running", "waiting", "unread"))
    w.keys("g", "j", "j")
    w.expect("担当の行は選べず、下の見出しへ進む。右にも出ない", level="PROJECTS", note="# (servers)", borrowed="", homes={pane: name + job})
    w.keys("k")
    w.expect("戻っても、担当の行は飛ばす", level="SESSIONS  demo", borrowed=call["pane"], homes={pane: name + job})
    w.python(FINISH, job)
    w.expect("終わった担当は、一覧から消える", no_list="Check the job", list="unread")
    w.keys("h")
    w.expect("h: 終わった担当も出す", list=("└ Check the job", "succeeded"))
    events = w.cli("events", "--context", context)["events"]
    w.cli("events", "ack", "--context", context, "--through", str(events[-1]["id"]))
    w.expect("既読にすると、件数が消える", no_list="unread")

    other = w.cli("parent", "open", "--project", "demo", "--new")
    w.until("--new: 別の親を開く", lambda: other["pane"] != call["pane"] and other["id"] != first["id"], other)
    w.launched("新しい親が起動する", 2)
    w.until("新しい親が動いている", lambda: w.cli("session", "show", other["id"])["state"] == "idle")
    w.tmux("kill-pane", "-t", other["pane"])
    w.until("ペインを閉じた親は終わっている", lambda: w.cli("session", "show", other["id"])["state"] == "ended")
    again = w.cli("parent", "open", "--project", "demo")
    w.until("最後に選んだ親を、同じ会話で開き直す", lambda: again["provider_id"] == other["provider_id"], again)
    call = w.launched("シェルが再開の行を受け取る", 3)
    w.until("--resume で起動する", lambda: call["args"][:2] == ["--resume", other["provider_id"]], call)
