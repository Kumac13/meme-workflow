"""Project の入力欄・Note のエディタ・移す(m)・x の取り消し・普通のペインを出す(a)・右の中で分けたペイン
端末から打った矢印や Tab が入力欄に届き、エディタに画面を渡して戻ること。何も動いていないシェルは出さず、閉じもしないこと。
"""
import json
import os
import shutil

from harness import DOWN, ENTER, MANAGER, TAB, alive, ctrl


def run(w):
    w.start(shutil.which("fish") or "/bin/bash")
    w.fixture()
    (w.home / "extra/docs").mkdir(parents=True)
    mine = w.tmux("new-window", "-d", "-t", "=bb:", "-c", str(w.b), "-P", "-F", "#{pane_id}")
    row = os.path.basename(w.env["SHELL"]) + "  ~/repo-b"

    def saved(name):
        return next((p for p in json.loads(w.projects.read_text())["projects"] if p["name"] == name), {})

    w.open("開く", level="PROJECTS", right="P-ONE")
    w.keys("N")
    w.expect("N: 新しい Project の入力欄", screen=("Create project", "Primary folder (one required)", "~/_"))
    w.keys(ctrl("u"), "~/extra", ENTER, "doc", TAB)
    w.expect("Tab: フォルダ名を補う", screen=("Name         extra", "docs/_"))
    w.keys(ENTER, ENTER)
    w.expect("空の行で Enter: 登録する", screen='Added project "extra"', level="PROJECTS")
    w.until("登録した内容が projects.json に入る", lambda: saved("extra").get("subdirs") == ["docs"], saved("extra"))
    w.keys("g", "e")
    w.expect("e: いまの設定が入力欄に出る", screen=("Edit project", "alpha_", "1  sub1", "2  sub2", "Model        fable"))
    w.keys(DOWN, DOWN, DOWN, DOWN, DOWN, "D")
    w.expect("下矢印で説明の欄へ移って打つ", screen="Description  D_")
    w.keys(ENTER, ENTER, ENTER)
    w.expect("保存すると、Project の設定に出る", screen="Saved project", level="PROJECTS", note="Description  D")
    w.until("ほかの項目は残る", lambda: [saved("alpha").get(k) for k in ("description", "subdirs", "default_model")]
            == ["D", ["sub1", "sub2"], "fable"] and saved("beta"), saved("alpha"))

    w.keys("j", "e")
    w.expect("e: エディタに画面を渡す", screen="EDITOR-OPEN")
    for key in "tesv":
        w.prefix(key)
    w.until("エディタの間の prefix t など: 知らせだけを出す", lambda: w.notices().count("Close the editor first") == 4)
    w.until("エディタには何も届かず、ペインも開かない",
            lambda: w.capture(w.ui).strip() == "EDITOR-OPEN" and len(w.panes()) == 2 and not w.option("@mw_request"))
    w.keys(ENTER)
    w.expect("エディタが終わると、一覧に戻る", level="SESSIONS  alpha", note="NOTE-BODY-A", no_screen="EDITOR-OPEN")
    w.until("Note のファイルを直している", lambda: w.note_file(w.sid_a).read_text().endswith("EDITED\n"))
    w.keys("m")
    w.expect("m: 移す先を選ばせる", screen=("Move to:", "[3] extra", "[0] clear"))
    w.keys("3")
    w.expect("番号の Project の下へ移り、選んだまま", screen='Moved to "extra"', level="SESSIONS  extra", right="P-ONE")
    w.until("Note に project: を書く", lambda: "\nproject: extra\n" in w.note_file(w.sid_a).read_text())
    w.keys("m", "0")
    w.expect("0: 元の Project に戻る", level="SESSIONS  alpha", note="NOTE-BODY-A")
    w.until("project: を消す", lambda: "project:" not in w.note_file(w.sid_a).read_text())

    w.keys("x")
    w.expect("x(会話): 確認が出る", screen="Close Claude Code session")
    w.prefix("t")
    w.until("確認の途中の prefix t: 何の途中かを知らせる", lambda: "Waiting for y or n to close. Press n first" in w.notices())
    w.resize(240, 60)
    w.expect("画面を広げても確認は残り、ペインは開かない", width=60, screen="Close Claude Code session", panes=2)
    w.keys("n")
    w.expect("n: 取り消し", screen="Cancelled")
    w.until("取り消したら閉じない", lambda: alive(w.pid_a))
    w.resize(200, 60)
    w.keys("a", "j")
    w.expect("a、j: コマンドが動いているペインが出る。何も動いていないシェルは出ない", right="P-TWO", list="cat  ~/repo-a", no_list=row)
    w.keys("x")
    w.expect("x(それ以外): 確認が出る", screen="Close pane")
    w.keys("y")
    w.expect("y: そのペインだけを閉じ、残ったセッションが右に出る", right="P-ONE", borrowed=w.pane_a, panes=2, width=50)
    w.until("閉じたのは1つだけ", lambda: w.plain not in w.homes() and alive(w.pid_a))

    # 何も動いていないシェル
    w.stays("一覧を見直しても出ない", lambda: row not in w.capture(w.ui))
    w.tmux("send-keys", "-t", mine, "sleep 300", "Enter")
    w.expect("コマンドを動かすと出る", list="sleep  ~/repo-b")
    w.tmux("send-keys", "-t", mine, "C-c")
    w.expect("コマンドが終わると消える", no_list=("sleep  ~/repo-b", row))
    w.tmux("send-keys", "-t", mine, "sleep 300 &", "Enter")
    w.expect("裏でコマンドが動いているシェルは出る", list=row)

    # tmux のほかのキーで分けたペイン
    w.keys("i")
    w.expect("右の中へ", inside=True)
    split = w.tmux("split-window", "-h", "-t", w.pane_a, "-c", str(w.a), "-P", "-F", "#{pane_id}")
    w.until("右を分けたペインは、会話の隣のシェルになる", lambda: w.sides() == {split: (MANAGER, "shell   ~/repo-a")})
    w.expect("分けた会話は右に出たまま、分けたシェルの中にいる", inside=True, borrowed=w.pane_a, panes=3)
    w.keys(ctrl("q"))
    w.expect("C-q: 一覧へ", inside=False)
    left = w.tmux("split-window", "-v", "-t", w.ui, "-c", str(w.a), "-P", "-F", "#{pane_id}")
    w.expect("一覧のほうを分けたペインは、会話の隣へ移す", panes=4, width=50, inside=True)
    w.until("どのシェルも閉じていない", lambda: {mine, split, left} <= set(w.homes()))
