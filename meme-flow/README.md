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

`doctor` は、設定の誤り、`git`・`tmux`・`mgtd`・`claude` が見つかるか、記録の大きさを出す。直すことがあれば終了コードは 1。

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
mflw sub start --title "原因を調べる" --mode read --file request.md
```

ID を出してすぐ返る。起動した端末を閉じても動き続ける。

```bash
mflw sub wait s-20270102-153012-4f2a
```

全部終わるか、時間(既定は100秒)が来るまで待ち、終わったものの報告を出す。時間切れでも、sub が失敗していても、終了コードは 0。結果は出力の状態で見る。

| コマンド | 動き |
|---|---|
| `mflw sub show ID` | 状態、報告、commit していないファイル、トークン、記録の場所。`--request` で依頼の原文 |
| `mflw sub list` | 動いているものと直近20件。`--all` で全部 |
| `mflw sub watch ID` | 発言と道具の呼び出しを流し、終わったら報告を出す |
| `mflw sub stop ID` | 止める |

依頼は次の形で書く。`# 完了条件` で始まる行が無ければ、起動せずに断る。

```markdown
# 目的
# 対象
# 変えてよい範囲
# 完了条件
# 分かっていること
```

- `--mode edit` は、git の本体の checkout では断る。`git worktree add` で作った場所を `--cwd` で指定する。同じ場所では、同時に1つだけ動かす。
- 続きは、前の報告を添えて新しい sub に頼む。
- 状態の `succeeded` は「報告が返った」という意味で、内容の正しさは示さない。`lost` は、見届けるプロセスがいなくなったもの。`sub stop` で、残った製品を止めて記録を閉じる。
- sub は `MGTD_ACTOR=ai` で動くので、`mgtd` の書き込みは AI のものとして残る。
- 製品とモデルの既定は、設定で変える。

```toml
[sub]
product = "claude"
model = "opus"
```

記録は `~/.local/state/meme-flow/sessions/<ID>/` にある。`context.md` が実際に渡した全文、`raw.jsonl` が製品の出力。

## parent: 同じ宛先に頼み続ける

```bash
mflw parent add gtd-web --project meme-gtd
```

```bash
mflw parent run gtd-web --task 2377 --file request.md
```

頼むたびに新しいセッションで動く。話は、最初に渡すコンテクスト(Project、Article、Task、現在地、直前のセッション)でつながる。parent は調査や実装を sub に頼んで一度終わり、sub がすべて終わると、報告と一緒にまた起きる。

| コマンド | 動き |
|---|---|
| `mflw parent list` | 状態、Task、待っている数、最後のセッションのトークン |
| `mflw parent show NAME` | 直近の報告と、まだ読んでいない報告の全文、待っているもの。`--session ID` で前のもの |
| `mflw parent stop NAME` | 動いているセッションを止める。待っているものは、次に頼んだときに始まる |
| `mflw context show NAME` | 次に渡すコンテクストを出す。起動しない |

- 同時に動くセッションは、1つの parent に1つ。動いている間に頼んだものは待ち、順に始まる。
- 状態は `running`、`waiting`(sub を待っている)、`needs you`(人が見る必要がある。まだ読んでいない報告も含む)、`idle`。報告は、人が `parent show` で出すと読んだことになる。人の依頼が無いまま報告で10回起きると、`needs you` で止まる。次に頼むと続く。
- 進み具合は `tmux attach -t mf-NAME` で見える。
- `mgtd` が失敗したら起動しない。頼んだときなら、依頼を預からずに理由を出す。待っていたものなら、残して `parent list` に理由を出し、次に頼んだときにやり直す。
- parent はファイルを変える道具を持たない。commit、push、PR の作成は行い、merge は行わない。

### 対話

```bash
mflw parent open gtd-web --task 2377
```

同じコンテクストで対話を始め、tmux に入る。動いている対話があれば、そこに入る。離れるときは tmux の detach(既定は `Ctrl-b` `d`)。対話は動き続ける。

```bash
mflw parent new gtd-web --task 2377
```

動いている対話を終わらせて記録し、同じペインで新しく始める。話した内容は、次のコンテクストの「直前のセッション」に入る。

- **会話の入れ替えは `parent new` で行う。** 製品の中で `/clear` すると、別の会話記録になり、コンテクストも入らない。
- 1回だけ動かすセッション(`parent run`)が動いている間は、`open` も `new` も断る。待つか、`parent stop` で止める。
- 対話の間に届いた依頼と sub の報告は待ち、製品を終わらせると始まる。`parent stop` か tmux を閉じて終わらせたときは、次に頼むまで始まらない。
- 初めてのフォルダでは、製品がそのフォルダを信頼するかを尋ねる。
- 会話記録は製品の内部の形式なので、製品の版が変わると読めなくなることがある。写しは残り、`mflw doctor` に出る。

```toml
[projects.meme-gtd]
articles = [2377]            # parent と sub に、全文を渡す Article

[parents.gtd-web]
project = "meme-gtd"
model = "opus"
role = "roles/web.md"        # 役割の文章。config.toml からの相対パス。無くてもよい
```

`gtd_project` があれば、その Project の Article の題も渡す(100件まで)。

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

## 画面: 全部を1画面で見て、操作する

```bash
mflw
```

左に parent、sub、server の一覧、右に選んだものの画面が出る。tmux のセッション `meme-flow` の中で動く。

| 印 | 状態 | 意味 |
|---|---|---|
| `!` | `needs you` | 人が見る必要がある。失敗、自動で起きる回数の上限、まだ読んでいない報告。Project の中で一番上に出る |
| `*` | `running` | 依頼の作業中 |
| `~` | `waiting` | 頼んだ sub を待っている |
| `>` | `talking` | 対話中 |
| `o` | `idle` | 何も動いていない |

| キー | 動き |
|---|---|
| `j` `k` / `g` `G` | 1行ずつ / 先頭と末尾 |
| `Ctrl-j` `Ctrl-k` | 次 / 前の Project へ移る。右の中にいるときも使え、移った先でも右の中にいる |
| `Enter` `i` | 右に入る。一覧へは `Ctrl-q` で戻る。server では、出力をさかのぼって読める |
| `p` / `R` | 対話を始めるか、動いている対話に入る / 会話を入れ替える |
| `s` | 対話をせずに、1回だけの依頼を預ける(`parent run` と同じ)。`$EDITOR` で書く。相手が作業中や対話中なら待ち、空いたら始まる |
| `e` | `s` で預けた依頼の、最後の報告を `$PAGER` で読む。読むと `needs you` が消える |
| `c` | 次に渡すコンテクストを見る |
| `x` | 選んだものを止める |
| `r` / `R` / `e` | server を起動する / 起動し直す / 登録を直す |
| `n` / `N` / `S` | parent / Project / server を足す |
| `h` / `J` `K` | 終わった sub を出さない / 左の下段を送る |
| `q` | 画面を離れる。動いているものは止めない |

- 操作は、同じことをするコマンドを別のプロセスで動かす。途中で画面を閉じても、最後まで進む。
- 依頼を預けられなかったときは、書いたものが残る。同じ parent で `s` を押すと続きから書ける。
- 終わった sub は、parent ごとに新しい5件まで出す。全部は `mflw sub list --all`。
- **tmux のセッション `meme-flow` を直接消さない。** 右に出している parent や server も一緒に終わる。離れるときは `q`。

## log: 過去の作業を探す

セッションが終わると、依頼、発言、道具の呼び出しと結果が `events.jsonl` に残る。

```bash
mflw log search 索引 --error --since 2027-01-01
```

| コマンド | 動き |
|---|---|
| `mflw log search 語...` | すべての語を含むもの。新しい順に20件。`--task`、`--parent`、`--tool`、`--error`、`--since` で絞り、`--offset` で続きを出す |
| `mflw log show ID` | 1件の全文。`ID` は検索の結果に出る `セッションID:n`。200行まで出し、続きは `--lines A-B` |
| `mflw log around ID` | 同じセッションの前後。`-n` で件数 |
| `mflw log sessions` | セッションの一覧 |
| `mflw log rebuild [ID]` | 履歴を製品の出力から作り直す |

- 4,000文字を超える結果は、先頭の1,000文字だけを検索する。全文は `log show` で読める。
- 親の中(`MEME_FLOW_PARENT` があるとき)から呼ぶと、その親と、その親が起動した sub だけを探す。`--all` で全体。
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
