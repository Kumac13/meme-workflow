"""管理画面の外の prefix・前の版からの移り方
外は利用者の元の割り当てのまま。t だけは、いまのフォルダで tig を隣に開く。
"""
import json
import shutil

from harness import MANAGER, ROOT


def run(w):
    shutil.copytree(ROOT / "meme_workflow", w.home / "src/meme_workflow", ignore=shutil.ignore_patterns("__pycache__"))
    w.source = w.home / "src"
    code = w.source / "meme_workflow/tui.py"
    good = code.read_text()
    w.start()
    w.tig()
    w.fixture()
    w.repository(w.a)
    w.tmux("set-option", "-g", "repeat-time", "0")       # -r の e の後、次の prefix をすぐ打てるようにする
    for row in (("s", "split-window", "-vc", "#{pane_current_path}"), ("v", "split-window", "-hc", "#{pane_current_path}"),
                ("-r", "e", "set-option", "-g", "@pressed", "it's \"e\"; #{x}", "\\;", "set-option", "-g", "@again", "yes")):
        w.tmux("bind-key", *row)

    def bindings():
        """prefix の表。t を除く。"""
        return [r for r in w.tmux("list-keys", "-T", "prefix").splitlines() if " t  " not in r]
    mine = bindings()

    def outside(label):
        w.tmux("set-option", "-gu", "@pressed", check=False)
        w.tmux("set-option", "-gu", "@again", check=False)
        w.until(label + ": prefix の表は、t のほかは元のまま", lambda: bindings() == mine, bindings())
        pane = w.tmux("new-session", "-d", "-s", "work", "-x", "200", "-y", "60", "-c", str(w.a), "-P", "-F", "#{pane_id}")
        w.tmux("switch-client", "-t", "work")
        w.until(label + ": 外へ出る", lambda: w.on() == "work")
        for key, field in (("s", "pane_top"), ("v", "pane_left"), ("t", "pane_left")):
            w.prefix(key)
            w.until("%s: %s でペインが増える" % (label, key), lambda: len(w.panes("work")) == 2)
            made = w.info("=work:", "pane_id")
            w.until(label + ": 同じフォルダ", lambda: w.info(made, "pane_current_path") == str(w.a))
            w.until("%s: %s の向き" % (label, key), lambda: int(w.info(made, field)) > int(w.info(pane, field)))
            if key == "t":
                w.until(label + ": tig が開く", lambda: "TIG status in %s" % w.a in w.capture(made))
                w.keys("q")
            else:
                w.tmux("kill-pane", "-t", made)
            w.until(label + ": 閉じる", lambda: w.panes("work") == [pane])
        w.prefix("e")
        w.until(label + ": e は元のまま", lambda: (
            w.tmux("show-options", "-gv", "@pressed", check=False), w.tmux("show-options", "-gv", "@again", check=False))
            == ("it's \"e\"; #{x}", "yes"))
        w.tmux("switch-client", "-t", "start")
        w.tmux("kill-session", "-t", "work")

    def limited(label):
        """管理画面の中では、決めたキーだけが効くこと。"""
        w.expect(label + ": 会話の中にいる", inside=True, borrowed=w.pane_a, panes=2)
        w.prefix("%")
        w.prefix("s")
        w.expect(label + ": % では増えず、s で1つ増える", panes=3)
        w.prefix("q")
        w.expect(label + ": q で閉じる", panes=2, inside=True)

    def replace(text):
        old = w.info(w.ui, "pane_pid")
        code.write_text(text)
        w.run()
        w.until("一覧を入れ替える", lambda: w.info(w.ui, "pane_pid") not in ("", old))

    def before_this_version(tried):
        """前の版が動いている状態にする。tried は、prefix の表の4つを包み、元の割り当てを残していた、試用した版。"""
        replace(good + "\n\ndef bind_prefix(ui, last=None):\n    return None\n")
        for name in ("prefix", "prefix2"):
            w.tmux("set-option", "-u", "-t", "=%s:" % MANAGER, name)
        w.tmux("unbind-key", "-a", "-T", MANAGER)
        w.tmux("unbind-key", "-n", "C-b")
        w.tmux("bind-key", "t", "clock-mode")
        if not tried:
            return
        split = 'split-window %s -c "#{pane_current_path}"'
        for key, repeat, command in (
                ("t", False, "clock-mode"), ("s", False, split % "-v"), ("v", False, split % "-h"),
                ("e", True, r'set-option -g @pressed "it' + "'" + r's \"e\"; #{x}" ; set-option -g @again yes')):
            w.tmux("set-option", "-g", "@mw_key_" + key, json.dumps([repeat, command]))
            w.tmux("bind-key", key, "if-shell", "-F", "#{==:#{session_name},%s}" % MANAGER, "set-option -g @mw_request x", command)

    w.open("開く", right="P-ONE")
    w.keys("i")
    limited("1回目")
    outside("1回目")
    w.prefix("t")
    w.stays("git 管理外では、t は何も開かない", lambda: len(w.panes("start")) == 1)

    for label, tried in (("試用した版から", True), ("main の版から", False)):
        w.open(label + ": 開く", on=MANAGER, panes=2)
        w.keys("i")
        w.expect(label + ": 会話の中へ", inside=True, borrowed=w.pane_a)
        before_this_version(tried)
        w.until("前の版の割り当てになっている", lambda: (bindings() != mine) == tried)
        replace(good)
        w.until(label + ": 新しい一覧が割り当てる", lambda: w.option("prefix") == "None")
        limited(label)
        w.until(label + ": 会話は閉じていない", lambda: w.info(w.pane_a, "pane_pid") == str(w.pid_a))
        w.until(label + ": 残してあった割り当ては消す", lambda: "@mw_key_" not in w.tmux("show-options", "-g"))
        outside(label)

    w.until("会話は元の場所へ戻っている", lambda: w.info(w.pane_a, "session_name") == "aa")
    w.tmux("kill-session", "-t", MANAGER)
    outside("管理画面が無いとき")
    w.open("作り直す", on=MANAGER, panes=2)
    w.keys("i")
    limited("作り直した後")
