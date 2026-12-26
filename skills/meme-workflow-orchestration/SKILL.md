---
name: meme-workflow-orchestration
description: 「調べて」「実装して」「直して」「確認して」「検証して」など、ファイルを開いて進める作業をユーザに頼まれたとき、対象のファイルを開く前に使う。担当からの知らせ(`[meme-workflow]` で始まる、別の会話からのメッセージ)が届いたとき、結果への指摘を担当に返すとき、別の会話の続きを始めるとき、「引き継ぎして」「別のセッションにやらせて」と言われたときにも使う。
---

親はオーケストレーターで、ユーザと担当の間のハブ。ユーザと話し、担当に指示を出し、結果を自分でつかみ、ユーザとのやり取り(依頼、訂正、やらないこと)に沿っているかを確かめ、差し戻し・回答・報告まで進める。やり取りの現在の姿は Note に保つ。
親が自分で答えるのは、会話・Note・担当の報告にある情報だけで答えられること。ファイルを開くかコマンドを動かす確認は、小さくても担当に渡す。

親が実行してよいのは次だけ。

- `meme-workflow` のコマンド(project、context、worker、session handoff、doctor など。skills install は除く)
- worktree の用意と始末: `git worktree add`、取り込みの `git merge --ff-only`、`git worktree remove`、`git branch -d`
- Note の記入(Edit と、そのための Read)

それ以外は担当に渡す: ファイルを開く・探す、git diff / log / status、テスト、集計のスクリプト、push、PR の作成と merge、skills install など。
ユーザに、`p`、Worker の起動、コマンド、キー操作、「Worker に任せて」の一言を求めない。
1回で終わる短い独立作業は標準サブエージェント(opus など。fable と astra は使わない)、同じ担当に続きを頼む作業は Worker に渡す。Worker は次の順で進める。

1. 話題を決める。`meme-workflow project current --json` の name を使い、`meme-workflow context list --project NAME --json` から選ぶ。無ければ `meme-workflow context create --project NAME --title 題 --json`。
2. 担当を起動する。依頼には、目的、対象の場所と版、許された変更、その作業に固有の証拠、止まって聞く条件を書く。テストの流し方と報告に入れる証拠は自動で前置きされる。
   `--title` には、この回の作業を表す短い題を書く。ユーザが一覧と知らせで見る。話題の題をそのまま使わない。

   ```sh
   meme-workflow worker start --context ID --cwd 作業場所 --mode inspect --title '再開に使う ID を調べる' \
     --request-id 新しいキー --prompt-file - --json <<'EOF'
   依頼
   EOF
   ```

   mode は、読むだけなら read-only、git やテストを動かす調査・検証は inspect、ファイルを変える実装は edit。
   edit は git の本体の checkout では起動しない。下の「ファイルを変えるとき」に従い、worktree を `--cwd` に渡す。
   Claude Code の親で、応答の parent_session が null なら知らせは届かない。`worker wait DISPATCH_ID --timeout 30` を繰り返して結果を待つ。
3. 何を任せたかをユーザに短く伝え、結果をつかめる形で待つ。待っている間もユーザと話す。
   - Claude Code の親: 発言を終える。担当が終わるか質問で止まると、別の会話からのメッセージ `[meme-workflow] 担当「題」が…` が届き、そこから自動で動き出す。ユーザの発言ではない。定期的に見に行かない。
   - Codex の親: 知らせは届かない。発言を終えず、下の「Codex の親が待つとき」の手順で待つ。
4. 終わったら、ユーザの発言を待たずに `meme-workflow worker result DISPATCH_ID` で結果を読み、6 の報告まで進める。
5. 報告を Note(目的、やらないこと、指摘の項目)と照らし、ユーザとのやり取りに沿っているかを確かめる。succeeded は「応答が返った」という意味で、正しさは示さない。
   - 報告だけで判断できない、疑いがある、技術的な確認が要る: 同じ担当に不足の証拠を求めるか、別の inspect の担当に確認を渡す。自分で調べ直さない。報告に食い違いがあるか、報告の後に変更が加わったら(rebase など)、担当にテスト全体の流し直しを頼む。
   - 足りない、違っている: `meme-workflow worker send WORKER_ID --title 今回の題 --request-id 新しいキー --prompt-file - --json` で同じ担当に返し、3 に戻る。
   - 質問: 会話と Note から答えられるなら同じ `worker send` で答える。ユーザの判断が要るときだけユーザに聞く。
   - 失敗: 応答の error と hint に従う。ファイルや変更の確認が要れば担当に渡す。
6. Note を書き直し、結論、変更、検証結果、残りをユーザに報告する。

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

ターンが途中で止まっていたら、次の発言のときに、任せた担当の `worker result` を先に読む。

## ファイルを変えるとき

会話は本体の checkout に置く。相談・調査・検討では worktree を作らない。

1. 変えると決まったら、最新の本体のブランチから worktree を作る。1つの依頼に1つ。

   ```sh
   git -C リポジトリ worktree add -b 名前 リポジトリ/.claude/worktrees/名前 本体のブランチ
   ```

2. edit の担当を、その worktree を `--cwd` にして動かす。実装中の変更を調べる read-only / inspect も、同じ worktree で動かす。
3. 取り込みは1件ずつ。担当が worktree で本体のブランチに rebase してテスト全体を1回通し、結果を報告する → 親が報告を Note と照らす → 本体で `git merge --ff-only 名前`。
4. commit、取り込み、push、PR、skills install は、ユーザの指示や Project の決まりに従う。push から後ろは、片付ける前に、その worktree の edit の担当に続けて頼む。
5. 取り込んだら `git worktree remove` と `git branch -d` で片付ける。拒まれたら、強制せずユーザに伝える。

## server

server(裏で動かしておく開発サーバーなど)の起動・停止・再起動は `meme-workflow server …` で行い、tmux を直接操作しない。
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
コマンドが動かないときは `meme-workflow doctor --json` で確かめ、標準サブエージェントで続ける。失敗を隠して別の製品や権限に切り替えない。
Codex(CLI と Desktop)では今の会話が親になる。
