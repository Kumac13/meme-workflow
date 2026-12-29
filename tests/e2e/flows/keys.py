"""管理画面の中で prefix の後に効くキー・効かないキー(prefix を C-s にし、別の tmux の中から打つ)
決めたキーのほかは何も起こさず、一覧にも会話にも届かない。利用者が設定を読み直しても保つ。
管理画面の外では利用者の元の割り当てのまま。t だけは、いまのフォルダで tig を隣に開く。
"""
import re

from harness import MANAGER, ctrl

LEFT, RIGHT = "\x1b[1;5D", "\x1b[1;5C"
DEAD = (" ", "H", LEFT, RIGHT, "%", '"', "c", "z", "!", "x", "&", "o", "{", "0", "1", ":", "d", "n", "r", "w", ",",
        "あ", "\r", ctrl("s"), ctrl("q"), ctrl("j"), ctrl("o"))
# 利用者の設定にあるもの
CONF = r'''
set -g prefix C-s
unbind C-b
set -g mouse on
setw -g mode-keys vi
set -sg escape-time 1
bind h select-pane -L
bind -r H resize-pane -L 5
bind v split-window -hc "#{pane_current_path}"
bind s split-window -vc "#{pane_current_path}"
bind q kill-pane
bind -r C-h select-window -t :-
bind -r e set-option -g @pressed "it's \"e\"; #{x}" \; set-option -g @again yes
'''


def run(w):
    w.start(nested=True)
    w.tig()
    w.fixture()
    w.repository(w.a)
    conf = w.home / "tmux.conf"
    conf.write_text(CONF)
    w.tmux("source-file", str(conf))

    def bindings():
        """prefix の表。t を除く。"""
        return [r for r in w.tmux("list-keys", "-T", "prefix").splitlines() if " t  " not in r]
    mine = bindings()
    w.open("開く", level="PROJECTS", right="P-ONE")

    def press(*keys):
        w.keys(ctrl("s"), *keys)

    def at():
        return w.info("=%s:" % MANAGER, "pane_id")

    def shape():
        """tmux 全体の窓とペインと配置、居るペイン、拡大、モード、端末の映しているもの。居た順("l")は除く。"""
        return re.sub(r'"l":\d+,', "", w.tmux(
            "list-panes", "-a", "-F", "#{session_name} #{window_id} #{window_layout} #{pane_id} #{pane_active} "
            "#{window_zoomed_flag} #{pane_in_mode}", ";", "list-clients", "-F", "#{client_session}"))

    # 一覧にいるとき
    before, text = shape(), w.capture(w.ui)
    for key in (*DEAD, "q", "["):
        press(key)
    press(ctrl("h"), "s")
    w.stays("一覧で、効かないキーと q と [ と、C-h の後の s: 何も起きない", lambda: shape() == before and w.capture(w.ui) == text)
    w.expect("案内に、開くキーも出る", screen=("C-s then t: tig, e: vim, s/v: shell", "C-s then h/j/k/l: move"), no_screen="[: copy")
    press("t")
    w.expect("一覧で t: 会話の隣に開いて、その中へ入る。一覧は分割しない", panes=3, inside=True, borrowed=w.pane_a, width=50)
    made = next(iter(w.sides()))
    w.until("右側に開く", lambda: at() == made and int(w.info(made, "pane_left")) > 50)
    press("q")
    w.expect("q: 閉じる", panes=2)
    w.tmux("select-pane", "-t", w.ui)
    w.expect("一覧へ", inside=False, level="PROJECTS")
    # 一覧がコピーモードに入ると、キーが一覧に届かず、固まって見える
    w.keys(*["\x1b[<64;10;5M"] * 3)
    w.stays("一覧でホイール: コピーモードに残らない", lambda: w.info(w.ui, "pane_in_mode") == "0")
    w.keys("j")
    w.expect("ホイールの後も、一覧の j が効く", level="SESSIONS  alpha")
    w.keys("k")
    w.expect("k で戻る", level="PROJECTS")
    press("l")
    w.expect("l: 一覧から右へ", inside=True, level="INPUT  alpha  >  目的A")
    press("h")
    w.expect("h: 右から一覧へ。元の階層に戻る", inside=False, level="PROJECTS")
    press("l")
    w.expect("また右へ", inside=True)

    # 会話にいるとき。後に打った1文字が届いた時点で、前のキーは処理が済んでいる
    dots = ""
    before = shape()

    def dead(where):
        """まとめて押す。会話に届く文字は間に打った . だけで、形は変わらない。"""
        nonlocal dots
        for key in (*DEAD, "q"):
            press(key)
            w.keys(".")
            dots += "."
        press(ctrl("h"), "s")
        dots += "s"
        w.until(where + ": 効かないキーは届かない。C-h の後の s は、ふつうの文字として届く",
                lambda: w.capture(w.pane_a).split() == ["P-ONE", dots])
        w.until(where + ": 何も変わらない", lambda: shape() == before)
    dead("会話")

    press("t")
    w.expect("t: tig が開く", inside=True, panes=3)
    tig = next(iter(w.sides()))
    w.tmux("select-pane", "-t", w.pane_a)
    press("s")
    w.expect("s: シェルが開く", inside=True, panes=4)
    shell = next(p for p in w.sides() if p != tig)
    before = shape()
    for key in DEAD:
        press(key)
    for key, there in (("k", w.pane_a), ("l", tig), ("h", w.pane_a), ("j", shell), ("h", w.ui), ("l", shell)):
        press(key)
        w.until("%s: 隣のペインへ" % key, lambda: at() == there)
    w.until("隣のペインでも、効かないキーは何も起こさない", lambda: shape() == before, (before, shape()))
    press("q")
    w.expect("隣のシェルで q: そのペインを閉じる", panes=3, homes={shell: None, tig: MANAGER})
    w.tmux("select-pane", "-t", w.pane_a)
    press("[")
    w.until("[: コピーモード", lambda: w.info(w.pane_a, "pane_in_mode") == "1")
    press("x")
    press("%")
    w.keys("q")
    w.until("コピーモードを終える", lambda: w.info(w.pane_a, "pane_in_mode") == "0")
    w.expect("コピーモードの中でも、効かないキーは何も起こさない", panes=3, homes={w.pane_a: MANAGER, tig: MANAGER})
    w.tmux("select-pane", "-t", tig)
    press("q")
    w.expect("tig で q: 閉じて、会話は残る", panes=2, homes={tig: None, w.pane_a: MANAGER})

    # 右がマウスの移動をすべて受けるとき(Claude Code と同じ)。prefix の直後に移動が挟まっても、次のキーは効く
    w.tmux("select-pane", "-t", w.pane_a)
    with open(w.info(w.pane_a, "pane_tty"), "w") as screen:
        screen.write("\033[?1003h\033[?1006h")
    w.until("移動を受ける", lambda: w.info(w.pane_a, "mouse_all_flag") == "1")

    def arrives():
        w.keys("\x1b[<35;100;20M")
        return "[<35;" in w.capture(w.pane_a)
    w.until("移動は、本当に右のペインまで届く", arrives)
    for where, x in (("右の中", 100), ("右の左端", 52), ("境界", 51), ("一覧の上", 10)):
        moves = ["\x1b[<35;%d;%dM" % (x, y) for y in (20, 21, 22)]
        press(*moves, "s")
        w.expect("prefix の後に%sで移動しても、s が効く" % where, panes=3)
        press(*moves, "q")
        w.expect("prefix の後に%sで移動しても、q が効く" % where, panes=2)
        w.tmux("select-pane", "-t", w.pane_a)
    w.keys("\r")                 # 打った行を cat に書き出させてから、画面を消す
    w.until("打った行を終える", lambda: w.capture(w.pane_a).count(dots) == 2)
    with open(w.info(w.pane_a, "pane_tty"), "w") as screen:
        screen.write("\033[?1003l\033[?1006l\033[2J\033[HP-ONE\r\n")
    dots = ""
    w.until("元に戻す", lambda: w.info(w.pane_a, "mouse_all_flag") == "0" and w.capture(w.pane_a).split() == ["P-ONE"])

    w.keys("\x1b[<0;51;20M", "\x1b[<32;56;20M", "\x1b[<32;61;20M", "\x1b[<0;61;20m")
    w.expect("境界をドラッグすると、幅が変わる", width=60)

    # 設定を読み直す・prefix を変える
    w.tmux("select-pane", "-t", w.pane_a)
    w.tmux("source-file", str(conf))
    before = shape()
    dead("設定を読み直した後")
    w.tmux("set-option", "-g", "prefix", "C-a")
    w.expect("prefix を変えると、案内も変わる。変えた幅のまま", screen="C-a then t: tig", width=60)
    w.keys(ctrl("a"), "v")
    w.expect("新しい prefix が効く", panes=3)
    w.keys(ctrl("a"), "q")
    w.expect("新しい prefix の q", panes=2)
    w.tmux("select-pane", "-t", w.pane_a)
    w.keys(ctrl("s"), "x")       # C-s は端末が受けて表示しない。続く x が捨てられずに届くことで見分ける
    w.until("前の prefix は、ふつうのキーに戻る", lambda: w.capture(w.pane_a).split() == ["P-ONE", dots + "x"])
    w.tmux("set-option", "-g", "prefix", "C-s")

    # 管理画面の外
    w.until("prefix の表は、t のほかは元のまま", lambda: bindings() == mine, bindings())
    pane = w.tmux("new-session", "-d", "-s", "work", "-x", "200", "-y", "60", "-c", str(w.a), "-P", "-F", "#{pane_id}")
    w.tmux("switch-client", "-t", "work")
    w.until("外へ出る", lambda: w.on() == "work")
    for key, field in (("s", "pane_top"), ("v", "pane_left"), ("t", "pane_left")):
        press(key)
        w.until("外で %s: ペインが増える" % key, lambda: len(w.panes("work")) == 2)
        made = w.info("=work:", "pane_id")
        w.until("外で %s: 向きとフォルダ" % key, lambda: int(w.info(made, field)) > int(w.info(pane, field))
                and w.info(made, "pane_current_path") == str(w.a))
        if key == "t":
            w.until("外で t: tig が開く", lambda: "TIG status in %s" % w.a in w.capture(made))
        press("q")
        w.until("外で q: 利用者の割り当てで閉じる", lambda: w.panes("work") == [pane])
    press("e")
    w.until("外で e: 元のまま", lambda: (
        w.tmux("show-options", "-gv", "@pressed", check=False), w.tmux("show-options", "-gv", "@again", check=False))
        == ("it's \"e\"; #{x}", "yes"))
    w.tmux("kill-session", "-t", MANAGER)
    w.until("管理画面が無くなっても、元のまま", lambda: bindings() == mine, bindings())
