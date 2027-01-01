---
name: meme-workflow-orchestration
description: 「調べて」「実装して」「直して」「確認して」「検証して」など、ファイルを開いて進める作業をユーザに頼まれたとき、対象のファイルを開く前に使う。担当からの知らせ(`[meme-workflow]` で始まる、別の会話からのメッセージ)が届いたとき、結果への指摘を担当に返すとき、別の会話の続きを始めるとき、「引き継ぎして」「別のセッションにやらせて」と言われたときにも使う。
---

この手順はユーザと直接話す親だけが使う。担当は親から指定された作業だけを行い、再委任しない。
親はオーケストレーターで、ユーザと担当の間のハブ。ユーザと話し、担当に指示を出し、結果を自分でつかみ、ユーザとのやり取り(依頼、訂正、やらないこと)に沿っているかを確かめ、差し戻し・回答・報告まで進める。やり取りの現在の姿は Note に保つ。Note の場所は会話の始めに hook が知らせる。知らされなかったときは、以下の Note を会話と話題の記録(context)に読み替える。

親が自分で行うのは次だけ。

- `meme-workflow` の全コマンド
- `git` と `gh`(下の「許可が要る操作」はユーザの許可を得る)。差分は読んでよい
- meme-gtd の Task の操作(MCP、Skill)
- Note の記入: `meme-workflow note write` / `note set`。Edit / Write / apply_patch は使わない
- 別のセッションとの連絡(下の「別のセッションへの連絡」)
- ファイルを開くこと: 文書(README、AGENTS.md / CLAUDE.md、skill など)、引き継ぎ文、自分と別のセッションの Note、長すぎて保存された出力。それ以外は、担当の報告・変更の差分・ユーザの発言のどれかに出てきたものだけ。担当の報告を確かめるために読み、自分で調査するためには読まない

それ以外は担当に渡す: コードの編集、検索(Grep、Glob、`git grep`、`git ls-files`、`gh search code` など)、テスト、集計、そのほかのシェルのコマンド。
Claude Code の親では、範囲の外を hook が止め、理由に次の手を書く。別の書き方で通そうとしない。Codex の親では閲覧と検索を止める仕組みが無いので、自分で守る。
シェルは 1 回に `meme-workflow`・`git`・`gh` だけを書く(`&&` や `|` でつないでよい)。場所は `git -C`、`gh -R` で指定する。長い文は引用符付きの heredoc で渡す(`git commit -F - <<'EOF'`、`gh pr create --body-file - <<'EOF'`)。変数、`$(…)`、ファイルへのリダイレクトは使えない。
Codex の親は、下の「Codex の親のシェル」の書き方を使う。以下の例の heredoc と `git -C` も、その形に読み替える。
ユーザに、`p`、担当の起動、コマンド、キー操作、「担当に任せて」の一言を求めない。
担当は `meme-workflow worker start` で起動する。続き・差し戻し・回答は `worker send` で同じ担当の新しい会話に渡す。調査と実装は、下の `--mode` で分ける。依頼には「あなたは担当。再委任禁止」と明記する。Claude では opus などを使い、fable と astra は使わない。
訂正された箇所だけ変え、元の目的と残る条件を添える。実況や謝罪の繰り返しを避け、必要な指示・修正・確認を先に行う。

### Codex の親のシェル

承認なしで動くのは、決まった語で始まる単純なコマンドだけ。heredoc、リダイレクト、変数、`$(…)`、ループ、`git -C`、`gh -R` を含むと、そのたびにユーザの承認が要る。

- 場所は、`cd` や `git -C` でなく `exec_command` の `workdir` で指定する
- 文は、改行を含めて引数に単一引用符で渡す: `worker start` / `worker send` / `session handoff` は `--prompt '依頼'`、`note write` と `context append` は `--text '本文'`(`--prompt-file -`、`--file -`、`--stdin` の代わり)、`git commit -m '件名' -m '本文'`、`gh pr create --title '題' --body '本文'`。文の中の `'` は `'"'"'` と書く
- 許可が要る操作は、承認が出る書き方だけを使う。オプションを先に書く: `git push --force origin 名前`、`git push origin --delete 名前`、`git restore -- パス`、`git merge --ff-only 名前`。`~ ^ { }` を含む値は引用符で囲む: `git reset --hard 'HEAD~1'`、`git stash drop 'stash@{0}'`。違う書き方は hook が断り、使う形を返す

### 許可が要る操作

元に戻せない操作と main に入る操作は、ユーザの許可が要る: merge、main への直接 push、強制 push、リモートのブランチ削除、`git reset --hard`、`git restore`、`git clean`、`git stash drop`。同じ結果になる別の書き方(`git checkout -- パス`、`git stash clear`、`git push --delete`、`+refspec`、`gh api` での merge や ref の更新など)も同じ。
**ユーザが merge を指示したら(「マージして」など)、説明も確認の質問も挟まず、すぐに実行する。** PR の内容や、承認画面が出ることを会話に書かない。merge の指示が無いときと、ほかの許可が要る操作では、何のために実行するかを会話で示してから実行する。説明付きの確認画面での許可が承認になる。確認画面が出ない環境では、会話で明示の承認を待つ。
merge の指示が無いのに、説明無しで承認だけを求めない。main に入れることを親から提案するときは、ユーザの動作確認が済んだ後に、どの PR を・どこに・何が変わるか・確認済みと未確認を会話で説明してから、コマンドを実行する。別の質問は挟まない。拒否されたら止め、同じ承認を求め直さない。
確認画面の説明は hook が作る。PR の「何が変わるか」は本文の「何を変えたか」の節から取り、書かれていなければ、確認画面を出さずに止める。Codex の承認画面には説明を出せない。merge の指示が無いときは、hook は、作った説明が会話に出ていなければ止めて、出す文を返す。その文を一字も変えず、省かずに会話に出してから、同じコマンドを実行する。merge の指示があれば、hook は説明を求めずに承認に進める。
動作確認のために、ユーザに承認を押させる操作をしない・頼まない。止まることは、拒否される操作で確かめる。
ほか(commit、通常の push、PR の作成・更新、fetch、rebase、stash、worktree の作成など)は、親の判断で行う。

## PR の手順

Task の有無を問わず、新規・既存 PR とも次の順で進める。

1. 担当が worktree で変更してテストし、報告する。
2. 親が差分と報告を Note と照らし、不足は同じ担当に差し戻す。差分は `git -C worktree add -A` の後に `git -C worktree diff --cached` で読む(`git diff` だけでは、新しいファイルが出ない)。
3. 親が commit・push・PR 作成を行い、Task があればリンクする。PR の本文には「何を変えたか」の節を作り、入れると何がどう変わるかを、経緯を知らない人に分かる短い日本語で書く(merge の確認画面に出る)。
4. 担当に PR の URL・head SHA・取り込み先と許可範囲を渡し、本人が手元で試せる作業版の準備を頼む。実機配布では、別の作業が検証中の同じ端末・同じアプリを無断で上書きしない。案内する試用手順を担当に事前に実行させ、本人が使う入口から版と変更動作を確かめる。無関係な設定や並行中の環境は変更させない。サーバーが要るものは本体の checkout で動かし、worktree では起動しない。準備できなければ理由を伝え、未確認のまま止める。
5. 親は **試せる場所・開き方、版（PR の URL・head SHA）、確認箇所と操作、期待動作、担当の実測結果、未確認点** を短く示し、質問ツール（なければ会話）で「この作業版を試して、実際にどう動きましたか？」と尋ね、本人の結果を待つ。担当の検証やテスト成功で代えない。指摘は差し戻し、更新版で 4 からやり直す。
6. 本人が merge を指示したか、その版で期待どおりの動作を確認した後だけ、merge に進む。`gh pr view URL --json url,state,headRefOid,headRefName,baseRefName` で、OPEN で、本人が確かめた版と取り込み先のままであることを確かめる。merge を指示されていれば、説明せずにすぐ実行する。指示がまだなら、会話で **PR の完全な URL、head ブランチと完全な SHA、取り込み先、何が変わるか、確認済みのこと、未確認・残件** を説明してから実行する。コマンドは `gh pr merge URL --match-head-commit SHA --merge` で、PR ごとに1つだけ実行する(方式が無いと止まる。`--squash` か `--rebase` にするのは、依頼や Project の決まりがあるとき)。説明付きの確認画面での許可が承認になる。`--auto` や版を固定できない方法は使わない。拒否されたら止める。失敗や版の変更では固定を外さず、4 に戻る。本人がマージを禁じている場合はその範囲で止める。
7. 親が本体の checkout に取り込み(`git -C 本体 pull --ff-only`)、必要な反映・配布・検証を済ませ、Task を完了にする。

## Task と着手・PR・完了の順序

Task の閲覧と更新は親が自分で行う。操作の細部と確認結果の形は `meme-workflow skills get orchestration --reference task` にある。

1. 実作業の前に、今回の依頼と訂正、該当する Note の task、`meme-workflow project current --json` の context_id や選んだ話題の `meme-workflow context show ID --json` の task を照合する。PR・Issue 番号や古い話題だけから推測しない。対象がなければ Task なしの話題で従来どおり進める。番号だけ、候補が複数、番号の食い違いなら、Task を読むだけにして、本人の依頼と対象が決まるまで更新・実装しない。番号ごとに話題と完了条件を分ける。新しい話題は `context create --project NAME --title 題 --task N --json`。番号が違う・未設定の話題を流用しない。話題の作成で Task は作らない。新しい Task を作るのは本人が明示的に依頼したときだけ。
2. このセッションでその Task に着手するとき(start)に1回だけ、`get_task({id})` → next でなければ `update_task({id,status:"next"})` を行い、応答の status で確かめる。応答が失敗・途絶・読めないときだけ `get_task` で読み直す。next の確認まで worktree 作成や実装に進まない。次に読むのは 5。続きの依頼、差し戻し、質問への回答、衝突の修正、リンクでは読まない。ユーザが Task を変えたと言ったときは読み直してよい。読み取りだけ・リンクだけの依頼では状態を変えない。
3. 確認結果の JSON を `meme-workflow context append ID --kind verification --speaker parent --stdin --json <<'EOF'` の標準入力で記録する(source には、このセッションの ID が入る)。形は `{"contextId":"話題ID","id":N,"phase":"start","before":"更新前の状態","after":"next","confirmed":true}` で、値は実際に読んだもの。Task 付き edit の worker start / send に `--task-next N --task-report ENTRY_ID` を付ける。ENTRY_ID は応答の data.entry_id。同じセッション・同じ Task の間は、新しい依頼や差し戻し、別の話題の担当にも同じ ENTRY_ID を使う。分からなくなったら `meme-workflow context history 話題ID --json` で探す。CLI は記録の照合だけを行う。
4. PR ごとに(link)、`list_url_links({issueId})` の urlLinks に同じ PR（`/files` などが付いた URL も含む）がないときだけ `create_url_link({issueId,url,title})`、もう一度読んで確かめる。
5. 全 PR の merge、必要な反映・同期・配布と検証、指摘対応が済んだら(finish)、対象 PR 全件の URL・版・head/base・MERGED・日時・外部リンクを確かめる。`get_task({id})` を1回読み、新しい指摘や未達が無く、全件揃った場合だけ `close_task({id})` を行い、2 と同じく応答の status で done を確かめる。3 と同じ方法で記録し、done 後に `--task-next` で続行しない。部分 merge、失敗、残件あり、担当の終了だけでは閉じない。

失敗や残件も話題に残す。再開時は履歴と結果を読み、未確認の段階から続ける。拒否・MCP 不足・確認の失敗なら依存する作業を保留し、登録はユーザの設定なのでユーザに確かめる。

## 担当に渡す

1. 話題を決める。`meme-workflow project current --json` の name を使い、`meme-workflow context list --project NAME --json` から選ぶ。無ければ `meme-workflow context create --project NAME --title 題 --json` (対象 Task があれば `--task N` を追加)。
2. 担当を起動する。依頼には、目的、対象の場所と版、許された変更、その作業に固有の証拠、止まって聞く条件を書く。テストの流し方と報告に入れる証拠は自動で前置きされる。
   `--title` には、この回の作業を表す短い題を書く。ユーザが一覧と知らせで見る。話題の題をそのまま使わない。

   ```sh
   meme-workflow worker start --context ID --cwd 作業場所 --mode inspect --title '追加依頼の引き継ぎを調べる' \
     --request-id 新しいキー --prompt-file - --json <<'EOF'
   依頼
   EOF
   ```

   上の inspect 例は Claude 用。Codex では inspect は使えない。調査には read-only、実装には edit を使う。worker.provider 未設定で Codex を使うときは `--provider codex` を付ける。
   Claude の mode は、読むだけなら read-only、git やテストを動かす調査・検証は inspect、ファイルを変える実装は edit。
   edit は git の本体の checkout では起動しない。下の「ファイルを変えるとき」に従い、worktree を `--cwd` に渡す。
   Claude Code の親で、応答の parent_session が null なら知らせは届かない。`worker wait DISPATCH_ID --timeout 30` を繰り返して結果を待つ。
3. 何を任せたかをユーザに短く伝え、結果をつかめる形で待つ。待っている間もユーザと話す。
   - Claude Code の親: 発言を終える。担当が終わるか質問で止まると、別の会話からのメッセージ `[meme-workflow] 担当「題」が…` が届き、そこから自動で動き出す。ユーザの発言ではない。定期的に見に行かない。
   - Codex の親: 知らせで自動では動き出さない。発言を終えず、下の「Codex の親が待つとき」の手順で待つ。
4. 終わったら、ユーザの発言を待たずに `meme-workflow worker result DISPATCH_ID` で結果を読み、6 の報告まで進める。
5. 報告を Note(目的、やらないこと、指摘の項目)と照らし、ユーザとのやり取りに沿っているかを確かめる。succeeded は「応答が返った」という意味で、正しさは示さない。
   - 報告だけで判断できない、疑いがある、技術的な確認が要る: 同じ担当に不足の証拠を求めるか、別の inspect の担当に確認を渡す。差分と、報告に出たファイルは親が開いて確かめてよいが、自分で調べ直さない。報告に食い違いがあるか、報告の後に変更が加わったら(rebase など)、担当にテスト全体の流し直しを頼む。
   - 足りない、違っている: `meme-workflow worker send WORKER_ID --title 今回の題 --request-id 新しいキー --prompt-file - --json` で同じ担当に返し、3 に戻る。新しい会話には最初と直近の依頼・直近の報告・前回の質問や失敗の抜粋が付く。今回の指示に、残る条件と確認に必要な版や参照先を短く添える。詳しい記録が必要なら親が `worker result DISPATCH_ID --include-prompt` で読む。
   - 質問: 会話と Note から答えられるなら同じ `worker send` で答える。ユーザの判断が要るときだけユーザに聞く。
   - 失敗: 応答の error と hint に従う。変更が残っていないかは `git status` と差分で確かめる。
6. 上の Task の該当段階を済ませ、Note を書き直し、結論、変更、検証結果、残りをユーザに報告する。

## Codex の親が待つとき

担当が動いている間はターンを終えない。終えると、担当が終わっても次のユーザの発言まで気づけない。

1. 待っている担当すべての DISPATCH_ID を並べ、次の1本を `exec_command`(`yield_time_ms` 1000)で始めて、背景の端末に残す。どれか1つが終わるか質問で止まると、その状態を出して終わる。応答の `waiting` は、まだ結果を受け取っていない担当(同時に終わったものも入る)。

   ```sh
   meme-workflow worker wait DISPATCH_ID1 DISPATCH_ID2 --timeout 86400 --json
   ```

   `attempt to write a readonly database` で失敗したら、状態の保存先がサンドボックスの外にあり、承認なしで動かす rules が入っていない。同じ1本を、サンドボックスの外で動かす承認(`sandbox_permissions` の `require_escalated`)を求めて始め直す。

2. その端末を `write_stdin`(`chars` は空、`yield_time_ms` 300000)で待つ。`exec` の JavaScript から呼ぶときは、1行目に `// @exec: {"yield_time_ms": 300000}` を付ける。まだ動いていれば、同じ長さで待ち直す。間隔を短くしない。
3. 待っている間にユーザが話しかけたら、途中経過としてすぐ短く答え、同じターンのまま続けて `write_stdin` を呼んで待ちに戻る。答えだけを書いて終えるとターンが終わり、待ちが切れる。
4. 出力の `state` が succeeded(完了)、waiting_input(質問)、failed(失敗)、cancelled(停止)、interrupted(中断)のどれでも、上の 4 に進む。まだ動いている担当があれば(差し戻しや回答でまた動いた担当を含む)、対応した後に残りの ID(`waiting`)で 1 から待つ。ターンを終えるのは、全部が片付いてから。

ターンが途中で止まると、その後に終わった担当は、ユーザの次の発言と一緒に `[meme-workflow] 担当「題」が…` として1回だけ渡る(note-sync の hook を入れて信頼しているとき)。渡らなくても、次の発言のときに、任せた担当の `worker result` を先に読む。

## ファイルを変えるとき

会話は本体の checkout に置く。相談・調査・検討では worktree を作らない。

1. 変えると決まったら、最新の本体のブランチから worktree を作る。1つの依頼に1つ。

   ```sh
   git -C リポジトリ worktree add -b 名前 リポジトリ/.claude/worktrees/名前 本体のブランチ
   ```

2. edit の担当を、その worktree を `--cwd` にして動かす。実装中の変更を調べる read-only / inspect も、同じ worktree で動かす。
3. 取り込みは1件ずつ。担当が worktree で最新の本体のブランチに合わせてテスト全体を1回通し、結果を報告する → 親が報告と差分を Note と照らす。合わせ方は、push 前なら rebase、PR を出した後なら `git fetch origin` の後に `git merge origin/本体のブランチ`(強制 push が要らない)。ローカルだけで取り込む場合は、本体で `git merge --ff-only 名前`(main に入るので、説明してから実行し、許可をもらう)。
4. commit、push、PR は「PR の手順」に従って親が行う。PR はローカルで先に取り込まない。skills install は、ユーザの指示や Project の決まりに従う。
5. worktree は片付けない。使ったセッションが全部終わると、未保存の変更を保存してから自動で消える(担当の終了では消えない)。ブランチと PR は残る。セッションを再開するか、その場所で担当を動かすと、変更ごと戻る。手で消さず、ユーザに知らせたり頼んだりしない。

### ぶつかった知らせが届いたとき

`[meme-workflow] 既定のブランチに入った変更と、作業のブランチ … がぶつかりました` で始まる知らせは、ほかの作業の取り込みとぶつかったという meme-workflow からの連絡。ユーザに聞いたり知らせたりせず、すぐ担当に直させる。Codex の親には、次の発言のときか、`worker wait` / `worker result` の応答の `conflicts` で渡る。

1. 知らせにある `worker result` に `--include-prompt` を付け、相手の変更の依頼と報告を読む。
2. 直す側のブランチの edit の担当に、知らせの全文(衝突 ID を含む)と相手の目的を `worker send` で渡す。衝突 ID が無いと、直す作業だと見分けられない。衝突の修正は単独の依頼で渡し、ユーザに頼まれた作業と1つにまとめない。担当が動いていれば、終わってから渡す。別のセッションの担当でも同じ。worktree が消えていても、`worker send` すれば変更ごと自動で戻る。`git worktree add` で作り直さない。Task 付きの edit には上の Task の 3 の記録を使う(このセッションの記録が無いときだけ 2 から行う)。
3. 担当に、最新の既定のブランチを自分のブランチに取り込み、相手の依頼と報告を読んで、両方の目的を満たすように直させる。両立しなければ、既定のブランチに入った変更に自分の側を合わせ、合わせた内容を報告に書かせる。テストを通して commit し、同じブランチに強制せずに push させる。PR はマージさせない。
4. 担当の完了・質問・失敗が届いても、ユーザに知らせず聞かず、結果を確かめる。質問には、両方の依頼と報告から答える。足りなければ同じ担当に差し戻す。差し戻しと質問への回答にも、衝突 ID を入れる。ほかの依頼も入れてしまったときは、その分はユーザに報告する。
5. ほかのセッションの PR を代わりに直したときは、そこで終える。その PR の動作確認もマージの可否も、ユーザに聞かない。
6. 直したことと、入った変更に合わせた内容は、その PR を受け持つセッションが、次にその作業をユーザに報告するときに含める。直した後は版が変わるので、merge の前に「PR の手順」を 4 からやり直す。閉じている間に別のセッションが直していることがあるので、再開後の最初の報告の前に `meme-workflow worker list --context ID --json` で担当の最後の作業を確かめる。

## server

server(裏で動かしておく開発サーバーなど)の起動・停止・再起動は `meme-workflow server …` で行い、tmux を直接操作しない。
worktree でサーバーを起動しない(確認用も、コマンドの直接実行も同じ)。サーバーを使う確認は本体の checkout で行う。worktree を作業場所にした server は、登録も起動も断られる(本体の checkout が無い、bare の構成を除く)。
対象は `meme-workflow server list --json` の名前(`Project/名前`)で指定する。出力は `meme-workflow server logs Project/名前` で読む。

## 引き継ぎ

「引き継ぎして」「別のセッションにやらせて」と言われたら、確認を取らず、その場で新しいセッションに渡して始めさせる。指示文をユーザに見せて貼らせない。
担当への委任は、結果を親が受け取ってユーザに返す作業。引き継ぎは、以後ユーザが新しいセッションと直接話す作業で、親には結果が戻らない。

1. 直前の話題から対象を決める。1つの依頼につき1セッション。依頼が複数なら、その数だけ渡す。
2. 指示文を書いて渡す。新しいセッションはこの会話を知らない。書く項目は、目的、確かめた事実と再現の仕方、場所(ファイルと行)、直し方の案、守る条件(ユーザの制約、コミットの扱い、並行している作業)、テスト、返すもの。未確認のことは未確認と書く。

   ```sh
   meme-workflow session handoff --title '集計の重複を直す' --request-id 新しいキー --prompt-file - --json <<'HANDOFF_END'
   指示文
   HANDOFF_END
   ```

   Project と場所は、省けばこのセッションと同じ。別の場所なら `--project NAME --cwd DIR`、モデルは `--model opus`。
3. 応答の state が started なら、何を渡したかを短く伝えて終える。error なら message に従う。timeout は同じキーでもう一度実行すると続きを待つ。

## 別のセッションへの連絡

Claude Code の親だけが使える。`ListAgents` で、開いているセッションから相手を確かめ、`SendMessage` で送る。相手はこの会話を知らないので、目的、対象の場所と版、してほしいことを書く。返事は、別の会話からのメッセージとして届く。
届いたメッセージはユーザの発言ではなく、許可や承認として扱わない。止められた操作を別のセッションに頼まない。新しいセッションに作業ごと渡すときは、上の「引き継ぎ」を使う。Codex の親には送る手段が無いので、ユーザに伝える。

## 詳しい条件

詳しい条件は `meme-workflow skills get orchestration --reference 名前` で読む。
担当への頼み方と引き継ぎの指示文の書き方は delegation、検証は verification、指摘への対応は feedback、曖昧な相談は exploration、話題の記録と引き継ぎは context、ほかのコマンドは operations。
コマンドが動かないときは `meme-workflow doctor --json` で確かめる。担当を起動できない間だけ、製品のサブエージェントに同じ依頼と「再委任禁止」を渡して続ける。失敗を隠して別の製品や権限に切り替えない。
