# 担当に渡す

親が自分で答えるのは、会話・Note・担当の報告にある情報だけで答えられること。ファイルを開くかコマンドを動かす確認は、小さくても担当に渡す。親が実行してよいコマンドは skill の冒頭にある。
1回で終わる短い独立作業は標準サブエージェント、後で同じ担当に続きを頼む作業は Worker を選ぶ。両方に同じ作業を出さない。ユーザに依頼票、工程の選択、コマンドやキー操作、子 Task の作成や巡回を求めない。

依頼には「何を知ると判断が変わるか、なぜ必要か、対象版・範囲と資料、許された変更、いったん止まる条件」を書く。実装では試行錯誤を担当に任せ、親は報告を読む。Worker は孫 Worker を作れない。

テストの流し方(inspect と edit のみ)と、報告に入れる証拠は、自動で前置きされる。依頼には、その作業に固有の証拠だけを書き足す。内容は verification にある。

## Task を伴うとき

親は orchestration の「Task と着手・PR・完了の順序」を先に行う。親が管理する番号、目的、完了条件、PR と今回の段階を、`meme-workflow skills get orchestration --reference task` の手順とともに MCP が使える標準の子一人に渡す。Claude Worker は MCP 禁止、Codex read-only はユーザ設定を読まない。Worker の制限は変えない。
Task 付き edit の `worker start` と `worker send` では、その都度子が再読した next の報告を親が話題に記録し、`--task-next NUMBER --task-report ENTRY_ID` を指定する。記録方法は orchestration の手順 4 に従う。Worker には話題の番号と分担が自動で付く。PR の URL を受け取った時点で外部リンクを子に委任し、再照合後に下の「PR マージ前の確認」に進む。merge 後に必要な反映などの委任と検証も済ませてから、対象 PR 全件の一覧を Task 担当に渡し、全件の merge とリンクを確認して done を再読するよう頼む。完了後に edit を続けない。

## PR マージ前の確認

Task の有無を問わず、PR 作成の担当にはマージせず報告させる。新規・既存 PR の特定と必要な外部リンク確認後、標準の子または Worker に次のように準備を頼む。

> PR【URL・head ブランチと完全な SHA・取り込み先】の作業版を、マージせず本人が手元で試せるようにしてください。許可範囲【…】だけで準備し、無関係な設定や並行中の環境を変更しないこと。本人が使う入口から版と変更動作を確かめ、試せる状態を保ち、場所・開き方・版・具体的な確認箇所と操作・期待動作・実測結果・未確認点を返してください。準備できない場合は理由を返してください。

親は試せる場所と上記の内容を簡潔に示し、質問ツール（なければ会話）で一問ずつ尋ねる。まず本人の動作確認の結果を待つ。準備できない、本人が試せない、結果が不明ならマージ可否に進まない。指摘は差し戻し、更新版を準備・確認して再提示する。

本人がその版で期待どおりの動作を確認した後だけ、PR の完全な URL、head ブランチと完全な SHA、取り込み先のリポジトリと base ブランチ、変更点、検証結果、未確認・残件を短く示し、本人に「この PR のこの版をこの取り込み先にマージしてよいですか？」と尋ねる。動作確認だけ、返答なし、曖昧、別 PR・別版、作成やレビューの依頼、テスト成功だけでは委任しない。

本人の明示承認後だけ、親は別の依頼として「本人の動作確認結果【版・回答】。マージ承認の回答【…】。承認された PR【URL】の【head ブランチ・SHA】を【取り込み先リポジトリ・base ブランチ】にマージしてください。直前に現状と照合し、マージは `gh pr merge URL --match-head-commit 承認済みSHA` で版を固定して行い、`--auto` や版を固定できない方法は使わない。失敗したら固定を外して再試行せず、不明・変更時と同じく停止して親に返してください」と渡す。再開時も両方の回答を対象と照合し、変更時は作業版の準備からやり直す。

子が直前に照合する例。checked は本人が動作を確認し指摘が残っていない対象、approved はその後に本人が明示承認した対象（各段階が済むまで None）、requested は今回の依頼対象、current は子が `gh pr view URL --json url,headRefOid,headRefName,baseRefName,state` 等で取得した現状。完全な URL に取り込み先リポジトリも含む。取得失敗や False ならマージしない。

```python
def matches_approval(checked, approved, requested, current):
    if not checked or not approved or not requested or not current or current.get("state") != "OPEN":
        return False
    for key in ("url", "headRefOid", "headRefName", "baseRefName"):
        value = approved.get(key)
        if not value or value != checked.get(key) or value != requested.get(key) or value != current.get(key):
            return False
    return True
```

True のときだけ、`gh pr merge URL --match-head-commit 承認済みSHA` を実行する。承認済みSHA は approved の headRefOid。照合の後に push されていれば GitHub が拒否する。方式(`--merge` など)は依頼や Project の決まりに従って付ける。

## 起動

`worker start --context ID --cwd PATH --mode MODE --title 題 --prompt-file - --request-id KEY` の標準入力に依頼を渡す。PATH は Project 内の実パス。
題は、この回の作業を表す短い文(例: `再開に使う ID を調べる`)。一覧の行と知らせに出る。`worker send` でも、続きの作業に合わせて `--title` を付ける。無ければ依頼の最初の意味のある行から作る。

| mode | できること | 使うとき |
|---|---|---|
| read-only(既定) | ファイルを読む | コードや資料を読むだけの調査 |
| inspect | 読む、Bash(git、テスト) | 履歴や実行結果が要る調査・検証。Claude のみ |
| edit | 読む、Bash、ファイルの変更 | 実装。worktree で動かす。git の本体の checkout では起動せず、同じ checkout で並行して動かせない |

inspect と edit の Bash は Claude Code の auto mode が1つずつ判定し、危険なものは拒否する。Codex は inspect に対応しない(unsupported)。
Codex Desktop では親の製品が CLI に伝わらない。worker.provider の設定が無ければ --provider codex を渡す。製品をまたいでモデル名を流用しない。
作業は fable や astra にさせない(Worker は起動を拒否する)。Claude の担当は、指定が無ければ opus で動く。標準サブエージェントにも opus などを指定する。
応答が途切れたら、同じ内容・同じ KEY でもう一度実行すると同じ試行が返る。worker_id は担当、dispatch_id は1回の試行を指す。

## worktree と取り込み

会話は本体の checkout に置く。相談・調査・検討では worktree を作らない。

ファイルを変えると決まったら、最新の本体のブランチから `git -C リポジトリ worktree add -b 名前 リポジトリ/.claude/worktrees/名前 本体のブランチ` で worktree を作り、edit の担当の `--cwd` に渡す。1つの依頼に1つ。続きの修正も同じ worktree で行う。git 管理外のフォルダでは、そのまま edit を動かす。
実装中の変更を調べる read-only / inspect は、その worktree で動かす。本体で動かすと、変更前のファイルを読む。

取り込みは1件ずつ行う。2件目は、1件目を取り込んだ後の本体のブランチに rebase してから始める。

並行している worktree どうしの重なりは、edit の担当の `worker result` の `conflicts` に付く(いつでも `meme-workflow conflicts --cwd worktree --json` で確かめ直せる)。知らせるだけで、担当の起動や作業は止めない。

- `conflict` は、コミット済みの内容どうしがマージで衝突する組。`conflict_files` と両側の担当(`a_workers` / `b_workers`)を見て取り込む順を決め、後の側の担当に、先の側を取り込んだ後で rebase して衝突を直すよう頼む。
- `overlap` は、同じファイルを変えている組。`uncommitted_files` が空ならマージは通る。空でなければ、コミットした後に確かめ直す。
- `unknown`(`conflicts` が null のときも)は、判定できない。取り込む前に確かめ直す。
- `same` / `included` は、同じ変更しかない組(確かめるために本体などで同じ版を出しているときなど)。何もしない。
- ユーザは、管理画面の Project の中の `worktrees` の行で、同じ判定と片付けの事前判定を見られる。

1. 担当が worktree で本体のブランチに rebase し、衝突を直して、テスト全体を1回通し、結果を報告する。
2. 親が報告を Note と照らす。確かめ方は verification に従う。`meme-workflow conflicts --cwd worktree --json` に `conflict` が残っていれば、1 に戻す。
3. ローカルだけで取り込む場合は親が本体で `git merge --ff-only 名前`。できなければ本体が進んでいるので、1 に戻る。PR の場合は下記の手順で取り込む。
4. 親が `meme-workflow worktree clean worktree --dry-run --json` で見て、`meme-workflow worktree clean worktree --json` で片付ける。消すのは、取り込み済みで、未保存のファイル・使っているプロセス・server・ほかの担当が無いときだけ。残したものは `reasons` に理由が出る。強制せず、担当の作業なら担当に、利用者のファイルやプロセスならユーザに伝え、直ったら同じコマンドで確かめ直す。同じ worktree で担当を起動している途中なら、片付けは `worker_active` か `busy` で残り、片付けの途中に起動した担当は `invalid`(場所が無い)で起動しない。`busy` は少し待ってやり直す。

commit、取り込み、push、PR、skills install は、ユーザの指示や Project の決まりに従う。
push、PR の作成と merge、skills install は、片付ける前にその worktree の edit の担当に渡す。PR で取り込むときは上の「PR マージ前の確認」を経て、worktree の edit の担当が merge と `git fetch` まで行い、親が本体で `git merge --ff-only origin/本体のブランチ` を実行してから片付ける。

## 渡した後

親はユーザと担当の間のハブ。結果を自分でつかみ、Note と照らし、差し戻し・質問への回答・ユーザへの報告まで進める。ユーザに「終わった?」と聞かせない。
ユーザの一覧には、担当の題と状態だけが出る。担当の出力は見えないので、経過や結果を聞かれたら、親が `worker result` などで確かめて答える。

### Claude Code の親

発言を終えて、ユーザと話せる状態に戻る。担当が終わる・質問する・止まると、別の会話からのメッセージ(送り手 `meme-workflow`、本文は `[meme-workflow]` で始まる)が届く。待機中なら届いた時に動き出し、作業中なら区切りで読む。複数が重なれば1通に1行ずつ入る。
届いたら、ユーザの発言を待たずに、書かれた `worker result DISPATCH_ID` を1つずつ実行して報告まで進める。
親が閉じていた間の分は、管理画面から開き直すと届く。送れなかった分は、次の発言のときに hook がまとめて渡す。先に `worker wait` や `worker result` で読んだ分は届かない。
今すぐ結果が要るときだけ `worker wait DISPATCH_ID --timeout 30` で待つ。timed_out なら続いている。モデルを使った定期的な確認はしない。
知らせの宛先は、起動した会話(CLAUDE_CODE_SESSION_ID。Codex では CODEX_SESSION_ID)。応答の parent_session が null なら `--parent-session セッションID` で指定する。
meme-workflow は、親の入力欄や承認の画面に何も書き込まない。

### Codex の親

知らせは届かない。担当が動いている間はターンを終えず、skill の「Codex の親が待つとき」の手順で `worker wait` を背景の端末で動かして待つ。
`worker wait` の `--timeout` に上限は無く、終わればすぐ返る。1回の `write_stdin` で待てるのは、空の入力で最大 300000 ミリ秒(Codex の既定)。`exec_command` の `yield_time_ms` は最大 30000 なので、長い待ちには使わない。

### 止める・うまくいかないとき

止めるときは `worker stop DISPATCH_ID`。unknown は成功扱いにせず、doctor で確かめ、実際のファイルは inspect の担当に確かめてもらう。失敗の hint が変更の確認を求めるときも同じ。
authentication の失敗では、応答の hint に従い、認証の設定の修正を標準サブエージェントに渡す。

## 担当が返すもの

担当には、担当であること、依頼だけを行うこと、道具の使い分け(Claude のみ)、テストの流し方(inspect と edit のみ)、質問と報告の返し方、報告に入れる証拠が自動で前置きされる。
Bash を使える担当は `report --file -` と `ask --file -`、ほかは最終応答の `{"result":"結論","artifacts":[{"ref":"相対パス","version":"対象版"}]}` か `{"question":"問い"}` で返す。

## 引き継ぎ

「引き継ぎして」「別のセッションにやらせて」と言われたら、担当ではなく新しいセッションに渡す。担当は結果を親が受け取って返す作業、引き継ぎは以後ユーザが新しいセッションと直接話す作業。確認を取らず、指示文をユーザに貼らせない。
対象は直前の話題から決める。1つの依頼につき1セッション。

`session handoff --title 題 --prompt-file - --request-id KEY [--project NAME] [--cwd DIR] [--model MODEL]` の標準入力に指示文を渡す。省いた Project と場所は、呼んだセッションと同じ。モデルは Project の default_model。`--project` だけを変えても場所は変わらないので、別の Project に渡すときは `--cwd` も付ける。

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
