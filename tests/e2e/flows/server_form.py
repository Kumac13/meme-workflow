"""画面からの server の追加(n)と編集(e)
編集しても、動いている server は止まらず、名前や Project を変えても同じプロセスのまま見失わない。
"""
import json
import sys

from harness import DOWN, ENTER, ESC, TAB, alive, ctrl

SERVE = r'''
import os, sys, time
print("SERVING", sys.argv[1:], os.getcwd(), flush=True)
time.sleep(300)
'''


def run(w):
    w.start()
    w.fixture()
    (w.home / "serve.py").write_text(SERVE)
    serve = "%s %s/serve.py" % (sys.executable, w.home)
    clear = ctrl("u")

    def registered():
        return {p["name"]: p.get("servers", []) for p in json.loads(w.projects.read_text())["projects"]}

    def state(title):
        return next((s for s in w.cli("server", "list")["servers"] if s["server"] == title), None)

    def output(title, text):
        w.until("%s: %s が出る" % (title, text), lambda: text in w.capture(state(title)["pane"], "-J", "-S", "-"))
        return state(title)

    w.open("開く: 登録が無くても見出しが出る", list="(servers)", right="P-ONE")
    w.keys("G")
    w.expect("(servers) の見出し", level="PROJECTS", screen="n: new server", note="servers: 0 running, 0 stopped")
    w.keys(ENTER)
    w.expect("行が無いときの Enter", screen="No servers. Press n to add one")

    # 追加: 間違いは、入力欄を閉じずに知らせる
    w.keys("n")
    w.expect("n: 入力欄", screen=("Create server", "Name         _", "Enter: next  Esc: cancel"))
    w.keys("a b", ENTER, "al", TAB)
    w.expect("Tab: Project の名前を補う", screen="Project      alpha_")
    w.keys(ENTER, "x && y", ENTER, ENTER)
    w.expect("使えない名前: 名前の欄へ", screen=("Name         a b_", "Could not add: "))
    w.keys(clear, "api", DOWN, DOWN, DOWN, ENTER)
    w.expect("&&: コマンドの欄へ", screen=("Command      x && y_", "Use sh -c '...' for && and pipes"))
    w.keys(clear, DOWN, ENTER)
    w.expect("空のコマンド", screen=("Command      _ Required", "Could not add: Enter a command"))
    w.keys(serve + " '日本 語'", DOWN, "none", ENTER)
    w.expect("無いフォルダ", screen=("Folder       none_", "not a directory: none"))
    w.until("まだ登録していない", lambda: registered() == {"alpha": [], "beta": []})
    w.keys(clear, ENTER)
    w.expect("登録して、その行を選ぶ", screen='Added server "alpha/api"', level="SESSIONS  (servers)", list="1 stopped")
    w.until("起動はしない", lambda: state("alpha/api")["pane"] is None and "meme-workflow-server" not in w.sessions())
    w.keys("n", "api", ENTER, "alpha", ENTER, "true", ENTER, ENTER)
    w.expect("同じ名前: 名前の欄へ", screen=("Name         api_", 'Could not add: a server named "alpha/api"'))
    w.keys(ESC)
    w.expect("Esc: 取り消す", screen="Cancelled", list="1 stopped")

    w.keys("r")
    w.expect("r: 起動する", list="running")
    first = output("alpha/api", "SERVING ['日本 語'] %s" % w.a)

    # 編集: 動いているものは止めず、同じプロセスのまま、名前も Project も変わる
    w.keys("e")
    w.expect("e: いまの内容が入っている", screen=("Edit server", "Name         api_", "Project      alpha", "'日本 語'"))
    w.keys(clear, "gone", ESC)
    w.expect("Esc: 取り消す", screen="Cancelled", list=("alpha/api", "running"))
    before = registered()
    w.keys("e", ENTER, ENTER, ENTER, ENTER)
    w.expect("そのまま保存", screen='Saved server "alpha/api"')
    w.until("登録の中身は変わらない", lambda: registered() == before)
    w.keys("e", clear, "web", ENTER, ENTER, ENTER, ENTER)
    w.expect("名前だけを変える", screen='Saved server "alpha/web"', list=("alpha/web", "running"), borrowed=first["pane"])
    w.keys("e", ENTER, clear, "beta", ENTER, clear, serve + " second", ENTER, ENTER)
    w.expect("Project とコマンドを変える", screen='Saved. Press R to apply to "beta/web"', list=("beta/web", "running"),
             no_list="alpha/web", borrowed=first["pane"], right="SERVING")
    w.until("同じプロセスのまま", lambda: (state("beta/web")["pid"], state("beta/web")["pane"]) == (first["pid"], first["pane"])
            and alive(first["pid"]))
    w.until("元の Project からは消える", lambda: registered()["alpha"] == [] and len(registered()["beta"]) == 1)
    w.keys("R")
    w.expect("R: 確認が出る", screen='Restart server "beta/web"? (y/n)')
    w.keys("y")
    second = output("beta/web", "SERVING ['second'] %s" % w.b)
    w.until("新しい内容で、同じペインに起動し直す", lambda: second["pane"] == first["pane"] and not alive(first["pid"]))

    w.expect("起動し直し終わる", screen='Restarted "beta/web"', list="running")      # stopping の間の e は断られる

    w.resize(100, 24)
    w.expect("狭い画面", width=44)
    w.keys("e", clear, "x y", ENTER, ENTER, ENTER, ENTER)
    w.expect("狭い画面でも、理由と入力中の行が読める", screen=("Edit server", "Name         x y_", "Could not save: ", "Esc: cancel"))
    w.keys(clear, "last", ENTER, ENTER, ENTER, ENTER)
    w.expect("保存する", screen='Saved server "beta/last"', list="beta/last")
    w.until("止まらない", lambda: state("beta/last")["pid"] == second["pid"])
    w.keys("x")
    w.expect("x: 確認が出る", screen='Stop server "beta/last"? (y/n)')
    w.keys("y")
    w.expect("名前を変えた後も止められる", list="1 stopped")
    w.until("プロセスは終わっている", lambda: not alive(second["pid"]))

    # CLI で登録したものを画面で開いて、そのまま保存する
    commands = dict(quoted=("env", "A=b c", "it's", '"q"', "日本語", ""), shell=("sh", "-c", "echo 'a b' && echo c | cat"))
    for name, command in commands.items():
        w.cli("server", "add", name, "--project", "beta", "--cwd", str(w.a / "sub1"), tail=command)
    before = registered()
    w.expect("CLI で足したものも一覧に出る", list="3 stopped")
    w.keys("G")
    for name in reversed(list(commands)):
        w.keys("e")
        w.expect(name + " を開く", screen=("Edit server", "Name         %s_" % name))
        w.keys(ENTER, ENTER, ENTER, ENTER)
        w.expect(name + " をそのまま保存", screen='Saved server "beta/%s"' % name)
        w.keys("k")
    w.until("登録の中身は変わらない", lambda: registered() == before and registered()["beta"][-1]["command"] == list(commands["shell"]))
