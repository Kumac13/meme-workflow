# meme-flow

複数の AI の親(Parent)が、互いに、また本人と、依頼・質問・返事・訂正をやり取りし、担当(Sub)を動かすための基盤。Rust で書く。

同じリポジトリの meme-workflow(Python)とは別のもので、並べて使える。記録・設定・tmux・ロックは共有せず、互いの記録も読まない。

まだ作っている途中で、次のことはできない。

- 新しい依頼や担当の結果が届いても、製品の画面で動く親には自動で渡らない。その親が `events` を読んだときに読まれる

管理プロセスが動かす親(native)の推論は、Claude Code か Codex の CLI をログインのまま使う。**実験扱いで、本物の CLI ではまだ確かめていない**(下の「native の推論」)。

## 導入

上から順に行う。入るのは実行ファイル1つだけで、シェルの設定・hook・Skill・launchd には何も足さない。

### 1. 必要なもの

- Rust 1.89 以上(`cargo --version` で確かめる)。SQLite は一緒にビルドするので、C のコンパイラが要る(macOS では Xcode の Command Line Tools)
- macOS。ほかの OS では確かめていない
- 画面と親には tmux、親と担当には Claude Code か Codex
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

`~/.config/meme-flow/config.json` に入る。製品の画面で動く親のモデルは、製品の中のものを製品の認証で使うので、ここでは設定しない。

- `models` と `default_model` は、native の親と Master が使うモデル。`{"models": {"名前": {"kind": "claude", "model": "モデル名"}}, "default_model": "名前"}`。`kind` は `claude`(Claude Code)か `codex`(Codex)。`model` は製品のモデル名で、空なら製品の既定。書くと、Master も native で開く
- Project の `skills` は、native の親の入力に入れる指示のファイル(Project からの場所)
- `limits` は省ける。`{"running": 4, "per_project": 2, "depth": 8, "exchanges": 10}` が既定で、`running` は同時に動かす native の親の数、`per_project` は Project ごとの数(Project の `max_running` で替える)、`depth` は依頼や質問のためにさらに頼んだり聞いたりできる深さ。深さを超えた依頼は送られず、本人に知らせる。`exchanges` は1つの依頼のために同じ相手へ頼んだり聞いたり訂正したりする回数で、超えると本人に1回知らせるだけで、止めはしない
- `project add` は `projects` に足すだけで、ほかの項目は変えない

手で書いたら `meme-flow doctor` の `warnings` で確かめる。

置き場は次のとおり。

| もの | 既定 | 替える環境変数 |
| --- | --- | --- |
| 記録(`flow.db`)、ロック、管理プロセスのログ | `~/.local/state/meme-flow` | `MEME_FLOW_STATE_DIR` |
| 設定(`config.json`) | `~/.config/meme-flow` | `MEME_FLOW_CONFIG_DIR` |

### 4. 動かす

```sh
meme-flow manager start
meme-flow
```

`manager start` は、裏で動く管理プロセスを1つ始める。端末を閉じても動き続け、Mac を再起動すると止まる(自動では始まらない)。`meme-flow` だけで画面を開く(tmux の中で動かす)。コマンドなら `agent list`、`agent show`、`events` で見る。

## 更新

```sh
meme-flow manager stop
git pull
cargo install --path meme-flow --locked
meme-flow manager start
```

止めている間に送ったものは保存され、始めると続きから動く。記録と設定はそのまま使う。前の形の記録は、開いたときにいまの版へ直る。前の版の管理プロセスが動いている間は直さず、止め方を出す。直した後は、前の版の meme-flow では開けない。前の版で開いた Claude Code の親は、起動の引数で hook を持ったままなので、更新の前に閉じ、後で `agent resume` する。前の版の `skills install` が製品の設定(`~/.claude/settings.json`、`~/.codex/hooks.json`)に入れた hook は、いまの版では何もしないが、`--remove` でも消えない。`[ -z "$MEME_FLOW_AGENT" ]` で始まるコマンドの項目を手で消す。版1の記録で動いていた native の親は止まり、`agent resume` で続けられる。作っている途中なので、記録の形が変わった版では、エラーになって古い `flow.db` を読めないことがある。そのときは、管理プロセスを止めて `~/.local/state/meme-flow` を別の場所へ移し、新しく始める(前の依頼は引き継がれない)。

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

担当の worktree は Project の `.claude/worktrees/` に作り、使い終わると片付ける(下の「担当の worktree」)。**コミットしていない変更があった worktree は `~/.local/state/meme-flow/worktrees/` に移してあるので、記録のフォルダを消すと、その変更も無くなる。** 手順の5の前に確かめる。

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
- tmux サーバーがまだ無ければ、ここで始まる。サーバーと後から開くペインに渡す環境変数は、場所・端末・言語など決まったものだけ(`src/external/tmux.rs` の `PASSED`)。端末の環境変数だけで渡しているものは、シェルの設定に書く
- API の鍵(`ANTHROPIC_API_KEY`・`ANTHROPIC_AUTH_TOKEN`・`OPENAI_API_KEY`・`CODEX_API_KEY`)は、シェルの設定にあっても、製品の親にも担当にも渡さない。管理プロセスと、ここで始まる tmux サーバーにも渡さない。製品には、製品でログインした契約を使わせる
- Codex は、ファイルを読むだけの範囲で始め、外で動かすものは画面で人が承認する。**`meme-flow` のコマンドも記録を読み書きするので、毎回、承認が要る**。承認せずに範囲の中で動かすと、記録を開けないか、親だと確かめられずに失敗する。許可の規則は用意しない。Claude Code の許可は、製品の設定のまま
- `agent stop ID` で画面を閉じる。会話は製品の記録に残り、`agent resume ID` で続けられる
- 別の tmux サーバー(`tmux -L` の名前)で動かすときは `MEME_FLOW_TMUX_SOCKET`
- `--provider native` は、製品の画面を使わず、管理プロセスが動かす親を開く。開くだけではモデルを動かさない。`config.json` の `models` が要り、`--model` はその名前

### 製品の親に届いたもの

送ったものは、宛先と一緒に保存する。**製品の会話には自動で渡さない**。製品の hook は使わず、画面の入力欄にも何も打ち込まない。中の親が自分の `events` を読んだときに `presented`、`events ack` するか答えたときに `received` になる。それまでは未提示・未受領のまま残る。

そのため、次のことはまだ起きない。

- 作業中の親に、途中で届ける
- 待機中の親を動かす
- 親が終わる直前に届いたものを渡して、続けさせる
- 親がまだ読んでいない訂正があることを、親に知らせる。読まずにその依頼に答えると `conflict` で断るが、答えずに会話だけで終えたことは止められない

Master も、ほかの親と同じ。急ぐときは、本人がその親の画面で `events` を読むように言う。

`session.status` は、`starting`、`idle`、`busy`、`approval`(画面で人の承認か返事を待っている)、`ended`(終わった)、`gone`(見届ける前にペインが消えた)、`unknown`(確かめられない。ペインが見えなくても、起動したプロセスが動いていればこれになる。終わったとは限らない)。製品が自分で書く記録とペインの題から読むので、製品の版が変わると `unknown` になることがある。管理プロセスが動いている間は、開いている製品の親の状態を3秒ごとに記録へ写す。製品もモデルも動かさない。

1回の起動が1つの実行になる。中の親の操作は、その実行のものとして残る(`run_id`)。閉じた後か開き直した後の前の画面と、交代した前の親から書こうとすると `stale` で断り、何も変えない。

親が自分の `events` を読むと、まだ受け取っていないものは、番号が `--after` より前でも全部出る。`events ack` で受け取ったことになるのは、出したものだけ。その依頼についての、`events` で出しただけで ack していない訂正・返事・結果・知らせがあれば、答えを `conflict` で断る。できなかったときは `agent reply --failed` で答え、依頼は `failed` で終わる。別の依頼についてのものは妨げない。連なりが `limits.depth` より深い依頼は `too_deep` で送らない。製品が終わるか止められたら、頼んで待っているエージェントに知らせる。中の親への応答には、操作の結果の文が `result` に入る。

### AI に渡す手順

```sh
meme-flow skills get operations
meme-flow skills get orchestration --current-project
meme-flow skills get orchestration --reference delegation
```

`orchestration` は、作業を頼まれた親が担当に任せて進める手順。`--full` で参照文書も全部出す。`--current-project` は、登録した Project の外と担当の中では何も出さない。

製品の skill の置き場に入口を入れるには `skills install` を使う。入れるのは skill だけで、製品の設定と hook には触れない。`--remove` で外す。手で直した skill があれば、何も書かずに `conflict` にする。

```sh
meme-flow skills install --agent codex --dry-run
meme-flow skills install --agent codex
```

Claude Code の親には、開くときに案内を起動の引数で渡す。Codex の親には渡さないので、先にこれを入れておく。

基盤が持つのは、記録・権利・配送の決まりだけ。仕事の進め方(テスト、commit、PR、報告の項目、Task の順序、Master の進め方など)は、この手順のほうに置く。担当には、親が依頼に写して伝える。

- `master open`: 親どうしの調整をする Master を開く。置き場ごとに1つ。`--provider claude`・`codex`・`native` で、何で動かすかを選ぶ(省けば、前に開いたもの。初めてなら、`models` に使えるモデルがあれば native、無ければ Claude Code)。ふだんは開かない。依頼が互いに待ち合って進めなくなると、Master 宛てに1回だけ知らせを残す。native なら管理プロセスが動かす。製品のものは自動では開かず、閉じていれば、画面とコマンドにそう出す
- `session handoff --title 題 --prompt-file - --request-id KEY`: 新しい親を作り、指示を依頼として渡す。同じ KEY では1つしか作らない。引き継ぎ元が分かれば、そこに残っている依頼・質問・担当を記録し、後継の入力にも入れる。受け持ちは移さない
  - `--provider claude` か `--provider codex` で、後継を開く製品を選ぶ。省けば、製品の中の親からは同じ製品、端末からは Claude Code になる。最初の発言として、届いた依頼を読むように渡す
  - `--model` を省けば、Claude Code では Project に登録した Model、無ければ製品の設定のまま。Codex では製品の設定のまま
  - 開けなければ `launch_failed`。依頼と後継の親は残るので、同じコマンドを同じ KEY で動かすか、`agent resume ID` でやり直す
- `agent send --for REQUEST_ID`: 製品の中の親が、自分のどの依頼のために頼むかを結ぶ。開いている依頼が1つなら省ける
- `agent withdraw --question EVENT_ID --request-id KEY`: 製品の中の親が、自分の質問を取り下げる
- `agent cancel --request REQUEST_ID --request-id KEY --text 理由`: 依頼と、そのために頼んだものを取り消す。済んだ操作は残る。本人の依頼は本人だけが取り消せる
- `agent approve --in-reply-to EVENT_ID --request-id KEY [--refuse]`: 求められた操作1つを承認するか断る。本人だけができる。何を承認するかは、先に `agent show` の `approvals`(`action`・`target`・`version`・`body`)で確かめる。対象・版・中身が変われば効かない

### 担当(Sub)

`worker start` は、Claude Code か Codex の CLI を、1つの仕事の担当として動かす。親も、製品の中から同じコマンドを使う。担当は管理プロセスが止まっていても終わりまで動き、結果は記録に残る。担当が `ask` で聞いたことに親が答えると、同じ担当が続きを始める。

- 続きの頼み・停止・受領ができるのは、始めた親だけ。一覧と結果は誰でも読める
- `--mode edit` は、git の本体の checkout では断る
- Task のある `edit` では、親が `worker task-start --task 番号` で ticket を発行してから Task を読み、照合と ticket を `--task-report` に渡す。同じ親のセッション・同じ Task の間は使い回せ、続きでは省ける。done を観測したら直ちに `worker task-finished --task-report JSON` で記録し、`recorded: true` を確かめる。確認時刻以前の着手の照合は失効する。記録の形は `meme-flow skills get orchestration --reference task`
- config.json の `worker` に、既定の `provider` と `model`、親ごとの同時に動かす数 `max_parallel`、CLI の前に付けるコマンド `command_prefix` を書ける。`max_parallel` のほかは Project ごとにも書ける

### 担当の worktree

担当の CLI に渡す環境変数は、`src/worker/environment.rs` に挙げたものだけ。`worker.command_prefix` のコマンドがほかの変数を使うなら、そのコマンドの中で用意する。

`worker start --mode edit --worktree 名前` で、編集する担当のための worktree を作り、その中で担当を動かす。親が依頼のために使うときは `--for REQUEST_ID` を付ける。場所は `.claude/worktrees/名前`、ブランチは `名前`、始まりは本体の checkout がいま出している commit。依頼ごとに1つで、続きの修正も同じものを使う。

使った親(交代先と引き継ぎ先も含む)が全部止まって1分たつと、管理プロセスが片付ける。worktree ごと `MEME_FLOW_STATE_DIR` の `worktrees/` へ移し、中身は消さない(`target` や `node_modules` も残り、その分の容量を使う)。そのときの commit は `refs/meme-flow/saved/ID` でも残す。ブランチは消さない。親を再開するか、その場所で担当を動かすと、元の場所に戻る。片付けている間にブランチが進んでいれば、片付けたときの commit のまま、ブランチを外した状態で戻る。

次のものは片付けない。理由は管理プロセスのログに出て、間を空けてやり直す。

- `--worktree` で作ったものではない
- 担当が動いているか、meme-flow の外の会話が担当を動かした
- 中を使っているプロセスがある(`lsof` で調べる)
- Project のフォルダ、`git worktree lock` したもの、中に別のリポジトリや submodule があるもの
- `MEME_FLOW_STATE_DIR` と別のボリュームにある

### 画面

引数を付けずに `meme-flow` を動かすと、専用の tmux セッションに一覧(左)と会話(右)を開く。tmux の中からでも外からでもよい。外から開いたときは、`q` で元のシェルに戻り、もう一度打つと同じ画面に戻る。管理プロセスが止まっていれば起動する。Project が1つも無ければ、`N` の欄に、打ったときのフォルダが入る。キーは meme-workflow と同じで、左の下に出る。できないときは、理由を出す。`meme-flow reload` は、開いている画面をいまの版で起動し直す。

- `n`: 始めるもの(Claude Code・Codex・native)を選んで、新しい親を開く。フォルダが2つ以上あれば、場所も選ぶ。Enter は Claude Code。Project に登録した Model があれば、Claude Code をそのモデルで始める(Codex には使わない)
- `p`: 選んでいる親を開く。Project の行では、最後に開いた Claude Code の親を開く。無ければ作る
- `f` / `R`: モデルを選んで、会話を分ける / 受け持ちを新しい会話に移す。Claude Code の既定は、Project に登録した Model。Master は1つだけなので、分けられない
  - native では、`models` から選ぶ。`f` は会話を写し、`R` は元を止めて続きを新しい会話で行う。下の2つは、製品の親のこと
  - `f` は製品の会話を写せないので、元の記録の場所を伝える依頼から始める
  - `R` は、元が終わったのを確かめてから後継を開く。確かめられなければ交代しない。後継を開けなかったときは、受け持ちは後継に移っているので、後継の行で `r` を押す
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
| `presented` | 実行 `run_id` のモデルが、入力として取り込んだ証拠が届いた。入力に組み込んだだけで、まだ証拠が無い間は `stored` のまま |
| `received` | それを読んだモデルの答えが返った。製品で動く親では、その親が答えたか、見せたものを `events ack` した |
| `handled` | 処理を終えた |

| `waiting_for` | 進むために要ること |
| --- | --- |
| `manager` | 管理プロセスが止まっている。保存済みで、実行を待っている。`manager start` で始まる |
| `resume` | 止めてあるか、失敗しているか、製品が終わっている。`agent resume ID` で続ける |
| `next_input` | 製品が開いている。自動では渡らず、中の親が自分の `events` を読んだときに読まれる |
| `observe` | 製品が開いているかを確かめられない |
| `run` | 順番か、次の区切りを待っている。することは無い |
| `reply` | 本人の返事を待っている。`agent reply` で答える |
| `approval` | 本人の承認を待っている。`agent approve` で答える |
| `agent` | ほかのエージェントに頼んだか聞いたものを待っている |

`agent show` と `events` の `requests` には、依頼ごとの `state` と、誰の何を待っているか(`waiting_on`)、待ちの種類(`wait`。`cycle` は互いに待っていて進めない、`unobservable` は動いているか分からない、`next_input` は、相手の製品の画面に誰かが入力して `events` を読ませるまで読まれない)、いつから待っているか(`wait_since`)が出る。交代した親には、移った先が `transferred_to` に出る。

エージェントの `state` は、管理プロセスが居ない間は、実行中のままの記録を `unknown` と出す。管理プロセスを起動すれば続きから動く。

`events wait` は見ているだけで、記録は変えない。`events ack` は、自分が読んだ位置だけを進める。照会のコマンドは、記録を書き換えない。例外は、製品の中の親が自分の `events` を読んだときで、出したことを残す(`presented`)。

### 誰が送ったか

送った人は、コマンドの接続元から決まる。本文や引数で名乗っても変わらない。

- **human(本人)**: 標準エラーが端末につながっていて、AI の道具から呼ばれていないとき
- **agent(親)**: meme-flow が開いた製品の中から動かしたとき。起動時に渡した ID(`MEME_FLOW_AGENT`)と、呼び出し元のプロセスが記録したペインの中にあることの両方で確かめる
- **program**: それ以外。スクリプトと、meme-flow が開いていない Claude Code や Codex などから動かしたコマンドが入る

`MEME_FLOW_AGENT` があるのに親だと確かめられないとき(プロセスの一覧を読めない、裏に回して親プロセスと切れた)は、記録を変えるコマンドを `unavailable` で断り、何も書かない。読むコマンドは動く。

製品で動く親のペインからの `events`・`agent show`・`session show` は、開いている会話がその親の記録と違えば `conflict`、会話を確認できなければ `unavailable` を返す。本人の端末からは通常どおり詳細を読める。

AI の道具かは、その道具が渡す環境変数と、呼び出し元のプロセスの名前で見分ける。確かめられなければ program として扱う。いまの判定は `meme-flow doctor` の `caller` に理由と一緒に出る。本人宛ての質問には、program からは答えられない。

自分の端末なのに program になるときは、`caller` の `reason` を見る。AI の道具の中で tmux サーバーを起動すると、その環境変数が後から開くペインにも残る。

tmux の窓のコマンドとしてじかに動かしたもの(`tmux new-window 'meme-flow …'`、キーの割り当てや popup も)も program になる。製品の中の AI が、この形で本人の承認や返事を行えてしまうため。本人が行うときは、シェルで打つ。

これは取り違えを防ぐためのもので、同じ利用者の権限で動くプログラムが意図して本人を装うことまでは防げない。たとえば、製品の中の AI が `tmux send-keys` で別の窓のシェルに打ち込むと、本人と見分けられない。AI に渡す手順では禁じている。

## 現行との違い

CLI の形は、meme-workflow の出力を採った `contract/*.json` と比べている。意図した違いは、理由と一緒に [contract/differences.json](contract/differences.json) に書く。コマンドごとの対応(同じ・違う・未対応・持たない)は [contract/coverage.md](contract/coverage.md) にある。そこに無い違いと、もう無い違いがあれば、試験が失敗する。

meme-flow に持たせないもの: 話題(`context`、`--context`)、Note(`note`、`path`)、`server`、`simulator`、`adopt`。まだ決めていないもの: meme-workflow の設定の読み取り。

モデルの API は呼ばない。native の親と Master は、meme-flow が次の入力とツールの実行を決める(`src/runtime.rs`)。推論だけを `src/model.rs` の `Model` に任せ、接続は `connect` が `kind` で選ぶ。

### 結果が不明な書き込みの照合

`doctor` の `unknown` に出た書き込みは、結果を照合するまで同じ対象への書き込みを保留する。`meme-flow write-recovery show SEQ` で、対象パス、実行 ID、書き込み前の版、予定した版、現在版を確かめられる。

本人が履歴やバックアップなどから元の操作の結果を確認できたら、端末から `meme-flow write-recovery record SEQ --run-id ID --target 'TARGET_PATH' --version CURRENT_VERSION --outcome applied --evidence '確認した事実と根拠'` で記録する。`--target` には `show` に出たパスをそのまま指定する。元の操作が書き込まなかったと確認できた場合は `--outcome not-applied` を使う。現在版が元の版と一致することだけでは結果を判定できないので、根拠が得られるまで保留する。記録後は `agent show` の操作履歴に `reconciled` と根拠が残る。

### native の推論

`src/model/` の接続が、Claude Code(`claude -p` の双方向の JSON)か Codex(`codex app-server`)を裏で開いたままにし、推論だけに使う。製品の付属ツールは使わせず、ツールを動かすのは meme-flow だけ。

- 使うのは CLI のログインだけ。API の鍵・接続先・クラウドの資格の環境変数は渡さない。契約のログインでないと分かれば、会話を渡さずに失敗にする
- 本人と Project の設定・指示・hook・skill・plugin・MCP を混ぜない引数で、`/` から起動する。付属ツールが残っているか、分離を確かめられなければ使わない
- 正しい会話は、いつも `flow.db` の記録。CLI の会話が記録のすぐ手前まで同じときだけ、新しい分だけを送る。違うか、CLI が終わっていれば、新しい会話を始めて記録から渡し直す。製品の会話の再開(`--resume` など)は使わない
- CLI は、実行が終わっても次の連絡まで待たせておく(最大4つ、1時間。`src/model/pool.rs`)。止めた・失敗した・交代した親のものと、モデル・指示・ツールを変える前のものは使わずに閉じる。管理プロセスが終わるか落ちると、CLI も終わる
- 途中で送った入力を取り込んだ知らせが無いまま答えが来たら、その答えは使わずに渡し直す
- 製品が会話を自動で要約したら、開いている依頼と訂正の原文を、次の入力に足す。要約の後、原文を読まずに呼んだツールは動かさず、未実行の結果と原文を一緒に返して決め直させる。最終文も返事として送らず、依頼を開いたまま原文を渡して答え直させる。要約の後の入力に原文がそのままあると分かれば止めない
- 渡し直す記録が長すぎるとき(約10万トークン)は、開いている依頼の原文と直近だけにし、落としたことを書く。落とした分も記録には残り、native の親は、ツール `events` で自分の会話を番号の範囲で読み返せる(ほかの親のものは読めない)

使っている形は、Claude Code は公式の SDK(2.1.358 の版)の型と実装、Codex は 0.180.0 のソースから読んだもの。Codex の `isolatedDynamicTools` と `experimentalRawEvents`、Claude Code の制御メッセージは、CLI を直接使う人への約束が無く、版が変わると動かなくなりうる。

## 試験

`meme-flow/` で実行する。通常試験は Cargo の既定どおり並列で動く。引数解析・記録・画面表示などを試験プロセス内で確かめる。通常試験から `meme-flow` を含む子プロセスは起動しない。

```sh
cargo test --locked
```

CLI の終了値・出力・設定の保護を確かめる場合は `external-tests` を明示する。ビルドした `meme-flow` だけを子プロセスとして起動し、一時ディレクトリと外部コマンドの無い `PATH` を使う。

```sh
cargo test --locked --features external-tests --test cli --test control --test skills --test contract -- external_tests
```

モデルと製品の CLI は呼ばない。native の実行は、プロセス内で決まった応答を返すテスト用の接続で確かめる(`tests/agents.rs`)。製品への起動経路は、引数の組み立て・記録・状態の判定を個別に確かめる。
