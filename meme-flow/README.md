# meme-flow

複数の AI の親(Parent)が、互いに、また本人と、依頼・質問・返事・訂正をやり取りし、担当(Sub)を動かすための基盤。Rust で書く。

同じリポジトリの meme-workflow(Python)とは別のもので、並べて使える。記録・設定・tmux・ロックは共有せず、互いの記録も読まない。

まだ作っている途中で、次のものは入っていない。呼ぶと `unsupported` のエラーになり、何も変えない。

- 担当の実行(`worker`、`report`、`ask`)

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

使い方の一覧は `meme-flow --help`、それぞれの引数は `meme-flow agent send --help` のように見る。

`parent open` で開いた親は管理プロセスが動かし、Project のフォルダの中を読み書きできる(権限は `read` と `write`)。

### 製品の CLI で親を開く

```sh
meme-flow parent open --project demo --provider claude
meme-flow parent open --project demo --provider codex --model MODEL
```

Claude Code か Codex を、tmux のセッション `mflow-PROJECT名` で開く。meme-workflow の tmux のセッションとは別。画面の場所は、応答の `session.place`(tmux のソケットとペイン)。

- 開いたものがあれば、それを選ぶ。終わっていれば、同じ会話を続ける。別に開くときは `--new`
- `--model` は製品のモデル名。省けば、前と同じか、製品の設定のまま
- 利用者のシェルを通して起動する。シェルの関数で認証や指示を足しているときも、それを通る
- Codex は、ファイルを読むだけの範囲で始め、外で動かすものは画面で人が承認する。Claude Code の許可は、製品の設定のまま
- `agent stop ID` で画面を閉じる。会話は製品の記録に残り、`agent resume ID` で続けられる
- 別の tmux サーバー(`tmux -L` の名前)で動かすときは `MEME_FLOW_TMUX_SOCKET`

### 製品の親に新着を渡す

Claude Code には、親を開くときと続けるときに、hook を起動の引数(`--settings`)で渡す。利用者の設定は変えず、そこにある hook も動く。Codex には引数で渡せないので、先に入れる。

```sh
meme-flow skills install --agent codex --dry-run
meme-flow skills install --agent codex
meme-flow doctor
```

`skills install` は、hook を Codex の `hooks.json`(`--agent claude` では Claude Code の `settings.json`)に、skill の入口を製品の skill の置き場に入れる。Claude Code では、引数で渡すものと同じ hook なので、両方あっても1回だけ動く。ほかの設定と hook は変えない。`--remove` で外す。設定が JSON として読めなければ、直さずに `conflict` にする。hook は meme-flow が開いた親の中だけで働き、ほかの会話では何も起動しない。Codex は、入れた後に本人が `/hooks` で信頼するまで hook を動かさない。入れる前から開いていた親は、開き直す。

| 親の状態 | Claude Code | Codex |
| --- | --- | --- |
| 動作中 | 次のツールの後に渡す | 同じ |
| 終わる直前 | 新着があれば、渡して続けさせる。続けて4回まで | 同じ |
| 待機中 | 管理プロセスが、新着があることと ID だけを会話の受け口(socket)に送る。本文は、それで始まる発言のときに渡す | 動かさない。次の入力のときに渡す |
| 閉じている | 保存だけ。勝手に開き直さない | 同じ |

- **画面の入力欄には何も打ち込まない**。許可の確認も飛ばさない
- 知らせが届いたことは、始まった発言の hook で確かめる。確かめられなければ、1分後と5分後に送り直し、それでも届かなければ本人に知らせてやめる。承認待ち・動作中・確かめられない会話と、hook がまだ動いていない会話には送らない
- 同時に動かす数(`limits` の `running` と `per_project`)は、管理プロセスが動かした発言で数える。本人が始めた発言と、開いているだけの会話は数えない
- 長いものは切って、全文の読み方を添える。入りきらなかったものは、次の区切りで渡す
- 途中までしか渡していないものは、親が `events` で全文を出して `events ack` するまで `received` にならず、その依頼に答えると `conflict` になる
- `doctor` の `hooks` に、hook が入っているか(`at_launch` は、入れていないが、開くときに渡す。`disabled` は、利用者の設定の `disableAllHooks` で止まっている)、`delivery` に、開いている親ごとに、hook が動いたか(`hooked`)と受け口があるか(`inbox`)が出る

`session.status` は、`starting`、`idle`、`busy`、`approval`(画面で人の承認か返事を待っている)、`ended`(終わった)、`gone`(見届ける前にペインが消えた)、`unknown`(確かめられない。終わったとは限らない)。製品が自分で書く記録とペインの題から読むので、製品の版が変わると `unknown` になることがある。管理プロセスが動いている間は、開いている製品の親の状態を3秒ごとに記録へ写す。製品もモデルも動かさない。

1回の起動が1つの実行になる。中の親の操作は、その実行のものとして残る(`run_id`)。閉じた後か開き直した後の前の画面と、交代した前の親から書こうとすると `stale` で断り、何も変えない。

決まりは、管理プロセスが動かす親と同じ。読んでいない訂正・取消・返事・知らせがあれば、依頼の答えを `conflict` で断る。連なりが `limits.depth` より深い依頼は `too_deep` で送らない。製品が終わるか止められたら、頼んで待っているエージェントに知らせる。中の親への応答には、操作の結果の文が `result` に入る。

### AI に渡す手順

```sh
meme-flow skills get operations
meme-flow skills get orchestration --current-project
meme-flow skills get orchestration --reference delegation
```

`orchestration` は、作業を頼まれた親が担当に任せて進める手順。`--full` で参照文書も全部出す。`--current-project` は、登録した Project の外と担当の中では何も出さない。

- `master open`: 親どうしの調整をする Master を開く。置き場ごとに1つ。開いただけではモデルを動かさない
- `session handoff --title 題 --prompt-file - --request-id KEY`: 新しい親を作り、指示を依頼として渡す。同じ KEY では1つしか作らない。引き継ぎ元が分かれば、そこに残っている依頼・質問・担当を記録し、後継の入力にも入れる。受け持ちは移さない
  - `--provider claude` か `--provider codex` で、後継を製品の CLI で開く。製品の中の親から呼んだときは、省いても同じ製品になる。最初の発言として、届いた依頼を読むように渡す
  - 開けなければ `launch_failed`。依頼と後継の親は残るので、同じコマンドを同じ KEY で動かすか、`agent resume ID` でやり直す
- `agent send --for REQUEST_ID`: 製品の中の親が、自分のどの依頼のために頼むかを結ぶ。開いている依頼が1つなら省ける
- `agent withdraw --question EVENT_ID --request-id KEY`: 製品の中の親が、自分の質問を取り下げる
- `agent cancel --request REQUEST_ID --request-id KEY --text 理由`: 依頼と、そのために頼んだものを取り消す。済んだ操作は残る。本人の依頼は本人だけが取り消せる
- `agent approve --in-reply-to EVENT_ID --request-id KEY [--refuse]`: 求められた操作1つを承認するか断る。本人だけができる。何を承認するかは、先に `agent show` の `approvals`(`action`・`target`・`version`・`body`)で確かめる。対象・版・中身が変われば効かない

### 画面

引数を付けずに `meme-flow` を動かすと、専用の tmux セッションに一覧(左)と会話(右)を開く。tmux の中からでも外からでもよい。外から開いたときは、`q` で元のシェルに戻り、もう一度打つと同じ画面に戻る。管理プロセスが止まっていれば起動する。Project が1つも無ければ、`N` の欄に、打ったときのフォルダが入る。キーは meme-workflow と同じで、左の下に出る。できないときは、理由を出す。`meme-flow reload` は、開いている画面をいまの版で起動し直す。

- `n`: 始めるもの(Claude Code・Codex・管理プロセスが動かす native)を選んで、新しい親を開く。フォルダが2つ以上あれば、場所も選ぶ。Enter は Claude Code
- `p`: 選んでいる親を開く。Project の行では、最後に開いた Claude Code の親を開く。無ければ作る
- `f` / `R`: モデルを選んで、会話を分ける / 受け持ちを新しい会話に移す。Master は1つだけなので、分けられない
  - native の親の `f` は履歴を写す。製品の親は写せないので、元の記録の場所を伝える依頼から始める
  - 製品の親の `R` は、元が終わったのを確かめてから後継を開く。確かめられなければ交代しない。後継を開けなかったときは、受け持ちは後継に移っているので、後継の行で `r` を押す
- `m`: 一覧で出す Project を変える。`project assign` と `project clear` と同じ
- 右で Tab: 承認・質問への返信・訂正・取消を切り替える

製品の親では、右に製品の画面がそのまま出る。画面から製品へは、キーも文も送らない。届いたものは、左の下段(`e`)で読める。Codex の会話が Codex Desktop で開いていれば、右ではなく Desktop で開く。右に出せるのは、画面と同じ tmux サーバーで開いたものだけ。管理プロセスが止まっている間は、画面が製品の親の状態を記録へ写す。

`ui` と `placeholder` は画面の本体で、端末の中でだけ動く。AI の道具の中から呼んでも、meme-workflow と同じく区別しない。

### 出力

`--json` を付けると、1行の JSON を標準出力に出す。成功は `{"v": 1, "ok": true, "data": …}`、失敗は `{"v": 1, "ok": false, "error": {"code", "message", "retryable"}}`。付けなければ、結果は標準出力、エラーは標準エラーに出る。終了値は、成功が 0、引数の誤りが 2、そのほかの失敗が 1。

送ったものがどこまで進んだかは、`status` と `waiting_for` で分かる。

| `status` | 意味 |
| --- | --- |
| `stored` | 保存済み。まだ読まれていない |
| `presented` | 実行 `run_id` の入力に入れた |
| `received` | それを読んだモデルの答えが返った。製品で動く親では、hook で渡した後に次の hook が動いたか、その親が答えたか、見せたものを `events ack` した(Codex のツールの後の hook だけでは、読んだと言えないので含めない) |
| `handled` | 処理を終えた |

| `waiting_for` | 進むために要ること |
| --- | --- |
| `manager` | 管理プロセスが止まっている。保存済みで、実行を待っている。`manager start` で始まる |
| `resume` | 止めてあるか、失敗しているか、製品が終わっている。`agent resume ID` で続ける |
| `next_input` | 製品の次の区切りか、次に入力があったときに読まれる。待機中の Claude Code は、管理プロセスが知らせて動かす |
| `observe` | 製品が開いているかを確かめられない |
| `run` | 順番か、次の区切りを待っている。することは無い |
| `reply` | 本人の返事を待っている。`agent reply` で答える |
| `approval` | 本人の承認を待っている。`agent approve` で答える |
| `agent` | ほかのエージェントに頼んだか聞いたものを待っている |

`agent show` と `events` の `requests` には、依頼ごとの `state` と、誰の何を待っているか(`waiting_on`)、待ちの種類(`wait`。`cycle` は互いに待っていて進めない、`unobservable` は動いているか分からない)が出る。交代した親には、移った先が `transferred_to` に出る。

エージェントの `state` は、管理プロセスが居ない間は、実行中のままの記録を `unknown` と出す。管理プロセスを起動すれば続きから動く。

`events wait` は見ているだけで、待っていなくても配送は進む。`events ack` は、自分が読んだ位置だけを進める。照会のコマンドは、記録を書き換えない。ただし、製品の中の親が自分の分を `events` で読んだときは、見せたことを残す。

### 誰が送ったか

送った人は、コマンドの接続元から決まる。本文や引数で名乗っても変わらない。

- **human(本人)**: 標準エラーが端末につながっていて、AI の道具から呼ばれていないとき
- **agent(親)**: `parent open --provider` で開いた製品の中から動かしたとき。起動時に渡した ID(`MEME_FLOW_AGENT`)と、呼び出し元のプロセスが記録したペインの中にあることの両方で確かめる
- **program**: それ以外。スクリプトと、meme-flow が開いていない Claude Code や Codex などから動かしたコマンドが入る。親と名乗っても確かめられなければ、ここに入る

AI の道具かは、その道具が渡す環境変数と、呼び出し元のプロセスの名前で見分ける。確かめられなければ program として扱う。いまの判定は `meme-flow doctor` の `caller` に理由と一緒に出る。本人宛ての質問には、program からは答えられない。

自分の端末なのに program になるときは、`caller` の `reason` を見る。AI の道具の中で tmux サーバーを起動すると、その環境変数が後から開くペインにも残る。

これは取り違えを防ぐためのもので、同じ利用者の権限で動くプログラムが意図して本人を装うことまでは防げない。

## 現行との違い

CLI の形は、meme-workflow の出力を採った `contract/*.json` と比べている。意図した違いは、理由と一緒に [contract/differences.json](contract/differences.json) に書く。コマンドごとの対応(同じ・違う・未対応・要判断)は [contract/coverage.md](contract/coverage.md) にある。そこに無い違いと、もう無い違いがあれば、試験が失敗する。

meme-flow に持たせるかが決まっていないもの: `adopt`、`context`、`path`、`note`、`server`、`simulator`、`events` と `parent open` の `--context`、meme-workflow の設定と記録の読み取り。

## 試験

```sh
cargo test --locked -- --test-threads=1
```

一時の置き場で動かす。モデルと製品の CLI は呼ばない。製品の起動に進むコマンド(`parent open --provider`、製品の親の `session handoff` と `agent resume`)は、試験では動かさず、引数の組み立て・記録・状態の判定を別々に確かめる。`src/external/tmux.rs` の試験は tmux が要る。専用のサーバーで `sleep` などを動かし、終わりに止める。
