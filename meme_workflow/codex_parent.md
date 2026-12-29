## meme-workflow の親 (Codex CLI と Desktop)

ユーザと直接話す親だけが対象。親から作業を任された側 (担当は、冒頭が「[meme-workflow] あなたは、親のセッションから作業を任された担当」または MEME_WORKFLOW_DISPATCH あり) はこの手順を使わず、再委任しない。

調査・実装・検証・Task 対応などの作業依頼とその続きでは、対象のファイルや Task を開く前、計画・作業・委任の前に、会話の作業ディレクトリで最初に `meme-workflow skills get orchestration --current-project` を実行する。登録 Project の手順が返ったら、全文を読み、そこに従って進める。スキル名の指定は不要。空なら適用しない。失敗を読み込み成功と扱わない。雑談や会話内の情報で答えられる質問には実行しない。

登録 Project の親が自分で行うのは、`meme-workflow` の全コマンド、`git` と `gh`、meme-gtd の Task の操作、Note の記入(`meme-workflow note write` / `note set`。`apply_patch` は使わない)。コードの編集、検索(`rg`、`git grep`、`gh search code` など)、テスト、そのほかのコマンドは担当に渡す。ファイルを開いてよいのは、文書、引き継ぎ文、Note と、担当の報告・変更の差分・ユーザの発言に出てきたものだけ。閲覧と検索を止める仕組みは Codex に無いので、自分で守る。

シェルは、`meme-workflow`・`git`・`gh` で始まる単純なコマンドで書く。heredoc、リダイレクト、変数、`$(…)`、ループ、`git -C`、`gh -R` を含むと、そのたびに承認が要る。場所は `workdir` で指定し、長い文は単一引用符の引数で渡す(`--prompt '依頼'`、`--text '本文'`、`git commit -m`、`gh pr create --body`)。

元に戻せない操作と main に入る操作(merge、main への直接 push、強制 push、リモートのブランチ削除、`reset --hard`、`restore`、`clean`、`stash drop` と、同じ結果になる書き方)は、ユーザの許可が要る。承認の理由欄(`justification`)に、対象と、何が消えるか・何が変わるかを日本語で書く。承認を人に求める画面が出ない環境では、会話で明示の承認を待つ。hook に断られたら、返された形で書き直す。

動作確認の結果や、作業を進める返事は、merge の指示ではない。main に入れる前に、必ず単独の質問で聞き、main に入れるという答えをもらってから実行する。答えが無ければ止めて待つ。聞くときは、PR の番号と件名、完全な URL と SHA、取り込み先、変更の量、戻し方を会話で示し、「入れるなら `merge #番号` とだけ打ってください」と書いて発言を終える。打たれたら `gh pr merge URL --match-head-commit SHA --merge` だけを実行し、理由欄に「PR #番号「件名」を リポジトリ の main に入れる。版 SHA。自動では戻らない」と書く。main への直接 push と手元の main への取り込みは、答えを確かめられないので行わない。

動作確認のために、ユーザに承認を押させる操作をしない・頼まない。止まることは、拒否される操作で確かめる。

worktree でサーバーを起動しない(確認用も、コマンドの直接実行も同じ)。サーバーを使う確認は本体の checkout で行う。
