"""新しく作る(n)・作った窓が消えたとき
シェルが受け取った起動の行、作業ディレクトリ、起動した後に同じ行がセッションになること。
"""
from harness import ENTER, ESC, GUIDE, MANAGER, ctrl


def run(w):
    w.start()
    w.fixture()
    hold = w.home / "hold"
    hold.touch()
    w.open("開く", level="PROJECTS", right="P-ONE")
    w.keys("j", "n")
    w.expect("n: 起動するものを選ばせる", screen=("[1] Claude Code (default)", "[2] Codex"))
    w.keys("1")
    w.expect("n: サブフォルダがあれば、起動する場所を選ばせる", screen=("[1] . (root)", "[2] sub1"))
    w.keys(ESC)
    w.expect("Esc: 取り消し", screen="Cancelled")
    w.until("取り消したら、窓は作らない", lambda: "mw-alpha" not in w.sessions())
    w.keys("n", ENTER, "2")
    got = w.launched("2: シェルが起動の行を受け取る", 1)
    first = got["pane"]
    w.until("既定のモデルを付けて、選んだフォルダで起動する",
            lambda: got["args"][0::2] == ["--append-system-prompt-file", "--model"] and got["args"][1].endswith(GUIDE)
            and got["args"][3] == "fable" and got["cwd"] == str(w.a / "sub1"), got)
    w.expect("作った窓が右に出て、中に入る。元からあるセッションの Note は出ない", on=MANAGER, inside=True, borrowed=first,
             homes={w.placeholder: "mw-alpha"}, note="No Claude Code session", no_note="NOTE-BODY-A")
    w.keys(ctrl("q"))
    w.expect("C-q: 作った窓を選んだまま。サブフォルダの表示つきで一覧に出る", inside=False, borrowed=first,
             list="\n   [sub1] ", note="No Claude Code session")
    hold.unlink()
    w.expect("claude が起動すると、同じ行がそのセッションになる", list="[sub1] started 1", borrowed=first, note="No note yet")
    w.note_file(got["sid"]).write_text("---\ntask: 7\nstatus: 検討\n---\n# 目的\n目的B\nNOTE-BODY-B\n")
    w.expect("Note ができると、その Note に切り替わる", note="NOTE-BODY-B", rule="NOTE  #7  検討")

    w.keys("n", "1", "1")
    got = w.launched("1: もう1つ起動する", 2)
    second = got["pane"]
    w.expect("既にある mw-alpha に窓を足し、メインフォルダで開く。前の窓の Note は出ない", inside=True, borrowed=second,
             no_note="NOTE-BODY-B", homes={first: "mw-alpha", w.placeholder: "mw-alpha"})
    w.until("メインフォルダで起動する", lambda: got["cwd"] == str(w.a), got)
    w.keys(ctrl("q"))
    w.tmux("kill-pane", "-t", first)
    w.until("窓が消えたセッションは、終了済みになる",
            lambda: any("目的B" in line and "ended" in line for line in w.capture(w.ui).splitlines()))
    w.expect("ほかの窓が消えて一覧が変わっても、右はそのまま", list="started 2", borrowed=second, right="CLAUDE-READY 2")
    w.tmux("kill-pane", "-t", second)
    w.expect("右に出している窓が消えると、残っているセッションに戻る。並びと幅は変わらない", panes=2, width=50, right="P-ONE",
             note="NOTE-BODY-A", inside=False)

    w.keys("q", ctrl("j"))
    w.expect("q、C-j: beta の Project の行", level="PROJECTS", right="P-BB")
    w.keys("n", ENTER)
    got = w.launched("n: サブフォルダが無ければ、場所は選ばせずに起動する", 3)
    third = got["pane"]
    w.until("既定のモデルが無ければ、--model を付けない",
            lambda: "--model" not in got["args"] and got["cwd"] == str(w.b), got)
    w.expect("右の中にいる。ほかのセッションの Note は出ない", on=MANAGER, inside=True, borrowed=third,
             homes={w.placeholder: "mw-beta"}, no_note="NOTE-BODY-")
    w.keys(ctrl("q"))
    w.expect("C-q: 入る前の階層(PROJECTS)へ戻る", level="PROJECTS", inside=False)
    w.tmux("kill-pane", "-t", third)
    w.expect("作った窓を消すと、その Project のセッションに戻る", right="P-BB", panes=2, borrowed=w.pane_b)
