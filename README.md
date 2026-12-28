# meme-workflow

Project と、その中の Claude Code と Codex のセッションを1つの画面で管理する。

- どの Project で、どのセッションが、何をしているかを一覧する。Codex の会話が出る条件は[Codex の会話](#codex-の会話)
- セッションごとの目的を md(Note)に持ち、画面で見て直す
- 選んだセッションの本物の tmux ペインを同じ画面に出し、そのまま入力する
- 裏で動かしておく [server](#server) を登録し、状態と出力を見て、起動・停止・再起動する

端末の窓は1枚にして、セッションの切り替えをこの画面で行う使い方を想定している。tmux セッションは裏側の置き場所で、一覧には出ない。

同じ Project で複数の話題を扱い、親との対話から調査や修正を担当に任せるためのローカル CLI と tmux 管理画面。
ユーザは親セッションとだけ話す。調査・実装・検証は裏の担当が行い、終わると親を起こす。親は作業せず、指示を出し、結果がユーザとのやり取りに沿っているかを確かめる。
話題ごとに発言、仮説、根拠、訂正と試行結果を残す。親が交代しても、必要な記録だけを読み直せる。
Task 指定なしで利用できる。meme-gtd の Task を連携する場合だけ、標準の子が使える meme-gtd MCP が必要。meme-workflow 自身の常駐サービスも要らない(登録した [server](#server) は、tmux の中で動かす)。

## 最初の設定

Python 3.9 以上で、チェックアウトしたディレクトリから実行する。動作時の依存は Python 標準ライブラリだけ。
TUI と独立 Worker には tmux と利用する製品の CLI が必要。各製品の認証と利用権限はその環境のものを使う。

```sh
python3 -m venv .venv
.venv/bin/python -m pip install --upgrade pip
.venv/bin/python -m pip install -e .
# fish でこのターミナルに反映する
source .venv/bin/activate.fish
meme-workflow doctor --json
meme-workflow skills install --agent both --dry-run
meme-workflow skills install --agent both
```

fish の別のターミナルでも使うには、PATH にある `~/.local/bin` に `.venv/bin/meme-workflow` へのリンクを置く。既存のコマンドがある場合は `type -a meme-workflow` で先に確認する。
`.venv/bin/python -m pip list --editable` で参照先がこのチェックアウトになっているか確認できる。
親のシェルからも同じ meme-workflow が PATH 上に見えるようにする。
一方だけなら both を claude または codex に替える。導入先は Claude の `~/.claude/skills/` と Codex の `~/.agents/skills/`。
手編集や同名の別 skill があれば競合箇所を確認する。全体設定や hook は自動変更しない。

### Codex の親に委任手順を読ませる

既存の利用者は先に親と担当が使う meme-workflow CLI をこの版に更新する。上記の editable 導入なら参照先のチェックアウトを更新し、それ以外なら更新版を入れ直す。古い CLI に skill だけを追加しても、新しいオプションは使えない。

CLI と Desktop の両方で、登録 Project での作業依頼を親から子に渡す場合は、上の導入コマンドに `--codex-parent` を付ける。確認だけなら1行目まで。

```sh
meme-workflow skills install --agent both --codex-parent --dry-run
meme-workflow skills install --agent both --codex-parent
```

[Codex が起動時に読む AGENTS.md](https://developers.openai.com/codex/guides/agents-md/)（`$CODEX_HOME/AGENTS.md`、既定は `~/.codex/AGENTS.md`）に[親の入口](meme_workflow/codex_parent.md)を追記する。CLI とアプリで CODEX_HOME が異なるならそれぞれに導入する。既存の本文を残し、再導入時は印の間だけを更新する。管理部分の手編集・重複、Codex フォルダか両ファイルのシンボリックリンク、空でない AGENTS.override.md は競合として止める。config.toml と developer_instructions は変更しない。同名の skill が複数見えても CLI の同梱手順を読む。

導入後に始める新しいセッションで有効になる。管理画面の p・n、通常の CLI 起動、Desktop に共通。開いている会話には注入しない。そのまま続ける場合は親に「最初に `meme-workflow skills get orchestration --current-project` を読んで進めて」と伝える。登録外の場所や担当ではこのコマンドは空を返す。雑談や会話だけで答えられる質問では呼ばない。projects.json が壊れていればエラーで知らせる。登録済みの場所で空なら projects.json と作業ディレクトリ、コマンドが見つからなければ親から見える PATH を確認する。

### プロジェクトを作成する

**メインフォルダを1つ選ぶだけで登録できる。** サブフォルダは任意で、後からいくつでも追加できる。

1. tmux 内で `meme-workflow` を開き、**Shift + n** を押す。小文字の `n` は Claude Code と Codex の起動に使う。
2. カーソルのあるメインフォルダ欄(Primary folder)を `Ctrl-u` で空にして、作業するフォルダを入力する。例えば `~/work/demo` と入力すると、名前(Name)に `demo` が入る。
3. `Enter` でサブフォルダ欄(Additional folders)へ進む。名前を変えるときは `↑`、説明(Description)とモデル(Model)を入れるときは `↓` で移る。
4. サブフォルダの最後の空欄(Add folder)で **Enter** を押して保存する。登録時に Claude Code は起動しない。

コマンドで登録する場合は、メインフォルダに移動して次を実行する。以降は `demo` という名前で登録した例を使う。

```sh
meme-workflow project add "$PWD" --name demo
meme-workflow project current --json
```

### 更新版を既存の管理画面に反映する

管理画面を表示したまま、もう一度 `meme-workflow` を実行する。tmux の `:` からなら次のとおり。

```tmux
run-shell "~/.local/bin/meme-workflow"
```

動いている一覧のコードがいまのソース(パッケージの `*.py`)と違えば、左の一覧だけをその場で新しいコードに入れ替える。同じなら何も入れ替えない。
右側の置き場のペインが無くなっていたときは、ソースが同じでも一覧を入れ替え、置き場を作り直して左右2つに戻す。`meme-workflow reload` でも戻る。
置き場のペインの中身が別のプロセスに替わっていたとき(外からの `tmux respawn-pane` など)も同じように作り直す。替わったプロセスは止めず、ペインごと裏の新しい tmux セッションへ移す。
端末は管理画面に居続け、選んでいた Project と行、右に出しているペインとその中のプロセス、フォーカスはそのまま残る。
保存前のフォーム、番号や y/n を選んでいる途中の操作、NOTE のスクロール位置は引き継がない。フォームは先に保存するか Esc で取り消し、`e` で開いた Note のエディタも先に閉じる。

`meme-workflow reload` は、ソースが同じでも一覧を入れ替える。管理画面を表示していても、別のペインからでも実行できる。
左のペインが管理用の一覧だと確認できないときは入れ替えない。新しいコードの一覧がエラーで落ちたときは、エラーを左のペインに残す。直してからもう一度 `meme-workflow` を実行すると起動し直す。

## 親を開いて一度差し戻す

**Claude Code** では tmux 内で `meme-workflow` を実行し、Project 行で **p** を押す。
親に `Worker の再開方法を調べて。変更はまだしないで` と伝える。親は担当を起動して発言を終え、担当が終わると自分で動き出して結果を確かめ、差し戻しや質問への回答をして、報告する。その間もユーザと話せる。
親を選び直すときも p を使う。CLI では `meme-workflow parent open --project demo`。
別の親を開くときは `--new`、話題を結び付けるときは `--context ID` を付ける。
親は、Project の窓のシェルに `MEME_WORKFLOW_PARENT_ID=… claude --session-id …`(再開時は `--resume …`)を打ち込んで起動する。シェルで `claude` を関数にしていれば、それを通る。Claude Code が終わると、[窓も閉じる](#claude-code-が終わった窓)。

**Codex CLI** を親にするときは、Project の `orchestrator` に `"provider": "codex"` を書いて **p** を押すか、`meme-workflow parent open --project demo --provider codex` を実行する。置き場と記録は Claude Code の親と同じで、違うのは次の点。

- 打ち込む行は `MEME_WORKFLOW_PARENT_ID=… codex -c 'tui.terminal_title=…'`(再開時は `codex resume <ID> -c …`)。`-c` を付けた Codex は共有のデーモンを使わず、窓を閉じると作業も止まる
- 会話の ID は Codex が決めるので、題に出るまでの間、応答の `provider_id` は null になる
- 話題は親の記録にだけ残し、Note は作らない
- `p` は、`orchestrator` の provider の親だけから、最後に選んだものを開く

### 親への指示

Claude Code の親として動く指示は [meme_workflow/parent_guide.md](meme_workflow/parent_guide.md) の1か所に書く。`p`、`n`、`f`、`R`、`r` で開く Claude Code に `--append-system-prompt-file` で渡す。Worker と Codex には渡さない(Codex の親には上記の AGENTS.md を使う)。
再開(`r` と、前の親を開き直す `p`)では、Claude Code が会話の最初に記録したシステムプロンプトを使い続けるので、引数の指示は届かない。その分と、手で起動したセッションには、[hook](#任意の-hook) が1回だけ渡す。

### PR マージ前の確認

Task の有無を問わず、PR 作成とマージは別の依頼にする。新規・既存 PR の特定と必要な Task の外部リンク確認後、親は子にマージせず手元で試せる作業版の準備を頼む。子は無関係な設定や並行中の環境を変更せず、本人が使う入口から対象版と変更動作を確認し、試せる状態を保つ。

親は試せる場所・開き方、版、具体的な確認箇所と操作、期待動作、実測結果、未確認点を短く示し、本人の動作確認の結果を待つ。準備できない、本人が試せない、結果が不明ならマージ可否に進まない。指摘は差し戻し、更新版を準備・確認して再提示する。

本人がその版で期待どおりの動作を確認した後だけ、親は PR の URL、head ブランチと完全な SHA、取り込み先のリポジトリとブランチ、変更点、検証結果、未確認・残件を簡潔に示し、マージしてよいかを尋ねる。動作確認とマージ可否は質問ツール（なければ会話）で PR ごとに一問ずつ尋ねる。

親は本人の明示承認を待つ。動作確認だけ、返答なし、曖昧な返答、別の PR や版への承認、作成やレビューの依頼、テスト成功だけではマージを委任しない。承認後、親が両方の回答と承認対象を明記して子に別途マージを依頼する。子は直前に PR を再取得し、動作確認・承認・依頼の URL・head・取り込み先と一致するか確認する。マージは `gh pr merge URL --match-head-commit 承認済みSHA` で版を固定して行い、`--auto` や版を固定できない方法は使わない。失敗したら固定を外して再試行せず停止する。変更や不明点があれば停止し、更新版では動作確認からやり直す。

この確認は親と子の手順で、CLI は本人の回答を判定しない。両製品の edit Worker には確認手順を自動で前置きする。

### Task を指定した作業

親は依頼・Note・話題の番号を照合し、対象別の完了条件、証拠と残件を記録する。番号だけなら子が本文とコメントを読み、対象が曖昧なら確定まで書き込まない。新しい話題では `context create --project demo --title 題 --task 123` のように指定し、別番号の話題を流用しない。

新しい Task は本人の明示依頼があるときだけ作る。話題の作成で Task は作らない。

1. 親は [Task 手順](skill-guides/task.md) と話題 ID・対象を MCP の使える標準の子一人に渡す。子が着手前に状態を読み、必要なときだけ next にして再読する。
2. 親が子の報告を同じ話題に記録し、Task 付き edit の開始・再開時には `--task-next` と `--task-report` を指定する。CLI は保存した報告を照合する。MCP の照会や報告の真正性の検証は行わない。Task なしの依頼や読み取り専用の Worker にはどちらも不要。
3. 新規・既存の各 PR の完全な URL を子が外部リンクと照合し、未登録分だけ追加して再読する。上記の確認を経た merge、必要な反映などの委任と検証を済ませ、親が対象 PR の全件を子に渡す。子は全件の URL・対象版・head/base・MERGED・日時・リンクを確認したときだけ一度閉じ、done を再読する。親は finish 報告も同じ手順で記録する。部分 merge や担当の終了だけでは閉じない。done 後に edit を続けない。

Task 123 の例。CTX は話題 ID、CHILD は標準の子の ID、REPORT はその子から受け取った JSON（例として `{"contextId":"話題ID","id":123,"phase":"start","before":"open","after":"next","confirmed":true}`）。値は実際の報告を使う。

```sh
printf '%s\n' "$REPORT" | meme-workflow context append "$CTX" --kind verification \
  --speaker task-child --source "$CHILD" --stdin --json
# 応答の data.entry_id を ENTRY に、用意した worktree を TREE に設定
meme-workflow worker start --context "$CTX" --cwd "$TREE" --mode edit --provider codex \
  --task-next 123 --task-report "$ENTRY" --request-id edit-01 --prompt-file - --json <<'EOF'
指定した修正を行い、検証結果を返して。
EOF
```

追加依頼や差し戻しでも毎回、標準の子に start の再読を頼み、上と同じ append で新しい entry_id を取得する。最初の報告は再利用できない。WORKER は上の worker_id、NEW_ENTRY は新しい entry_id。応答が途絶えた同一依頼の照会だけは元のキーと入力をそのまま使う。

```sh
meme-workflow worker send "$WORKER" --task-next 123 --task-report "$NEW_ENTRY" \
  --request-id edit-02 --prompt-file - --json <<'EOF'
先ほどの検証で残った指摘を修正して。
EOF
```

### 担当が終わったとき

親は、ユーザの発言を待たずに担当の結果をつかみ、差し戻し・回答・報告まで進める。meme-workflow は、どの場合も親の入力欄に文字やキーを送らない。

**Claude Code の親**には、担当が完了・質問・失敗・停止・中断したとき、または状態を確認できないとき、別の会話からのメッセージ(送り手は `meme-workflow`)を送る。ユーザの発言としては出ない。

```
[meme-workflow] 担当「再開に使う ID を調べる」が完了しました。次のコマンドを実行して結果を確かめ、ユーザに報告してください: meme-workflow worker result <ID>
```

- 宛先は `worker start` / `worker send` を呼んだ会話。`--parent-session セッションID`、Claude Code が Bash に渡す `CLAUDE_CODE_SESSION_ID`、Codex がコマンドに渡す `CODEX_SESSION_ID`、`CODEX_THREAD_ID` の順に、最初にあったもので決まる。どれも無ければ知らせない(応答の `parent_session` が null になる)
- 送り先は、Claude Code が会話ごとに開いている socket(`~/.claude/sessions/*.json` の `messagingSocketPath`)。会話を開き直すと変わるので、送る直前に引く。この項目の無い版の Claude Code には送れず、次の発言のときに hook が渡す
- 待機中ならすぐ動き出す。作業中や、承認・質問の画面の間も送り、親は区切りで読む。入力途中の文はそのまま残る。続けて終わった分は1通にまとめる
- 送れただけでは伝わったことにしない。親が読むと [hook](#任意の-hook) が動き、伝わったことを記録する。会話記録に受付(`queue-operation` の `enqueue`)があれば、読まれるまで送り直さない。受付が20秒無いときと、読まれる前に会話が閉じたときは送り直す。送るのは、1つの知らせにつき3回まで
- 送れなかった分は、ユーザの次の発言のときに hook が渡す。親が `worker wait` / `worker result` で先に読んだ分は知らせない
- 待つのは、親ごとに1つの裏のプロセス(`python -m meme_workflow.wake`)。モデルを呼ばず、窓も出さない。伝えるものが無くなるか、親がいなくなって60秒たつか、12時間たつと終わる

**Codex の親**には何も送らない。親が、担当の動いている間はターンを終えずに `meme-workflow worker wait` で待ち、完了・質問・失敗を受け取る(手順は skill の「Codex の親が待つとき」)。待っている間も、ユーザの発言に答える。ターンを中断すると、次の発言まで気づかない。

### 別のセッションに引き継ぐ

親に `引き継ぎして` と伝えると、親が指示文を書き、新しいセッションを起動して作業を始めさせる。指示文を貼る操作は要らない。
新しいセッションは担当ではなく、普通のセッション。一覧では親と同じ階層に並び、報告も質問もそこで直接受ける。元の親には結果が戻らず、終わっても知らせない。画面の選択と、いま居るペインは動かない。

親が実行するコマンドは次のとおり。端末からも使える。

```sh
meme-workflow session handoff --title '集計の重複を直す' --request-id fix-01 --prompt-file - --json <<'EOF'
目的: …
EOF
```

```json
{"v": 1, "ok": true, "data": {"session_id": "4b7e…", "title": "集計の重複を直す", "project": "demo", "cwd": "/Users/me/work/demo", "model": null, "pane": "%41", "state": "started", "source_session": "90c1…", "prompt_file": "/Users/me/.local/state/meme-workflow/handoffs/4b7e….md"}}
```

- `--project NAME`、`--cwd DIR`、`--model MODEL` は省ける。Project と場所は呼んだセッションと同じ、モデルは Project の `default_model` になる。応答の `model` は `--model` で指定した値
- 指示文は、引き継ぎ元のセッションと、報告と質問をユーザに直接行うことを先頭に付けて、状態の保存先の `handoffs/<新しいセッション ID>.md` に置く。起動の行に入れるのは、そのファイルを読んで始めるという1行だけ
- 窓は `n` / `f` と同じく `mw-<Project 名>` に作る。Claude Code がセッションとして登録されるまで、最大60秒待つ
- 起動しなければ `launch_failed`。シェルに最後に出ていた画面を message に入れ、残った窓を閉じる。60秒たっても起動の途中なら `timeout` で、窓は残る。同じコマンドをもう一度実行すると続きを待つ
- Project のメインフォルダとサブフォルダのうち、起動する場所の外にあって、Claude Code でまだ信頼していないものは渡さない(渡すと、信頼するかを聞かれて始まらない)。渡さなかったことは指示文の先頭に付く
- 同じ `--request-id` では二つ起動しない。`launch_failed` の後にやり直すときは新しい値にする
- 一覧の題は、Note の `# 目的` ができるまで `--title` の文になる

**Codex Desktop** では入口を導入後、demo の新しいチャットで
`Worker の再開方法を調べて。変更はまだしないで`
と伝える。親は project current、context list、context show で対象を確かめ、会話ごとに話題 ID を保持する。
担当を起動すると、そのチャットが一覧に親として出て、`Enter` で Desktop のそのチャットを開ける。担当が終わっても、Desktop がそのチャットを開いている間は残る([Codex の会話](#codex-の会話))。一覧から Desktop のチャットに文を送る機能はない。tmux が使えないときも照会・記録と、環境で許可された標準サブエージェントを使える。

**どちらも**、結果を読んでから「実行中の追加依頼も同じ担当に確認してもらって」と伝える。
長く参照する調査には独立 Worker を使うよう初回に伝えると、次の手順を試せる。
以下は親が行う操作を手動で追う例。対象リポジトリで実行し、実際に CLI を使用できる製品を指定する。
各 ID は直前の JSON の data から取り出す。Codex CLI で試す場合は `--provider claude` を `--provider codex` に替える。

```sh
field() { python3 -c 'import json,sys; print(json.load(sys.stdin)["data"][sys.argv[1]])' "$1"; }
CTX=$(meme-workflow context create --project demo --title 'Worker の再開' --json | field context_id)
printf '%s\n' '追加依頼で以前の会話をどう再開するか。' |
  meme-workflow context append "$CTX" --kind question --source 'chat:1' --stdin
first=$(printf '%s\n' 'worker send が再開に使う ID を調べ、コードの場所と対象版を添えて説明して。' |
  meme-workflow worker start --context "$CTX" --cwd "$PWD" --provider claude \
    --mode read-only --title '再開に使う ID を調べる' --prompt-file - --request-id check-01 --json)
WORKER=$(printf '%s' "$first" | field worker_id)
D=$(printf '%s' "$first" | field dispatch_id)
meme-workflow worker wait "$D" --timeout 30 --json
meme-workflow worker result "$D" --json
meme-workflow events --context "$CTX" --after 0 --json
```

timed_out が true なら処理は続いている。結果が必要な時点で再び有限時間だけ待つ。
成功または質問待ちになり、内容を確認してから同じ担当に返す。

```sh
D2=$(printf '%s\n' '同じ版で実行中に追加依頼した場合も確認して。未確認点も教えて。' |
  meme-workflow worker send "$WORKER" --title '実行中の追加依頼を調べる' \
    --prompt-file - --request-id check-02 --json | field dispatch_id)
meme-workflow worker wait "$D2" --timeout 30 --json
meme-workflow worker result "$D2" --json
meme-workflow context show "$CTX" --json
meme-workflow events --context "$CTX" --json
```

前の試行は引き続き `worker result "$D"` で読める。結果と対象版を照合し、判断の根拠を context append で記録する。
議論に反映したイベントの最後の番号を N として `meme-workflow events ack --context "$CTX" --through N` で既読にする。
Claude Code の親が閉じている間に終わった分は、管理画面から開き直すと届く。送れなかった分は、次の発言のときに hook が渡す。入力欄や承認の画面への自動入力、定期的なモデル呼び出し、通知を契機にした Task の自動完了は行わない。

## 話題と実行の管理

| 操作（meme-workflow に続ける） | 用途 |
|---|---|
| `project list` / `project show NAME` / `project current` | 設定を確認。親との明示的な対応、次に現在地の最長一致を使う |
| `context list --project NAME` / `context show ID` | 話題を探し、直近の要点と未確認事項を読む。作成時に任意で `--task NUMBER` を指定できる |
| `context history ID --after N --limit 20` | 要約後や省略範囲の原文を連番で追う |
| `context append ID --kind KIND --stdin` | UTF-8 で追記。出所は `--source REF`、訂正は `--supersedes ENTRY_ID` |
| `session list --project NAME` / `session show ID` | 親・担当・従来のセッションを確認 |
| `session handoff --title 題 --prompt-file - --request-id KEY` | 指示文を渡して、新しいセッションを始める |
| `worker list --context ID` / `worker stop DISPATCH_ID` | 担当の確認と試行の停止要求。stopping 中はまだ終了していない |
| `server add` / `list` / `start` / `stop` / `restart` / `logs` / `remove` / `autostart` / `check` | [server](#server) の登録と操作、[確かめている間の印](#確かめている間の-server) |
| `conflicts [--cwd DIR]` | [worktree の競合](#worktree-の競合)を確認 |
| `worktree clean PATH... [--dry-run]` | 取り込み済みの [worktree の片付け](#worktree-の片付け) |
| `report --file -` / `ask --file -` | 実行中の担当から結果・質問を記録。書き込みできない場合は最終応答を使う |
| `skills list` / `skills get orchestration --full` / `skills get orchestration --reference verification` | 導入前でも同梱ガイドを参照 |
| `doctor` | モデルを呼ばずに実行環境、対応機能、保存先を確認 |

記録の種類は observation、hypothesis、decision、feedback、question、verification、summary。
AI が人間の発言を整理した記録には元発言への参照を付ける。
新しいコマンドの `--json` は stdout に v、ok と data または error を持つ JSON を1個返す。成功は 0、入力不正は 2、その他の失敗は 1。
同じ話題で同一依頼を再送するときは同じ request-id を使い、内容を変えるときは新しいキーにする。
実行中の追加依頼は busy。再開に失敗したら前回の結果を参照し、別の会話への引き継ぎを判断する。

| `--mode` | できること | Claude Code の起動 | Codex |
|---|---|---|---|
| `read-only`(既定) | ファイルを読む | `--restricted`、Read / Glob / Grep、`dontAsk` | sandbox `read-only` |
| `inspect` | 読む、Bash(git、テスト) | Read / Glob / Grep / Bash、`auto` | 対応しない(`unsupported`) |
| `edit` | 読む、Bash、ファイルの変更 | 上に Edit / Write を足す、`auto` | sandbox `workspace-write` |

mode を強制できない環境では起動を拒否する。`auto` は Claude Code がコマンドを1つずつ判定する mode で、権限の確認を無効にするものではない。inspect は Edit / Write を持たないが、Bash からの書き込みを OS で止めるものではない。
担当に渡す依頼の先頭には、担当であること、dispatch_id と話題、道具の使い分け(Claude のみ)、テストの流し方(`inspect` と `edit` のみ)、質問と報告の返し方、報告に入れる証拠を付ける。保存する依頼の本文は元のまま。
`edit` は、git の本体の checkout では起動を拒否する。worktree を作って `--cwd` に渡す(エラーにコマンドの形が出る)。前に本体で動かした edit の担当への `worker send` も同じ。git 管理外のフォルダでは、そのまま動く。`read-only` と `inspect` は本体でも動く。
同一 Git 作業ツリーでの並行編集はできない。表示先の変更はアクセス範囲を変えない。
最終応答を構造化する場合の例は `{"result":"確認した内容","artifacts":[{"ref":"meme_workflow/workers.py","version":"v1"}]}`。質問は `{"question":"確認したい点"}`。
succeeded は担当が応答を返したことを示し、正しさは示さない。親は報告を Note と照らし、ユーザとのやり取りに沿っているかを確かめる。技術的な確認は担当が行う。

状態と依頼本文はローカルの `~/.local/state/meme-workflow/` に保存する。
`MEME_WORKFLOW_STATE_DIR` で変更できる。試験用に `MEME_WORKFLOW_CLAUDE_HOME` を指定すると既定の状態保存先もその配下になる。
tmux と親から同じ環境を使うこと。依頼や結果には機微な情報が含まれうるため、状態領域や Note を公開しない。

### worktree の競合

`conflicts` は、登録した Project のリポジトリごとに worktree を2つずつ比べ、同じファイルを変更している組だけを出す。本体の checkout も比べる。
知らせるだけで、担当の起動や作業は止めない。関係の無い worktree や、同じファイルの別の場所を変える worktree は、そのまま並行して進められる。

```sh
meme-workflow conflicts --json
meme-workflow conflicts --cwd .claude/worktrees/fix --json      # その worktree を含む組だけ
```

| `status` | 意味 |
|---|---|
| `overlap` | 同じファイル(`files`)を変更している。コミット済みの内容どうしは、マージしても衝突しない。未コミットと未追跡の内容は、マージを試せないので、同じファイルかどうかだけを見る。そのファイルは `uncommitted_files` に出る(空なら、全部マージを試して通った) |
| `conflict` | コミット済みの内容どうしをマージすると衝突する。衝突するファイルは `conflict_files` |
| `unknown` | 変更かマージの結果を読めず、判定できない |
| `same` | 同じ commit で、どちらにも重なるファイルの未コミットの変更が無い。同じ変更しかないので、調整することは無い(例えば、確かめるために本体で担当のブランチと同じ版を出しているとき) |
| `included` | 片方の commit が、もう一方に入っている(`included_in` が入っている側)。ほかは `same` と同じ |

`same` と `included` は、重なるファイルに未コミットか未追跡の変更が片方にでもあれば使わず、`overlap` などで判定する。

ほかの項目は、両側のブランチ(`a_branch` / `b_branch`)と、そこで動いた担当(`a_workers` / `b_workers`。`worker_id`、`dispatch_id`、`title`、`state`、`parent_session`)。担当は、ファイルを変える担当(edit)と、いま動いている担当を、新しい順に出す。
変更は、既定のブランチ(`origin/HEAD`、無ければ main / master / trunk / develop、どれも無ければ本体に出ているブランチ)から分かれた後のもの。改名は、元の名前と新しい名前の両方に数える。
マージは `git merge-tree`(git 2.38 以上)で試し、作業ツリー、index、ブランチは変えない。衝突には、片方だけが取り込み済みの、既定のブランチの変更によるものも含む。

親が早めに気づけるよう、edit の担当の `worker result` には、その担当の worktree を含む組が `conflicts` に付く(重なりが無ければ空、判定できなければ null)。親は、結果を読むたびにこれを見て、取り込む順を決め、後の側の担当に rebase を頼む。取り込む前には `conflicts --cwd` で確かめ直す(手順は skill の「ファイルを変えるとき」)。

一覧(管理画面)でも、コマンドを使わずに見られる([worktrees の行](#worktrees-の行))。

### worktree の片付け

`worktree clean` は、取り込み済みの作業用 worktree とそのブランチを、安全なときだけ消す。対象は名前で渡したものだけ。まとめて探して消すことはしない。

```sh
meme-workflow worktree clean .claude/worktrees/fix --dry-run --json      # 消せるか、なぜ残すかを見る
meme-workflow worktree clean .claude/worktrees/fix --json                # 消す
```

```json
{"v": 1, "ok": true, "data": {"dry_run": false, "worktrees": [{"path": "/Users/me/work/demo/.claude/worktrees/fix", "repo": "/Users/me/work/demo", "branch": "fix", "head": "5602a5f…", "removable": true, "reasons": [], "removed": true, "branch_removed": true}]}}
```

次のどれかに当たれば消さずに残し、`reasons` に `code`、`detail`、あれば `items`(ファイル、プロセス、server など)を出す。直したら、同じコマンドで確かめ直す。

| `code` | 残す理由 |
|---|---|
| `main_checkout` / `not_top` / `not_git` / `missing` | 本体の checkout、worktree の下のフォルダ、git 管理外、フォルダが無い |
| `outside_projects` | 登録した Project のリポジトリではない |
| `not_worker_worktree` | meme-workflow の edit の担当が動いていない(利用者が自分で作った worktree) |
| `history_mismatch` | そのパスで edit の担当が動いた記録はあるが、いまの worktree のものではない。同じパスに作り直した worktree、別のブランチに切り替えた worktree、この版より前の記録だけのもの。担当は、起動したときの worktree の印(ブランチと、git の側の置き場 `.git/worktrees/名前` のフォルダそのもの)を残し、それが合うときだけ担当の worktree とみなす |
| `other_parent` | ほかの親のセッションの担当が動いた(親から実行したとき。端末から実行したときは見ない) |
| `worker_active` | 担当がいま動いているか、質問で止まっている。状態の分からない担当も含む |
| `locked` / `git_operation` | `git worktree lock` されている、merge や rebase などの途中 |
| `detached` / `protected_branch` | ブランチが無い、既定のブランチか本体に出ているブランチ |
| `no_commits_yet` | 作ってから一度も commit していない。これから作業を始めるところかもしれない |
| `not_merged` | 既定のブランチ(手元のもの)に入っていない commit がある |
| `uncommitted` / `untracked` / `ignored_files` | 未コミット、未追跡、ignored のファイルがある。ignored は名前だけで決めず、中身まで見て作り直せると分かるものだけを消してよいものとして扱う: `.pyc` / `.pyo` だけの `__pycache__`、`pyvenv.cfg` があり venv の決まったものだけの `.venv` / `venv`、`CACHEDIR.TAG` のある `.pytest_cache` / `.mypy_cache` / `.ruff_cache`、`PKG-INFO` などだけの `*.egg-info`、隣に `package.json` があり中がパッケージのフォルダ(と `.bin` などの決まったもの)だけの `node_modules`、`.DS_Store`。リンクと、ほかのもの(`.env`、`*.log` など)は残す |
| `server` | 登録した server がこの中で動く(止まっていても) |
| `in_use` | ほかのプロセスが、この中を作業フォルダにしているか、中のファイルを開いている(端末、エディタ、Claude Code、server など。`lsof` で調べる) |
| `unknown` | 確かめられない(git、DB、tmux、lsof が読めない) |

- 消す直前に、もう一度全部を確かめる。見たときから HEAD が変わっていれば `changed` で残す
- 消すのは `git worktree remove` と `git branch -d` だけ。強制(`--force`、`-D`)はしない。git が断れば、その文を `git_refused` / `branch_kept` で返す
- worktree を消した後、ブランチがもう取り込み済みでなければ、ブランチは残す(`branch_kept`)
- 同時に動く片付けは1つだけ
- 担当の起動・再開(`worker start` / `worker send`)とは、worktree ごとのロックで互いに守る。担当は、場所を確かめ直してから起動を予約する(`starting` で記録する)までロックを持ち、片付けは、確かめ直してから worktree とブランチを消し終えるまでロックを持つ。担当が先なら、片付けは予約を見て `worker_active` で残す。片付けが先なら、担当はロックが外れた後で場所が無いと分かり、起動しない(`invalid`)。60秒待ってもロックが取れなければ、どちらも `busy`(やり直せる)
- ロックは worktree ごとなので、別の worktree の担当の起動と片付けは待たずに並行して進む。取る順は「片付け全体 → worktree → DB」だけで、担当は worktree のロックの後に DB を使うので、待ち合いの輪はできない

### いまできていないこと(worktree)

- squash で取り込んだ PR のブランチは、既定のブランチに commit が入らないので `not_merged` で残る。手で確かめて消す
- `no_commits_yet` は、ブランチの reflog で見る。reflog が消えた古いブランチも残す
- meme-workflow を通らないもの(利用者の端末、エディタ、外のプロセス、手で打った git)は、ロックを取らない。確かめ直してから消し終えるまでの間に、その中で始めたものは防げない(git が断れば `git_refused` で残す)
- 担当の起動の予約が30秒たっても起動しないと、予約は `interrupted` になり、片付けを止めなくなる
- この版より前に動いた担当の記録には worktree の印が無いので、その worktree は `history_mismatch` で残る。手で確かめて消す
- `node_modules` の中のパッケージを手で直したもの(patch-package を使わない直し)は見分けられない
- `lsof` が、ほかのユーザのプロセスや、名前に特殊な文字を含むパスを読めないことがある
- 一覧の worktrees の行は、調べた時点の結果。変わってから出るまで最大60秒かかる(`r` ですぐ調べ直す)。片付けの事前判定は、その行を選んだ Project だけ調べる

## 画面

左の一覧には、Project ごとにセッションと未処理イベント数が出る。親として開いたセッションには `Parent` が付く。
セッションの下には、そのセッションがいま任せている担当が、枝・題・状態だけで並ぶ。独立 Worker も標準サブエージェントも同じ形で出る。

```
オーケストレーションを直す    実装  F:309k  waiting   8s
├ 通しテスト3本の実行                          succeeded
├ 担当の画面を読めるようにする                   running
└ Orca の実装の調査                              running
```

- 担当の行は、親が何を任せているかを見せるだけで、選べない。右のペインにも出ない。担当の出力を見たいときは、親に聞くか `meme-workflow worker result DISPATCH_ID` を使う。追加の依頼も親に伝える
- 担当は、起動方法に関係なく、セッションの下に同じ字下げの1階層で並ぶ。担当がさらに使ったサブエージェントは出ない(`h` や `meme-workflow list` でも同じ)
- 起動した親がその Project の一覧に居ない Worker は、枝を付けずに出る
- Worker の題は `worker start` / `worker send` の `--title`。無ければ、依頼の最初の意味のある行(先頭の「目的:」は除く)から作る。send で続きを頼むと新しい題に変わる。題を保存していない古い試行は、話題の題で出る
- 終わった担当(Worker は succeeded / failed / cancelled / interrupted、サブエージェントは done)は、既定では出ない。`h` ですべて出す
- Worker の会話は、普通のセッションとしては一覧に出ない

一覧を見るだけでは既読にならない。右ペインから一覧に戻るには Ctrl-q を使う。

`meme-workflow` を実行すると、`meme-workflow` という名前の管理用の tmux セッションへ移る(無ければ作る)。中は左右2つのペイン。右の会話の[隣にペインを開く](#会話の隣にペインを開く)こともできる。

```
┌ LIST / NOTE ────────────┬ SESSION  C-j/C-k: …  back to list: C-q ┐
│ hr-data-analytics  idle │ ❯                                      │
│   [lookml] 集計を直す   │                                        │
│   PR を出す        実装 │                                        │
│   古い作業        ended │                                        │
│ meme-workflow      busy │                                        │
│   管理画面を作る   修正 │                                        │
│─ NOTE  #1067  実装 ─────│                                        │
│ # 目的                  │                                        │
│ 集計を直す              │                                        │
│ # いまの状況            │                                        │
│ ...                     │                                        │
│                         │                                        │
│ SESSIONS  hr-data-ana…  │                                        │
│ j/k: move  Enter/i: …   │                                        │
└─────────────────────────┴────────────────────────────────────────┘
```

| 場所 | 内容 |
|---|---|
| LIST(左の上) | Project と、その下の Claude Code セッション(稼働中と終了済み)と [Codex の会話](#codex-の会話)、そのセッションが任せている担当 |
| NOTE(左の下) | SESSIONS と INPUT では、選んだ行の Claude Code セッションの Note。区切り線に Task 番号とステータス、幅に余りがあれば触っている worktree(`wt:名前`)と本体モデル・コンテキスト量(`fable 214k`)、その下に本文(冒頭の `---` の項目は除く)。PROJECTS では、選んでいる Project の設定(区切り線は `─ PROJECT`) |
| 左の一番下 | 知らせ、いま操作している階層、その階層で使えるキー |
| SESSION(右) | 選んだ行の本物の tmux ペイン。写しではなく、元の場所から借りてきたペインそのもの。画面の上から下まで使う |

LIST と NOTE は1つのプログラムが同じペインに描いている。NOTE と SESSION は、どちらも一覧で選んでいる行のものが出る。

大きさは画面から決まる。

- 左のペインの幅は画面の4分の1(44〜72桁)。残りが SESSION。画面の幅が変わると合わせ直す
- 左のペインの中は、一番下の案内を除いた行を LIST 45% : 区切り線 1 行 : NOTE 55% に分ける

NOTE に出るもの:

| 選んだ行 | NOTE |
|---|---|
| Note のある Claude Code セッション | Note の本文。`#` で始まる行は太字。収まらないときは区切り線の右端に行の位置(`1-25/48`) |
| Note の無い Claude Code セッション | `No note yet. Press e to create and edit it.` |
| Codex の会話と、Claude Code の無いペイン(シェルなど) | `No Claude Code session`。同じ Project の別のセッションの Note は出さない |
| 行の無い Project | `No sessions here. Press n to start Claude Code or Codex.` |
| [worktrees の行](#worktrees-の行) | その Project の worktree の重なり・衝突と、片付けの事前判定(区切り線は `─ WORKTREES`) |

### 一覧に出るもの

- 第1階層は Project(`projects.json` に書いたもの)。行の右端に、稼働中のセッションの要約(返事待ちが一番長いものの `idle`、無ければ `busy`、それも無ければ `waiting` と経過。ほかにもあれば `+N`)が出る。Worker の会話は、稼働中のセッションが無いときだけ数える
- 第2階層は、その Project に入る Claude Code セッション。行には、目的(Note の `# 目的` の最初の行。無ければ Claude Code が付けた名前)、`status`、稼働(`busy` / `idle` / `waiting` / `ended`)、その状態になってからの時間が出る
- `waiting`(水色)は、発言を終えたセッションが起動した Worker(starting / running / stopping)かサブエージェント(`running`)が動いていること。どちらも終わると `idle`(黄色)に戻る。承認や質問の画面で止まっているときは `idle` のまま
- メインフォルダの下の階層で動いているセッションは、行の先頭に `[client]` のように相対パスが付く
- 稼働中のセッションは、行の右端(稼働の左)に、本体モデルの頭文字とコンテキスト量が `F:214k` / `O:136k` のように出る。幅が足りなければ量だけ(`214k`)。量が分からないときは出ない
- コンテキスト量は、次のどちらかのときに赤で出る
  - `idle` が1時間以上続いていて、10万トークン以上(プロンプトキャッシュが切れていて、このまま発言すると大きな `cache_write` が起きる。`R` で入れ替える目安)
  - 20万トークン以上(稼働に関係なく)
- worktree(`<リポジトリ>/.claude/worktrees/<名前>`)を触っているセッションは、題名の後ろに `[wt:名前]` が付く。別のリポジトリの worktree なら `[wt:リポジトリ名/名前]`
- どの Project にも入らないセッションは `(other)` にまとまる
- 終了して Note だけ残ったセッションも、その cwd の Project の下に出る。既定では Project ごとに直近3件。`h` ですべて出す
- 登録した [server](#server) は、会話とは分けて、一覧の最後の `(servers)` にまとまる
- Claude Code の無いペイン(登録していない開発サーバーなど、コマンドが動いているもの)は、既定では出ない。`a` で出す。何も動いていないシェルと、登録した server のペインは、`a` でも出ない
- この画面で `n` で作った窓は、Claude Code が起動する前でも、起動に失敗したときも出る
- 会話の隣に開いたペインは、中で何が動いていても出ない
- 管理用の tmux セッション自身は出ない
- worktree のある Project には、中の最後に [worktrees の行](#worktrees-の行)が出る

### worktrees の行

Project のリポジトリに worktree があれば、その Project の中の最後に `worktrees (数)` の行が出る。数は本体を除いた worktree の数。コマンド([`conflicts`](#worktree-の競合) と [`worktree clean --dry-run`](#worktree-の片付け))と同じ判定を使い、読むだけで何も消さない。

```
 alpha                    2 conflict idle  20815d
   目的A                 #1067 実装  idle  20815d
   worktrees (4)                       2 conflict
```

- 行の右端は、`N conflict`(警告色)、無ければ `N unknown`、`N overlap`、どれも無ければ `no conflict`。調べられなかったときは `error`
- 衝突(`conflict`)か判定できない組(`unknown`)があるときは、Project の行の右端の先頭にも数が出る。閉じた Project の行でも気付ける。幅が足りないときは、こちらを残す
- 同じ変更しかない組(`same` / `included`)は、どの数にも入れない
- PROJECTS の階層の NOTE には `worktrees: 4 (2 conflict, 3 overlap, 1 same)` のような1行が出る。まだ調べていない間は `worktrees: checking…`、調べられなかったときは `worktrees: could not check (理由)`、worktree が無ければ `worktrees: none`、git 管理外なら `worktrees: not a git repository`
- まだ調べていない間と、worktree が無い Project には、行は出ない(並びを変えない)。調べられなかったときは出る

行を選ぶと、NOTE(区切り線は `─ WORKTREES`)に次が出る。右には何も出さない。

```
 conflicts checked 0s ago, clean checked 0s ago
 # Conflicts and overlaps
 ! conflict: wt:fix (fix) <-> wt:other (other)
     conflicts in: f.txt
     same files: f.txt
     wt:fix: "job fix" succeeded
     wt:other: no worker
 ~ overlap: wt:draft (draft) <-> wt:fix (fix)
     same files: f.txt
     not committed yet: f.txt
 = same: wt:fix (fix) <-> wt:verify (verify/fix)
     only the same changes (same commit). Nothing to adjust
 # Worktrees (worktree clean --dry-run)
 wt:fix (fix)
     ~/repo-a/.claude/worktrees/fix
     workers: "job fix" succeeded
     clean: kept
       not_merged: The branch has commits that are not in main
       untracked: There are untracked files
         notes.txt
     server alpha/web: running; checking: worker A
```

- 組は、衝突(`!`)、判定できない(`?`)、重なり(`~`)、同じ変更だけ(`=`)の順。両側の worktree とブランチ(本体は `main checkout`)、同じファイル、衝突するファイル、未コミットのファイル、そこで動いた担当
- worktree ごとに、パス(長ければ末尾を残す)、担当、片付けの事前判定(`can be removed` か `kept` と[残す理由](#worktree-の片付け)の `code`・文・ファイルなど)、中で動く server と、[確かめている](#確かめている間の-server)人
- 長い行は語の切れ目で折り返し、続きは字下げする

調べ方:

- 重い判定(git、DB、lsof)は、描くたびには行わない。裏で1つずつ行い、結果を覚えておいて描く。一覧の操作は待たせない
- 重なり・衝突は、Project ごとに60秒に1回(同時に2つまで)。片付けの事前判定と server は、worktrees の行を選んでいる Project だけ、60秒に1回か `r` を押したとき。`lsof` は、worktree ごとではなく1回の判定につき1回だけ走らせる(`worktree clean` で消すときは、毎回読み直す)
- 先頭の行に、それぞれ何秒前に調べたかが出る。調べている間は `Checking…`。調べ直しに失敗したときは、前の結果を出したまま `Could not check: 理由` が出る

| worktrees の行でのキー | 動き |
|---|---|
| `r` | いま調べ直す(片付けの事前判定も) |
| `J` / `K`、`Ctrl-d` / `Ctrl-u` | NOTE を送る / 戻す |
| `q` | PROJECTS へ戻る |
| `x` / `e` / `f` / `m` / `o` / `R` | 使えない(`Not available on worktrees`)。消すときは `meme-workflow worktree clean` を使う |
| `Enter` / `i` | 何もしない(NOTE に出ていることを知らせる) |

### Codex の会話

次の Codex の会話が、Claude Code のセッションと同じ階層に出る。行の右端の、モデルとコンテキスト量の場所に `Codex` と出る。

```
Fix the build         Codex  waiting   8s
└ 再開に使う ID を調べる           running
```

| 出るもの | 条件 | 出る場所 |
|---|---|---|
| tmux のペインで動いている Codex CLI の会話 | ペインの題に会話の ID が出ているか、題の `会話の名前 \| フォルダ` から1つに決まる | 会話の cwd の Project |
| 担当を起動した会話(CLI と Desktop) | その担当が一覧に出ているか、会話がまだ開いている。閉じた会話は `h` のときだけ | 担当のある Project ごとに1行。その下に担当が並ぶ |

担当がすべて終わっても、会話が開いている間は、親の行が残る。開いているのは、ペインがあるか、会話のロック(`~/.codex/thread-writer-locks/<ID>.lock`)を Codex のアプリ、CLI、共有のデーモンのどれかが開いているとき。

それ以外の過去の会話と、自動審査などの子の会話は出ない。前面で動いているコマンドが `codex` でないペインも、Codex の会話としては出さない。

ふつうに `codex` と打って起動した会話は、題に ID が出ないので、次のすべてに合う会話が1つだけのときに出る。決まらなければ、`a` で出る「ただのペイン」のまま。

- 題に出ている名前と、ペインの作業ディレクトリが合う
- 会話のロックを、そのペインの Codex か、共有のデーモンが開いている
- 同じ会話を、別のペインでも開いていない

最初の発言をするまでと `/new` の直後は、題に名前が無いので出ない。

次の設定で起動すると、題に ID が出て、最初の発言の前から必ず出る。`n`、`r`、`p` で起動する Codex には、これが付く。

```sh
codex -c 'tui.terminal_title=["thread-id","run-state","activity"]'
```

- 状態は題から読む。`Ready` は `idle`、`Working` は `busy`、承認待ち(`Action Required`)は Claude Code と同じく `idle`。Codex が作業を止めずに質問を出したときも同じ題になるが、その発言が続いている間は、返事をするまで `busy`(この間に承認待ちで止まっても、記録から区別できないので `busy` のまま)。既定の題では、先頭のスピナーが `busy`。題に状態が無いときとペインの無い会話では、最新の発言が終わっているかで決める。ペインの無い CLI の会話を発言の途中で強制終了すると、`busy` のまま残る
- 発言を終えていて、起動した Worker かサブエージェントが動いていれば `waiting`
- Codex のサブエージェント(`spawn_agent`)も、Claude Code のものと同じく、会話の行の下に枝・題・状態で出る。動いている間は `running`。終わったもの(`done`)は `h` のときだけ出る。サブエージェントがさらに起動したものは出ない。題は Codex が付けた名前(`/root/preflight` なら `preflight`)
- `Enter` / `i` は、ペインがあれば右に出して中に入る。ペインの無い Desktop の会話は、Codex のアプリでその会話を開く(`codex://threads/<ID>`)。ペインの無い CLI の会話(閉じたもの、tmux の外で動いているもの、ペインが1つに決まらないもの)は、`This session is not in a tmux pane` と出る。閉じたものは、`r` で再開してから開く
- Codex のアプリが開いている会話(ロックをアプリが持っているもの)は、CLI で始めたものも、ペインがあるものも、`Enter` / `i` と `r` でアプリの側を開く。その間は、CLI で開いても読むだけになるため。アプリが持っているかは5秒に1回までしか調べないので、開いた直後と閉じた直後は、前の動きになることがある
- `x` は、ペインで動いている Codex CLI を終わらせる。ふつうに `codex` で起動した会話は共有のデーモンが持つので、作業中なら画面を閉じた後も続く。`r` は、ペインの無い CLI の会話を、元の作業ディレクトリの窓で `codex resume <ID>` に上の `-c` を付けて再開する。共有のデーモンがまだ持っている会話は、`-c` を付けると読むだけになるので、付けずに再開する。窓の置き場と、終わった窓の片付けは [Claude Code と同じ](#claude-code-が終わった窓)。Desktop で始めた会話では、`x` は使えず、`r` はアプリが開いている間だけ使える
- 担当を起動したことのない会話の行は、閉じると消える。`h` でも出ない
- `e` / `f` / `R` / `m` は、Codex の会話では使えない
- Codex が終わってもペインが残っていれば、会話の隣に開いたペインは閉じない
- 会話の名前と最新の発言は Codex の DB から読む。Codex の内部の形式なので、版が変わって読めなくなると Codex の会話だけが出なくなる

## Project

1つのプロジェクトに、作業の中心となるメインフォルダを1つ登録する。メインフォルダ内のファイルは、それだけでプロジェクトに含まれる。

例えば `~/work/demo` で作業し、必要に応じてその中の `client` と別のリポジトリ `~/work/shared` も使う場合は、次のように登録できる。

```text
demo
  メインフォルダ       ~/work/demo
  サブフォルダ 1       client
  サブフォルダ 2       ~/work/shared
```

- **メインだけで使う**　サブフォルダを空のまま保存する。`n` では `~/work/demo` で起動する。
- **起動場所を増やす**　サブフォルダに `client` を追加する。`n` で `~/work/demo` と `~/work/demo/client` から選べる。
- **別のフォルダも一緒に使う**　サブフォルダに `~/work/shared` を追加する。このフォルダも同じプロジェクトで管理し、Claude Code には `--add-dir` で渡す。メインの外にあるフォルダは起動場所の選択肢には入らない。

### 画面から追加・編集する

プロジェクト行に移動すると、メインフォルダと登録済みの各サブフォルダが表示される。収まらないときは `J` / `K` でスクロールする。`e` で編集、`Shift + n` で新規作成を開く。

| 項目 | 入力する内容 |
|---|---|
| Name(プロジェクト名) | 作成時はメインフォルダ名を自動入力。別の名前にする場合は `Ctrl-u` で消してから入力する |
| Primary folder(メインフォルダ) | 必須。実在するフォルダを1つ指定する。作成時はこの欄から始まる。`(other)` から追加するときは、選択中のセッションの作業場所が初期値になることがある |
| Additional folders(サブフォルダ) | 任意。1行に1つ。最後の空欄に入力すると、その下に次の空欄ができる |
| Description(説明) | 任意。プロジェクトの用途など |
| Model(モデル) | 任意。小文字の `n` で起動する Claude Code に使用する |

`Tab` でフォルダ名を補完する。メインフォルダでは `/` や `~` で始まらない入力をホームから探す。サブフォルダでは同じ入力をメインフォルダから探す。候補が複数なら共通部分まで補い、候補を表示する。

`↑` と `↓` で項目を移動し、`Backspace` で1文字、`Ctrl-u` で欄全体を消す。サブフォルダを外すにはその行を空にする。サブフォルダの最後の空欄で `Enter` を押すと保存し、`Esc` で変更を取り消す。説明とモデルへは、その空欄から `↓` で移る。モデルで `Enter` を押すと、保存できる空欄に戻る。

既に登録されたメインフォルダや名前、存在しないフォルダは保存できない。名前を変えると Note の `project:` も更新される。設定ファイルに追加したほかの項目は維持される。

### 設定ファイル

Project は `projects.json` に書く。

| 場所 | 条件 |
|---|---|
| `~/.config/meme-workflow/projects.json` | 通常 |
| `$MEME_WORKFLOW_CLAUDE_HOME/projects.json` | 環境変数 `MEME_WORKFLOW_CLAUDE_HOME` があるとき(試験用) |

```json
{
  "version": 1,
  "projects": [
    {
      "name": "demo",
      "root": "~/work/demo",
      "subdirs": ["client", "~/work/shared"],
      "default_model": "fable"
    }
  ]
}
```

| 項目 | 内容 |
|---|---|
| `name` | 一覧に出す名前。無ければ `root` のディレクトリ名 |
| `root` | メインフォルダ（必須、1つ）。`~` を展開し、シンボリックリンクを解決して比べる |
| `description` | Project の説明。PROJECTS の階層で、フォルダ一覧の下に出る。無くてもよい |
| `subdirs` | サブフォルダの一覧（任意、複数可）。省略または `[]` ならメインのみ |
| `default_model` | `n` で Claude Code を起動するときに `--model` に渡す。無ければ付けない。`f` / `R` では、モデルの選択の `[1] default` になる |
| `orchestrator` | 親の provider（既定 claude）と任意の model。provider が codex なら、`p` は Codex CLI を起動し、`n` の問いの既定は Codex になる。どちらもこの model を `--model` に渡す（`default_model` は使わない） |
| `servers` | 登録した [server](#server) の並び。`server add` が書く。`id` は、動いているものとの対応に使うので変えない(手で足すときは書かなくてよい)。`port`(1〜65535 の整数、無くてもよい)は、一覧に出すポート番号 |
| `worker` | 担当の provider（既定は親と同じ）、model、command_prefix。一番上の階層(`projects` と同じ並び)に書くと、すべての Project の既定になる。同時に動かす数の `max_parallel` は、一番上の階層だけに書ける(下を参照)。model に fable と astra は使えない(起動を拒否する)。Claude の担当は、指定が無ければ opus |

例えば Project 内に `"worker": {"provider":"codex"}` を追加できる。担当の起動時は `--provider`、`--model` で指定できる。

1つの親セッションが同時に動かせる担当は5つまで。別の親の担当は数えず、同じ親の担当は別の Project で動いていても数える。超える `worker start` / `worker send` は busy で断る。`parent_session` が null になる起動は、親が分からないので数えず、断らない。
数を変えるときは、一番上の階層の `worker` に `max_parallel`(1以上の整数)を書く。Project の `worker` に書いても使わない。

```json
{
  "version": 1,
  "worker": { "max_parallel": 8 },
  "projects": []
}
```

担当は利用者のシェルを通らないので、シェルで `claude` を関数にして認証用のコマンドを付けていても、担当には付かない。同じものを `command_prefix` に、製品ごとに書く。秘密の値そのものは書かない。

```json
{
  "version": 1,
  "worker": { "command_prefix": { "claude": ["my-auth-wrapper", "exec", "--"] } },
  "projects": []
}
```

### Project の範囲

メインフォルダと、そこに含まれないサブフォルダが対象になる。`n` と `r` では、起動場所を含まない対象フォルダを Claude Code に `--add-dir` で渡す。

- セッションは cwd で振り分ける。cwd が範囲のどれかと同じか、その下にある Project のうち、一致したディレクトリが一番長いものに入る(入れ子の Project では内側が勝つ。同じ長さなら `projects.json` で先に書いたほう)
- メインフォルダの外で動いているセッションは、行の先頭に `[shared]` のようにそのディレクトリ名が付く
- cwd は、稼働中なら `~/.claude/sessions/*.json` の `cwd`、終了済みなら Note の冒頭の `cwd:`、それも無ければ会話記録(`~/.claude/projects/*/<セッション ID>.jsonl`)から取る
- ファイルが無ければ Project は空で、すべて `(other)` に入る
- JSON として読めないとき、`root` が存在しないとき、名前が重なるときは、画面の下に警告を出して動き続ける(読めないときは Project を空として扱う)
- 一覧は動いている間もファイルを読み直す。書き換えると1秒ほどで反映される

`project add` で指定できるのはメインフォルダと名前。説明、モデル、サブフォルダは画面の `e` から、または設定ファイルで追加できる。

## server

裏で動かしておくもの(開発サーバーなど)を「名前、Project、起動コマンド」の組で登録する。登録は `projects.json` に残り、止めても、マシンを再起動しても消えない。

```sh
meme-workflow server add mcp --project demo --port 3100 -- env API_URL=http://127.0.0.1:3000 node packages/mcp/dist/index.js
meme-workflow server start demo/mcp
```

- `--` の後が起動コマンド。プログラムと引数として、そのまま渡す。パイプや `&&` を使うときは `-- sh -c '…'` にする
- 動かすフォルダは Project のメインフォルダ。別の場所なら `--cwd DIR` を付ける
- `--port N` は、一覧に出すポート番号(任意)。表示するだけで、コマンドには渡さず、実際に待ち受けているかも調べない。登録した後に足すか直すときは、`projects.json` のその server に `"port": 3100` のように書く
- 普段の端末と同じく、利用者の既定のシェルが設定を読んでから、コマンドを動かす
- 登録しただけでは起動しない

一覧では、最後の `(servers)` にまとまる。見出しの右には、止まっている数が出る。

```
 (servers)                            1 stopped
   demo/api                  :3000  running  1d
   demo/mcp         :3100  stopped (exit 1)  2m
   demo/job                         running 15h
```

- 状態の左の `:3000` は、登録した `port`。止まっていても出る。登録に無ければ出ない。幅が足りないときは省く
- 状態は `running`、`stopping`(止めるか起動し直すために、終わるのを待っている間)、`stopped` のどれか。右は、`running` か `stopped` になってからの時間。止まっても行は残る。自分から終わったときは終了コードも出る(シグナルで終わったものは 128 + 番号)。落ちても、自動では起動し直さない
- 行を選ぶと、右に出力が出る。止まった後も残る。右の中では prefix の後の `[` でさかのぼれる。打ったキーは server に届かない。残るのは tmux の画面の履歴だけで、ファイルには書かない

| `(servers)` の行でのキー | 動き |
|---|---|
| `Enter` / `i` | 右の出力に入る |
| `x` | 止める(y/n)。待っている間も一覧を操作できる。落ちたものは「自分で止めたもの」になる |
| `r` | 止まっている server を起動する |
| `R` | 起動し直す(y/n)。待っている間も一覧を操作できる。止まっていれば起動する |

| コマンド(`meme-workflow server` に続ける) | 内容 |
|---|---|
| `add NAME --project PROJECT [--cwd DIR] [--port N] -- COMMAND...` | 登録する |
| `list` | 登録したものと、いまの状態 |
| `start PROJECT/NAME` / `stop PROJECT/NAME` / `restart PROJECT/NAME` | 起動する / 止める / 起動し直す |
| `start --all` | 「動かしておくもの」で止まっているものを、登録順(`projects.json` に並んでいる順)に起動する |
| `logs PROJECT/NAME` | 出力を出す |
| `autostart install` / `autostart remove` | ログインしたときの[自動起動](#ログイン時の自動起動)を入れる / 外す |
| `remove PROJECT/NAME` | 登録を消す。動いていれば消さない。先に `stop` する |
| `check begin PROJECT/NAME [--holder 名前] [--minutes N]` / `check end CHECK_ID` / `check list` | [確かめている間の印](#確かめている間の-server)を付ける / 外す / 一覧 |

- 起動したものは「動かしておくもの」、`stop` か `x` で止めたものは「自分で止めたもの」として覚える。まだ一度も起動していないものは、`start --all` でも起動しない
- 止めるときは終了シグナル(SIGTERM)を送り、10秒待つ。終わらなければ、`Not stopped:` か `Not restarted:` で始まる理由を出し、再起動では新しく起動しない。強制終了はしない
- 一覧の `x` / `R` は裏で待つ。一覧を閉じても、入れ替えても、最後まで進む。`stopping` の間は、同じ server の `x` / `r` / `R` を受け付けない。コマンドの `stop` / `restart` は、終わるまで待ってから結果を返す
- 動かす場所は `meme-workflow-server` という tmux セッション。ペインに付けた印で見分けるので、右に出している間も操作できる。tmux を直接操作しない
- `server list` の `launch` は、起動ごとに変わる印(止まっていれば null)。`checks` は、いま確かめている人

### 確かめている間の server

同じ URL で動作を確かめている間に、別の担当が server を止めたり起動し直したりすると、確かめる先が変わってしまう。確かめる人は、始めと終わりに次を実行する。

```sh
meme-workflow server check begin demo/api --json      # check_id と、いまの起動の印(server.launch)が返る
# … http://127.0.0.1:3000 で確かめる …
meme-workflow server check end CHECK_ID --json
```

```json
{"v": 1, "ok": true, "data": {"check_id": "9f…", "server": "demo/api", "verdict": "same", "recheck": false, "reason": "\"demo/api\" kept running as the same launch", "expired": false, "launch_before": "c1…", "launch_now": "c1…"}}
```

| `verdict` | 意味 |
|---|---|
| `same` | 始めたときと同じ起動のまま。確かめた結果を使える |
| `changed` | 確かめている間に、止まったか、起動し直したか、入れ替わった。`recheck` が true。始めから確かめ直す |
| `unknown` | tmux が読めないか、登録が消えて、確かめられない。`recheck` が true |

- 印のある間は、ほかの人の `stop` / `restart` / `remove` と、一覧の `x` / `R` を断る(`in_use`。文に確かめている人と期限が出る)。止まっているものの `start` と一覧の `r`、`start --all` は断らない(起動の印が変わるので、`end` で分かる)
- 印を付けた担当が自分で `restart` するのは断らない。`end` は `changed` になる
- 動いていない server には付けられない(`not_running`)。何人でも同時に付けられる
- 印は、担当が付けたものなら、その担当が終わるか、異常終了で居なくなると外れる(状態の分からない担当の間は残す)。親や端末が付けたものは `--minutes`(既定 30 分、最大 1440 分)で外れる。外れた後でも `end` は使え、`expired` が true になる
- 確かめている人の名前は、担当なら `worker 題`、親なら `session セッション ID`。`--holder` で変えられる
- 前の版が起動した server には起動の印が無いので、ペイン、pid、起動した時刻で代える

### ログイン時の自動起動

```sh
meme-workflow server autostart install
```

次に Mac にログインしたときから、「動かしておくもの」が自動で起動する(`start --all` と同じ)。自分で止めたものと、まだ一度も起動していないものは起動しない。

- 動くのはログインしたときの1回だけ。落ちたものを見張ったり、起動し直したりはしない
- `~/Library/LaunchAgents/meme-workflow.server-autostart.plist` を置くだけで、その場では何も起動しない。外すときは `meme-workflow server autostart remove`。動いている server はそのまま
- tmux の既定のシェルが設定を読んでから動かす。`install` は普段の tmux の中で行う。既定のシェルか、meme-workflow の置き場所を変えたら、もう一度 `install` する
- 結果は、状態の保存先の `autostart.log` に、ログインごとに日時付きで1行足す。起動したものは `started:`、起動できないものがあれば `failed:` とその理由。1つ起動できなくても、残りは起動する。起動した後に落ちたものは `server list` と `server logs` で見る

## 操作

操作する階層は3つ。同じキーが、階層ごとにその階層のものに対して効く。

```
PROJECTS ──Enter──▶ SESSIONS ──Enter / i──▶ INPUT
    ◀──────q──────          ◀───── Ctrl-q ─────
    ─────────────────i─────────────────▶
```

| キー | PROJECTS | SESSIONS |
|---|---|---|
| `j` / `k` | 一覧の次 / 前の行へ(Project の行もセッションの行も区別しない。担当の行は飛ばす。Project の行に来たら PROJECTS、セッションの行に来たら SESSIONS) | 同左 |
| `Enter` | SESSIONS へ | 右のペインに入って入力する |
| `i` | 右のペインに入って入力する | 右のペインに入って入力する |
| `q` | 管理用のセッションを離れ、直前の tmux セッションへ戻る | PROJECTS へ戻る |
| `p` | 最後に選んだ親を開く。いなければ作る | 親の行ならその親に切り替える |
| `n` | その Project で Claude Code か Codex CLI を新しく起動する。どちらにするかは、押した後に選ぶ | 同左 |
| `x` | — | Claude Code セッションを、この画面で起動した窓ごと閉じる(それ以外の行ではペインを閉じる) |
| `e` | Project の設定を直す | Note を `$EDITOR` で開く |
| `r` | — | 終了したセッションを再開する |
| `f` | — | 分岐(fork)。元のセッションを残したまま、その Note を引き継ぐ新しいセッションを起動する |
| `R`(Shift + r) | — | 入れ替え(rotate)。稼働中のセッションを閉じて、その Note を引き継ぐ新しいセッションを起動する |
| `o` | — | そのペインへ画面ごと切り替える([server](#server) の行では使えない) |
| `m` | — | セッションを別の Project の下へ移す(表示上の所属だけ) |
| `N` | 新しい Project を足す | 同左 |
| `h` | 終了済みを、直近3件だけ / すべて で切り替える。終わった担当は すべて のときだけ出る | 同左 |
| `a` | Claude Code の無いペイン(コマンドが動いているもの)を、出さない / 出す で切り替える | 同左 |
| `J` / `K` | NOTE を1行ずつ送る / 戻す | 同左 |
| `Ctrl-d` / `Ctrl-u` | NOTE を半分ずつ送る / 戻す | 同左 |
| `Ctrl-j` / `Ctrl-k` | 次 / 前の Project へ | 次 / 前の Project へ |
| prefix の後に `t` / `e` / `s` / `v` | 会話の隣に tig / vim / シェルを開く([詳しく](#会話の隣にペインを開く)) | 同左 |
| prefix の後に `h` / `j` / `k` / `l` | 左 / 下 / 上 / 右のペインへ移る([prefix の後のキー](#prefix-の後のキー)) | 同左 |

- `x` は確認が出る。`y` で確定、それ以外で取り消し
- `(servers)` の行では、`x` / `r` / `R` は [server](#server) を止める / 起動する / 起動し直すキーになる
- [worktrees の行](#worktrees-の行)では、`r` は調べ直すキーになる。ほかの行の操作(`x` など)は使えない
- `g` / `G` で一覧の先頭 / 末尾の選べる行へ
- NOTE の送りは、選んでいる行が変わると先頭に戻る
- 終了済みの行や、tmux の外で動いているセッションの行を選んでいる間は、右には何も出ない

### 新しく作る(`n`)

- 押すと、左の一番下に `Start:   [1] Claude Code (default)   [2] Codex   Esc: cancel` と出る。番号で決める。`Enter` は `(default)` の付いたほうで、`orchestrator` の provider が codex の Project では Codex、ほかでは Claude Code。`Esc` で取り消し。選んでいる間、ほかのキーは受けない
- Codex を選んだときに `codex` が見つからなければ、`Codex CLI executable not found` と出て、何も起動しない
- メインの中のサブフォルダを登録している場合、`Dir:  [1] . (root)  [2] client` のように起動場所が表示される。`1` はメインフォルダ。番号を押すと起動し、`Esc` で取り消す。
- 選択肢がメインフォルダだけならそこで起動する。`(other)` ではホームディレクトリで起動する。
- 窓は、`mw-<Project 名>` という tmux セッション(無ければ作る)に `new-window` で作る。`(other)` は `mw-other`。この名前を利用者が意識する必要はない
- Claude Code を選ぶと、その窓のシェルに `claude`(`default_model` があれば `--model <値>`)を打ち込む。前に `MEME_WORKFLOW_GUIDE=…`、後ろに `--append-system-prompt-file …` が付く([親への指示](#親への指示))。行の最後には、終わった窓を片付けるコマンド(`; python … shells.py …`)が付く
- Codex を選ぶと、代わりに `codex -c 'tui.terminal_title=…'`(`orchestrator` の provider が codex で、model があれば `--model <値>`)を打ち込む。場所の選び方、窓の置き場、`--add-dir`、片付けは同じ
- 作った窓は右に出て、そのまま中に入る。選んでいる行もその窓に移るので、NOTE にはその窓のもの(Claude Code が起動するまでは `No Claude Code session`)が出る。Claude Code が起動すると、同じ行がそのセッションになる
- `r` も同じ仕組みで、元の作業ディレクトリの窓を作り、`claude --resume <セッション ID> …` を打ち込む。作業ディレクトリが分からない、または無くなっているセッションは再開しない
- `mw-*` 以外の tmux セッションで動いている Claude Code も、ペインが分かれば同じように右に出せる

### Claude Code が終わった窓

`n` / `r` / `f` / `R` / `p` と `session handoff` で作った窓は、Claude Code が終わると閉じる。`x`、`R`、中での `/exit`、異常終了のどれでも同じ。右に出していた窓なら、一覧に戻る。

次の窓は閉じない。

- 起動に失敗した窓。エラーが読めるように、シェルのまま一覧に残る。`x` か、中で `exit` を打つと閉じる。起動を一覧が見届ける前に終わったものと、見届けてから5秒のうちに異常終了したものを、失敗として扱う
- 利用者が自分で開いた窓やペイン。その中で `claude` を起動して終わっても閉じない
- Claude Code が終わって3秒たっても、ほかのプロセスがその端末で動いている窓
- Claude Code を `Ctrl-z` で止めてシェルに戻った窓や、終わる前に次の行を打ってあった窓

残った窓は、起動に失敗したものを除き、何も動いていない間は一覧に出ない。
窓を閉じると tmux セッションごと消える場合、それを直接映している端末(`o` で移ったとき)は、先に管理画面へ移す。

### 分岐(`f`)と入れ替え(`R`)

作業の途中で、Note の文脈だけを引き継いだ新しい Claude Code セッションを起動する。Task 番号の無いセッション(調査、PR 起点の作業)でも、Note の無いセッションでも使える。

| キー | 元のセッション | 使いどころ |
|---|---|---|
| `f` | 残す(稼働中でも終了済みでもよい) | ここから別のセッション(別のモデルの作業者、別件の窓口)に切り出す |
| `R` | 閉じる(Note は残る)。稼働中のセッションだけ。終了済みでは `r` か `f` を案内する | 数時間〜数日空いて大きくなったセッションを、Note だけ引き継いだ新品に入れ替える(キャッシュ切れの大きな `cache_write` を避ける) |

- 押すと、左の一番下に `Model:  [1] default (fable)  [2] fable  [3] opus  [4] sonnet   Esc: cancel` と出る。`1` か `Enter` で Project の既定(`default_model`。無ければ Claude Code の既定で、`--model` を付けない)、`2`〜`4` でそのモデル。`Esc` で取り消し。選んでいる間、ほかのキーは受けない
- 起動する場所は、元のセッションの cwd(分からない、または無くなっていれば Project の `root`。`(other)` ではホームディレクトリ)。`subdirs` のある Project でも、ディレクトリは選ばせない
- 窓は `n` と同じく `mw-<Project 名>` に作り、右に出して中に入る。打ち込むコマンドは `claude '<引き継ぎの文>' --append-system-prompt-file … [--model <モデル>] [--add-dir ...]`(`--add-dir` は後ろの引数をいくつでもディレクトリとして取るので、文はオプションより前に置く)
- 引き継ぎの文は1行。Note の中身は埋め込まず、元のセッションの Note のパスを渡して読ませる。Task 番号と worktree が分かっていれば末尾に添える

  ```
  前セッション <ID> から分岐した新しいセッション(元のセッションは別に残っている)。引き継ぎ元の Note <パス> を読んで文脈を引き継ぎ、このセッションの Note を作成して、状況を簡潔に確認してから指示を待ってください。(task: #1099, worktree: fix-agg)
  ```

- Note の無いセッションでは、Note が無いことと、分かっていること(会話記録のパス、cwd、worktree)だけを渡す
- `R` を作業中(`busy`)のセッションで押すと、知らせの行が `Rotate (busy) = close it, ...` になる
- `R` は、元のセッションを閉じられなかったとき、終了シグナルを送って 5 秒待ってもプロセスが終わらないときは、新しいセッションを起動しない(2つ同時に動かさない)。後者は、終了した後にその行で `f` を押す
- 元のセッションが Note の `project:` で Project に入っていた(cwd だけではその Project に入らない)ときは、新しいセッションが起動した時点で、その Note にも同じ `project:` を書く。新しいセッションも同じ Project の下に出る

### 別の Project へ移す(`m`)

ホームディレクトリなど、Project の外で起動したセッションを、Project の下に出すための操作。

- SESSIONS でセッションの行を選んで `m` を押すと、左の一番下に `Move to:  [1] hr  [2] tools  [0] clear (use cwd)` と出る。番号で決める。`Esc` で取り消し
- 選んだ名前を、そのセッションの Note の冒頭の `project:` に書く(Note が無ければ雛形から作る)。`task:` / `status:` / `cwd:` と本文は変えない
- `[0]` を選ぶと `project:` の行を消し、cwd で決まる Project(無ければ `(other)`)に戻る。cwd だけで入る Project を選んだときも、`project:` は書かずに消す
- 変わるのは表示上の所属だけ。`r`(再開)は元の作業ディレクトリを使う
- 移した行は選んだままになり、一覧はその行が入った Project に付いていく
- `project:` に登録に無い名前が書かれている Note は、cwd で振り分けたうえで、NOTE の区切り線に `(unknown project: 名前)` と出る

コマンドでもできる。

```sh
meme-workflow project assign <セッション ID> <Project 名>
meme-workflow project clear <セッション ID>
```

### prefix の後のキー

管理画面の中では、tmux の prefix の後に効くキーは次のものだけになる。ほかのキー(分割、幅の変更、並べ替え、`c`、`z`、`x`、prefix をもう一度、など)は何も起こさず、右のペインにも一覧にも届かない。prefix は利用者の tmux の設定から読み、左の下の案内に出す。

| prefix の後 | 動き | 効く場所 |
|---|---|---|
| `t` / `e` / `s` / `v` | [会話の隣に tig / vim / シェルを開く](#会話の隣にペインを開く) | どこでも。開く場所は、いつも会話の隣(右側) |
| `q` | いまいる隣のペインを閉じる | 隣のペインにいるときだけ。会話と一覧では何も起きない |
| `h` / `j` / `k` / `l` | 左 / 下 / 上 / 右のペインへ移る | どこでも |
| `[` | コピーモード | 右(会話か、隣のペイン)にいるときだけ |

- 一覧は、マウスのホイールやドラッグでもコピーモードに入らない(入ると、抜けるまで一覧のキーが効かない)
- ペインの幅は、境界をマウスでドラッグして変える(tmux の `mouse on` のとき)
- 管理画面の外では、利用者の元の割り当てのまま動く。`t` だけは、そのペインのいまのフォルダで tig を隣に開く(tmux の既定の時計は出ない)

### 会話の隣にペインを開く

prefix の後に次のキーを押すと、選んでいる会話の隣にペインを開いて、その中に入る。一覧にいても、右の中にいても同じ。一覧のペインは分割しない。

| prefix の後 | 開くもの | 向き |
|---|---|---|
| `t` | `tig status` | 会話のペインの高さ × 1.5 が幅より大きければ下、そうでなければ横 |
| `e` | 変更中のファイル(未追跡を含み、vim の swap を除く)を vim で。1つならそのまま、2つ以上なら[左の画面で選ぶ](#vim-で開くファイルを選ぶ) | 同上 |
| `s` | シェル | 下 |
| `v` | シェル | 横 |

開くフォルダは4つとも同じで、最初に当てはまったものになる。

1. 隣に開いたシェルの中で押したら、そのシェルのいまのフォルダ
2. 会話に取り込み前の worktree があれば、その中で、最後に担当を動かしたもの(続きの依頼を出したものも含む)
3. 無ければ、会話を始めたフォルダ

ほかの worktree を見たいときは、`s` か `v` でシェルを開いて `cd` し、その中で `t` や `e` を押す。

取り込み前の worktree は、その会話が `worker start` / `worker send` で動かした担当の作業フォルダから求める。フォルダが残っているリンク worktree で、担当が動いている、未コミットの変更がある、本体に出ているブランチに入っていない commit がある、のどれかに当たるもの。

- ペインの上の枠に、開いたものと場所とブランチが出る。`tig   meme-workflow / wt:fix-agg (fix-agg)`、本体なら `tig   meme-workflow (main)`。開いた時点のもの
- `q` / `:q` / `exit` で終わるか、prefix の後の `q` で閉じるとペインごと消え、会話が元の大きさに戻る
- 別の会話へ移ると一緒に裏へ回り、戻ると、プロセスを保ったまま同じ配置で並ぶ。管理画面を離れたときも同じ
- 会話が終わると、隣のペインも閉じる。中で動いているコマンドも終わる
- 一覧に行は増えない
- git 管理外のフォルダでは tig と vim を開かない。動いていない会話の隣には開かない
- 開けなかったときは、理由(`Not a git repository`、`No changed files in …` など)が左の下に出る。右にいるときは、端末の一番下の行にも4秒出る(キーを押すと消える)
- 閉じる確認やモデル選びなど、ほかのことを選んでいる途中と、Note のエディタを開いている間は、開かずに、何の途中かを端末の一番下の行に出す

#### vim で開くファイルを選ぶ

変更中のファイルが2つ以上あるときは、左の画面が一覧から選ぶ画面に替わり、上から `[1] a.py`、`[2] b.py` のように並ぶ。右の中で押したときは、左へ移って選ぶ。

| キー | 動き |
|---|---|
| `j` / `k`(`↓` / `↑`)、`g` / `G` | 下 / 上へ動く、先頭 / 末尾へ |
| `Enter` | 選んでいるものを開く |
| `1`〜`9` | その番号のものをすぐ開く |
| `Esc` / `q` | やめる。右の中で押していたなら、会話の中へ戻る |
| `Ctrl-j` / `Ctrl-k` | やめて、次 / 前の Project へ移る |

選ぶ途中で右のペインへ移っても、選ぶ画面は出たままで、左へ戻ると続きから選べる。選ぶ画面を出したまま prefix の後の `t` / `e` / `s` / `v` を押すと、選ぶのをやめて、そのキーの動きをする。

### 右の中(INPUT)

右のペインに入っている間は、キーはすべてそのセッション(Claude Code やシェル)に届く([server](#server) には届かない)。次の3つと、[prefix とその後のキー](#prefix-の後のキー)だけは管理画面が受ける。

| キー | 動き |
|---|---|
| `Ctrl-q` | 一覧へ戻る(入る前にいた階層へ) |
| `Ctrl-j` / `Ctrl-k` | 次 / 前の Project へ。移った先でも右の中にいる。移った先に右へ出せるペインが無いとき(終了済みだけの Project など)は、一覧へ戻ってその Project の SESSIONS に居る |

右のペインの上の枠にも同じ案内が出ている。

### Project の切り替え(`Ctrl-j` / `Ctrl-k`)

どの階層でも、次 / 前の Project へ移る。すべての Project を順に巡る(`(other)` も含む)。階層は変わらない(右の中から、ペインの無い Project へ移ったときだけ SESSIONS になる)。移った先では、前に選んでいた行に関わらず、稼働中のセッションの一番上を選ぶ。稼働中のセッションが無い Project では、終了済みの一番上を選ぶ。

### 右のペインの仕組み

- 右のペインは、選んでいる間だけ元の場所から借りている(`tmux swap-pane`)。プロセスも履歴もそのまま
- 借りている間、元の場所には meme-workflow の置き場のペインが入っている
- 選択を変えると、前のペインは元の場所へ戻り、新しく選んだペインが右に入る
- Worker のペインは借りない
- 管理用のセッションを離れると(`q`、`o`)、借りていたペインは元の場所へ戻る。一覧のプログラムが終了したときも戻す
- 会話の隣のペインには、どの会話のものかの印を付ける。出していない間は `meme-workflow-side` という tmux セッションに置く。置くものが無くなると、このセッションも消える

### 管理画面が tmux に入れる設定

一覧のプログラムは、起動時に次を tmux に設定する。tmux を再起動すると消え、`meme-workflow` を開くとまた入る。

| 設定 | 範囲 | 内容 |
|---|---|---|
| `Ctrl-q`、`Ctrl-j`、`Ctrl-k` | プレフィックス無しのキー | 管理用のセッションの中でだけ上の動きをする。ほかの tmux セッションでは、キーはそのまま届く |
| `prefix`、`prefix2` | 管理用のセッション | `None`。tmux の prefix の表を使わない |
| 利用者の prefix のキー | プレフィックス無しのキー | 管理用のセッションの中でだけ、`meme-workflow` という専用のキーの表へ移る。[上のキー](#prefix-の後のキー)だけがそこにある。ほかの tmux セッションでは、元の prefix として動く |
| `t` | prefix の後のキー | そのペインのいまのフォルダで tig を隣に開く |
| `pane-mode-changed` の hook | 一覧のペイン | コピーモードに入ったら、すぐ抜ける |
| ペインの枠の名前 | 管理用のセッションのウィンドウ | `LIST / NOTE` と `SESSION`、戻り方、隣に開いたものの名前を枠に出す |

`~/.tmux.conf` を読み直して prefix や `t` の割り当てが変わっても、管理画面が動いていれば入れ直す。

管理用のセッションの中では、`Ctrl-q`、`Ctrl-j`、`Ctrl-k` は Claude Code やシェルに届かない。

ペインの並びが違う版(`LAYOUT`)で作られた管理用のセッションが残っているときは、`meme-workflow` を実行すると作り直す(一覧のプログラムも新しい版になる)。借りていたペインは先に元の場所へ戻す。並びが同じで一覧のコードだけが違うときは、一覧だけをその場で入れ替える。

## Note

セッションの目的を書く md。meme-workflow のディレクトリの中の `session-notes/<セッション ID>.md` に置く(`~/.claude` の中に置くと、Claude Code が書くたびに確認が出るため)。

```markdown
---
task: 1067
status: 実装
cwd: /Users/me/ghq/github.com/org/hr-data-analytics/lookml
---
# 目的
ワークフローの PR を出して Task に結ぶ

# やらないこと
- merge はしない

# いまの状況
- PR 作成済み、CI 待ち
```

| 項目 | 内容 |
|---|---|
| `task` | meme-gtd の Task 番号。無ければ空 |
| `status` | 検討 / 計画 / 実装 / 修正 |
| `project` | 登録済みの Project の名前。書くと、cwd に関係なくその Project の下に出る(ホームディレクトリで起動したセッションを Project に入れるとき)。登録に無い名前は無視する |
| `cwd` | セッションの作業ディレクトリ。終了した後に、どの Project の下に出すかを決める。無くてもよい(会話記録から探す) |
| `worktree` | 触っている worktree。名前、または `<リポジトリ>/.claude/worktrees/<名前>` のパス。書くと、会話記録から読み取ったものより優先して一覧と区切り線に出る。無くてもよい |
| `# 目的` | 最初の行が一覧に出る |

- `e` で開くと、md が無ければ雛形から作る。このとき、分かっている作業ディレクトリを `cwd:` に入れる。既にある Note は書き換えない
- ユーザも Claude も同じファイルを直す
- Note に経緯は積まない。20〜30 行以内の、現在のスナップショットに保つ(hook が Claude にそう伝える)

### いまできていないこと

- meme-gtd-workflow の skill は Note を書かない

### 任意の hook

既に登録されていれば、その設定を維持し、二重登録しない。

`hooks/note-sync.py` は、Note を Claude と同期する hook。`UserPromptSubmit` と `PostToolUse` の両方に登録する(同じスクリプトが、標準入力の `hook_event_name` で動きを分ける)。Worker の中では何もしない(Note を作らず、指示も渡さない)。

`UserPromptSubmit`(ユーザの発言のたび):

| Note の状態 | 動き |
|---|---|
| 無い | 発言の `cwd` が分かれば、雛形(`cwd:` 付き)を作り、パスと記入の指示(6 行)を渡す。`cwd` が分からなければ作成の指示を渡す(作られるまで毎回) |
| 雛形のまま(本文に見出しと空行しか無い) | 記入の指示を渡す(記入されるまで毎回)。`e` や `m` が作った雛形でも同じ |
| 前回渡したときから変わっている | 全文を渡す(人間が `e` / `m` やエディタで、外から書き換えたとき) |
| 変わっていない | 何も渡さない |

同じ `UserPromptSubmit` で、次の2つも渡す。どちらも失敗したときは何も出さず、ユーザの発言を止めない。

- 親として動く指示。起動時に届いていないセッション(手で起動したものと、再開したもの)に1回だけ。`parent_guide.md` をそのまま読む。書き換えると、次の発言で新しいものをもう1回渡す。対象は、登録済みの Project の中(メインフォルダと、その外にあるサブフォルダ)で動いているセッションと、親として開かれたセッション
- 送れなかった担当の知らせ。1つにつき1回、一度に10件まで。発言が、送られてきた知らせそのものなら、伝わったことを記録する。まだ読まれていないだけの分は渡さない。DB が無い・壊れている・使用中(0.3 秒待つ)なら次の発言に回す

`PostToolUse`(`Write` / `Edit` / `MultiEdit` の後):

- Claude が書き換えたファイルがそのセッション自身の Note なら、何も出さずに、渡し済みの印(`session-notes/.state/<セッション ID>` の SHA-256)だけを最新にする。これで、Claude が自分で書いた Note が、次の発言で送り返されない
- 書き換えたファイルは `tool_input.file_path` で見る。`~`、相対パス(発言の `cwd` から見る)、シンボリックリンクは解決してから比べる
- ほかのファイル(ほかのセッションの Note を含む)を書き換えたときは、何もしない。Claude の作業中に人間が外から Note を書き換えた分を、次の発言で渡すため
- matcher に `Bash` を足すと(`"Write|Edit|MultiEdit|Bash"`)、コマンドに Note のファイル名(`<セッション ID>.md`)が出てくる Bash の後にも印を最新にする。Bash のたびに hook が動くので、Claude が Note を Bash で書くことがあるときだけ足す

登録は `~/.claude/settings.json` の `hooks` に、次の2つを足す。`PostToolUse` を登録しないと、Claude が Note を書くたびに、次の発言でその全文が Claude に送り返される。

```json
{
  "hooks": {
    "UserPromptSubmit": [
      { "hooks": [ { "type": "command", "command": "python3 -I ~/projects/meme-workflow/hooks/note-sync.py", "timeout": 10 } ] }
    ],
    "PostToolUse": [
      { "matcher": "Write|Edit|MultiEdit",
        "hooks": [ { "type": "command", "command": "python3 -I ~/projects/meme-workflow/hooks/note-sync.py", "timeout": 10 } ] }
    ]
  }
}
```

## 導入

```sh
uv tool install --editable ~/projects/meme-workflow   # ~/.local/bin/meme-workflow が入る
```

`--editable` なので、ソースを変えるとそのまま反映される。動いている一覧に反映するには、管理画面を表示したまま `meme-workflow` をもう一度実行する(「更新版を既存の管理画面に反映する」を参照)。

tmux のキーから開く(`~/.tmux.conf`。未設定):

```tmux
bind-key g run-shell "meme-workflow"
```

## コマンド

| コマンド | 内容 |
|---|---|
| `meme-workflow` | 管理用の tmux セッションへ移る(無ければ作る)。一覧のコードがいまのソースと違えば、一覧だけを入れ替える。tmux の中で実行する |
| `meme-workflow reload` | ソースが同じでも、左の一覧をその場で起動し直す |
| `meme-workflow list` | 一覧をテキストで出す(終了済みはすべて) |
| `meme-workflow project add <パス> [--name 名前]` | ディレクトリを Project として `projects.json` に足す。名前を省くとディレクトリ名。同じディレクトリ・同じ名前があるとき、ファイルが JSON として読めないときは足さない |
| `meme-workflow project assign <セッション ID> <Project 名>` | そのセッションを Project の下に出す(Note の `project:` に書く)。`projects.json` に無い名前なら、何も書かずに終了コード 1 |
| `meme-workflow project clear <セッション ID>` | `project:` を外す。`project assign <セッション ID> --clear` も同じ |
| `meme-workflow adopt` | 番号だけの名前の tmux セッションを、ディレクトリから付けた名前に変える(ホームは `home`、同名があれば `-2`、`-3`)。一覧の操作からは使わない |
| `meme-workflow adopt --dry` | 変える前に、新しい名前だけ出す |
| `meme-workflow path <セッション ID>` | そのセッションの Note のパスを出す |

`ui`、`placeholder` は、管理用のセッションの各ペインが内部で使う。

## 読んでいるもの

| 内容 | 場所 |
|---|---|
| Project | `~/.config/meme-workflow/projects.json` |
| tmux のペイン | `tmux list-panes -a` |
| Claude Code セッションの稼働(`busy` / `idle`)、ペイン、名前、cwd、メッセージを受ける socket | `~/.claude/sessions/*.json` |
| server を「動かしておくもの」か「自分で止めたもの」か | 状態の保存先の `workflow.db` |
| Note | `~/projects/meme-workflow/session-notes/*.md` |
| 終了したセッションの作業ディレクトリ(Note に `cwd:` が無いとき) | `~/.claude/projects/*/<セッション ID>.jsonl` |
| サブエージェントの題と状態 | `~/.claude/projects/*/<セッション ID>/subagents/agent-*.meta.json` と、同じ名前の `.jsonl` の末尾 |
| Codex の会話の題、cwd、最新の発言の状態 | `~/.codex/state_5.sqlite` と `~/.codex/thread_history_1.sqlite`(`CODEX_HOME` があればその中)。読み取り専用で、更新1回につき1回ずつ。題に ID の無いペインのサブエージェントと、`Action Required` のときの質問の有無は、もう1回ずつ読む |
| Codex のサブエージェントの題と状態 | 同じ2つの DB。最新の発言が終わっているか、6時間記録が進んでいないか、会話のロックを誰も開いていなければ、終わったとみなす |
| Codex の会話が開いているか、どのペインにあるか | `~/.codex/thread-writer-locks/` を開いているプロセス(`lsof`)と、`~/.codex/app-server-daemon/daemon.pid`。ペインの決まらない会話か、ペインの無い親の会話か、動いているサブエージェントがあるときと、Codex の会話で `Enter` / `i` / `r` を押したときだけ、5秒に1回まで |
| 会話が動かした担当の作業フォルダ | 状態の保存先の `workflow.db` |
| 稼働中のセッションの本体モデル、コンテキスト量、触っている worktree | `~/.claude/projects/*/<セッション ID>.jsonl` の末尾 |

Claude Code セッションが動いているかは、`~/.claude/sessions/` に記録があり、その pid のプロセスが生きていることで判断する。

サブエージェントは、`meta.json` の `finished` が真なら終わっている。止められたときや、セッションごと終わったときは、この印が付かない。印が無くても、次のものは終わったとみなす。

- セッションが動いていない、または最後の記録が、いまのプロセスの起動より前(前のプロセスと一緒に終わった)
- サブエージェントの会話記録が、最後の応答か中断(`[Request interrupted by user]`)で終わっている
- 記録が6時間進んでいない

会話記録からの読み取り:

- 本体モデルは、最後の assistant メッセージの `message.model`。コンテキスト量は、最後の assistant メッセージの `usage` の `input_tokens + cache_creation_input_tokens + cache_read_input_tokens`。サブエージェントの行は数えない
- worktree は、直近の tool の入力(ファイルパスやコマンド)にある `<リポジトリ>/.claude/worktrees/<名前>`。Note に `worktree:` があれば、そちらを使う
- 会話記録は先頭から読まない。末尾 128KB を逆順に見る(大きな tool の結果が続いて `usage` が見つからないときだけ、2MB まで広げる)。結果は(パス、更新時刻、大きさ)ごとに覚えていて、会話記録が変わるまで読み直さない
- worktree は、読んだ範囲にある一番新しいものを出す(別の worktree に移れば変わる)。サブエージェントの一時 worktree(名前が `agent-` で始まる)は拾わない。Edit / Write が書いている中身(`old_string` / `new_string` / `content` など)に出てくるパスも拾わない
- 末尾 128KB に worktree が1つも無いときは、その会話記録を初めて読むときに1回だけ、末尾 2MB まで広げて探す(実際の会話記録は1行が大きく、128KB には数ターン分しか入らない)。2回目からは、前に見つけたものを出し続ける
- worktree の表示が長いときは、先頭を切って後ろの名前を残す(`[wt:…a-interview-evaluations]`)

## 依存

依存は Python 標準ライブラリだけ(Python 3.9 以上)。tmux が必要。隣のペインには git、tig、vim を使う。

## テスト

原本の挙動を検証する `test_compatibility.py`、`test_original_data.py`、`test_original_tui.py` と、追加機能の試験をまとめて実行する。テストには一時ディレクトリ、偽の CLI、隔離した tmux サーバーを使う。Node.js があれば Task 手順の実行例も偽の MCP で試す。

リポジトリのルートから実行する場合

```sh
python3 -m unittest discover -s tests                          # 単体テスト
python3 -m unittest discover -s tests -p test_project_form.py  # 1ファイルだけ
bash tests/e2e.sh                                              # 通しテスト(全部を同時に)
```

通しテストには、本物の tmux と画面を通さないと確かめられない流れだけを置く。画面の出し分けや入力の検査は単体テストで確かめる。

流れは `tests/e2e/flows/` に1本1ファイルで置く。ファイル名が名前になり、置くだけで集まる。先頭の docstring の1行目が `--list` に出る説明、`run(w)` が中身。

```sh
bash tests/e2e.sh open launch     # 選んだものだけ
bash tests/e2e.sh -v open         # 確認を1つずつ出す
bash tests/e2e.sh --list          # 一覧
```

通しテストは、`tests/e2e.sh` のあるチェックアウトのコードを動かす。導入済みの `meme-workflow` は使わない。
1本ごとに一時フォルダ、HOME、tmux サーバー、状態の置き場を分け、`claude` は引数を記録する偽物にする。利用者の `~/.tmux.conf`、シェルの履歴、`~/.claude` は読み書きしない。
成功、失敗、中断のどれでも、作ったプロセスと一時フォルダを消す。失敗したときは、落ちた確認、期待した値と実際の値、全部のペインの画面を出す。

どのディレクトリからでも実行できる。

```sh
python3 -m unittest discover -s ~/projects/meme-workflow/tests
bash ~/projects/meme-workflow/tests/e2e.sh
```
