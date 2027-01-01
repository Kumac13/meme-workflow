# meme-flow

複数の AI の親(Parent)が、互いに、また本人と、依頼・質問・返事・訂正をやり取りし、担当(Sub)を動かすための基盤。Rust で書く。

同じリポジトリの meme-workflow(Python)とは別のもので、並べて使える。記録・設定・tmux・ロックは共有せず、互いの記録も読まない。

まだ作っている途中で、次のものは入っていない。呼ぶと `unsupported` のエラーになり、何も変えない。

- 画面(引数なし、`ui`、`placeholder`、`reload`)
- 担当の実行(`worker`、`report`、`ask`)
- 製品への手順の導入(`skills install`)

親は Claude Code か Codex で動かす。モデルの API を直接呼ぶ部分(`default_model`、`models`、`master open`)がコードに残っているが、使わない。取り除くかは、まだ決まっていない。

## 導入

上から順に行う。入るのは実行ファイル1つだけで、シェルの設定・hook・Skill・launchd には何も足さない。

### 1. 必要なもの

- Rust 1.89 以上(`cargo --version` で確かめる)。SQLite は一緒にビルドするので、C のコンパイラが要る(macOS では Xcode の Command Line Tools)
- macOS。ほかの OS では確かめていない
- tmux と、Claude Code か Codex
- 初めてのビルドは、依存を crates.io から取る

### 2. 入れる

リポジトリの一番上で動かす。

```sh
cargo install --path meme-flow --locked
meme-flow doctor
```

`~/.cargo/bin/meme-flow` に入る(`CARGO_HOME` を替えていれば、その `bin`)。見つからなければ、そこを `PATH` に足す。別の場所に入れるには `--root フォルダ` を付ける(`フォルダ/bin/meme-flow` に入る)。入れずに試すなら `cargo build --release --locked --manifest-path meme-flow/Cargo.toml` で、`meme-flow/target/release/meme-flow` にできる。

### 3. Project を登録する

```sh
meme-flow project add ~/work/demo
```

`~/.config/meme-flow/config.json` に Project が入る。認証は製品のものを使うので、ここには書かない。

```json
{
  "version": 1,
  "projects": [
    {"name": "demo", "root": "~/work/demo", "subdirs": [], "description": ""}
  ]
}
```

- `limits` は省ける。`{"running": 4, "per_project": 2, "depth": 8, "exchanges": 10}` が既定で、`running` は同時に動かす親の数、`per_project` は Project ごとの数、`depth` は依頼や質問のためにさらに頼んだり聞いたりできる深さ。深さを超えた依頼は送られず、本人に知らせる。`exchanges` は1つの依頼のために同じ相手へ頼んだり聞いたり訂正したりする回数で、超えると本人に1回知らせるだけで、止めはしない
- `project add` は `projects` に足すだけで、ほかの項目は変えない

書いたら `meme-flow doctor` の `warnings` で確かめる。

置き場は次のとおり。

| もの | 既定 | 替える環境変数 |
| --- | --- | --- |
| 記録(`flow.db`)、ロック、管理プロセスのログ | `~/.local/state/meme-flow` | `MEME_FLOW_STATE_DIR` |
| 設定(`config.json`) | `~/.config/meme-flow` | `MEME_FLOW_CONFIG_DIR` |

### 4. 動かす

```sh
meme-flow manager start
meme-flow parent open --project demo
meme-flow agent list
```

`parent open` は、Claude Code を tmux で開く(Codex なら `--provider codex`)。`manager start` は、裏で動く管理プロセスを1つ始める。親の状態を記録に写し、終わった親を、頼んで待っている親に知らせる。端末を閉じても動き続け、Mac を再起動すると止まる(自動では始まらない)。画面はこの版にまだ無い。状態は `agent list`、`agent show`、`events` で見る。

## 更新

```sh
meme-flow manager stop
git pull
cargo install --path meme-flow --locked
meme-flow manager start
```

止めている間に送ったものは保存され、始めると続きから動く。記録と設定はそのまま使う。作っている途中なので、記録の形が変わった版では、エラーになって古い `flow.db` を読めないことがある。そのときは、管理プロセスを止めて `~/.local/state/meme-flow` を別の場所へ移し、新しく始める(前の依頼は引き継がれない)。

## 止め方と外し方

止めるだけなら、1 と 2 まで。

1. `meme-flow agent list` で見て、製品の CLI で開いた親(`runner` が `claude` か `codex`)を `meme-flow agent stop ID` で閉じる。管理プロセスを止めても、製品の画面は開いたまま残る
2. `meme-flow manager stop`
3. 保存した変更が残っていないかを見る(下の「worktree」)
4. 実行ファイルを消す。`--root` を付けて入れたなら、同じものを付ける

   ```sh
   cargo uninstall meme-flow
   ```

5. 記録と設定を消す。依頼・返事・設定は、ここで無くなる。環境変数で場所を替えていれば、そこを消す

   ```sh
   rm -r ~/.local/state/meme-flow ~/.config/meme-flow
   ```

6. 入れずにビルドしたものも消すなら、`cargo clean --manifest-path meme-flow/Cargo.toml`

これで、meme-flow が置いたものは全部無くなる。次のものは、meme-flow のものではないので残る。

- 親が Project の中に書いたファイル
- 製品の CLI の会話の記録(`~/.claude` や `~/.codex` の下)
- meme-workflow の hook が、製品の会話ごとに作った Note

### worktree

この版は worktree を作らない。担当の実行が入った版では、担当の worktree を Project の `.claude/worktrees/` に作り、使い終わると片付ける。**コミットしていない変更があった worktree は `~/.local/state/meme-flow/worktrees/` に移してあるので、記録のフォルダを消すと、その変更も無くなる。** 手順の5の前に確かめる。

```sh
ls ~/.local/state/meme-flow/worktrees
git -C ~/work/demo worktree list
git -C ~/work/demo for-each-ref refs/meme-flow/saved/
```

残っていれば、その worktree を使った親を再開して元の場所に戻すか、中の変更を自分で取り出してから消す。`refs/meme-flow/saved/` は、消した worktree の commit を残しておく git の参照で、`git update-ref -d 参照名` で消せる。

### meme-workflow への影響

止めても外しても、meme-workflow はそのまま動く。実行ファイル・記録・設定・ロック・tmux のセッションの名前が別で、meme-flow は `~/.local/state/meme-workflow`、`~/.config/meme-workflow`、hook、Skill、launchd の登録を読み書きしない。上の手順に、それらを消すものは無い。

## meme-workflow と並べて使うとき

- meme-flow が製品の CLI で開いた会話は、meme-workflow の一覧にも出る(一覧は、製品の会話をすべて出す)。一覧で閉じると、meme-flow の親も終わる
- 終わった会話を meme-workflow の側で開き直している間は、`agent resume` を `conflict` で断る。同じ会話を2か所で動かさないため。Codex では、会話のロックを開いているプロセスから確かめる。Codex の共有のデーモンだけが開いている会話は、画面を閉じた後と見分けられないので断らない
- meme-workflow の hook を入れてあると、meme-flow が開いた Claude Code の会話にも、meme-workflow の親としての指示と Note の案内が届く
- meme-workflow から開いた Claude Code の親は、シェルで `meme-workflow`・`git`・`gh` しか動かせないので、`meme-flow` は動かせない
- meme-workflow の親や担当の中から動かしたものは、本人でも meme-flow の親でもなく `program` になる
- 1つの worktree を、両方の担当に使わせない。互いのロックも記録も見ないので、同時に書き換えたり、片方が使い終わったと見て片付けたりする

## 使う

```sh
meme-flow agent send --to AGENT_ID --request-id KEY --text "依頼の本文"
meme-flow events wait --agent AGENT_ID --after SEQ --timeout 60
meme-flow agent show AGENT_ID
```

使い方の一覧は `meme-flow --help`、それぞれの引数は `meme-flow agent send --help` のように見る。

### 親を開く

```sh
meme-flow parent open --project demo
meme-flow parent open --project demo --provider codex --model MODEL
```

Claude Code(`--provider` を省いたとき)か Codex を、tmux のセッション `mflow-PROJECT名` で開く。meme-workflow の tmux のセッションとは別。画面の場所は、応答の `session.place`(tmux のソケットとペイン)。

- 開いたものがあれば、それを選ぶ。終わっていれば、同じ会話を続ける。別に開くときは `--new`。製品の記録を読めないときは、新しい会話にせず、`unavailable` で何も起動しない
- `--model` は製品のモデル名。省けば、前と同じか、製品の設定のまま
- 利用者のシェルを通して起動する。シェルの関数で認証や指示を足しているときも、それを通る
- tmux サーバーがまだ無ければ、ここで始まる。サーバーと後から開くペインに渡す環境変数は、場所・端末・言語など決まったものだけ(`src/external/tmux.rs` の `PASSED`)。API キーなどを端末の環境変数だけで渡しているなら、シェルの設定に書く
- Codex は、ファイルを読むだけの範囲で始め、外で動かすものは画面で人が承認する。**`meme-flow` のコマンドも記録を読み書きするので、毎回、承認が要る**。承認せずに範囲の中で動かすと、記録を開けないか、親だと確かめられずに失敗する。許可の規則は用意しない。Claude Code の許可は、製品の設定のまま
- `agent stop ID` で画面を閉じる。会話は製品の記録に残り、`agent resume ID` で続けられる
- 別の tmux サーバー(`tmux -L` の名前)で動かすときは `MEME_FLOW_TMUX_SOCKET`

送ったものは保存するだけで、**製品の画面には何も打ち込まず、知らせも出ない**。中の親が、次に入力があったときに `meme-flow events` で読む。Claude Code には、起動時にその案内を渡す。Codex には渡していないので、画面で頼む。

`session.status` は、`starting`、`idle`、`busy`、`approval`(画面で人の承認か返事を待っている)、`ended`(終わった)、`gone`(見届ける前にペインが消えた)、`unknown`(確かめられない。ペインが見えなくても、起動したプロセスが動いていればこれになる。終わったとは限らない)。製品が自分で書く記録とペインの題から読むので、製品の版が変わると `unknown` になることがある。管理プロセスが動いている間は、開いている製品の親の状態を3秒ごとに記録へ写す。製品もモデルも動かさない。

1回の起動が1つの実行になる。中の親の操作は、その実行のものとして残る(`run_id`)。閉じた後か開き直した後の前の画面と、交代した前の親から書こうとすると `stale` で断り、何も変えない。

親が自分の `events` を読むと、まだ受け取っていないものは、番号が `--after` より前でも全部出る。`events ack` で受け取ったことになるのは、出したものだけ。その依頼についての、ack していない訂正・返事・結果・知らせがあれば、答えを `conflict` で断る。できなかったときは `agent reply --failed` で答え、依頼は `failed` で終わる。別の依頼についてのものは妨げない。連なりが `limits.depth` より深い依頼は `too_deep` で送らない。製品が終わるか止められたら、頼んで待っているエージェントに知らせる。中の親への応答には、操作の結果の文が `result` に入る。

### AI に渡す手順

```sh
meme-flow skills get operations
meme-flow skills get orchestration --current-project
meme-flow skills get orchestration --reference delegation
```

`orchestration` は、作業を頼まれた親が担当に任せて進める手順。`--full` で参照文書も全部出す。`--current-project` は、登録した Project の外と担当の中では何も出さない。製品に入れる `skills install` は、これから作る。

- `session handoff --title 題 --prompt-file - --request-id KEY`: 新しい親を作り、指示を依頼として渡す。同じ KEY では1つしか作らない。引き継ぎ元が分かれば、そこに残っている依頼・質問・担当を記録し、後継の入力にも入れる。受け持ちは移さない
  - 後継は、製品の中の親から呼べば同じ製品、端末からは Claude Code で開く。変えるときは `--provider`。最初の発言として、届いた依頼を読むように渡す
  - 開けなければ `launch_failed`。依頼と後継の親は残るので、同じコマンドを同じ KEY で動かすか、`agent resume ID` でやり直す
- `agent send --for REQUEST_ID`: 製品の中の親が、自分のどの依頼のために頼むかを結ぶ。開いている依頼が1つなら省ける
- `agent withdraw --question EVENT_ID --request-id KEY`: 製品の中の親が、自分の質問を取り下げる
- `agent cancel --request REQUEST_ID --request-id KEY --text 理由`: 依頼と、そのために頼んだものを取り消す。済んだ操作は残る。本人の依頼は本人だけが取り消せる
- `agent approve --in-reply-to EVENT_ID --request-id KEY [--refuse]`: 求められた操作1つを承認するか断る。本人だけができる。何を承認するかは、先に `agent show` の `approvals`(`action`・`target`・`version`・`body`)で確かめる。対象・版・中身が変われば効かない

### 出力

`--json` を付けると、1行の JSON を標準出力に出す。成功は `{"v": 1, "ok": true, "data": …}`、失敗は `{"v": 1, "ok": false, "error": {"code", "message", "retryable"}}`。付けなければ、結果は標準出力、エラーは標準エラーに出る。終了値は、成功が 0、引数の誤りが 2、そのほかの失敗が 1。

送ったものがどこまで進んだかは、`status` と `waiting_for` で分かる。

| `status` | 意味 |
| --- | --- |
| `stored` | 保存済み。まだ読まれていない |
| `presented` | 実行 `run_id` の入力に入れた |
| `received` | それを読んだモデルの答えが返った。製品で動く親では、その親が `events ack` した |
| `handled` | 処理を終えた |

| `waiting_for` | 進むために要ること |
| --- | --- |
| `manager` | 管理プロセスが止まっている。保存済みで、実行を待っている。`manager start` で始まる |
| `resume` | 止めてあるか、失敗しているか、製品が終わっている。`agent resume ID` で続ける |
| `next_input` | 製品の画面で、次に入力があったときに読まれる |
| `observe` | 製品が開いているかを確かめられない |
| `run` | 順番か、次の区切りを待っている。することは無い |
| `reply` | 本人の返事を待っている。`agent reply` で答える |
| `approval` | 本人の承認を待っている。`agent approve` で答える |
| `agent` | ほかのエージェントに頼んだか聞いたものを待っている |

`agent show` と `events` の `requests` には、依頼ごとの `state` と、誰の何を待っているか(`waiting_on`)、待ちの種類(`wait`。`cycle` は互いに待っていて進めない、`unobservable` は動いているか分からない、`next_input` は、相手の製品の画面に誰かが入力するまで読まれない)、いつから待っているか(`wait_since`)が出る。交代した親には、移った先が `transferred_to` に出る。

エージェントの `state` は、管理プロセスが居ない間は、実行中のままの記録を `unknown` と出す。管理プロセスを起動すれば続きから動く。

`events wait` は見ているだけで、待っていなくても配送は進む。`events ack` は、自分が読んだ位置だけを進める。照会のコマンドは、記録を書き換えない。例外は、製品の中の親が自分の `events` を読んだときで、出したことを残す(`presented`)。

### 誰が送ったか

送った人は、コマンドの接続元から決まる。本文や引数で名乗っても変わらない。

- **human(本人)**: 標準エラーが端末につながっていて、AI の道具から呼ばれていないとき
- **agent(親)**: `parent open` で開いた製品の中から動かしたとき。起動時に渡した ID(`MEME_FLOW_AGENT`)と、呼び出し元のプロセスが記録したペインの中にあることの両方で確かめる
- **program**: それ以外。スクリプトと、meme-flow が開いていない Claude Code や Codex などから動かしたコマンドが入る

`MEME_FLOW_AGENT` があるのに親だと確かめられないとき(プロセスの一覧を読めない、裏に回して親プロセスと切れた)は、記録を変えるコマンドを `unavailable` で断り、何も書かない。読むコマンドは動く。

AI の道具かは、その道具が渡す環境変数と、呼び出し元のプロセスの名前で見分ける。確かめられなければ program として扱う。いまの判定は `meme-flow doctor` の `caller` に理由と一緒に出る。本人宛ての質問には、program からは答えられない。

自分の端末なのに program になるときは、`caller` の `reason` を見る。AI の道具の中で tmux サーバーを起動すると、その環境変数が後から開くペインにも残る。

tmux の窓のコマンドとしてじかに動かしたもの(`tmux new-window 'meme-flow …'`、キーの割り当てや popup も)も program になる。製品の中の AI が、この形で本人の承認や返事を行えてしまうため。本人が行うときは、シェルで打つ。

これは取り違えを防ぐためのもので、同じ利用者の権限で動くプログラムが意図して本人を装うことまでは防げない。たとえば、製品の中の AI が `tmux send-keys` で別の窓のシェルに打ち込むと、本人と見分けられない。AI に渡す手順では禁じている。

## 現行との違い

CLI の形は、meme-workflow の出力を採った `contract/*.json` と比べている。意図した違いは、理由と一緒に [contract/differences.json](contract/differences.json) に書く。コマンドごとの対応(同じ・違う・未対応・持たない)は [contract/coverage.md](contract/coverage.md) にある。そこに無い違いと、もう無い違いがあれば、試験が失敗する。

meme-flow に持たせないもの: `adopt`、`context`、`path`、`note`、`server`、`simulator`、`events` と `parent open` の `--context`。まだ決まっていないもの: meme-workflow の設定と記録の読み取り。

## 試験

```sh
cargo test --locked -- --test-threads=1
```

一時の置き場で動かす。モデルと製品の CLI は呼ばない。製品の起動に進むコマンド(`parent open`、`session handoff`、製品の親の `agent resume`)は、試験では動かさず、引数の組み立て・記録・状態の判定を別々に確かめる。`src/external/tmux.rs` の試験は tmux が要る。専用のサーバーで `sleep` などを動かし、終わりに止める。
