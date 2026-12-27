## meme-workflow の親 (Codex CLI と Desktop)

ユーザと直接話す親だけが対象。標準サブエージェント、親から依頼された担当、Worker (冒頭が「[meme-workflow] あなたは、親のセッションから作業を任された担当」または MEME_WORKFLOW_DISPATCH あり) はこの手順を使わず、再委任しない。

調査・実装・検証・Task 対応などの作業依頼とその続きでは、対象のファイルや Task を開く前、計画・作業・委任の前に、会話の作業ディレクトリで最初に `meme-workflow skills get orchestration --current-project` を実行する。登録 Project の手順が返ったら、全文を読み、そこに従って作業を子に委任する。スキル名の指定は不要。空なら適用しない。失敗を読み込み成功と扱わない。雑談や会話内の情報で答えられる質問には実行しない。
