# meme-workflow

Project と、その中の Claude Code セッションを1つの画面で管理する。

- どの Project で、どの Claude Code セッションが、何をしているかを一覧する
- セッションごとの目的を md(Note)に持ち、画面で見て直す
- 選んだセッションの本物の tmux ペインを同じ画面に出し、そのまま入力する

端末の窓は1枚にして、セッションの切り替えをこの画面で行う使い方を想定している。tmux セッションは裏側の置き場所で、一覧には出ない。

## 画面

`meme-workflow` を実行すると、`meme-workflow` という名前の管理用の tmux セッションへ移る(無ければ作る)。中は左右2つのペイン。

```
┌ LIST / NOTE ────────────┬ SESSION  C-j/C-k: …  back to list: C-q ┐
│ hr-data-analytics  idle │ ❯                                      │
│   [lookml] 集計を直す   │                                        │
│   PR を出す        実装 │                                        │
│   古い作業        ended │                                        │
│ meme-workflow      busy │                                        │
│   管理画面を作る   修正 │                                        │
│─ NOTE  [#1067](/memos/1067)  実装 ─────│                                        │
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
| NOTE(左の下) | SESSIONS と INPUT では、選んだ行の Claude Code セッションの Note。区切り線に Task 番号とステータス、その下に本文(冒頭の `---` の項目は除く)。PROJECTS では、選んでいる Project の設定(区切り線は `─ PROJECT`) |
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
| Claude Code の無いペイン(シェルなど) | `No Claude Code session`。同じ Project の別のセッションの Note は出さない |
| 行の無い Project | `No sessions here. Press n to start Claude Code.` |

### 一覧に出るもの

- 第1階層は Project(`projects.json` に書いたもの)。行の右端に、稼働中のセッションの要約(返事待ちが一番長いものの `idle` / `busy` と経過、ほかにもあれば `+N`)が出る
- 第2階層は、その Project に入る Claude Code セッション。行には、目的(Note の `# 目的` の最初の行。無ければ Claude Code が付けた名前)、`status`、稼働(`busy` / `idle` / `ended`)、その状態になってからの時間が出る
- Project の root より下のディレクトリで動いているセッションは、行の先頭に `[lookml]` のように相対パスが付く
- どの Project にも入らないセッションは `(other)` にまとまる
- 終了して Note だけ残ったセッションも、その cwd の Project の下に出る。既定では Project ごとに直近3件。`h` ですべて出す
- Claude Code の無いペイン(シェルや開発サーバー)は、既定では出ない。`a` で出す。この画面で `n` / `s` で作った窓は、Claude Code が起動する前でも出る
- 管理用の tmux セッション自身は出ない

## Project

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
      "name": "hr-data-analytics",
      "root": "~/ghq/github.com/org/hr-data-analytics",
      "subdirs": ["lookml", "dbt"],
      "default_model": "fable"
    }
  ]
}
```

| 項目 | 内容 |
|---|---|
| `name` | 一覧に出す名前。無ければ `root` のディレクトリ名 |
| `root` | Project のディレクトリ。`~` を展開し、シンボリックリンクを解決して比べる |
| `description` | Project の説明。PROJECTS の階層で、設定の先頭に出る。無くてもよい |
| `subdirs` | Project に含めるディレクトリ。書き方で2種類ある(下の「Project の範囲」) |
| `default_model` | `n` で Claude Code を起動するときに `--model` に渡す。無ければ付けない |

### Project の範囲

Project は、AI が気にするディレクトリの範囲を決める。範囲は `root` と、`subdirs` に書いた `root` の外のディレクトリ。

| `subdirs` の書き方 | 意味 |
|---|---|
| `/` か `~` で始まるパス(`~/ghq/github.com/org/other-repo`) | `root` の外のディレクトリ(別のリポジトリなど)。Project の範囲に入る。`n` で起動する Claude Code に `--add-dir` で渡すので、Claude がそこも読み書きできる |
| 相対パス(`lookml`) | `root` の下のディレクトリ。`n` / `s` で、起動する場所として選べる |

- `n` は `root`(か、選んだ `root` の下のディレクトリ)で `claude --add-dir <root の外のディレクトリ> ...` を打ち込む。`r`(再開)も同じ引数を付ける。起動する場所が `root` の外のディレクトリのときは、`root` のほうを `--add-dir` で渡す
- セッションは cwd で振り分ける。cwd が範囲のどれかと同じか、その下にある Project のうち、一致したディレクトリが一番長いものに入る(入れ子の Project では内側が勝つ。同じ長さなら `projects.json` で先に書いたほう)
- `root` の外のディレクトリで動いているセッションは、行の先頭に `[other-repo]` のようにそのディレクトリ名が付く
- cwd は、稼働中なら `~/.claude/sessions/*.json` の `cwd`、終了済みなら Note の冒頭の `cwd:`、それも無ければ会話記録(`~/.claude/projects/*/<セッション ID>.jsonl`)から取る
- ファイルが無ければ Project は空で、すべて `(other)` に入る
- JSON として読めないとき、`root` が存在しないとき、名前が重なるときは、画面の下に警告を出して動き続ける(読めないときは Project を空として扱う)
- 一覧は動いている間もファイルを読み直す。書き換えると1秒ほどで反映される

### 画面で設定を見る・足す・直す

PROJECTS の階層では、左の下(SESSIONS の階層で Note が出る場所)に、選んでいる Project の設定が出る。区切り線は `─ PROJECT`。

```
─ PROJECT ──────────────────
 # hr-data-analytics
 人事データの集計
 
 root: ~/ghq/github.com/org/hr-data-analytics
 subdirs: lookml, dbt
 more dirs (claude --add-dir): ~/ghq/github.com/org/other-repo
 default_model: fable
 
 sessions: 2 active, 3 ended shown
```

| キー | 動き |
|---|---|
| `N`(Shift + n) | 新しい Project を足す。PROJECTS でも SESSIONS でも効く |
| `e`(PROJECTS) | 選んでいる Project の設定を直す。入力欄にいまの値が入って出る。`(other)` には設定が無い |

どちらも、左の下に入力欄が1行ずつ出る。打っている項目が反転で示される。Project に含めるディレクトリ(`DIR`)は1行に1つで、いくつでも書ける。

```
 PATH   ~/ghq/github.com/org/hr-data-analytics
 NAME   hr-data-analytics
 DESC   (none)  what this project is
 MODEL  (none)  --model for n
 DIR    ~/ghq/github.com/org/semantic-layer
 DIR    ~/ghq/github.com/org/other-repo_
 DIR    (add a directory)  lookml or ~/ghq/other-repo
```

| 項目 | 内容 |
|---|---|
| `PATH` | Project のディレクトリ(`root`)。`/` と `~` で始まらないパスは、ホームディレクトリからの相対として扱う |
| `NAME` | 一覧に出す名前。足すときは、打つまで `PATH` のディレクトリ名が入っている。打ち直せばその名前になる。空のまま足すとディレクトリ名 |
| `DESC` | Project の説明(`description`)。設定の先頭に出る。空なら無し |
| `MODEL` | `n` で Claude Code を起動するときの `--model`(`default_model`)。空なら付けない |
| `DIR` | Project に含めるディレクトリ(`subdirs`)。1行に1つ。`/` か `~` で始めると `PATH` の外のディレクトリ(Claude Code に `--add-dir` で渡す)、相対パスは `PATH` の下のディレクトリ(`n` / `s` で起動する場所として選べる) |

- `DIR` の最後の行はいつも空。そこに打つと、その下にまた空の行が足されるので、続けていくつでも書ける。消したい行は `Ctrl-u` で空にする(空の行は書かれない)
- `Enter` で次の項目へ。最後の空の `DIR` の行で `Enter` を押すと `projects.json` に書かれ、一覧でその Project が選ばれる
- 直すときに名前を変えると、Note の `project: 古い名前` も新しい名前に書き換える。`projects.json` に利用者が足したほかの項目は残す
- `↑` / `↓` で項目を移る(足す前に戻って直せる)
- `Tab` でディレクトリ名を補う。`PATH` ではそのパス、`DIR` では、相対パスは `PATH` の下から、`/` か `~` で始まるものはそのパスから補う。候補が複数あれば、共通する先頭まで補って候補を上の行に出す
- `(other)` の行を選んで `N` を押すと、その行の作業ディレクトリが `PATH` に最初から入っている(ホームディレクトリのときは `~/`)
- `Backspace` で1文字消す。`Ctrl-u` でその項目を全部消す。`Esc` で取り消し。入力している間、ほかのキーは受けない
- `PATH` がディレクトリでない、同じディレクトリが登録済み、同じ名前がある、`DIR` に無いディレクトリがある、のときは足さずに理由を出し、直す項目へ移る

コマンドでもできる。

```sh
meme-workflow project add ~/ghq/github.com/org/hr-data-analytics
meme-workflow project add ~/work/zaimu --name zaimu
```

コマンドで指定できるのはパスと名前だけ。`description` / `subdirs` / `default_model` は、画面(`N` / `e`)か、ファイルを直接編集して書く。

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
| `n` | その Project で Claude Code を新しく起動する | 同左 |
| `s` | その Project でシェルの窓を作る | 同左 |
| `x` | — | Claude Code セッション(それ以外はペイン)を閉じる |
| `e` | Project の設定を直す | Note を `$EDITOR` で開く |
| `r` | — | 終了したセッションを再開する |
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

- `subdirs` のある Project では、先にディレクトリを選ぶ。左の一番下に `Dir:  [1] . (root)  [2] lookml  [3] dbt` と出るので、番号を押す。`Esc` で取り消し。選んでいる間、ほかのキーは受けない
- `subdirs` の無い Project では、`root` でそのまま作る。`(other)` ではホームディレクトリで作る
- 窓は、`mw-<Project 名>` という tmux セッション(無ければ作る)に `new-window` で作る。`(other)` は `mw-other`。この名前を利用者が意識する必要はない
- `n` は、その窓のシェルに `claude`(`default_model` があれば `claude --model <値>`)を打ち込む。`s` は何も打ち込まない
- 作った窓は右に出て、そのまま中に入る。選んでいる行もその窓に移るので、NOTE にはその窓のもの(Claude Code が起動するまでは `No Claude Code session`)が出る。Claude Code が起動すると、同じ行がそのセッションになる
- `r` も同じ仕組みで、元の作業ディレクトリの窓を作り、`claude --resume <セッション ID>` を打ち込む。作業ディレクトリが分からない、または無くなっているセッションは再開しない
- `mw-*` 以外の tmux セッションで動いている Claude Code も、ペインが分かれば同じように右に出せる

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
| `# 目的` | 最初の行が一覧に出る |

- `e` で開くと、md が無ければ雛形から作る。このとき、分かっている作業ディレクトリを `cwd:` に入れる。既にある Note は書き換えない
- ユーザも Claude も同じファイルを直す

### いまできていないこと

Note を Claude が自分から読み書きする経路は、まだ繋がっていない。

- 下の hook は作ってあるが、`~/.claude/settings.json` に登録していない
- meme-gtd-workflow の skill は Note を書かない
- Note が更新されていないことを Claude に気づかせる仕組みは無い

いま Note に内容が入るのは、ユーザが `e` で書いたときと、Claude に直接頼んだときだけ。

### hook(未登録)

`hooks/note-sync.py` は、ユーザの発言のたびに動かす hook。

- Note が前回渡したときから変わっていれば、内容を Claude に渡す
- Note が無いセッションでは、最初の発言のときに Note のパスと書き方を1回だけ渡す

登録するときは、`~/.claude/settings.json` の `hooks.UserPromptSubmit` に追加する。

```json
{ "hooks": [ { "type": "command", "command": "python3 ~/projects/meme-workflow/hooks/note-sync.py" } ] }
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

Claude Code セッションが動いているかは、`~/.claude/sessions/` に記録があり、その pid のプロセスが生きていることで判断する。

## 構成

| ファイル | 内容 |
|---|---|
| `meme_workflow/data.py` | 記録と `projects.json` の読み取り、一覧の組み立て、表示の整形。tmux にも画面にも触らない |
| `meme_workflow/tui.py` | 管理用のセッション、ペインの貸し借り、キーの処理 |
| `meme_workflow/cli.py` | コマンドの入口 |
| `hooks/note-sync.py` | Note を Claude に渡す hook |
| `tests/test_meme_workflow.py` | 単体テスト |
| `tests/e2e.sh` | 専用の tmux サーバーで、管理画面の操作を通しで確かめる |

依存は Python 標準ライブラリだけ(Python 3.9 以上)。tmux が必要。

## テスト

```sh
python3 -m unittest discover -s ~/projects/meme-workflow/tests
bash ~/projects/meme-workflow/tests/e2e.sh
```

どのディレクトリからでも実行できる。
