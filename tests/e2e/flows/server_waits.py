"""server が終わるのを待っている間の一覧
待っている間も操作でき、行は stopping と出る。重ねて押しても、二重に実行しない。
"""
from flows._slow import Servers
from harness import alive


def run(w):
    s = Servers(w, "slow", "other", "deaf")
    pane, state, starts, row, confirm = s.pane, s.state, s.starts, s.row, s.confirm

    old = starts("slow")[0]
    confirm("x", "slow")
    w.keys("j")
    w.until("x: 終わる前に、行を移って右を切り替えられ、stopping と出る", lambda: w.option("@mw_borrowed") == pane["other"]
            and "stopping" in row("slow") and "running" in row("other") and alive(old))
    now = state("slow")
    w.until("server list でも stopping", lambda: (now["state"], now["pid"] is not None, now["keep_running"]) == ("stopping", True, False)
            and alive(old), now)
    w.expect("終わると stopped になり、知らせが出る", list="1 stopped", no_list="stopping", screen='Stopped "alpha/slow"')
    w.until("終わっている", lambda: not alive(old) and "stopped" in row("slow") and state("slow")["state"] == "stopped")

    # 待っている間に重ねて押す
    w.keys("k", "r")
    w.until("slow: また動く", lambda: len(starts("slow")) == 2 and "running" in row("slow"))
    old = starts("slow")[-1]
    confirm("R", "slow")
    w.keys("j")
    w.until("R: 終わる前に、行を移って右を切り替えられ、stopping と出る", lambda: w.option("@mw_borrowed") == pane["other"]
            and "stopping" in row("slow") and alive(old))
    w.keys("k")
    for key in "xrR":
        w.keys("j", "k", key)            # 前の知らせを消してから押す
        w.expect("待っている間の " + key + ": 止めている途中だと出る", screen='"alpha/slow" is already stopping', no_screen="(y/n)")
    w.until("まだ終わっていない", lambda: alive(old))
    w.until("終わると、新しいプロセスで running になる", lambda: len(starts("slow")) == 3 and not alive(old) and "running" in row("slow"))
    w.expect("起動し直した知らせが出る", screen='Restarted "alpha/slow"')
    w.stays("プロセスは1つのまま", lambda: [alive(pid) for pid in starts("slow")] == [False, False, True])

    # 終了シグナルで終わらないもの。待っている間に、ほかの server を操作する
    w.keys("j", "j")
    w.expect("deaf の行へ", borrowed=pane["deaf"])
    confirm("x", "deaf")
    w.keys("k")
    confirm("R", "other")
    w.until("待っている間に、ほかの server を起動し直せる", lambda: len(starts("other")) == 2 and not alive(starts("other")[0])
            and "running" in row("other") and "stopping" in row("deaf"))
    w.resize(180, 60)
    w.expect("10秒で終わらなければ、45桁でも止まらなかったと分かり、running に戻る", no_list="stopping", width=45,
             screen='Not stopped: "alpha/deaf" did not end')
    if w.verbose:
        print(w.capture(w.ui))
    w.until("前のプロセスのまま", lambda: "running" in row("deaf") and alive(starts("deaf")[0]) and len(starts("deaf")) == 1)
