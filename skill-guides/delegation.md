# 担当に渡す

親が自分で行う範囲は skill の冒頭にある。それ以外は、小さな確認でも担当に渡す。
短い作業も長い作業も担当に渡す。続きは同じ担当に頼み、同じ作業を二人に出さない。ユーザに依頼票、工程の選択、コマンドやキー操作、子 Task の作成や巡回を求めない。

依頼には「何を知ると判断が変わるか、なぜ必要か、対象版・範囲と資料、許された変更、いったん止まる条件」を書く。実装では試行錯誤を担当に任せ、親は報告と差分を読む。担当は別の担当を起動できない。

テストの流し方(inspect と edit のみ)と、報告に入れる証拠は、自動で前置きされる。依頼には、その作業に固有の証拠だけを書き足す。内容は verification にある。

## Task を伴うとき

Task の照合・更新・リンク・完了は、親が orchestration の「Task と着手・PR・完了の順序」に従って自分で行う。
Task 付き edit の `worker start` と `worker send` では、着手のときに next を確かめた記録を `--task-next NUMBER --task-report ENTRY_ID` で指定する。同じ親セッション・同じ Task の間は、別の話題の担当にも同じ ENTRY_ID を使う。CLI は、別の Task・別の親セッションの記録と、後に完了が記録された Task の記録を断る。実装の担当には、話題の番号と分担が自動で付く。完了後に edit を続けない。

## PR

順序と、main に入れるときの説明と許可の取り方は orchestration の「PR の手順」と「許可が要る操作」にある。作業版の準備は、次のように頼む。

> PR【URL・head ブランチと完全な SHA・取り込み先】の作業版を、マージせず本人が手元で試せるようにしてください。許可範囲【…】だけで準備し、無関係な設定や並行中の環境を変更しないこと。サーバーが要るものは本体の checkout で動かし、worktree では起動しないこと。本人が使う入口から版と変更動作を確かめ、試せる状態を保ち、場所・開き方・版・具体的な確認箇所と操作・期待動作・実測結果・未確認点を返してください。準備できない場合は理由を返してください。

準備できない、本人が試せない、結果が不明なら merge に進まない。動作確認の後に push されていれば、`--match-head-commit` を付けた merge を GitHub が拒否する。方式は必ず付ける。`--merge` を使い、依頼や Project の決まりがあれば `--squash` か `--rebase` にする。担当は merge しない(Claude Code の担当では `gh pr merge` を止めてある)。

## 起動

`worker start --context ID --cwd PATH --mode MODE --title 題 --prompt-file - --request-id KEY` の標準入力に依頼を渡す(Codex の親は `--prompt-file -` の代わりに `--prompt '依頼'`)。PATH は Project 内の実パス。
題は、この回の作業を表す短い文(例: `追加依頼の引き継ぎを調べる`)。一覧の行と知らせに出る。`worker send` でも、続きの作業に合わせて `--title` を付ける。無ければ依頼の最初の意味のある行から作る。同じ担当 ID と作業場所を使い、Claude と Codex の会話は試行ごとに新しく始まる。前回の詳細は `worker result DISPATCH_ID --include-prompt` で確かめる。

| mode | できること | 使うとき |
|---|---|---|
| read-only(既定) | ファイルを読む | コードや資料を読むだけの調査 |
| inspect | 読む、Bash(git、テスト) | 履歴や実行結果が要る調査・検証。Claude のみ |
| edit | 読む、Bash、ファイルの変更 | 実装。worktree で動かす。git の本体の checkout では起動せず、同じ checkout で並行して動かせない |
| task | meme-gtd の Task の確認・更新・作成、ファイルを読む、`gh pr view` | ふだんは使わない(Task は親が操作する)。使う製品に meme-gtd の MCP が登録されていないと起動しない |

inspect と edit の Bash は Claude Code の auto mode が1つずつ判定し、危険なものは拒否する。Codex は inspect に対応しない(unsupported)。
Codex Desktop では親の製品が CLI に伝わらない。worker.provider の設定が無ければ --provider codex を渡す。製品をまたいでモデル名を流用しない。
作業は fable や astra にさせない(起動を拒否する)。指定が無ければ、Claude の担当は opus、Codex の担当は gpt-6.2-sol で動く。
応答が途切れたら、同じ内容・同じ KEY でもう一度実行すると同じ試行が返る。worker_id は担当、dispatch_id は1回の試行を指す。

## worktree と取り込み

会話は本体の checkout に置く。相談・調査・検討では worktree を作らない。

ファイルを変えると決まったら、最新の本体のブランチから `git -C リポジトリ worktree add -b 名前 リポジトリ/.claude/worktrees/名前 本体のブランチ` で worktree を作り、edit の担当の `--cwd` に渡す。1つの依頼に1つ。続きの修正も同じ worktree で行う。git 管理外のフォルダでは、そのまま edit を動かす。
実装中の変更を調べる read-only / inspect は、その worktree で動かす。本体で動かすと、変更前のファイルを読む。
worktree でサーバーを起動しない(確認用も、コマンドの直接実行も同じ)。サーバーを使う確認は本体の checkout で行う。

取り込みは1件ずつ行う。2件目は、1件目を取り込んだ後の本体のブランチに合わせてから始める。
合わせ方は、push 前なら rebase、PR を出した後なら `git fetch origin` の後に `git merge origin/本体のブランチ`。push した後の rebase は強制 push が要るので、しない。

1. 担当が worktree で本体のブランチに合わせ、衝突を直して、テスト全体を1回通し、結果を報告する。
2. 親が報告と差分を Note と照らす。差分は `git -C worktree add -A` の後に `git -C worktree diff --cached` で読む(新しいファイルも出る)。確かめ方は verification に従う。
3. ローカルだけで取り込む場合は親が本体で `git merge --ff-only 名前`(main に入るので、説明してから実行し、許可をもらう)。できなければ本体が進んでいるので、1 に戻る。PR の場合は「PR の手順」で取り込む。
4. worktree は片付けない。使ったセッションが全部終わると、裏で自動で消える(担当の終了では消えない)。手で消さず、ユーザに知らせたり頼んだりしない。
   - 未コミット・未追跡の変更と `.env` などの無視ファイルは、保存してから消す。作り直せるもの(`.venv`、`node_modules`、キャッシュ)は保存しない。
   - ブランチと PR は残る。
   - セッションを再開するか、その場所を `--cwd` にした `worker start`、前の担当への `worker send` をすると、同じ場所に変更ごと戻る。`git worktree add` で作り直さない。
   - 引き継ぎ先のセッションと、その場所で開いている会話も、使っているものに数える。プロセスが中を使っているなどで消せなければ、裏でやり直す。

commit、push、PR の作成、merge、本体への取り込み(`git -C 本体 pull --ff-only`)は親が行う。担当は変更を作業ツリーに残して報告する。衝突の修正だけは、担当が commit と push まで行う。skills install は、ユーザの指示や Project の決まりに従う。

## 渡した後

親はユーザと担当の間のハブ。結果を自分でつかみ、Note と照らし、差し戻し・質問への回答・ユーザへの報告まで進める。ユーザに「終わった?」と聞かせない。
ユーザの一覧には、担当の題と状態だけが出る。担当の出力は見えないので、経過や結果を聞かれたら、親が `worker result` などで確かめて答える。

### Claude Code の親

発言を終えて、ユーザと話せる状態に戻る。担当が終わる・質問する・止まると、別の会話からのメッセージ(送り手 `meme-workflow`、本文は `[meme-workflow]` で始まる)が届く。待機中なら届いた時に動き出し、作業中なら区切りで読む。複数が重なれば1通に1行ずつ入る。
届いたら、ユーザの発言を待たずに、書かれた `worker result DISPATCH_ID` を1つずつ実行して報告まで進める。衝突を直した分だけは、ユーザに報告しない(知らせにそう書いてある)。
親が閉じていた間の分は、管理画面から開き直すと届く。送れなかった分は、次の発言のときに hook がまとめて渡す。先に `worker wait` や `worker result` で読んだ分は届かない。
今すぐ結果が要るときだけ `worker wait DISPATCH_ID --timeout 30` で待つ。timed_out なら続いている。モデルを使った定期的な確認はしない。
知らせの宛先は、起動した会話(CLAUDE_CODE_SESSION_ID。Codex では CODEX_SESSION_ID)。応答の parent_session が null なら `--parent-session セッションID` で指定する。
meme-workflow は、親の入力欄や承認の画面に何も書き込まない。

### Codex の親

ユーザの操作なしにターンを始めないように、担当が終わっても Codex の親は起こさない。担当が動いている間はターンを終えず、skill の「Codex の親が待つとき」の手順で `worker wait ID1 ID2 …` を背景の端末で動かして待つ。どれか1つが終わると返る。
ターンを終えた後に終わった分は、ユーザの次の発言のときに hook が1回だけ渡す。先に `worker wait` や `worker result` で読んだ分は渡さない。
`worker wait` の `--timeout` に上限は無く、終わればすぐ返る。1回の `write_stdin` で待てるのは、空の入力で最大 300000 ミリ秒(Codex の既定)。`exec_command` の `yield_time_ms` は最大 30000 なので、長い待ちには使わない。

### 止める・うまくいかないとき

止めるときは `worker stop DISPATCH_ID`。unknown は成功扱いにせず、doctor で確かめ、残った変更は `git status` と差分で確かめる。
authentication の失敗では、応答の hint に従い、認証の設定の修正を製品のサブエージェントに渡す。

## 担当が返すもの

担当には、担当であること、依頼だけを行うこと、道具の使い分け(Claude のみ)、テストの流し方(inspect と edit のみ)、質問と報告の返し方、報告に入れる証拠が自動で前置きされる。
Claude の inspect・edit・task の担当は `report --file -` と `ask --file -`、ほかは最終応答の `{"result":"結論","artifacts":[{"ref":"相対パス","version":"対象版"}]}` か `{"question":"問い"}` で返す。

## 引き継ぎ

「引き継ぎして」「別のセッションにやらせて」と言われたら、担当ではなく新しいセッションに渡す。担当は結果を親が受け取って返す作業、引き継ぎは以後ユーザが新しいセッションと直接話す作業。確認を取らず、指示文をユーザに貼らせない。
対象は直前の話題から決める。1つの依頼につき1セッション。

`session handoff --title 題 --prompt-file - --request-id KEY [--project NAME] [--cwd DIR] [--model MODEL]` の標準入力に指示文を渡す(Codex の親は `--prompt '指示文'`)。省いた Project と場所は、呼んだセッションと同じ。モデルは Project の default_model。`--project` だけを変えても場所は変わらないので、別の Project に渡すときは `--cwd` も付ける。

指示文に書くこと:

- 目的: 何ができれば終わりか。ユーザの言葉があれば、そのまま引用する
- 確かめた事実と再現の仕方: 実行したコマンドと結果、対象の版。未確認のことは未確認と書く
- 場所: ファイルと行
- 直し方の案: 案であることと、選んだ理由
- 守る条件: ユーザの制約、コミットの扱い、並行している作業と触ってはいけない場所
- テスト: 動かすコマンドと、通るべきもの
- 返すもの: ユーザに何を報告するか

引き継ぎ元のセッションと、報告と質問をユーザに直接行うことは、CLI が先頭に付ける。書き足さなくてよい。
応答の state が started なら、何を渡したかを短く伝えて終える。結果は親に戻らず、知らせも届かない。
Project のフォルダのうち、ユーザが Claude Code でまだ信頼していないものは開かずに始め、指示文の先頭にそのことが付く。
timeout はまだ起動の途中。同じ内容・同じ KEY でもう一度実行すると続きを待ち、二つは起動しない。画面がフォルダを信頼するかを聞いているときは、代わりに答えず、ユーザに伝える。launch_failed は message の画面を読み、原因の修正を担当に渡してから新しい KEY で出し直す。
