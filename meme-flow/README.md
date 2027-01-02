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
