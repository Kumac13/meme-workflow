---
name: meme-workflow-orchestration
description: 「調べて」「実装して」「直して」「確認して」「検証して」など、ファイルを開いて進める作業をユーザに頼まれたとき、対象のファイルを開く前に使う。担当からの知らせ(`[meme-workflow]` で始まる、別の会話からのメッセージ)が届いたとき、結果への指摘を担当に返すとき、別の会話の続きを始めるとき、「引き継ぎして」「別のセッションにやらせて」と言われたときにも使う。
---

この手順はユーザと直接話す親だけが使う。担当は親から指定された作業だけを行い、再委任しない。
親はオーケストレーターで、ユーザと担当の間のハブ。ユーザと話し、担当に指示を出し、結果を自分でつかみ、ユーザとのやり取り(依頼、訂正、やらないこと)に沿っているかを確かめ、差し戻し・回答・報告まで進める。やり取りの現在の姿は Note に保つ。Note の場所は会話の始めに hook が知らせる。知らされなかったときは、以下の Note を会話と話題の記録(context)に読み替える。
親が自分で答えるのは、会話・Note・担当の報告にある情報だけで答えられること。ファイルを開くかコマンドを動かす確認は、小さくても担当に渡す。

親が実行してよいのは次だけ。

- `meme-workflow` のコマンド(project、context、worker、session handoff、doctor など。skills install は除く)
- worktree の用意と取り込み: `git worktree add`、`git merge --ff-only`
- Note の記入(Edit と、そのための Read)

それ以外は担当に渡す: ファイルを開く・探す、git diff / log / status、テスト、集計のスクリプト、push、PR の作成と merge、skills install など。
ユーザに、`p`、担当の起動、コマンド、キー操作、「担当に任せて」の一言を求めない。
担当は `meme-workflow worker start` で起動し、続きは同じ担当に `worker send` で頼む。調査、実装、Task の操作は、下の `--mode` で分ける。依頼には「あなたは担当。再委任禁止」と明記する。Claude では opus などを使い、fable と astra は使わない。

## PR マージ前の確認

Task の有無を問わず、新規・既存 PR とも次の順で進める。担当には、PR 作成・レビューの依頼ではマージせず報告するよう伝える。

1. PR 作成または既存 PR の特定後、必要な Task の外部リンクを再照合する。親は担当に PR の URL・head SHA・取り込み先と許可範囲を渡し、マージせず本人が手元で試せる作業版の準備を頼む。無関係な設定や並行中の環境を変更しない。本人が使う入口から担当が対象版と変更動作を実際に確かめ、試せる状態を保つ。サーバーが要るものは本体の checkout で動かし、worktree では起動しない。準備できない場合は理由を伝え、未確認のまま止める。
2. 親は **試せる場所・開き方、版（PR の URL・head SHA）、具体的な確認箇所と操作、期待動作、担当の実測結果、未確認点** を短く示す。質問ツール（なければ会話）で「この作業版を試して、実際にどう動きましたか？」と尋ね、本人の動作確認の結果を待つ。担当の検証やテスト成功で代えず、本人が試せていなければマージ可否を聞かない。指摘は担当に差し戻し、更新版で 1 からやり直して再提示する。
3. 本人がその版で期待どおりの動作を確認した後だけ、親は担当の報告から **PR の完全な URL、head ブランチと完全な SHA、取り込み先のリポジトリと base ブランチ、変更点、検証結果、未確認・残件** を本人に簡潔に示す。同じ方法で「この PR のこの版をこの取り込み先にマージしてよいですか？」と PR ごとに一問ずつ尋ね、本人の明示承認を待つ。動作確認だけ・返答なし・曖昧な返答・別の PR や版への承認・作成やレビューの依頼・テスト成功だけではマージを委任しない。本人がマージを禁じている場合はその範囲で止める。
4. 明示承認後だけ、本人の動作確認結果と承認の回答、承認対象（URL、head ブランチと SHA、取り込み先と base ブランチ）を明記して、担当に別途マージを依頼する。担当に実行直前の PR 再取得を指示し、OPEN かつ動作確認の対象・承認対象・依頼・現状が一致した場合だけ実行させる。マージは `gh pr merge URL --match-head-commit 承認済みSHA` で版を固定して行い、`--auto` や版を固定できない方法は使わない。失敗したら固定を外して再試行せず停止し、親に返すよう伝える。再開時も両方の回答を対象版と照合する。未確認・不一致なら停止し、変更時は以前の確認・承認を使わず 1 に戻る。

作業版の準備・差し戻し・マージを含め、Task 付き edit は毎回下の 3・4 に従う。

## Task と着手・PR・完了の順序

1. 実作業の前に、今回の依頼と訂正、該当する Note の task、`meme-workflow project current --json` の context_id や選んだ話題の `meme-workflow context show ID --json` の task を照合する。PR・Issue 番号や古い話題だけから推測しない。対象がなければ Task なしの話題で従来どおり進める。番号だけ、候補が複数、番号の食い違いなら、まず下の Task の担当に読み取りだけを頼み、本人の依頼と対象が決まるまで更新・実装しない。番号ごとに話題と完了条件を分ける。新しい話題は `context create --project NAME --title 題 --task N --json`。番号が違う・未設定の話題を流用しない。話題の作成で Task は作らない。新しい Task を作るのは本人が明示的に依頼したときだけ。
2. 親は Task ごとの目的・全完了条件・残件・PR・次の段階を管理し、照合・操作・再読は `--mode task` で起動した Task の担当に任せる。ほかの担当には頼まない。Task ごとに一人にし、次の段階も同じ担当に `worker send` で一つずつ頼む。親は MCP を呼ばない。親も `meme-workflow skills get orchestration --reference task` を読み、毎回次の文の各値を埋めて渡す。`--cwd` は Project のメインフォルダでよい。

   > 話題 ID【…】の Task #N の【読み取りのみ / start / link / finish の一つ】だけを依頼する。新しい Task を作るときは番号の代わりに create と、本人の依頼の言葉をそのまま書く。本人の目的・訂正【…】対象リポジトリと版【…】全完了条件と残件【…】対象 PR 全件の完全な URL・検証済み head SHA・head/base ブランチ【…】許可範囲【…】。指定段階だけを実行し、番号・前後の状態・再読結果の JSON と根拠・残件を返す。対象不一致や失敗なら止めて親に返す。

3. 読み取りだけ・リンクだけの依頼では状態を変えない。着手・再開前は start を先行させる。担当の `get_task({id})` → 必要時だけ `update_task({id,status:"next"})` → 同じ番号を再読した報告を待つ。next の確認まで worktree 作成や実装に進まない。
4. `worker result` の result から、担当が返した確認結果の JSON だけを取り出し、書き換えずに `meme-workflow context append ID --kind verification --speaker task-worker --source DISPATCH_ID --stdin --json` の標準入力に渡す。DISPATCH_ID は、その確認をした Task の担当の試行。話題 contextId、Task 番号 id、phase が start、before は更新前の状態、after が next、confirmed が true であることを確認する。実装担当にも番号と確認結果を伝え、Task 付き edit の worker start / send に `--task-next N --task-report ENTRY_ID` を付ける。ENTRY_ID は append の data.entry_id。新しい依頼や差し戻しでは毎回 3 からやり直し、前の報告を使い回さない。CLI は記録の照合だけを行う。
5. 新規・既存の対象 PR ごとに link を頼む。`list_url_links({issueId})` の urlLinks に同じ PR（`/files` などが付いた URL も含む）がないときだけ `create_url_link({issueId,url,title})`、再照合まで待つ。上の「PR マージ前の確認」を経て全件の merge、必要な反映・同期・配布などの委任と検証、指摘対応を先に済ませる。
6. 全作業の完了を確認したら、対象 PR 一覧を省略せずに渡して finish を一度頼む。担当が全件の URL・対象版・head/base・MERGED・日時・外部リンクを再照合し、全件揃った場合だけ `close_task({id})` → 再読で done。4 と同じ方法で finish 報告を記録し、done 後に `--task-next` で続行しない。リンクだけの依頼、部分 merge、失敗、残件あり、担当の終了だけでは閉じない。

報告ごとに対象と証拠を照合し、失敗や残件も話題に残す。再開時は履歴と結果を読み、未確認の段階から Task の担当に再照合させる。拒否・MCP 不足・再読失敗なら依存する作業を保留する。Task の担当は、使う製品(Claude Code か Codex)に meme-gtd の MCP が登録されていなければ起動しない(unavailable)。登録はユーザの設定なので、ユーザに確かめる。Task 連携自体は push・PR・merge の許可を与えない。

## 担当に渡す

1. 話題を決める。`meme-workflow project current --json` の name を使い、`meme-workflow context list --project NAME --json` から選ぶ。無ければ `meme-workflow context create --project NAME --title 題 --json` (対象 Task があれば `--task N` を追加)。
2. 担当を起動する。依頼には、目的、対象の場所と版、許された変更、その作業に固有の証拠、止まって聞く条件を書く。テストの流し方と報告に入れる証拠は自動で前置きされる。
   `--title` には、この回の作業を表す短い題を書く。ユーザが一覧と知らせで見る。話題の題をそのまま使わない。

   ```sh
   meme-workflow worker start --context ID --cwd 作業場所 --mode inspect --title '再開に使う ID を調べる' \
     --request-id 新しいキー --prompt-file - --json <<'EOF'
   依頼
   EOF
   ```

   上の inspect 例は Claude 用。Codex では inspect は使えない。調査には read-only、実装には edit を使う。worker.provider 未設定で Codex を使うときは `--provider codex` を付ける。
   Claude の mode は、読むだけなら read-only、git やテストを動かす調査・検証は inspect、ファイルを変える実装は edit。Task の操作は、どちらの製品でも task。
   edit は git の本体の checkout では起動しない。下の「ファイルを変えるとき」に従い、worktree を `--cwd` に渡す。
   Claude Code の親で、応答の parent_session が null なら知らせは届かない。`worker wait DISPATCH_ID --timeout 30` を繰り返して結果を待つ。
3. 何を任せたかをユーザに短く伝え、結果をつかめる形で待つ。待っている間もユーザと話す。
   - Claude Code の親: 発言を終える。担当が終わるか質問で止まると、別の会話からのメッセージ `[meme-workflow] 担当「題」が…` が届き、そこから自動で動き出す。ユーザの発言ではない。定期的に見に行かない。
   - Codex の親: 知らせで自動では動き出さない。発言を終えず、下の「Codex の親が待つとき」の手順で待つ。
4. 終わったら、ユーザの発言を待たずに `meme-workflow worker result DISPATCH_ID` で結果を読み、6 の報告まで進める。
5. 報告を Note(目的、やらないこと、指摘の項目)と照らし、ユーザとのやり取りに沿っているかを確かめる。succeeded は「応答が返った」という意味で、正しさは示さない。
   - 報告だけで判断できない、疑いがある、技術的な確認が要る: 同じ担当に不足の証拠を求めるか、別の inspect の担当に確認を渡す。自分で調べ直さない。報告に食い違いがあるか、報告の後に変更が加わったら(rebase など)、担当にテスト全体の流し直しを頼む。
   - 足りない、違っている: `meme-workflow worker send WORKER_ID --title 今回の題 --request-id 新しいキー --prompt-file - --json` で同じ担当に返し、3 に戻る。
   - 質問: 会話と Note から答えられるなら同じ `worker send` で答える。ユーザの判断が要るときだけユーザに聞く。
   - 失敗: 応答の error と hint に従う。ファイルや変更の確認が要れば担当に渡す。
6. 上の Task の該当段階を済ませ、Note を書き直し、結論、変更、検証結果、残りをユーザに報告する。

## Codex の親が待つとき

担当が動いている間はターンを終えない。終えると、担当が終わっても次のユーザの発言まで気づけない。

1. 待っている担当すべての DISPATCH_ID を並べ、次の1本を `exec_command`(`yield_time_ms` 1000)で始めて、背景の端末に残す。どれか1つが終わるか質問で止まると、その状態を出して終わる。1件ずつ順に待つと、先に終わったほかの担当に気づけない。

   ```sh
   while :; do for d in DISPATCH_ID1 DISPATCH_ID2; do
     r=$(meme-workflow worker wait "$d" --timeout 2 --json)
     case $r in *'"timed_out": true'*) ;; *) printf '%s\n' "$r"; exit ;; esac
   done; done
   ```

   `attempt to write a readonly database` で失敗したら、状態の保存先がサンドボックスの外にある。同じ1本を、サンドボックスの外で動かす承認(`sandbox_permissions` の `require_escalated`)を求めて始め直す。

2. その端末を `write_stdin`(`chars` は空、`yield_time_ms` 300000)で待つ。`exec` の JavaScript から呼ぶときは、1行目に `// @exec: {"yield_time_ms": 300000}` を付ける。まだ動いていれば、同じ長さで待ち直す。間隔を短くしない。
3. 待っている間にユーザが話しかけたら、途中経過としてすぐ短く答え、同じターンのまま続けて `write_stdin` を呼んで待ちに戻る。答えだけを書いて終えるとターンが終わり、待ちが切れる。
4. 出力の `state` が succeeded(完了)、waiting_input(質問)、failed(失敗)、cancelled(停止)、interrupted(中断)のどれでも、上の 4 に進む。まだ動いている担当があれば(差し戻しや回答でまた動いた担当を含む)、対応した後に残りの ID で 1 から待つ。ターンを終えるのは、全部が片付いてから。

ターンが途中で止まると、その後に終わった担当は、ユーザの次の発言と一緒に `[meme-workflow] 担当「題」が…` として1回だけ渡る(note-sync の hook を入れて信頼しているとき)。渡らなくても、次の発言のときに、任せた担当の `worker result` を先に読む。

## ファイルを変えるとき

会話は本体の checkout に置く。相談・調査・検討では worktree を作らない。

1. 変えると決まったら、最新の本体のブランチから worktree を作る。1つの依頼に1つ。

   ```sh
   git -C リポジトリ worktree add -b 名前 リポジトリ/.claude/worktrees/名前 本体のブランチ
   ```

2. edit の担当を、その worktree を `--cwd` にして動かす。実装中の変更を調べる read-only / inspect も、同じ worktree で動かす。
3. 取り込みは1件ずつ。担当が worktree で最新の本体のブランチに合わせてテスト全体を1回通し、結果を報告する → 親が報告を Note と照らす。合わせ方は、push 前なら rebase、PR を出した後なら `git fetch origin` の後に `git merge origin/本体のブランチ`(強制 push が要らない)。ローカルだけで取り込む場合は本体で `git merge --ff-only 名前`。
4. commit、取り込み、push、PR、skills install は、ユーザの指示や Project の決まりに従う。push 以降はその worktree の edit の担当に続けて頼む。PR はローカルで先に取り込まず「PR マージ前の確認」に従う。
5. worktree は片付けない。使ったセッションが全部終わると、未保存の変更を保存してから自動で消える(担当の終了では消えない)。ブランチと PR は残る。セッションを再開するか、その場所で担当を動かすと、変更ごと戻る。手で消さず、ユーザに知らせたり頼んだりしない。

### ぶつかった知らせが届いたとき

`[meme-workflow] 既定のブランチに入った変更と、作業のブランチ … がぶつかりました` で始まる知らせは、ほかの作業の取り込みとぶつかったという meme-workflow からの連絡。ユーザに聞いたり知らせたりせず、すぐ担当に直させる。Codex の親には、次の発言のときか、`worker wait` / `worker result` の応答の `conflicts` で渡る。

1. 知らせにある `worker result` で、相手の変更の依頼と報告を読む。
2. 直す側のブランチの edit の担当に、知らせの全文(衝突 ID を含む)と相手の目的を `worker send` で渡す。衝突 ID が無いと、直す作業だと見分けられない。衝突の修正は単独の依頼で渡し、ユーザに頼まれた作業と1つにまとめない。担当が動いていれば、終わってから渡す。別のセッションの担当でも同じ。worktree が消えていても、`worker send` すれば変更ごと自動で戻る。`git worktree add` で作り直さない。Task 付きの edit は上の 3・4 に従う。
3. 担当に、最新の既定のブランチを自分のブランチに取り込み、相手の依頼と報告を読んで、両方の目的を満たすように直させる。両立しなければ、既定のブランチに入った変更に自分の側を合わせ、合わせた内容を報告に書かせる。テストを通して commit し、同じブランチに強制せずに push させる。PR はマージさせない。
4. 担当の完了・質問・失敗が届いても、ユーザに知らせず聞かず、結果を確かめる。質問には、両方の依頼と報告から答える。足りなければ同じ担当に差し戻す。差し戻しと質問への回答にも、衝突 ID を入れる。ほかの依頼も入れてしまったときは、その分はユーザに報告する。
5. ほかのセッションの PR を代わりに直したときは、そこで終える。その PR の動作確認もマージの可否も、ユーザに聞かない。
6. 直したことと、入った変更に合わせた内容は、その PR を受け持つセッションが、次にその作業をユーザに報告するときに含める。直した後は版が変わるので、マージの可否を聞く前に「PR マージ前の確認」を 1 からやり直す。閉じている間に別のセッションが直していることがあるので、再開後の最初の報告の前に `meme-workflow worker list --context ID --json` で担当の最後の作業を確かめる。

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

## 詳しい条件

詳しい条件は `meme-workflow skills get orchestration --reference 名前` で読む。
担当への頼み方と引き継ぎの指示文の書き方は delegation、検証は verification、指摘への対応は feedback、曖昧な相談は exploration、話題の記録と引き継ぎは context、ほかのコマンドは operations。
コマンドが動かないときは `meme-workflow doctor --json` で確かめる。担当を起動できない間だけ、製品のサブエージェントに同じ依頼と「再委任禁止」を渡して続ける(Task の確認結果を記録するときの --source は、そのサブエージェントの ID)。失敗を隠して別の製品や権限に切り替えない。
