"""親に伝える担当の知らせ。

hooks/note-sync.py(python3 -I で単体で動く)からも読むので、標準ライブラリだけを使い、ほかのモジュールを import しない。

dispatches.notified の値(N は送った回数、PATH は送った先の socket):
  NULL             まだ伝えていない
  (Codex の会話では、PATH は QUEUE)
  posted:N:B:PATH  送ったが、会話が受け付けたかを確かめていない(B は送る前の会話記録の大きさ)
  queued:N:PATH    会話が受け付けた。親はまだ読んでいない
  lost:N           読まれる前に失われた。N が SENDS なら送り直さず、次の発言のときに hook が伝える
  sent             送ったものを親が読んだ
  hook             次の発言のときに hook が伝えた
  read             親が worker wait / result で自分で読んだ
前の版が書いた typing:N は、まだ伝えていないものとして扱う。
"""
import collections
import unicodedata

WORDS = {
    "succeeded": "が完了しました",
    "waiting_input": "が質問して止まっています",
    "failed": "が失敗しました",
    "cancelled": "が停止しました",
    "interrupted": "が途中で終わりました",
    "unknown": "の状態を確認できません",
}
SENDS = 3               # 1つの知らせを送る回数の上限
QUEUE = "codex queue"   # Codex の会話に送る手段。socket の代わりに書く
AT_ONCE = 10            # hook が1度に渡す知らせの数
UNREAD = "coalesce(notified,'') NOT IN ('sent','hook','read')"
# unknown は、tmux の応答が一時的に無いだけのことがある。しばらく続いたときだけ伝える
SELECT = """SELECT d.id, d.state, d.notified, coalesce(d.title, c.title) AS title FROM dispatches d
            JOIN contexts c ON c.id=d.context_id WHERE d.parent_session=? AND """ + UNREAD + """
             AND (d.state IN ('succeeded','waiting_input','failed','cancelled','interrupted')
                  OR (d.state='unknown' AND d.updated_at<=datetime('now','-15 seconds')))
            ORDER BY d.updated_at, d.rowid"""
# 操作(コマンド、シェル、ファイルの参照)や、封筒の終わりと読まれうる文字
_KEYS = str.maketrans({"/": "／", "!": "！", "@": "＠", "#": "＃", "\\": "＼", "`": "｀", "$": "＄", "<": "＜", ">": "＞"})

# untold: 親に向かっているものが無く、伝えてよい
Told = collections.namedtuple("Told", "untold sent accepted start path", defaults=(True, 0, False, 0, ""))


def parse(notified):
    kind, _, rest = (notified or "").partition(":")
    if kind == "posted":
        sent, start, path = rest.split(":", 2)
        return Told(False, int(sent), False, int(start), path)
    if kind == "queued":
        sent, path = rest.split(":", 1)
        return Told(False, int(sent), True, 0, path)
    return Told(sent=int(rest) if kind == "lost" else 0)


def posted(sent, start, path):
    return "posted:%d:%d:%s" % (sent, start, path)


def queued(sent, path):
    return "queued:%d:%s" % (sent, path)


def lost(sent):
    return "lost:%d" % sent


def label(text, limit=40):
    """題を、1行の中に入れても操作にならない文字だけにする。"""
    text = "".join(" " if unicodedata.category(c)[0] in "CZ" else c for c in str(text))
    text = " ".join(text.split()).translate(_KEYS)
    return text if len(text) <= limit else text[:limit - 1] + "…"


def message(title, state, dispatch):
    return "[meme-workflow] 担当「%s」%s。次のコマンドを実行して結果を確かめ、ユーザに報告してください: meme-workflow worker result %s" % (
        label(title), WORDS[state], dispatch)


def envelope(lines):
    """別の会話からのメッセージの形。画面には、送り手の名前と本文だけが出る。"""
    return '<cross-session-message from-name="meme-workflow">\n%s\n</cross-session-message>' % "\n".join(lines)


def take(db, session_id, prompt, path=""):
    """発言のときに渡す文。渡す分には、出す前に印を付ける。

    prompt が送った知らせなら、伝わったことを記録するだけにする。path は、この会話の socket(Codex では QUEUE)。
    同じ socket に送ったものは後から届くので、ここでは渡さない。
    """
    if not db.execute(SELECT, (session_id,)).fetchone():
        return ""                   # 書き込みのロックを取らずに済ませる
    db.execute("BEGIN IMMEDIATE")
    lines = []
    for dispatch, state, notified, title in db.execute(SELECT, (session_id,)).fetchall():
        arrived, told = dispatch in prompt, parse(notified)
        if not arrived and (len(lines) == AT_ONCE or not (told.untold or told.path != path)):
            continue
        db.execute("UPDATE dispatches SET notified=? WHERE id=?", ("sent" if arrived else "hook", dispatch))
        if not arrived:
            lines.append(message(title, state, dispatch))
    db.execute("COMMIT")
    return "\n".join(lines)
