# 話題の選択と引き継ぎ

親の会話ごとに Project と話題 ID を保持する。割り込みは別 ID で扱い、戻ったときは元の ID を明示する。
再開時は `context show ID` の要点、要約の基準連番以降の差分、未読 events を読む。結論の根拠や省略部分だけ `context history ID --after N --limit 20` で追う。全文ログやデータ行を一括投入しない。

`context append ID --kind KIND --stdin --source REF` に必要な本文を UTF-8 で渡す(Codex の親は `--stdin` の代わりに `--text '本文'`)。原発言を引用するときは --speaker human で区別し、AI による整理は AI 著のまま元発言を参照する。事実は observation、推測は hypothesis、明示された判断は decision、未回答の問いは question、指摘は feedback、確認結果は verification とする。対象版は --version で残す。
訂正は同じ話題の --supersedes ENTRY_ID でつなぎ、変化のきっかけ、残る制約、以前の依頼への影響を書く。未指定の決定、期限、優先度を作らない。

親が必要な区切りで summary に現在の問い、判断の根拠、未検証点、関連する試行や成果物をまとめる。Note は、担当の報告と照らせるよう、目的、やらないこと、いまの状況、指摘の項目と、作業別の「条件」「期限」「報告条件」を独立して保つ。再開時は `note show`、`worker list --context ID`、`worker result DISPATCH_ID` の report_when・unread と最新の発言を照合する。期限や実況の指定だけで範囲を変えず、変更のない条件を保持して未達分から再開する。結果を議論に反映してから `events ack --context ID --through N` を使う。親の交代、担当の終了、話題の区切りから Issue の完了を推定しない。

対象の meme-gtd Task ごとに `context create --project NAME --title 題 --task NUMBER` で話題を分ける。再開と引き継ぎでは、話題 ID と task、再読した状態、PR の完全な URL とリンク確認、merge の証拠と残件を渡す。番号の食い違いは更新前に解決し、再開時は実際の状態を読み直す。
