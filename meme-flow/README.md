# meme-flow

複数の AI の親(Parent)が、互いに、また本人と、依頼・質問・返事・訂正をやり取りし、担当(Sub)を動かすための基盤。Rust で書く。

同じリポジトリの meme-workflow(Python)とは別のもので、並べて使える。記録・設定・tmux・ロックは共有せず、互いの記録も読まない。

まだ作っている途中で、次のものは入っていない。呼ぶと `unsupported` のエラーになり、何も変えない。

- 画面(引数なし、`ui`、`placeholder`、`reload`)

## 作る

Rust 1.89 以上で、このフォルダで動かす。

```sh
cargo build --release --locked
./target/release/meme-flow doctor
```

## 置き場と設定

| もの | 既定 | 替える環境変数 |
| --- | --- | --- |
| 記録(`flow.db`)、ロック、管理プロセスのログ | `~/.local/state/meme-flow` | `MEME_FLOW_STATE_DIR` |
| 設定(`config.json`) | `~/.config/meme-flow` | `MEME_FLOW_CONFIG_DIR` |

```json
{
  "version": 1,
  "default_model": "main",
  "models": {
    "main": {"kind": "anthropic", "model": "MODEL_ID", "auth": {"env": "NAME_OF_VARIABLE"}}
  },
  "projects": [
    {"name": "demo", "root": "~/work/demo", "subdirs": [], "description": "", "default_model": "", "skills": []}
  ]
}
```

- `auth` には、認証情報そのものではなく、どこから取るかを書く。`{"env": "名前"}` か、標準出力に出すコマンド `{"command": ["program", "arg"]}`。環境変数は、管理プロセスを起動したときのものを使う
- `skills` は、毎回の入力に入れる指示のファイル。`root` からの相対パスで書ける
- `limits` は省ける。`{"running": 4, "per_project": 2, "depth": 8}` が既定で、`running` は同時に動かす親の数、`per_project` は Project ごとの数、`depth` は依頼や質問のためにさらに頼んだり聞いたりできる深さ。深さを超えた依頼は送られず、本人に知らせる
- `project add` は `projects` に足すだけで、ほかの項目は変えない

## 使う

```sh
meme-flow project add ~/work/demo
meme-flow parent open --project demo
meme-flow agent send --to AGENT_ID --request-id KEY --text "依頼の本文"
meme-flow manager start
meme-flow events wait --agent AGENT_ID --after SEQ --timeout 60
meme-flow agent show AGENT_ID
```

使い方の一覧は `meme-flow --help`、それぞれの引数は `meme-flow agent send --help` のように見る。AI に渡す操作の手順は `meme-flow skills get operations`。

親は、Project のフォルダの中を読み書きできる(権限は `read` と `write`)。

- `master open`: 親どうしの調整をする Master を開く。置き場ごとに1つ。開いただけではモデルを動かさない
- `session handoff --title 題 --prompt-file - --request-id KEY`: 新しい親を作り、指示を依頼として渡す。同じ KEY では1つしか作らない。引き継ぎ元が分かれば、そこに残っている依頼・質問・担当を記録し、後継の入力にも入れる。受け持ちは移さない
- `agent cancel --request REQUEST_ID --request-id KEY --text 理由`: 依頼と、そのために頼んだものを取り消す。済んだ操作は残る。本人の依頼は本人だけが取り消せる
- `agent approve --in-reply-to EVENT_ID --request-id KEY [--refuse]`: 求められた操作1つを承認するか断る。本人だけができる。何を承認するかは、先に `agent show` の `approvals`(`action`・`target`・`version`・`body`)で確かめる。対象・版・中身が変われば効かない

### 担当(Sub)

`worker start` は、Claude Code か Codex の CLI を、1つの仕事の担当として動かす。親は同じことをツール(`worker_start` など)で行う。担当は管理プロセスが止まっていても終わりまで動き、結果は記録に残る。担当が `ask` で聞いたことに親が答えると、同じ担当が続きを始める。

- 続きの頼み・停止・受領ができるのは、始めた親だけ。一覧と結果は誰でも読める
- `--mode edit` は、git の本体の checkout では断る
- config.json の `worker` に、既定の `provider` と `model`、親ごとの同時に動かす数 `max_parallel`、CLI の前に付けるコマンド `command_prefix` を書ける。`max_parallel` のほかは Project ごとにも書ける

### 担当の worktree

担当の CLI に渡す環境変数は、`src/worker/environment.rs` に挙げたものだけ。`worker.command_prefix` のコマンドがほかの変数を使うなら、そのコマンドの中で用意する。

書く権限のある親は、ツール `worktree_add` で、編集する担当のための worktree を作る。場所は `.claude/worktrees/名前`、ブランチは `名前`、始まりは本体の checkout がいま出している commit。依頼ごとに1つで、続きの修正も同じものを使う。

使った親(交代先と引き継ぎ先も含む)が全部止まって1分たつと、管理プロセスが片付ける。worktree ごと `MEME_FLOW_STATE_DIR` の `worktrees/` へ移し、中身は消さない(`target` や `node_modules` も残り、その分の容量を使う)。そのときの commit は `refs/meme-flow/saved/ID` でも残す。ブランチは消さない。親を再開するか、その場所で担当を動かすと、元の場所に戻る。片付けている間にブランチが進んでいれば、片付けたときの commit のまま、ブランチを外した状態で戻る。

次のものは片付けない。理由は管理プロセスのログに出て、間を空けてやり直す。

- `worktree_add` で作ったものではない
- 担当が動いているか、meme-flow の外の会話が担当を動かした
- 中を使っているプロセスがある(`lsof` で調べる)
- Project のフォルダ、`git worktree lock` したもの、中に別のリポジトリや submodule があるもの
- `MEME_FLOW_STATE_DIR` と別のボリュームにある

### 出力

`--json` を付けると、1行の JSON を標準出力に出す。成功は `{"v": 1, "ok": true, "data": …}`、失敗は `{"v": 1, "ok": false, "error": {"code", "message", "retryable"}}`。付けなければ、結果は標準出力、エラーは標準エラーに出る。終了値は、成功が 0、引数の誤りが 2、そのほかの失敗が 1。

送ったものがどこまで進んだかは、`status` と `waiting_for` で分かる。

| `status` | 意味 |
| --- | --- |
| `stored` | 保存済み。まだ読まれていない |
| `presented` | 実行 `run_id` の入力に入れた |
| `received` | それを読んだモデルの答えが返った |
| `handled` | 処理を終えた |

| `waiting_for` | 進むために要ること |
| --- | --- |
| `manager` | 管理プロセスが止まっている。保存済みで、実行を待っている。`manager start` で始まる |
| `resume` | 止めてあるか、失敗している。`agent resume ID` で続ける |
| `run` | 順番か、次の区切りを待っている。することは無い |
| `reply` | 本人の返事を待っている。`agent reply` で答える |
| `approval` | 本人の承認を待っている。`agent approve` で答える |
| `agent` | ほかのエージェントに頼んだか聞いたものを待っている |

`agent show` と `events` の `requests` には、依頼ごとの `state` と、誰の何を待っているか(`waiting_on`)、待ちの種類(`wait`。`cycle` は互いに待っていて進めない、`unobservable` は動いているか分からない)が出る。交代した親には、移った先が `transferred_to` に出る。

`events wait` は見ているだけで、待っていなくても配送は進む。`events ack` は、自分が読んだ位置だけを進める。照会のコマンドは、記録を書き換えない。

### 誰が送ったか

送った人は、コマンドの接続元から決まる。本文や引数で名乗っても変わらない。

- **human(本人)**: 標準エラーが端末につながっていて、AI の道具から呼ばれていないとき
- **program**: それ以外。スクリプトと、Claude Code や Codex などから動かしたコマンドが入る

AI の道具かは、その道具が渡す環境変数と、呼び出し元のプロセスの名前で見分ける。確かめられなければ program として扱う。いまの判定は `meme-flow doctor` の `caller` に理由と一緒に出る。本人宛ての質問には、program からは答えられない。

自分の端末なのに program になるときは、`caller` の `reason` を見る。AI の道具の中で tmux サーバーを起動すると、その環境変数が後から開くペインにも残る。

これは取り違えを防ぐためのもので、同じ利用者の権限で動くプログラムが意図して本人を装うことまでは防げない。

## 現行との違い

CLI の形は、meme-workflow の出力を採った `contract/*.json` と比べている。意図した違いは、理由と一緒に [contract/differences.json](contract/differences.json) に書く。そこに無い違いと、もう無い違いがあれば、試験が失敗する。

meme-flow に持たせるかが決まっていないもの: `adopt`、`context`、`path`、`note`、`server`、`simulator`、`skills install`、`events` と `parent open` の `--context`、meme-workflow の設定と記録の読み取り。

## 試験

```sh
cargo test --locked -- --test-threads=1
```

一時の置き場で動かす。モデルと製品の CLI は呼ばない。製品の CLI の確認(`--help`)・起動と、それを見届けるプロセスに至る関数やコマンドも、代役を立てずに、試験から外してある。そこは本物で確かめる。worktree の試験は、一時の置き場に作った git リポジトリだけを使う。
