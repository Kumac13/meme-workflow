"""管理画面の中で prefix の後に効くキー・効かないキー(prefix を C-s にし、別の tmux の中から打つ)
決めたキーのほかは何も起こさず、一覧にも会話にも届かない。利用者が設定を読み直しても保つ。
"""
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
'''


def run(w):
    w.start(nested=True)
    w.tig()
    w.fixture()
    w.repository(w.a)
    conf = w.home / "tmux.conf"
    conf.write_text(CONF)
    w.tmux("source-file", str(conf))
    w.open("開く", level="PROJECTS", right="P-ONE")

    def press(*keys):
        w.keys(ctrl("s"), *keys)

    def at():
        return w.info("=%s:" % MANAGER, "pane_id")

    def shape():
        """tmux 全体の窓とペインと配置、居るペイン、拡大、モード、端末の映しているもの。"""
        return w.tmux("list-panes", "-a", "-F", "#{session_name} #{window_id} #{window_layout} #{pane_id} #{pane_active} "
                      "#{window_zoomed_flag} #{pane_in_mode}"), w.on()

    # 一覧にいるとき
    before, text = shape(), w.capture(w.ui)
    for key in (*DEAD, "q"):
        press(key)
    press("[")
    w.stays("一覧で、効かないキーと q と [: 何も起きない", lambda: shape() == before and w.capture(w.ui) == text, 1.5)
    press(ctrl("h"), "s")
    w.stays("一覧で C-h の後の s: 何も起きない", lambda: shape() == before, 1)
    w.expect("案内に、開くキーも出る", screen=("C-s then t: tig, e: vim, s/v: shell", "C-s then h/j/k/l: move"), no_screen="[: copy")

    def box():
        return [w.info(w.ui, "pane_" + k) for k in ("left", "top", "width", "height")]
    left = box()
    for key in "tsv":
        press(key)
        w.expect("一覧で %s: 会話の隣に開いて、その中へ入る" % key, panes=3, inside=True, borrowed=w.pane_a)
        made = next(iter(w.sides()))
        w.until("一覧で %s: 開いたペインにいる" % key, lambda: at() == made)
        w.until("一覧で %s: 右側に開き、一覧は分割しない" % key, lambda: int(w.info(made, "pane_left")) > 50 and box() == left)
        press("q")
        w.expect("一覧で %s: 閉じる" % key, panes=2)
        w.tmux("select-pane", "-t", w.ui)
        w.expect("一覧へ", inside=False, level="PROJECTS")
    # 一覧がコピーモードに入ると、キーが一覧に届かず、固まって見える
    for label, keys in (("ホイール", ["\x1b[<64;10;5M"] * 3),
                        ("ドラッグ", ["\x1b[<0;5;5M", "\x1b[<32;9;5M", "\x1b[<32;15;6M", "\x1b[<0;15;6m"]),
                        ("ダブルクリック", ["\x1b[<0;5;5M", "\x1b[<0;5;5m"] * 2)):
        w.keys(*keys)
        w.stays("一覧で%s: コピーモードに残らない" % label, lambda: w.info(w.ui, "pane_in_mode") == "0")
        w.keys("j")
        w.expect("%sの後も、一覧の j が効く" % label, level="SESSIONS  alpha")
        w.keys("k")
        w.expect("%sの後も、一覧の k が効く" % label, level="PROJECTS")
    press("e")
    w.expect("一覧で e: 開けない理由を出す", inside=False, panes=2, screen="No changed files in repo-a")
    w.keys("G", "k")
    w.expect("動いていない会話の行へ", borrowed="", level="SESSIONS  (other)", no_screen="No changed files")
    press("s")
    w.expect("動いていない会話の隣には開かない", inside=False, panes=2, screen="No running session")
    w.keys("g")
    w.expect("元の行へ", borrowed=w.pane_a, level="PROJECTS")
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
        """1つずつ押す。会話に届く文字は間に打った . だけで、形は変わらない。"""
        nonlocal dots
        for key in (*DEAD, "q"):
            press(key)
            w.keys(".")
            dots += "."
            w.until("%s: prefix %r は届かない" % (where, key), lambda: w.capture(w.pane_a).split() == ["P-ONE", dots])
            w.until("%s: prefix %r では何も変わらない" % (where, key), lambda: shape() == before)
    dead("会話")
    press(ctrl("h"), "s")
    dots += "s"
    w.until("C-h の後の s: ふつうの文字として届き、ペインは増えない",
            lambda: w.capture(w.pane_a).split() == ["P-ONE", dots] and shape() == before)

    press("t")
    w.expect("t: tig が開く", inside=True, panes=3)
    tig = next(iter(w.sides()))
    w.tmux("select-pane", "-t", w.pane_a)
    press("s")
    w.expect("s: シェルが開く", inside=True, panes=4)
    shell = next(p for p in w.sides() if p != tig)
    for key, there in (("k", w.pane_a), ("l", tig), ("h", w.pane_a), ("j", shell), ("h", w.ui), ("l", shell)):
        press(key)
        w.until("%s: 隣のペインへ" % key, lambda: at() == there)
    before = shape()
    for key in DEAD:
        press(key)
    w.stays("隣のペインでも、効かないキーは何も起こさない", lambda: shape() == before)
    press("q")
    w.expect("隣のシェルで q: そのペインを閉じる", panes=3, homes={shell: None, tig: MANAGER})
    w.tmux("select-pane", "-t", w.pane_a)
    press("[")
    w.until("[: コピーモード", lambda: w.info(w.pane_a, "pane_in_mode") == "1")
    before = shape()
    press("x")
    press("%")
    w.stays("コピーモードの中でも、効かないキーは何も起こさない", lambda: shape() == before)
    w.keys("q")
    w.until("コピーモードを終える", lambda: w.info(w.pane_a, "pane_in_mode") == "0")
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
    before = shape()
    press("\x1b[<35;100;20M", "x", "s")
    w.stays("移動の後でも、効かないキーで prefix は終わる", lambda: shape() == before)
    w.keys("\r")                 # 打った行を cat に書き出させてから、画面を消す
    w.until("打った行を終える", lambda: w.capture(w.pane_a).count(dots) == 2)
    with open(w.info(w.pane_a, "pane_tty"), "w") as screen:
        screen.write("\033[?1003l\033[?1006l\033[2J\033[HP-ONE\r\n")
    dots = ""
    w.until("元に戻す", lambda: w.info(w.pane_a, "mouse_all_flag") == "0" and w.capture(w.pane_a).split() == ["P-ONE"])

    # 幅は、境界のドラッグで変えられる
    w.expect("左の幅", width=50)
    w.keys("\x1b[<0;51;20M", "\x1b[<32;56;20M", "\x1b[<32;61;20M", "\x1b[<0;61;20m")
    w.expect("境界をドラッグすると、幅が変わる", width=60)
    w.stays("変えた幅のまま", lambda: w.info(w.ui, "pane_width") == "60", 1.5)

    # 設定を読み直す・prefix を変える
    w.tmux("select-pane", "-t", w.pane_a)
    w.tmux("source-file", str(conf))
    before = shape()
    dead("設定を読み直した後")
    w.tmux("set-option", "-g", "prefix", "C-a")
    w.expect("prefix を変えると、案内も変わる", screen="C-a then t: tig")
    w.keys(ctrl("a"), "v")
    w.expect("新しい prefix が効く", panes=3)
    w.keys(ctrl("a"), "q")
    w.expect("新しい prefix の q", panes=2)
    w.tmux("select-pane", "-t", w.pane_a)
    w.keys(ctrl("s"), "x")       # C-s は端末が受けて表示しない。続く x が捨てられずに届くことで見分ける
    w.until("前の prefix は、ふつうのキーに戻る", lambda: w.capture(w.pane_a).split() == ["P-ONE", dots + "x"])
