#!/usr/bin/env python3
"""UserPromptSubmit hook: セッションの目的 md が変わっていたら、その内容を Claude に渡す。

標準入力の JSON から session_id を読み、~/.claude/session-notes/<session_id>.md を見る。
前回渡した内容と違うときだけ標準出力に書く(標準出力は Claude のコンテクストに入る)。
"""
import hashlib
import json
import os
import re
import sys
from pathlib import Path


def main() -> int:
    try:
        payload = json.load(sys.stdin)
    except ValueError:
        return 0
    sid = str(payload.get("session_id") or "")
    if not re.match(r"^[0-9a-fA-F-]{8,}$", sid):
        return 0
    # Note は ~/.claude の外に置く(中に置くと、Claude Code が書くたびに利用者へ確認が出る)
    home = os.environ.get("MEME_WORKFLOW_CLAUDE_HOME")
    if home:
        notes = Path(home).expanduser() / "session-notes"
    else:
        notes = Path(__file__).resolve().parent.parent / "session-notes"
    note = notes / (sid + ".md")
    seen = notes / ".state" / sid

    try:
        text = note.read_text(encoding="utf-8")
        digest = hashlib.sha256(text.encode("utf-8")).hexdigest()
    except OSError:
        text, digest = None, "none"
    try:
        if seen.read_text(encoding="utf-8").strip() == digest:
            return 0
    except OSError:
        pass

    if text is None:
        print(
            "このセッションの Note: %s (未作成)\n"
            "このセッションは Note で管理する。ユーザの依頼に取りかかる前に、このファイルを作る。\n"
            "- 冒頭の --- の間に `task:`(meme-gtd の Task 番号。無ければ空)と "
            "`status:`(検討 / 計画 / 実装 / 修正 のいずれか)\n"
            "- その下に `# 目的`(ユーザの依頼から1〜3行)`# やらないこと` `# いまの状況`\n"
            "段階が変わったとき、ユーザから指摘を受けたとき、作業の区切りがついたときは、"
            "`status:` と `# いまの状況` を書き直す。"
            "指摘は `# いまの状況` に項目として書き、対応と確認が済んだら印を付ける。"
            "ユーザへの報告は、Note の項目がすべて済んでから行う。" % note
        )
    else:
        print(
            "このセッションの Note %s の現在の内容。"
            "ユーザが直接編集していることがある。この内容を正として扱う。"
            "段階が変わったとき、指摘を受けたとき、作業の区切りがついたときは、"
            "`status:` と `# いまの状況` を書き直す。\n\n%s" % (note, text)
        )
    try:
        seen.parent.mkdir(parents=True, exist_ok=True)
        seen.write_text(digest, encoding="utf-8")
    except OSError:
        pass
    return 0


if __name__ == "__main__":
    sys.exit(main())
