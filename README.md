# meme-workflow

Project と、その中の Claude Code セッションを1つの画面で管理する。

- どの Project で、どの Claude Code セッションが、何をしているかを一覧する
- セッションごとの目的を md(Note)に持ち、画面で見て直す
- 選んだセッションの本物の tmux ペインを同じ画面に出し、そのまま入力する

端末の窓は1枚にして、セッションの切り替えをこの画面で行う使い方を想定している。tmux セッションは裏側の置き場所で、一覧には出ない。

同じ Project で複数の話題を扱い、親との対話から調査や修正を担当に任せるためのローカル CLI と tmux 管理画面。
話題ごとに発言、仮説、根拠、訂正と試行結果を残す。親が交代しても、必要な記録だけを読み直せる。
meme-gtd の番号は任意の参照。MCP 接続、常駐サービス、専用の API キーは不要。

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

### プロジェクトを作成する

**メインフォルダを1つ選ぶだけで登録できる。** サブフォルダは任意で、後からいくつでも追加できる。

1. tmux 内で `meme-workflow` を開き、**Shift + n** を押す。小文字の `n` は Claude Code の起動に使う。
2. メインフォルダ欄を `Ctrl-u` で空にして、作業するフォルダを入力する。例えば `~/work/demo` と入力すると、プロジェクト名に `demo` が入る。
3. `Enter` で名前、説明、モデルの順に進む。変更がなければそのまま `Enter` で進める。
4. サブフォルダが不要なら、最後の空欄で **Enter** を押して保存する。登録時に Claude Code は起動しない。

コマンドで登録する場合は、メインフォルダに移動して次を実行する。以降は `demo` という名前で登録した例を使う。

```sh
meme-workflow project add "$PWD" --name demo
meme-workflow project current --json
```

### 更新版を既存の管理画面に反映する

既に管理画面を開いている場合、フォームの入力は先に保存するか Esc で取り消す。
右ペインからは Ctrl-q で一覧へ戻り、PROJECTS で q を押して管理画面を離れる。
更新した環境で `meme-workflow reload` を実行し、作業ディレクトリから `meme-workflow` を開き直す。
reload は接続中のクライアントや借用中のペインがなく、管理用の一覧と確認できた場合のみ左ペインを再起動する。
保存前のフォームやカーソル位置は引き継がない。既存の管理画面がなければ通常どおり `meme-workflow` で開ける。

## 親を開いて一度差し戻す

**Claude Code** では tmux 内で `meme-workflow` を実行し、Project 行で **p** を押す。
親に `/meme-workflow-orchestration Worker の再開方法を独立 Worker に調べてもらって。変更はまだしないで` と伝える。
親を選び直すときも p を使う。CLI では `meme-workflow parent open --project demo`。
別の親を開くときは `--new`、話題を結び付けるときは `--context ID` を付ける。

**Codex Desktop** では既存のチャットで
`$meme-workflow-orchestration demo で Worker の再開方法を独立 Worker に調べてもらって。変更はまだしないで`
と伝える。親は project current、context list、context show で対象を確かめ、会話ごとに話題 ID を保持する。
Desktop のチャットを外部から操作する機能はない。tmux が使えないときも照会・記録と、環境で許可された標準サブエージェントを使える。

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
    --mode read-only --prompt-file - --request-id check-01 --json)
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
  meme-workflow worker send "$WORKER" --prompt-file - --request-id check-02 --json | field dispatch_id)
meme-workflow worker wait "$D2" --timeout 30 --json
meme-workflow worker result "$D2" --json
meme-workflow context show "$CTX" --json
meme-workflow events --context "$CTX" --json
```

前の試行は引き続き `worker result "$D"` で読める。結果と対象版を照合し、判断の根拠を context append で記録する。
議論に反映したイベントの最後の番号を N として `meme-workflow events ack --context "$CTX" --through N` で既読にする。
親が閉じている間の結果は次の発話で確認する。自動入力、定期的なモデル呼び出し、Task の完了操作は行わない。

## 話題と実行の管理

| 操作（meme-workflow に続ける） | 用途 |
|---|---|
| `project list` / `project show NAME` / `project current` | 設定を確認。親との明示的な対応、次に現在地の最長一致を使う |
| `context list --project NAME` / `context show ID` | 話題を探し、直近の要点と未確認事項を読む。作成時に任意で `--task NUMBER` を指定できる |
| `context history ID --after N --limit 20` | 要約後や省略範囲の原文を連番で追う |
| `context append ID --kind KIND --stdin` | UTF-8 で追記。出所は `--source REF`、訂正は `--supersedes ENTRY_ID` |
| `session list --project NAME` / `session show ID` | 親・担当・従来のセッションを確認 |
| `worker list --context ID` / `worker stop DISPATCH_ID` | 担当の確認と試行の停止要求。stopping 中はまだ終了していない |
| `report --file -` / `ask --file -` | 実行中の担当から結果・質問を記録。書き込みできない場合は最終応答を使う |
| `skills list` / `skills get orchestration --full` / `skills get orchestration --reference verification` | 導入前でも同梱ガイドを参照 |
| `doctor` | モデルを呼ばずに実行環境、対応機能、保存先を確認 |

記録の種類は observation、hypothesis、decision、feedback、question、verification、summary。
AI が人間の発言を整理した記録には元発言への参照を付ける。
新しいコマンドの `--json` は stdout に v、ok と data または error を持つ JSON を1個返す。成功は 0、入力不正は 2、その他の失敗は 1。
同じ話題で同一依頼を再送するときは同じ request-id を使い、内容を変えるときは新しいキーにする。
実行中の追加依頼は busy。再開に失敗したら前回の結果を参照し、別の会話への引き継ぎを判断する。

既定の read-only を強制できない環境では起動を拒否する。編集依頼に限り `--mode edit` を指定する。
同一 Git 作業ツリーでの並行編集はできない。表示先の変更はアクセス範囲を変えない。
最終応答を構造化する場合の例は `{"result":"確認した内容","artifacts":[{"ref":"meme_workflow/workers.py","version":"v1"}]}`。質問は `{"question":"確認したい点"}`。
succeeded は担当が応答を返したことを示す。内容の検証は親が行う。

状態と依頼本文はローカルの `~/.local/state/meme-workflow/` に保存する。
`MEME_WORKFLOW_STATE_DIR` で変更できる。試験用に `MEME_WORKFLOW_CLAUDE_HOME` を指定すると既定の状態保存先もその配下になる。
tmux と親から同じ環境を使うこと。依頼や結果には機微な情報が含まれうるため、状態領域や Note を公開しない。

## 画面

左の一覧で Parent と Worker を区別し、Project ごとの未処理イベント数を表示する。
Worker 行に移動すると右側で進行状況や結果を読める。追加の依頼は親から worker send で渡す。
一覧を見るだけでは既読にならない。右ペインから一覧に戻るには Ctrl-q を使う。

`meme-workflow` を実行すると、`meme-workflow` という名前の管理用の tmux セッションへ移る(無ければ作る)。中は左右2つのペイン。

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
| LIST(左の上) | Project と、その下の Claude Code セッション(稼働中と終了済み)、サブエージェント |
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
| 独立 Worker | WORKER 欄に担当と試行の ID、作業ディレクトリ、親からの操作方法を表示 |
| Note のある Claude Code セッション | Note の本文。`#` で始まる行は太字。収まらないときは区切り線の右端に行の位置(`1-25/48`) |
| Note の無い Claude Code セッション | `No note yet. Press e to create and edit it.` |
| Claude Code の無いペイン(シェルなど) | `No Claude Code session`。同じ Project の別のセッションの Note は出さない |
| 行の無い Project | `No sessions here. Press n to start Claude Code.` |

### 一覧に出るもの

- 第1階層は Project(`projects.json` に書いたもの)。行の右端に、稼働中のセッションの要約(返事待ちが一番長いものの `idle` / `busy` と経過、ほかにもあれば `+N`)が出る
- 第2階層は、その Project に入る Claude Code セッション。行には、目的(Note の `# 目的` の最初の行。無ければ Claude Code が付けた名前)、`status`、稼働(`busy` / `idle` / `ended`)、その状態になってからの時間が出る
- メインフォルダの下の階層で動いているセッションは、行の先頭に `[client]` のように相対パスが付く
- 稼働中のセッションは、行の右端(稼働の左)に、本体モデルの頭文字とコンテキスト量が `F:214k` / `O:136k` のように出る。幅が足りなければ量だけ(`214k`)。量が分からないときは出ない
- コンテキスト量は、次のどちらかのときに赤で出る
  - `idle` が1時間以上続いていて、10万トークン以上(プロンプトキャッシュが切れていて、このまま発言すると大きな `cache_write` が起きる。`R` で入れ替える目安)
  - 20万トークン以上(稼働に関係なく)
- worktree(`<リポジトリ>/.claude/worktrees/<名前>`)を触っているセッションは、題名の後ろに `[wt:名前]` が付く。別のリポジトリの worktree なら `[wt:リポジトリ名/名前]`
- どの Project にも入らないセッションは `(other)` にまとまる
- 終了して Note だけ残ったセッションも、その cwd の Project の下に出る。既定では Project ごとに直近3件。`h` ですべて出す
- Claude Code の無いペイン(シェルや開発サーバー)は、既定では出ない。`a` で出す。この画面で `n` / `s` で作った窓は、Claude Code が起動する前でも出る
- 管理用の tmux セッション自身は出ない

## Project

1つのプロジェクトに、作業の中心となるメインフォルダを1つ登録する。メインフォルダ内のファイルは、それだけでプロジェクトに含まれる。

例えば `~/work/demo` で作業し、必要に応じてその中の `client` と別のリポジトリ `~/work/shared` も使う場合は、次のように登録できる。

```text
demo
  メインフォルダ       ~/work/demo
  サブフォルダ 1       client
  サブフォルダ 2       ~/work/shared
```

- **メインだけで使う**　サブフォルダを空のまま保存する。`n` や `s` では `~/work/demo` で起動する。
- **起動場所を増やす**　サブフォルダに `client` を追加する。`n` や `s` で `~/work/demo` と `~/work/demo/client` から選べる。
- **別のフォルダも一緒に使う**　サブフォルダに `~/work/shared` を追加する。このフォルダも同じプロジェクトで管理し、Claude Code には `--add-dir` で渡す。メインの外にあるフォルダは起動場所の選択肢には入らない。

### 画面から追加・編集する

プロジェクト行に移動すると、メインフォルダと登録済みの各サブフォルダが表示される。収まらないときは `J` / `K` でスクロールする。`e` で編集、`Shift + n` で新規作成を開く。

| 項目 | 入力する内容 |
|---|---|
| メインフォルダ | 必須。実在するフォルダを1つ指定する。`(other)` から追加するときは、選択中のセッションの作業場所が初期値になることがある |
| プロジェクト名 | 作成時はメインフォルダ名を自動入力。別の名前にする場合は `Ctrl-u` で消してから入力する |
| 説明 | 任意。プロジェクトの用途など |
| モデル | 任意。小文字の `n` で起動する Claude Code に使用する |
| サブフォルダ | 任意。1行に1つ。最後の空欄に入力すると、その下に次の空欄ができる |

`Tab` でフォルダ名を補完する。メインフォルダでは `/` や `~` で始まらない入力をホームから探す。サブフォルダでは同じ入力をメインフォルダから探す。候補が複数なら共通部分まで補い、候補を表示する。

`↑` と `↓` で項目を移動し、`Backspace` で1文字、`Ctrl-u` で欄全体を消す。サブフォルダを外すにはその行を空にする。最後の空欄で `Enter` を押すと保存し、`Esc` で変更を取り消す。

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
| `orchestrator` | 親の provider（既定 claude）と任意の model |
| `worker` | 担当の provider（既定は親と同じ）、model、max_parallel（既定 2）。model に fable と astra は使えない(起動を拒否する)。Claude の担当は、指定が無ければ opus |

例えば Project 内に `"worker": {"provider":"codex","max_parallel":2}` を追加できる。担当の起動時は `--provider`、`--model` で指定できる。

### Project の範囲

メインフォルダと、そこに含まれないサブフォルダが対象になる。`n` と `r` では、起動場所を含まない対象フォルダを Claude Code に `--add-dir` で渡す。

- セッションは cwd で振り分ける。cwd が範囲のどれかと同じか、その下にある Project のうち、一致したディレクトリが一番長いものに入る(入れ子の Project では内側が勝つ。同じ長さなら `projects.json` で先に書いたほう)
- メインフォルダの外で動いているセッションは、行の先頭に `[shared]` のようにそのディレクトリ名が付く
- cwd は、稼働中なら `~/.claude/sessions/*.json` の `cwd`、終了済みなら Note の冒頭の `cwd:`、それも無ければ会話記録(`~/.claude/projects/*/<セッション ID>.jsonl`)から取る
- ファイルが無ければ Project は空で、すべて `(other)` に入る
- JSON として読めないとき、`root` が存在しないとき、名前が重なるときは、画面の下に警告を出して動き続ける(読めないときは Project を空として扱う)
- 一覧は動いている間もファイルを読み直す。書き換えると1秒ほどで反映される

`project add` で指定できるのはメインフォルダと名前。説明、モデル、サブフォルダは画面の `e` から、または設定ファイルで追加できる。

## 操作

操作する階層は3つ。同じキーが、階層ごとにその階層のものに対して効く。

```
PROJECTS ──Enter──▶ SESSIONS ──Enter / i──▶ INPUT
    ◀──────q──────          ◀───── Ctrl-q ─────
    ─────────────────i─────────────────▶
```

| キー | PROJECTS | SESSIONS |
|---|---|---|
| `j` / `k` | 一覧の次 / 前の行へ(Project の行もセッションの行も区別しない。Project の行に来たら PROJECTS、セッションの行に来たら SESSIONS) | 同左 |
| `Enter` | SESSIONS へ | 右のペインに入って入力する |
| `i` | 右のペインに入って入力する | 右のペインに入って入力する |
| `q` | 管理用のセッションを離れ、直前の tmux セッションへ戻る | PROJECTS へ戻る |
| `p` | 最後に選んだ親を開く。いなければ作る | 親の行ならその親に切り替える。Worker の行からは最後に選んだ親へ戻る |
| `n` | その Project で Claude Code を新しく起動する | 同左 |
| `s` | その Project でシェルの窓を作る | 同左 |
| `x` | — | Claude Code セッション(それ以外はペイン)を閉じる |
| `e` | Project の設定を直す | Note を `$EDITOR` で開く |
| `r` | — | 終了したセッションを再開する |
| `f` | — | 分岐(fork)。元のセッションを残したまま、その Note を引き継ぐ新しいセッションを起動する |
| `R`(Shift + r) | — | 入れ替え(rotate)。稼働中のセッションを閉じて、その Note を引き継ぐ新しいセッションを起動する |
| `o` | — | そのペインへ画面ごと切り替える |
| `m` | — | セッションを別の Project の下へ移す(表示上の所属だけ) |
| `N` | 新しい Project を足す | 同左 |
| `h` | 終了済みを、直近3件だけ / すべて で切り替える | 同左 |
| `a` | Claude Code の無いペインを、出さない / 出す で切り替える | 同左 |
| `J` / `K` | NOTE を1行ずつ送る / 戻す | 同左 |
| `Ctrl-d` / `Ctrl-u` | NOTE を半分ずつ送る / 戻す | 同左 |
| `Ctrl-j` / `Ctrl-k` | 次 / 前の Project へ | 次 / 前の Project へ |

- `x` は確認が出る。`y` で確定、それ以外で取り消し
- `g` / `G` で一覧の先頭 / 末尾の行へ
- NOTE の送りは、選んでいる行が変わると先頭に戻る
- 終了済みの行や、tmux の外で動いているセッションの行を選んでいる間は、右には何も出ない

### 新しく作る(`n` / `s`)

- メインの中のサブフォルダを登録している場合、`Dir:  [1] . (root)  [2] client` のように起動場所が表示される。`1` はメインフォルダ。番号を押すと起動し、`Esc` で取り消す。
- 選択肢がメインフォルダだけならそこで起動する。`(other)` ではホームディレクトリで起動する。
- 窓は、`mw-<Project 名>` という tmux セッション(無ければ作る)に `new-window` で作る。`(other)` は `mw-other`。この名前を利用者が意識する必要はない
- `n` は、その窓のシェルに `claude`(`default_model` があれば `claude --model <値>`)を打ち込む。`s` は何も打ち込まない
- 作った窓は右に出て、そのまま中に入る。選んでいる行もその窓に移るので、NOTE にはその窓のもの(Claude Code が起動するまでは `No Claude Code session`)が出る。Claude Code が起動すると、同じ行がそのセッションになる
- `r` も同じ仕組みで、元の作業ディレクトリの窓を作り、`claude --resume <セッション ID>` を打ち込む。作業ディレクトリが分からない、または無くなっているセッションは再開しない
- `mw-*` 以外の tmux セッションで動いている Claude Code も、ペインが分かれば同じように右に出せる

### 分岐(`f`)と入れ替え(`R`)

作業の途中で、Note の文脈だけを引き継いだ新しい Claude Code セッションを起動する。Task 番号の無いセッション(調査、PR 起点の作業)でも、Note の無いセッションでも使える。

| キー | 元のセッション | 使いどころ |
|---|---|---|
| `f` | 残す(稼働中でも終了済みでもよい) | ここから別のセッション(別のモデルの作業者、別件の窓口)に切り出す |
| `R` | 閉じる(Note は残る)。稼働中のセッションだけ。終了済みでは `r` か `f` を案内する | 数時間〜数日空いて大きくなったセッションを、Note だけ引き継いだ新品に入れ替える(キャッシュ切れの大きな `cache_write` を避ける) |

- 押すと、左の一番下に `Model:  [1] default (fable)  [2] fable  [3] opus  [4] sonnet   Esc: cancel` と出る。`1` か `Enter` で Project の既定(`default_model`。無ければ Claude Code の既定で、`--model` を付けない)、`2`〜`4` でそのモデル。`Esc` で取り消し。選んでいる間、ほかのキーは受けない
- 起動する場所は、元のセッションの cwd(分からない、または無くなっていれば Project の `root`。`(other)` ではホームディレクトリ)。`subdirs` のある Project でも、ディレクトリは選ばせない
- 窓は `n` と同じく `mw-<Project 名>` に作り、右に出して中に入る。打ち込むコマンドは `claude '<引き継ぎの文>' [--model <モデル>] [--add-dir ...]`(`--add-dir` は後ろの引数をいくつでもディレクトリとして取るので、文はオプションより前に置く)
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

### 右の中(INPUT)

右のペインに入っている間は、キーはすべてそのセッション(Claude Code やシェル)に届く。次の3つだけは管理画面が受ける。

| キー | 動き |
|---|---|
| `Ctrl-q` | 一覧へ戻る(入る前にいた階層へ) |
| `Ctrl-j` / `Ctrl-k` | 次 / 前の Project へ。移った先でも右の中にいる。移った先に右へ出せるペインが無いとき(終了済みだけの Project など)は、一覧へ戻ってその Project の SESSIONS に居る |

右のペインの上の枠にも同じ案内が出ている。

### Project の切り替え(`Ctrl-j` / `Ctrl-k`)

どの階層でも、次 / 前の Project へ移る。すべての Project を順に巡る(`(other)` も含む)。階層は変わらない(右の中から、ペインの無い Project へ移ったときだけ SESSIONS になる)。Project ごとに、最後に選んでいた行を覚えている。

### 右のペインの仕組み

- 右のペインは、選んでいる間だけ元の場所から借りている(`tmux swap-pane`)。プロセスも履歴もそのまま
- 借りている間、元の場所には meme-workflow の置き場のペインが入っている
- 選択を変えると、前のペインは元の場所へ戻り、新しく選んだペインが右に入る
- 管理用のセッションを離れると(`q`、`o`)、借りていたペインは元の場所へ戻る。一覧のプログラムが終了したときも戻す
- 右の中でペインを分けると、新しいペインは右に出しているセッションと同じ Project のペインになり、右に出る。管理画面のペインは2つのまま

### 管理画面が tmux に入れる設定

一覧のプログラムは、起動時に次を tmux に設定する。tmux を再起動すると消え、`meme-workflow` を開くとまた入る。

| 設定 | 範囲 | 内容 |
|---|---|---|
| `Ctrl-q`、`Ctrl-j`、`Ctrl-k` | プレフィックス無しのキー | 管理用のセッションの中でだけ上の動きをする。ほかの tmux セッションでは、キーはそのまま届く |
| ペインの枠の名前 | 管理用のセッションのウィンドウ | `LIST / NOTE` と `SESSION`、戻り方を枠に出す |

管理用のセッションの中では、`Ctrl-q`、`Ctrl-j`、`Ctrl-k` は Claude Code やシェルに届かない。

前の版で作られた管理用のセッションが残っているときは、`meme-workflow` を実行すると作り直す(一覧のプログラムも新しい版になる)。借りていたペインは先に元の場所へ戻す。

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

`hooks/note-sync.py` は、Note を Claude と同期する hook。`UserPromptSubmit` と `PostToolUse` の両方に登録する(同じスクリプトが、標準入力の `hook_event_name` で動きを分ける)。

`UserPromptSubmit`(ユーザの発言のたび):

| Note の状態 | 動き |
|---|---|
| 無い | 発言の `cwd` が分かれば、雛形(`cwd:` 付き)を作り、パスと記入の指示(6 行)を渡す。`cwd` が分からなければ作成の指示を渡す(作られるまで毎回) |
| 雛形のまま(本文に見出しと空行しか無い) | 記入の指示を渡す(記入されるまで毎回)。`e` や `m` が作った雛形でも同じ |
| 前回渡したときから変わっている | 全文を渡す(人間が `e` / `m` やエディタで、外から書き換えたとき) |
| 変わっていない | 何も渡さない |

同じ `UserPromptSubmit` で、ユーザと話すセッションに、親(オーケストレーター)として動く指示を最初の発言のときに1回だけ渡す。ユーザは親とだけ話す。`p` で開いたか、`n` や手で起動したかを問わない。

- 対象は、登録済みの Project の中(メインフォルダと、その外にあるサブフォルダ)で動いているセッションと、親として開かれたセッション
- Worker には渡さない
- 指示の内容: 作業は自分で抱えずに meme-workflow-orchestration の skill を読んで Worker か標準サブエージェントに任せる、作業を fable や astra にさせない、ユーザに操作を求めない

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

`--editable` なので、ソースを変えるとそのまま反映される。動いている一覧に反映するには、管理用のセッションを開き直す。

tmux のキーから開く(`~/.tmux.conf`。未設定):

```tmux
bind-key g run-shell "meme-workflow"
```

## コマンド

| コマンド | 内容 |
|---|---|
| `meme-workflow` | 管理用の tmux セッションへ移る(無ければ作る)。tmux の中で実行する |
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
| Claude Code セッションの稼働(`busy` / `idle`)、ペイン、名前、cwd | `~/.claude/sessions/*.json` |
| Note | `~/projects/meme-workflow/session-notes/*.md` |
| 終了したセッションの作業ディレクトリ(Note に `cwd:` が無いとき) | `~/.claude/projects/*/<セッション ID>.jsonl` |
| 稼働中のセッションの本体モデル、コンテキスト量、触っている worktree | `~/.claude/projects/*/<セッション ID>.jsonl` の末尾 |

Claude Code セッションが動いているかは、`~/.claude/sessions/` に記録があり、その pid のプロセスが生きていることで判断する。

会話記録からの読み取り:

- 本体モデルは、最後の assistant メッセージの `message.model`。コンテキスト量は、最後の assistant メッセージの `usage` の `input_tokens + cache_creation_input_tokens + cache_read_input_tokens`。サブエージェントの行は数えない
- worktree は、直近の tool の入力(ファイルパスやコマンド)にある `<リポジトリ>/.claude/worktrees/<名前>`。Note に `worktree:` があれば、そちらを使う
- 会話記録は先頭から読まない。末尾 128KB を逆順に見る(大きな tool の結果が続いて `usage` が見つからないときだけ、2MB まで広げる)。結果は(パス、更新時刻、大きさ)ごとに覚えていて、会話記録が変わるまで読み直さない
- worktree は、読んだ範囲にある一番新しいものを出す(別の worktree に移れば変わる)。サブエージェントの一時 worktree(名前が `agent-` で始まる)は拾わない。Edit / Write が書いている中身(`old_string` / `new_string` / `content` など)に出てくるパスも拾わない
- 末尾 128KB に worktree が1つも無いときは、その会話記録を初めて読むときに1回だけ、末尾 2MB まで広げて探す(実際の会話記録は1行が大きく、128KB には数ターン分しか入らない)。2回目からは、前に見つけたものを出し続ける
- worktree の表示が長いときは、先頭を切って後ろの名前を残す(`[wt:…a-interview-evaluations]`)

## 構成

| ファイル | 内容 |
|---|---|
| `meme_workflow/data.py` | 記録と `projects.json` の読み取り、一覧の組み立て、表示の整形。tmux にも画面にも触らない |
| `meme_workflow/tui.py` | 管理用のセッション、ペインの貸し借り、キーの処理 |
| `meme_workflow/cli.py` | コマンドの入口 |
| `meme_workflow/store.py` / `journal.py` | SQLite、話題と履歴、イベントの既読位置 |
| `meme_workflow/sessions.py` | 親の選択、起動とセッションの照合 |
| `meme_workflow/workers.py` / `runner.py` / `providers/` | 依頼の受付、試行の実行と結果の回収 |
| `meme_workflow/skills_cli.py` / `skills/` / `skill-guides/` | 同梱 skill とガイドの参照・導入 |
| `hooks/note-sync.py` | Note を Claude と同期する hook(`UserPromptSubmit` と `PostToolUse`) |
| `tests/test_meme_workflow.py` | 単体テスト(管理画面、Note、hook) |
| `tests/test_orchestration.py` / `test_workers.py` / `test_skills.py` / `test_project_form.py` | 単体テスト(話題、親、Worker、skill、Project の入力欄) |
| `tests/e2e.sh` / `original_e2e.sh` | 専用の tmux サーバーで、管理画面の操作を通しで確かめる |
| `tests/e2e_orchestration.sh` | 専用の tmux サーバーで、親と Worker を通しで確かめる |

依存は Python 標準ライブラリだけ(Python 3.9 以上)。tmux が必要。

## テスト

原本の挙動を検証する `test_compatibility.py`、`test_original_data.py`、`test_original_tui.py` と、追加機能の試験をまとめて実行する。テストには一時ディレクトリ、偽の CLI、隔離した tmux サーバーを使う。

リポジトリのルートから実行する場合

```sh
python3 -m unittest discover -s tests
bash tests/e2e.sh
bash tests/original_e2e.sh
bash tests/e2e_orchestration.sh
```

`tests/e2e.sh` と `tests/original_e2e.sh` は従来の画面操作、`tests/e2e_orchestration.sh` は親と Worker を含む追加機能を確認する。

ほかのディレクトリから実行する場合は、インストールした場所にパスを合わせる。

```sh
python3 -m unittest discover -s ~/projects/meme-workflow/tests
bash ~/projects/meme-workflow/tests/e2e.sh
bash ~/projects/meme-workflow/tests/e2e_orchestration.sh
```

どのディレクトリからでも実行できる。
