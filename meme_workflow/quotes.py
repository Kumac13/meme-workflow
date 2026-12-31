"""親が示した「ユーザの発言」が、親の会話の記録に本当にあるかを確かめる。

人が打った発言と、質問への回答だけを見る。担当の知らせ、hook の文、別のセッションからの連絡、引き継ぎの最初の1行は含めない。
"""
import json
import re
import unicodedata

from . import codex_threads, data, parent_guard, wake
from .store import Error

SHORTEST = 4            # これより短い引用は、どの発言にも当てはまりうる

# 画面の確認を求める語。30〜31日に人が求めた発言(「英語になってるかくらい自分で確認しろよ」「確認は別のエージェントに…」
# 「そもそもアプリとして機能のデグレが疑われる」)が通るように決めた。「確認」は広いが、外すと前の2つが通らない
SCREEN = re.compile(r"画面|シミュ|実機|ブラウザ|スクショ|スクリーン|撮影|表示|見た目|見栄え|配色|ダーク|ライトモード|機種|端末|確認|操作|"
                    r"デザイン|レイアウト|アプリ|アイフォン|"
                    r"(?<![a-z])(?:screens?(?:shots?)?|simulators?|devices?|browsers?|display(?:s|ed)?|appearance|dark mode|light mode|"
                    r"iphones?|ipads?|safari|chrome|ui|ux|apps?|visual(?:ly)?|layout|looks? (?:like|right|good|ok))(?![a-z])", re.I)


def squeeze(text):
    return "".join(str(text).split())


def human(row, codex):
    """記録の1行にある、ユーザの発言。"""
    if codex:
        said = row.get("payload") if row.get("type") == "response_item" else None
        texts = [parent_guard.typed(said.get("content"))] if isinstance(said, dict) and said.get("role") == "user" else []
    elif row.get("isSidechain") or row.get("isMeta"):
        texts = []
    elif row.get("type") == "attachment":
        queued = row.get("attachment") or {}
        texts = [parent_guard.flat(queued.get("prompt"))] if (
            queued.get("type") == "queued_command" and parent_guard.kind_of(queued) == "human") else []
    elif row.get("type") == "user":
        content = (row.get("message") or {}).get("content")
        blocks = [b for b in content if isinstance(b, dict)] if isinstance(content, list) else []
        answered = isinstance(row.get("toolUseResult"), dict) and "answers" in row["toolUseResult"]
        texts = parent_guard.said(row, content, blocks) if parent_guard.kind_of(row) == "human" or answered else []
    else:
        texts = []
    return [t for t in texts if not t.lstrip().startswith(("[meme-workflow]", "<", "引き継ぎ: /"))]


def check(session, quote):
    """引用が無ければ Error。空白と改行の違いは見ない。"""
    wanted, codex = squeeze(quote), bool(session) and wake.is_codex(session)
    if len(wanted) < SHORTEST:
        raise Error("invalid", "--user-said needs the user's own words, at least %d characters" % SHORTEST)
    if not SCREEN.search(unicodedata.normalize("NFKC", quote)):
        raise Error("invalid", "--user-said must quote the user asking to check the screen (画面, 実機, 表示, 確認, simulator, ...)")
    path = (codex_threads if codex else data).transcript_path(session) if session else ""
    try:
        with open(path, encoding="utf-8", errors="replace") as f:
            for line in f:
                if '"user"' not in line and '"queued_command"' not in line:
                    continue
                try:
                    row = json.loads(line)
                except ValueError:
                    continue
                if isinstance(row, dict) and any(wanted in squeeze(text) for text in human(row, codex)):
                    return
    except OSError:
        pass
    raise Error("invalid", "--user-said was not found in what the user said in this conversation. Quote the user exactly, or omit it")
