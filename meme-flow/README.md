# meme-flow

AI の作業を短いセッションで動かし、長い出力を会話に入れないための CLI。コマンド名は `mflw`。

現行の `meme_workflow/`(Python 版)とは独立していて、並べて使える。

## 導入

旧版の meme-flow を入れたことがあるときは、先に外し、`~/.local/state/meme-flow` と `~/.config/meme-flow` を別の場所へ移す。

```bash
cargo uninstall meme-flow
```

```bash
cargo install --path meme-flow --locked
```

```bash
mflw doctor
```

`doctor` は、設定の誤り、`git`・`tmux`・`mgtd`・`claude` が見つかるか、Skill の置き場所、記録の大きさを出す。直すことがあれば終了コードは 1。

## Project の登録

```bash
mflw project add ~/work/meme-gtd --gtd-project 3
```

`~/.config/meme-flow/config.toml` に足される。`run` で使うコマンドは、設定に直接書く。

```toml
[projects.meme-gtd]
root = "~/work/meme-gtd"     # 本体の checkout
gtd_project = 3              # meme-gtd の Project ID。無くてもよい

[projects.meme-gtd.run]
test = "pnpm --filter meme-gtd-api test"
build = "pnpm build"
```

`mflw project list` で一覧、`mflw project show NAME` で設定と使える `run` の名前を出す。

## run: 長い出力を会話に入れない

```bash
mflw run test
```

```bash
mflw run test -- --grep "一部だけ"
```

```bash
mflw run -- cargo test
```

- 出力が 2,000 文字以下なら全文を出す。超えたらファイルに保存し、終了コード、エラーの行、末尾、保存した場所だけを出す。
- 終了コードは、動かしたコマンドのもの。シグナルで終わったときは 128 + 番号。
- Project は現在のフォルダから決まる。worktree の中でも、本体の Project の設定で、**worktree のファイルに対して**動く。
- 標準入力は空。端末から切り離して動かすので、質問をするコマンドは使えない。

## sub: 1つの依頼で起動し、報告して終わる

```bash
mflw sub start --wait "テストを流し、失敗だけ報告"
```

終わるのを100秒まで待ち、報告を出す。`--wait` を付けなければ、ID を出してすぐ返る。どちらも、起動した端末を閉じても動き続ける。

```bash
mflw sub wait s-20270102-153012-4f2a
```

全部終わるか、時間(既定は100秒)が来るまで待ち、終わったものの報告を出す。時間切れでも、sub が失敗していても、終了コードは 0。結果は出力の状態で見る。

| コマンド | 動き |
|---|---|
| `mflw sub show ID` | 状態、報告、commit していないファイル、トークン、記録の場所。`--request` で依頼の原文 |
| `mflw sub list` | 動いているものと直近20件。`--all` で全部 |
| `mflw sub stop ID` | 止める |

結果を読んで判断する雑用に使う。テストを流すだけなら `mflw run` で足りる。

- 長い依頼は `--file PATH`、標準入力からは `--file -` で渡す。
- `--title` を省くと、依頼の最初の行(見出しは除く)が題になる。
- 既定は `--mode read`。難しいものは `--model opus` のように、強いモデルを指定する。
- 渡すのは依頼の文だけ。決まりや前提は足さないので、要ることは依頼に書く。
- sub は commit、push、merge と、別の sub の起動ができない。
- `--mode edit` は、git の本体の checkout では断る。`git worktree add` で作った場所を `--cwd` で指定する。同じ場所では、同時に1つだけ動かす。
- 続きは、前の報告を添えて新しい sub に頼む。
- 状態の `succeeded` は「報告が返った」という意味で、内容の正しさは示さない。`lost` は、見届けるプロセスがいなくなったもの。`sub stop` で、残った製品を止めて記録を閉じる。
- sub は `MGTD_ACTOR=ai` で動くので、`mgtd` の書き込みは AI のものとして残る。
- モデルは、設定に製品ごとに書く。雑用に使うので、軽いものを選ぶ。書いていない製品は、`--model` を付けなければ起動しない。製品は `--product` で選ぶ。

```toml
[sub]
product = "claude"           # --product を省いたとき。無ければ claude

[sub.models]
claude = "haiku"
```

記録は `~/.local/state/meme-flow/sessions/<ID>/` にある。`request.md` が渡した依頼、`raw.jsonl` が製品の出力。

## slot: 人と話す居場所

```bash
mflw slot new gtd-web --project meme-gtd --task 2377
```

slot(枠)を作り、tmux の中で対話を始めて入る。離れるときは tmux の detach(既定は `Ctrl-b` `d`)。対話は動き続ける。

slot は長く残り、中の会話は短く入れ替える。会話の最初には何も渡さない。続きから始めるための事実(Task、現在地、今の場所、直前のセッションなど)は `mflw context show` が返すので、AI が読みに行く。

`mflw` は道具で、仕事の進め方は持たない。進め方は Skill [`skills/mflw/SKILL.md`](skills/mflw/SKILL.md) に書いてある。設定ファイルの隣の `skills/` に置くと、**slot の対話だけ**が使える。sub と、`mflw` を通さない会話には渡らない。文章を変えても `mflw` を入れ直さなくてよい。変えた文章は、次に始める対話から使われる。

```bash
mkdir -p ~/.config/meme-flow/skills
```

```bash
ln -s "$PWD/meme-flow/skills/mflw" ~/.config/meme-flow/skills/mflw
```

```bash
mflw slot renew gtd-web
```

動いている対話を終わらせて記録し、同じペインで新しく始める。**会話の入れ替えはこれで行う。** 製品の中で `/clear` すると、別の会話記録になり、次の対話に伝わらない。

| コマンド | 動き |
|---|---|
| `mflw slot open NAME` | 対話に入る。無ければ始める |
| `mflw slot task NAME ID` | Task を替える。`0` で外す。動いている対話は入れ替わる |
| `mflw slot stop NAME` | 対話を止める。slot は残る |
| `mflw slot close NAME` | slot とペインを消す。対話が動いていれば断る。記録と worktree は残る |
| `mflw slot list` | 状態、Task、ブランチ、動いている sub の数。本体に commit していないファイルがあれば `main dirty` |
| `mflw slot show NAME` | 詳しい状態と、前の対話の最後の発言 |
| `mflw context show [NAME]` | 続きから始めるための事実を出す。対話の中では名前を省ける |

- 状態は `busy`(AI が作業中)、`idle`(人の入力待ち)、`open`(動いているが、どちらか分からない)、`stopped`、`failed`(理由も出す)。`busy` と `idle` は製品の内部の記録から読むので、製品の版が変わると `open` になることがある。
- これらは人が使う。AI の対話の中からは断る。
- 始められなければ理由を出し、`slot list` にも残す。
- 初めてのフォルダでは、製品がそのフォルダを信頼するかを尋ねる。
- 会話記録は製品の内部の形式なので、製品の版が変わると読めなくなることがある。写しは残り、`mflw doctor` に出る。

### worktree

編集すると決まったら、AI が対話の中で `mflw slot worktree ブランチ名` を呼ぶ。本体の `.claude/worktrees/` に worktree を作り(もうあれば、それを使う)、slot に付ける。会話は続いたまま、そこで編集する。次の対話は、最初からそこで始まる。

- 新しいブランチは、`origin` の既定のブランチから作る。`fetch` はしない。
- `--off` で外し、本体に戻る。外した worktree は消さない。
- Task を替えると、その Task で最後に使った worktree に移る。無ければ本体に戻る。
- 1つの worktree を使えるのは1つの slot だけ。編集する sub が動いている間も、対話は始められない。逆に、対話が動いている worktree では、編集する sub を断る。
- 対話の中で本体のファイルが変わると、次に `mflw run` か `mflw slot worktree` を動かしたときに警告が出る。

### 設定

```toml
[projects.meme-gtd]
articles = [2377]            # context show に全文を出す Article
product = "claude"           # 無くてもよい。既定は claude

[projects.meme-gtd.models]
claude = "opus"              # 製品ごとの、対話に使うモデル。無いと始まらない
```

`gtd_project` があれば、その Project の Article の題も出す(100件まで)。

## 画面: すべての slot と server を見て操作する

```bash
mflw
```

左に slot と server の一覧、右に選んだもののペインが出る。右は本物のペインなので、そのまま話せる。

| キー | 動き |
|---|---|
| `j` `k` / `Ctrl-j` `Ctrl-k` | 行の移動 / Project の移動(右の中からも効く) |
| `Enter` `i` | 対話に入る。無ければ始める。server の行では、出力をさかのぼって読む |
| `n` | 名前を聞いて slot を作り、対話に入る |
| `r` `R` | 対話を入れ替える。止まっていれば始める |
| `t` | Task を替える。`0` で外す。動いている対話は入れ替わる |
| `x` | 対話を止める |
| `D` | slot を消す。対話が動いていれば断る |
| `N` | Project を足す。モデルは設定に書く |
| server の行の `r` / `R` / `x` | 起動 / 起動し直し / 停止 |
| `Ctrl-q` / `q` | 右から一覧へ戻る / 画面を離れる |

- 動いている対話を終わらせる `r` と `x`、`D`、server の `R` と `x` は、y/n を聞く。
- 印は `*` が作業中、`>` が人の入力待ち、`~` が動いているがどちらか分からない、`o` が停止、`!` が失敗。右の `81k` は、対話がいまモデルに渡している長さ(トークン)。大きくなったら `r` で入れ替える。
- `main dirty` は、その Project の本体に commit していないファイルがあること。
- 下に、選んだ slot の Task の題と現在地を出す(30秒ごとに読み直す)。
- 操作は `mflw` のコマンドを別のプロセスで動かす。画面を閉じても、動いているものは止まらず、操作も最後まで進む。
- 画面は専用の tmux セッション `meme-flow` で動き、選んだペインを元の場所から借りる。画面が途中で落ちても、次に開いたときに元へ戻す。

## server: 裏で動かしておくもの

```bash
mflw server add meme-gtd/mcp --port 3100 --cwd packages/mcp -- node dist/index.js
```

```bash
mflw server start meme-gtd/mcp
```

登録は `config.toml` に足される。Project の中で呼ぶときは、`meme-gtd/` を省ける。

```toml
[projects.meme-gtd.servers.mcp]
command = ["node", "dist/index.js"]
port = 3100                  # 表示するだけ。無くてもよい
cwd = "packages/mcp"         # root からの相対パス。省くと root
```

| コマンド | 動き |
|---|---|
| `mflw server list` | ポート、状態、その状態になってからの時間。自分から終わったものには終了コードも出す |
| `mflw server stop NAME` / `restart NAME` | 終わるのを待って、止める / 起動し直す |
| `mflw server logs NAME` | 出力の末尾。止まった後も読める。`--lines` で行数、`--grep` で語を含む行だけ |
| `mflw server start --all` | 前に起動し、自分で止めていないもののうち、止まっているものをすべて起動する |
| `mflw server remove NAME` | 登録を消す。動いていれば断る |
| `mflw server autostart install` / `remove` | ログイン時に `start --all` を1回だけ動かす / やめる(macOS だけ)。結果は `~/.local/state/meme-flow/autostart.log` |

- 利用者のシェルの設定を読んでから動かす。引数はそのまま渡るので、パイプや `&&` は `-- sh -c "..."` と書く。
- 落ちても、自動では起動し直さない。
- 止めるときは終了の合図(SIGTERM)を送り、10秒待つ。終わらなければ、残った PID を出して失敗にする。強制終了はしない。残っている間は、次の起動も断る。
- worktree の中のフォルダでは、登録も起動も断る。
- 動いている間に Project や server の名前を変えると、操作できなくなる。先に止める。変えてしまったときは `list` に出るので、元の名前に戻して止める。
- tmux のセッション `meme-flow-server` で動く。現行の meme-workflow で動かしているものは、そちらで止めてから登録する。

## log: 過去の作業を探す

セッションが終わると、依頼、発言、道具の呼び出しと結果が `events.jsonl` に残る。

```bash
mflw log search 索引 --error --since 2027-01-01
```

| コマンド | 動き |
|---|---|
| `mflw log search 語...` | すべての語を含むもの。新しい順に20件。`--task`、`--slot`、`--tool`、`--error`、`--since` で絞り、`--offset` で続きを出す |
| `mflw log show ID` | 1件の全文。`ID` は検索の結果に出る `セッションID:n`。200行まで出し、続きは `--lines A-B` |
| `mflw log around ID` | 同じセッションの前後。`-n` で件数 |
| `mflw log sessions` | セッションの一覧 |
| `mflw log rebuild [ID]` | 履歴を製品の出力から作り直す |

- 4,000文字を超える結果は、先頭の1,000文字だけを検索する。全文は `log show` で読める。
- slot の中(`MEME_FLOW_SLOT` があるとき)から呼ぶと、その slot の対話と、そこから起動した sub だけを探す。`--all` で全体。
- 履歴と、退避した出力(`outputs/`)では、鍵やパスワードの形をした値を `[redacted]` に替える。製品の出力の写し(`raw.jsonl`)と、セッションの外で使った `run` の出力は替えない。

## 共通

- `--json` を付けると JSON で出す。
- 終了コードは、0 が成功、1 が失敗、2 が引数か設定の誤り。
- 記録は `~/.local/state/meme-flow`。`MEME_FLOW_STATE` と `MEME_FLOW_CONFIG` で場所を変えられる。

## 開発

`meme-flow/` の中で動かす。

```bash
cargo test --locked
```

```bash
cargo clippy --locked --all-targets -- -D warnings
```

テストは `src/` の中に書き、外部のプログラムを1つも起動しない。子プロセスは `src/process.rs` だけが作り、テストの中で呼ばれると panic する。外部を呼ぶ所は、merge の前に実物で確かめ、結果を PR に書く。
