"""親に伝える担当の知らせ。

hooks/note-sync.py(python3 -I で単体で動く)からも読むので、標準ライブラリだけを使い、ほかのモジュールを import しない。

dispatches.notified の値:
  NULL        まだ伝えていない
  typing:N    親の入力欄に打ち込んだが、送信を確かめていない(N は打ち込む前の promptedAt)
  sent        入力欄から伝えた
  hook        次の発言のときに hook が伝えた
  read        親が worker wait / result で自分で読んだ
"""
import unicodedata

WORDS = {
    "succeeded": "が完了しました",
    "waiting_input": "が質問して止まっています",
    "failed": "が失敗しました",
    "cancelled": "が停止しました",
    "interrupted": "が途中で終わりました",
    "unknown": "の状態を確認できません",
}
# unknown は、tmux の応答が一時的に無いだけのことがある。しばらく続いたときだけ伝える
PENDING = """d.parent_session=? AND (d.notified IS NULL OR d.notified LIKE 'typing:%')
             AND (d.state IN ('succeeded','waiting_input','failed','cancelled','interrupted')
                  OR (d.state='unknown' AND d.updated_at<=datetime('now','-15 seconds')))"""
SELECT = """SELECT d.id, d.state, d.notified, coalesce(d.title, c.title) AS title FROM dispatches d
            JOIN contexts c ON c.id=d.context_id WHERE """ + PENDING + " ORDER BY d.updated_at, d.rowid LIMIT 10"
# 入力欄で、コマンド・シェル・ファイルの候補・改行の操作になりうる文字
_KEYS = str.maketrans({"/": "／", "!": "！", "@": "＠", "#": "＃", "\\": "＼", "`": "｀", "$": "＄"})


def label(text, limit=40):
    """題を、1行の中に入れても操作にならない文字だけにする。"""
    text = "".join(" " if unicodedata.category(c)[0] in "CZ" else c for c in str(text))
    text = " ".join(text.split()).translate(_KEYS)
    return text if len(text) <= limit else text[:limit - 1] + "…"


def message(title, state, dispatch):
    return "[meme-workflow] 担当「%s」%s。meme-workflow worker result %s で確認してください" % (
        label(title), WORDS[state], dispatch)


def take(db, session_id, prompt):
    """次の発言のときに渡す文。渡す分には、出す前に印を付ける。入力欄から届いた分は出さない。"""
    if not db.execute(SELECT, (session_id,)).fetchone():
        return ""                   # 書き込みのロックを取らずに済ませる
    db.execute("BEGIN IMMEDIATE")
    lines = []
    for dispatch, state, _, title in db.execute(SELECT, (session_id,)).fetchall():
        arrived = dispatch in prompt
        db.execute("UPDATE dispatches SET notified=? WHERE id=?", ("sent" if arrived else "hook", dispatch))
        if not arrived:
            lines.append(message(title, state, dispatch))
    db.execute("COMMIT")
    return "\n".join(lines)
