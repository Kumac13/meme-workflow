"""何も動いていないシェルは一覧に出さない・動いているものは出す・右の中で分けたペイン
出さないだけで、利用者のシェルは閉じない。
"""
import os
import shutil

from harness import MANAGER, ctrl


def run(w):
    w.start(shutil.which("fish") or "/bin/bash")
    w.fixture()
    name = os.path.basename(w.env["SHELL"])
    mine = w.tmux("new-window", "-d", "-t", "=bb:", "-c", str(w.b), "-P", "-F", "#{pane_id}")
    row = name + "  ~/repo-b"
    w.open("開く", level="PROJECTS", right="P-ONE")
    w.keys("a")
    w.expect("a: コマンドが動いているペインは出る", list="cat  ~/repo-a", screen="a: hide other panes")
    # 新しい HOME の fish は、最初の起動で補完を裏で作る。その数秒は、本当にコマンドが動いている
    w.expect("何も動いていないシェルは出ない", no_list=(row, name + "  ~\n"))
    w.stays("見直しても出ない", lambda: row not in w.capture(w.ui), 2)
    w.tmux("send-keys", "-t", mine, "sleep 300", "Enter")
    w.expect("コマンドを動かすと出る", list="sleep  ~/repo-b")
    w.tmux("send-keys", "-t", mine, "C-c")
    w.expect("コマンドが終わると消える", no_list=("sleep  ~/repo-b", row))
    w.tmux("send-keys", "-t", mine, "sleep 300 &", "Enter")
    w.expect("裏でコマンドが動いているシェルは出る", list=row)

    # tmux は起動コマンドを既定のシェルで動かすので、いまのコマンドはシェルになる
    served = w.tmux("new-window", "-d", "-t", "=bb:", "-c", str(w.b), "-P", "-F", "#{pane_id}", "env X=1 sleep 300")
    if name == "fish":
        w.until("起動コマンドは fish の下で動く", lambda: w.info(served, "pane_current_command") == "fish")
    w.expect("シェル経由で動くものは、起動コマンドを短くして出す", list="sleep 300  ~/repo-b")
    w.tmux("kill-pane", "-t", served)

    # 前の版の s で開いたシェルが残っていれば、出し続ける
    w.tmux("set-option", "-p", "-t", mine, "@mw_pane", "shell")
    w.tmux("send-keys", "-t", mine, "kill %1", "Enter")
    w.stays("前の版の s のシェルは、何も動いていなくても出る", lambda: row in w.capture(w.ui), 2)

    w.keys("g")
    w.expect("alpha へ", level="PROJECTS", right="P-ONE")
    w.keys("i")
    w.expect("右の中へ", inside=True)
    split = w.tmux("split-window", "-h", "-t", w.pane_a, "-c", str(w.a), "-P", "-F", "#{pane_id}")
    w.until("tmux のほかのキーで分けたペインも、会話の隣のシェルになる", lambda: w.sides() == {split: (MANAGER, "shell   ~/repo-a")})
    w.expect("分けた会話は右に出たまま、分けたシェルの中にいる", inside=True, borrowed=w.pane_a, panes=3)
    w.tmux("send-keys", "-t", split, "sleep 300", "Enter")
    w.until("コマンドが動き出す", lambda: w.info(split, "pane_current_command") == "sleep")
    w.stays("一覧に行は増えない", lambda: "sleep" not in w.capture(w.ui), 2)
    w.keys(ctrl("q"))
    w.expect("C-q: 一覧へ", inside=False)
    left = w.tmux("split-window", "-v", "-t", w.ui, "-c", str(w.a), "-P", "-F", "#{pane_id}")
    w.expect("一覧のほうを分けたペインは、会話の隣へ移す", panes=4, width=50, inside=True)
    w.until("一覧は、画面の上から下まで", lambda: w.info(w.ui, "pane_height") == w.info("=%s:" % MANAGER, "window_height")
            or int(w.info(w.ui, "pane_height")) >= 57)
    w.until("どのシェルも閉じていない", lambda: {mine, split, left} <= set(w.homes()))
