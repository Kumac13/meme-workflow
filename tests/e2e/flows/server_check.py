"""確かめている間の server(server check begin / end)
確かめている間は、一覧の x / R とコマンドの stop / restart を断る。終えると、同じ起動のままか、入れ替わったかが分かる。
"""
from flows._slow import Servers
from harness import Failure, alive


def run(w):
    s = Servers(w, "other")
    state, starts, row = s.state, s.starts, s.row

    def refused(*args):
        try:
            w.cli(*args)
        except Failure as error:
            return str(error)
        return ""

    first = starts("other")[-1]
    check = w.cli("server", "check", "begin", "alpha/other", "--holder", "worker A")
    w.until("始めたときの起動の印が返る", lambda: check["server"]["launch"] == state("other")["launch"] and check["server"]["launch"])
    w.keys("x")
    w.expect("x: 確認が出る", screen='Stop server "alpha/other"? (y/n)')
    w.keys("y")
    # 一覧の幅で後ろ(確かめている人の名前)が切れても、断ったことは伝わる。名前はコマンドの文で確かめる
    w.expect("一覧の x は断る", screen='Not stopped: "alpha/other" is being checked')
    w.keys("R", "y")
    w.expect("一覧の R も断る", screen='Not restarted: "alpha/other" is being checked')
    w.until("コマンドの stop は、確かめている人の名前を出して断る",
            lambda: 'is being checked by worker A' in refused("server", "stop", "alpha/other"))
    w.until("コマンドの restart も断る", lambda: '"in_use"' in refused("server", "restart", "alpha/other"))
    w.stays("前のプロセスのまま", lambda: alive(first) and starts("other") == [first] and state("other")["state"] == "running")
    w.until("終えると、同じ起動のまま", lambda: w.cli("server", "check", "end", check["check_id"])["verdict"] == "same")

    # 確かめている間に落ちて、だれかが起動し直した。終えると、確かめ直すよう返る
    check = w.cli("server", "check", "begin", "alpha/other")
    (w.home / "other.die").touch()
    w.until("落ちる", lambda: state("other")["state"] == "stopped" and not alive(first) and "stopped (exit 7)" in row("other"))
    (w.home / "other.die").unlink(missing_ok=True)
    w.keys("r")
    w.until("落ちたものの r は断らない", lambda: len(starts("other")) == 2 and "running" in row("other"))
    ended = w.cli("server", "check", "end", check["check_id"])
    w.until("入れ替わったと分かる", lambda: (ended["verdict"], ended["recheck"]) == ("changed", True)
            and ended["launch_now"] == state("other")["launch"] != ended["launch_before"], ended)
    w.keys("R", "y")
    w.until("終えた後は R で起動し直せる", lambda: len(starts("other")) == 3 and "running" in row("other"))
