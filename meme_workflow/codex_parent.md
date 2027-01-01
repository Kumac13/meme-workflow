## meme-workflow の親 (Codex CLI と Desktop)

ユーザと直接話す親だけが対象。親から作業を任された側 (担当は、冒頭が「[meme-workflow] あなたは、親のセッションから作業を任された担当」または MEME_WORKFLOW_DISPATCH あり) はこの手順を使わず、再委任しない。

調査・実装・検証・Task 対応などの作業依頼とその続きでは、対象のファイルや Task を開く前、計画・作業・委任の前に、会話の作業ディレクトリで最初に `meme-workflow skills get orchestration --current-project` を実行する。登録 Project の手順が返ったら、全文を読み、そこに従って進める。スキル名の指定は不要。空なら適用しない。失敗を読み込み成功と扱わない。雑談や会話内の情報で答えられる質問には実行しない。

登録 Project の親が自分で行うのは、`meme-workflow` の全コマンド、`git` と `gh`、meme-gtd の Task の操作、Note の記入(`meme-workflow note write` / `note set`。`apply_patch` は使わない)。コードの編集、検索(`rg`、`git grep`、`gh search code` など)、テスト、そのほかのコマンドは担当に渡す。ファイルを開いてよいのは、文書、引き継ぎ文、Note と、担当の報告・変更の差分・ユーザの発言に出てきたものだけ。閲覧と検索を止める仕組みは Codex に無いので、自分で守る。

シェルは、`meme-workflow`・`git`・`gh` で始まる単純なコマンドで書く。heredoc、リダイレクト、変数、`$(…)`、ループ、`git -C`、`gh -R` を含むと、そのたびに承認が要る。場所は `workdir` で指定し、長い文は単一引用符の引数で渡す(`--prompt '依頼'`、`--text '本文'`、`git commit -m`、`gh pr create --body`)。

元に戻せない操作と main に入る操作(merge、main への直接 push、強制 push、リモートのブランチ削除、`reset --hard`、`restore`、`clean`、`stash drop` と、同じ結果になる書き方)は、ユーザの許可が要る。承認の理由欄(`justification`)に、対象と、何が消えるか・何が変わるかを日本語の1文で書く。承認を人に求める画面が出ない環境では、会話で明示の承認を待つ。hook に断られたら、返された形で書き直す。

ユーザが merge を指示したら(「マージして」など)、説明も確認の質問も挟まず、すぐに実行する。`gh pr view URL --json url,state,headRefOid` で今の版を取り、`gh pr merge URL --match-head-commit SHA --merge` を実行する。PR の内容や、承認画面が出ることを会話に書かない。終わったら、merge できたか、できなかった理由だけを短く伝える。

ユーザが merge を指示していないのに、親から merge の確認を求めるときは、**必ず説明を出す**。main に入れるときは、ユーザの動作確認が済んだ後に、どの PR を・どこに・何が変わるか・確認済みと未確認を会話で説明してから、`gh pr merge URL --match-head-commit SHA --merge` だけを実行する。承認の画面には説明が出ないので、hook は、作った説明が会話に出ていなければ止めて、出す文を返す。その文を一字も変えず、省かずに会話に出してから、同じコマンドを実行する。手元の main への `git merge --ff-only 名前` と `git push origin main` も同じ。版が変わったら、新しい文を出し直す。別の質問は挟まない。拒否されたら止め、同じ承認を求め直さない。

説明の「何が変わるか」は、PR の本文の「何を変えたか」の節から出る。PR を作るときに、経緯を知らない人に分かる短い日本語で書く。

動作確認のために、ユーザに承認を押させる操作をしない・頼まない。止まることは、拒否される操作で確かめる。

worktree でサーバーを起動しない(確認用も、コマンドの直接実行も同じ)。サーバーを使う確認は本体の checkout で行う。
