# 現行の CLI との比較

現行(meme-workflow の 24bcfbc)のコマンド全部と、meme-flow の対応。1つの違いごとの理由は [differences.json](differences.json) にある。この表に無いコマンドと、もう無いコマンドは、tests/contract.rs が失敗にする。

- **同じ**: 引数・出力・終了値が同じ
- **違う**: 使えるが、意図した違いがある
- **未対応**: 作ることは決まっていて、まだ無い。呼ぶと `unsupported` になり、何も変わらない
- **持たない**: meme-flow には持たせないと、本人が決めた。呼ぶと引数の誤りになる

コマンドはあり、その一部だけを本人がまだ決めていないものは、説明に **要判断** と書く。

| 現行 | 対応 | 違いと理由、または誰の部分か |
| --- | --- | --- |
| `(引数なし)` | 未対応 | 画面の担当(src/tui)。入口の src/cli/screen.rs だけがある |
| `-h` | 違う | `--help` も同じ。現行と同じく、使い方を標準エラーに出して 2 で終わる。使い方の文は meme-flow のもの。サブコマンドの `-h` / `--help` は、標準出力に出して 0 で終わる(`project -h` / `project --help` だけは、現行と同じく 2) |
| `ui` | 未対応 | 画面の担当(src/tui) |
| `placeholder` | 未対応 | 画面の担当(src/tui) |
| `reload` | 未対応 | 画面の担当(src/tui) |
| `list` | 違う | 状態の名前がエージェントのものになる。担当を親の下に出す。`--json` も受け付ける。meme-flow が開いていない製品の会話は出ない |
| `project add` | 違う | `--json` も受け付ける。`--help` は標準出力に出して 0 で終わる。登録先は meme-flow の config.json。**要判断**: meme-workflow の設定(`projects.json`)を読むか。いまは読まない |
| `project assign` | 違う | 無い ID は `not_found`。現行は無いセッションにも Note を作る。`--json` も受け付ける。**要判断**: meme-workflow の Note にある `project:` の指定を読むか。いまは読まない |
| `project clear` | 違う | `project assign` と同じ |
| `project list` | 違う | 照会なので、ID をその場で登録しない。設定の項目は `orchestrator` と `worker` が無く、`skills` がある |
| `project show` | 違う | `project list` と同じ |
| `project current` | 違う | 設定の項目は `project list` と同じ。親の中では、meme-flow が開いた製品の画面の中と確かめられたときだけ `reason` が `parent` になる |
| `parent open` | 違う | **要判断**: 製品を省いたときに、どれで開くか。現行は Claude Code で、meme-flow は管理プロセスが動かす親。本人に判断してもらう。製品がすぐ終われば失敗にする。`--context` は持たない |
| `session list` | 違う | 項目がエージェントの記録の形になる。製品のペインと会話の ID は `session` の中に出る |
| `session show` | 違う | `session list` と同じ。依頼・質問・承認・実行の履歴も出る |
| `session handoff` | 違う | 指示は依頼のイベントとして残る。`--provider` を足した。省くと、製品の中からは現行と同じく同じ製品。**要判断**: 端末から製品を省いたとき。現行は Claude Code で、meme-flow は管理プロセスが動かす親。本人に判断してもらう。起動に失敗しても依頼を残し、同じ `--request-id` でやり直せる |
| `worker start` | 未対応 | 担当の実行の担当(src/worker) |
| `worker list` | 未対応 | 担当の実行の担当(src/worker) |
| `worker result` | 未対応 | 担当の実行の担当(src/worker) |
| `worker wait` | 未対応 | 担当の実行の担当(src/worker) |
| `worker send` | 未対応 | 担当の実行の担当(src/worker) |
| `worker stop` | 未対応 | 担当の実行の担当(src/worker) |
| `report` | 未対応 | 担当の実行の担当(src/worker) |
| `ask` | 未対応 | 担当の実行の担当(src/worker) |
| `events` | 違う | 話題(context)ではなく、エージェントごとに読む(`--agent`)。`wait` を足した。`--context` は持たない |
| `events ack` | 違う | `--through` で読んだ位置を進めるのは同じ。`--context` の代わりに `--agent` を指定する。製品の中の親が自分の分を ack すると、届いた依頼を受け取ったことにもなる |
| `skills list` | 同じ | 参照文書の名前も同じ |
| `skills get` | 違う | 引数と出し方は同じ。中身は、話題と Note ではなく、依頼とイベントで書いた meme-flow の手順 |
| `skills install` | 未対応 | 作る。中身は、新着の届け方が決まってから |
| `doctor` | 違う | 製品と tmux は場所だけを見る。管理プロセス、モデルの設定、呼び出し元、結果の分からない操作を足した。skill の導入は見ない |
| `adopt` | 持たない | 画面の外の tmux のセッション名を変える |
| `adopt --dry` | 持たない | `adopt` で変わる名前を、変えずに出す |
| `path` | 持たない | Note の場所を出す |
| `context create` | 持たない | 話題 |
| `context list` | 持たない | 話題 |
| `context show` | 持たない | 話題 |
| `context history` | 持たない | 話題 |
| `context append` | 持たない | 話題 |
| `note show` | 持たない | Note |
| `note write` | 持たない | Note |
| `note set` | 持たない | Note |
| `server add` | 持たない | 開発サーバー |
| `server list` | 持たない | 開発サーバー |
| `server start` | 持たない | 開発サーバー |
| `server start --all` | 持たない | 止まっている開発サーバーのうち、本人が止めたもの以外を起動する |
| `server stop` | 持たない | 開発サーバー |
| `server restart` | 持たない | 開発サーバー |
| `server logs` | 持たない | 開発サーバー |
| `server remove` | 持たない | 開発サーバー |
| `server autostart` | 持たない | 開発サーバー。次の2つのどちらかを指定する |
| `server autostart install` | 持たない | macOS へのログイン時に `server start --all` を行うようにする |
| `server autostart remove` | 持たない | それを外す |
| `simulator create` | 持たない | iOS シミュレータ |
| `simulator clone` | 持たない | iOS シミュレータ |

## meme-flow で増えたコマンド

`manager start` / `status` / `stop`、`master open`、`agent list` / `show` / `stop` / `resume` / `send` / `reply` / `cancel` / `withdraw` / `approve`。
