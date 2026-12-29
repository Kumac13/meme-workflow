"""表示したままの入れ替え(実行と reload)・一覧が落ちたとき・右の置き場が消えたり別のプロセスに替わったりした後の作り直し
写しのソースを書き換えて試す。端末、右のペイン、その中のプロセスは動かない。
"""
import shutil

from harness import MANAGER, ROOT, ctrl

OTHER = "echo OTHER-SERVER listening; exec sleep 999"
EMPTY = "The pane that belongs here is shown"      # 置き場の文面


def run(w):
    shutil.copytree(ROOT / "meme_workflow", w.home / "src/meme_workflow", ignore=shutil.ignore_patterns("__pycache__"))
    w.source = w.home / "src"
    code = w.source / "meme_workflow/tui.py"
    good = code.read_text()
    w.start()
    w.fixture()
    w.tmux("kill-pane", "-t", w.plain)        # aa は、会話のペイン1つだけの tmux セッションにする
    kept = {w.pane_a: str(w.pid_a), w.pane_b: str(w.pid_b)}

    def pid():
        return w.info(w.ui, "pane_pid")

    def replaced(label, old):
        w.until(label, lambda: pid() not in ("", old), old)
        return pid()

    def same(label):
        w.until(label + ": 一覧のペインと、会話と、替わったプロセスは同じ", lambda: w.ui == ui
                and all(w.info(pane, "pane_pid") == number for pane, number in kept.items()))

    # 入れ替え
    w.open("開く", level="PROJECTS", right="P-ONE", panes=2, width=50)
    clients = w.tmux("list-clients", "-F", "#{client_pid}")
    w.keys("j", "i")
    w.expect("alpha のセッションの中にいる", inside=True, borrowed=w.pane_a, level="INPUT  alpha  >  目的A")
    ui, old = w.ui, pid()
    w.run()
    w.until("ソースが同じなら、一覧を入れ替えない", lambda: pid() == old)
    code.write_text(good + "\n# changed\n")
    w.run()
    old = replaced("ソースが変わっていれば、一覧を入れ替える", old)
    w.expect("端末・借りたペイン・右の中の居場所はそのまま", on=MANAGER, inside=True, borrowed=w.pane_a, panes=2,
             homes={w.pane_a: MANAGER, w.placeholder: "aa"}, level="INPUT  alpha  >  目的A")
    same("入れ替え")
    w.keys("Z")
    w.expect("打った文字は、借りたペインに届く", right="Z")
    w.keys(ctrl("q"))
    w.expect("C-q: 入れ替える前と同じ行へ戻る", inside=False, level="SESSIONS  alpha", note="NOTE-BODY-A")
    w.keys("j")
    w.expect("終了済みの行を選ぶ", note="NOTE-BODY-E", borrowed="")
    w.run("reload")
    replaced("reload: ソースが同じでも入れ替える", old)
    w.expect("選んでいた行のまま。右には何も借りない", on=MANAGER, inside=False, level="SESSIONS  alpha", note="NOTE-BODY-E",
             borrowed="")
    code.write_text(good + '\ndef main():\n    raise RuntimeError("BROKEN-UI")\n')
    w.run()
    w.expect("新しいコードが起動できなければ、エラーを左のペインに残す", screen="BROKEN-UI", panes=2, on=MANAGER)
    code.write_text(good)
    w.run()
    w.expect("直して実行すると、同じ行から続ける", level="SESSIONS  alpha", note="NOTE-BODY-E", panes=2)

    # 置き場が消えた
    w.tmux("send-keys", "-t", w.placeholder, "C-c")
    w.expect("置き場で Ctrl-C を打たれると、一覧だけになる", panes=1, homes={w.placeholder: None})
    w.run()
    w.expect("もう一度の実行で、左右2つに戻る", on=MANAGER, panes=2, width=50, borrowed="", note="NOTE-BODY-E",
             homes={w.placeholder: MANAGER})
    w.keys("k")
    w.expect("選んだ会話が、右にまた出る", right="P-ONE", panes=2, width=50, homes={w.placeholder: "aa"})
    same("置き場が消えた")

    # 置き場の中身が、別のプロセスに替わった
    def replace(label, target):
        """置き場のペインの中身を、外から別のプロセスに替える。"""
        old = w.placeholder
        w.tmux("respawn-pane", "-k", "-t", target, OTHER)
        w.until(label + ": 置き場の中身が替わる", lambda: "OTHER-SERVER" in w.capture(old))
        kept[old] = w.info(old, "pane_pid")
        return old

    def shown(label, old):
        """終了済みの行を選んでいるときの右は置き場で、替わったペインは裏に居る。"""
        w.expect(label + ": 終了済みの行を選んでいる", on=MANAGER, panes=2, width=50, borrowed="", note="NOTE-BODY-E",
                 homes={w.pane_a: "aa", w.placeholder: MANAGER})
        w.until(label + ": 右に置き場の文面が出て、替わったペインは裏に居る", lambda: EMPTY in w.capture(w.placeholder)
                and w.homes()[old] not in (MANAGER, "aa", "bb"))
        same(label)

    label = "会話を右に出している間に替わった"
    old = replace(label, "=aa:")              # 置き場は aa に居て、名前で当たる
    w.run("reload")
    w.expect(label + ": 会話は右に出たまま", on=MANAGER, borrowed=w.pane_a, right="P-ONE", panes=2, width=50,
             homes={w.placeholder: "aa"})
    w.keys("j")
    shown(label, old)

    label = "替わった後に終了済みの行を選んだ"
    w.keys("k")
    w.expect(label + ": 会話の行へ", borrowed=w.pane_a, homes={w.placeholder: "aa"})
    old = replace(label, "=aa:")
    w.keys("j")
    w.expect(label + ": 終了済みの行へ", note="NOTE-BODY-E", borrowed="", homes={old: MANAGER})
    w.run()
    shown(label, old)

    label = "何も出していない間に替わった"
    old = replace(label, w.placeholder)
    w.run("reload")
    shown(label, old)
    w.keys("k")
    w.expect("会話の行へ戻る", borrowed=w.pane_a)
    w.keys("a", "G")
    w.expect("替わったペインは、普通のペインとして一覧に並ぶ", list="sleep", note="NOTE-BODY-O", borrowed="")
    w.keys("k")
    w.expect("選ぶと右に出る", right="OTHER-SERVER")
    w.keys("q", "g")
    w.expect("alpha へ", level="PROJECTS", right="P-ONE")

    # 置き場が、会話の元の場所の tmux セッションごと閉じられた
    w.keys("i")
    w.expect("会話の中にいる", inside=True, borrowed=w.pane_a)
    old = w.placeholder
    w.tmux("kill-session", "-t", "=aa")
    w.expect("置き場だけが消える", panes=2, homes={old: None, w.pane_a: MANAGER})
    w.run("reload")
    w.expect("会話は右に出たまま、その中にいる", on=MANAGER, inside=True, borrowed=w.pane_a, right="P-ONE", panes=2, width=50)
    w.until("置き場を作り直す", lambda: w.placeholder != old and w.placeholder in w.homes())
    home = w.homes()[w.placeholder]
    w.keys(ctrl("q"), ctrl("j"))
    w.expect("別の会話に替えると、置き場の居た所へ戻る", homes={w.pane_a: home}, panes=2, right="P-BB")
    same("tmux セッションごと閉じられた")

    # 一覧が落ちた
    w.tmux("kill-pane", "-t", w.ui)
    w.until("一覧が落ちたら、置き場は管理画面に戻り、端末は管理画面を映したまま",
            lambda: w.homes().get(w.placeholder) == MANAGER and w.homes()[w.pane_b] == "bb" and w.on() == MANAGER)
    w.run()
    w.until("別の一覧になる", lambda: w.ui not in ("", ui))
    w.expect("開き直すと、作り直される", on=MANAGER, panes=2, width=50, right="P-ONE")
    w.keys(ctrl("j"))
    w.expect("beta へ", right="P-BB")

    # 一覧も置き場も無い: 管理用のセッションごと作り直すが、右に残った会話は消さない
    w.tmux("kill-session", "-t", "=bb")
    ui = w.ui
    w.tmux("kill-pane", "-t", ui)
    w.expect("会話だけが管理画面に残る", panes=1, homes={w.pane_b: MANAGER})
    w.run()
    w.until("また別の一覧になる", lambda: w.ui not in ("", ui))
    ui = w.ui
    w.expect("左右2つに戻り、会話も出せる", on=MANAGER, panes=2, width=50, right="P-ONE")
    same("管理用のセッションごと作り直した")

    w.keys(ctrl("j"))
    w.expect("beta へ", right="P-BB")
    w.tmux("kill-pane", "-t", w.pane_b)
    w.expect("借りているペインが消えても、一覧は動き、左右2つのまま", panes=2, width=50, homes={w.pane_b: None}, inside=False)
    w.keys("g")
    w.expect("別の行を選べば、右にまた出る", right="P-ONE", level="PROJECTS")
    w.until("端末は、一度も tmux から切り離されない",
            lambda: w.tmux("list-clients", "-F", "#{client_pid}") == clients and w.client.poll() is None)
