"""server が終わるのを待つ裏の処理が、途中で居なくなったとき
stopping のまま残らず、後で自分から落ちれば終了コードが出る。
"""
import json
import os
import signal

from flows._slow import Servers
from harness import alive, processes


def run(w):
    s = Servers(w, "deaf")
    id = json.loads(w.projects.read_text())["projects"][0]["servers"][0]["id"]
    s.confirm("x", "deaf")
    w.until("待っている", lambda: "stopping" in s.row("deaf"))

    def waiting():
        return [pid for pid, row in processes().items() if "meme_workflow.servers stop %s " % id in row[2]]
    w.until("裏の処理は1つ", lambda: len(waiting()) == 1 and w.info(s.pane["deaf"], "@mw_server_stopped"))
    os.kill(waiting()[0], signal.SIGKILL)
    w.expect("裏の処理が居なくなると、running に戻る", list="running", no_list="stopping")
    w.until("server は動いたまま", lambda: alive(s.starts("deaf")[0]))
    (w.home / "deaf.die").touch()
    w.expect("後で自分から落ちると、終了コードが出る", list="stopped (exit 7)")
