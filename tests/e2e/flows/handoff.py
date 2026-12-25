"""分岐(f)・入れ替え(R)・終了・再開(r)
引き継ぎの文は、画面の文字ではなく、シェルが受け取った引数で確かめる。
"""
from harness import ENTER, GUIDE, MANAGER, alive, ctrl


def run(w):
    w.start()
    w.fixture()
    w.open("開く", level="PROJECTS", right="P-ONE")
    w.keys("j", "f")
    w.expect("f: モデルを選ばせる", screen=("Model:", "[1] default (fable)", "[3] opus"), note="NOTE-BODY-A")
    w.keys("3")
    fork = w.launched("f → 3: シェルが起動の行を受け取る", 1)
    prompt = fork["args"][0]
    w.until("引き継ぎの文は、元のセッション・Note・Task を指す1つの引数", lambda: all(text in prompt for text in (
        "前セッション %s から分岐" % w.sid_a, "%s を読んで" % w.note_file(w.sid_a), "(task: #1067")), prompt)
    w.until("選んだモデルで、文の後ろにオプションが続く", lambda: fork["args"][1] == "--append-system-prompt-file"
            and fork["args"][2].endswith(GUIDE) and fork["args"][3:] == ["--model", "opus"], fork)
    w.until("元のセッションと同じ場所で起動する", lambda: fork["cwd"] == str(w.a), fork)
    w.expect("場所は選ばせず、同じ Project の窓を右に出して中に入る。元のセッションは残る", on=MANAGER, inside=True,
             borrowed=fork["pane"], no_screen="Dir:", list=("started 1", "目的A"),
             homes={w.placeholder: "mw-alpha", w.pane_a: "aa"})
    w.until("元のセッションは閉じない", lambda: alive(w.pid_a))

    w.keys(ctrl("q"))
    w.expect("C-q: 分岐したセッションの行", inside=False, note="No note yet", level="SESSIONS  alpha")
    w.keys("R")
    w.expect("R: 何をするかの知らせと、モデルの選択が出る", screen=("Rotate = close it", "[1] default (fable)"))
    w.until("選ぶ前は閉じない", lambda: alive(fork["pid"]))
    w.keys(ENTER)
    fresh = w.launched("R → Enter: 新しいセッションを起動する", 2)
    w.until("元のセッションは閉じている", lambda: not alive(fork["pid"]))
    prompt = fresh["args"][0]
    w.until("Note が無くても続きの文を渡し、Project の既定のモデルを使う", lambda: "前セッション %s の続き" % fork["sid"] in prompt
            and "Note は無い" in prompt and fresh["args"][-2:] == ["--model", "fable"], fresh)
    w.until("入れ替えた窓も、元のセッションと同じ場所", lambda: fresh["cwd"] == str(w.a), fresh)
    w.expect("新しい窓を右に出して中に入る", inside=True, borrowed=fresh["pane"], homes={w.placeholder: "mw-alpha"},
             list="started 2", right="CLAUDE-READY 2")
    w.until("別の窓に作る", lambda: fresh["pane"] != fork["pane"])
    w.keys(ctrl("d"))
    w.expect("Claude Code が終わると窓も閉じ、残っているセッションと一覧に戻る", borrowed=w.pane_a, inside=False)
    w.until("窓は残らない", lambda: fresh["pane"] not in w.homes())
    w.reach("終了済みの行を選ぶ", "j", level="SESSIONS  alpha", note="NOTE-BODY-E")
    w.expect("終了済みの行では、右に何も借りない", borrowed="")
    w.keys("r")
    back = w.launched("r: シェルが再開の行を受け取る", 3)
    w.until("同じセッション ID で、元の作業ディレクトリで再開する",
            lambda: back["args"][:2] == ["--resume", w.sid_e] and back["cwd"] == str(w.a / "sub1"), back)
    w.expect("再開した窓を右に出して中に入る。同じ Note が付く", inside=True, borrowed=back["pane"], note="NOTE-BODY-E",
             homes={w.placeholder: "mw-alpha"}, right="CLAUDE-READY 3")
