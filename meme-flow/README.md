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
