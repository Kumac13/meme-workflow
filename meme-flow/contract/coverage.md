# 現行の CLI との比較

現行(meme-workflow の 24bcfbc)のコマンド全部と、meme-flow の対応。1つの違いごとの理由は [differences.json](differences.json) にある。この表に無いコマンドと、もう無いコマンドは、tests/contract.rs が失敗にする。

- **同じ**: 引数・出力・終了値が同じ
- **違う**: 使えるが、意図した違いがある
- **未対応**: 後で作ると決まっていて、まだ無い。呼ぶと引数の誤りになる
- **持たない**: meme-flow には持たせないと、本人が決めた。呼ぶと引数の誤りになる

まだ本人が決めていないことは、説明に **要判断** と書く。

| 現行 | 対応 | 違いと理由、または誰の部分か |
| --- | --- | --- |
| `(引数なし)` | 違う | キーと見た目は同じ。Master の行があり、サーバーの行と Note の編集は無い。製品の親の `f` は、Note ではなく記録の場所を伝える |
| `-h` | 違う | `--help` も同じ。現行と同じく、使い方を標準エラーに出して 2 で終わる。使い方の文は meme-flow のもの。サブコマンドの `-h` / `--help` は、標準出力に出して 0 で終わる(`project -h` / `project --help` だけは、現行と同じく 2) |
| `ui` | 違う | 端末の外では `forbidden` で断る |
| `placeholder` | 違う | 端末の外では `forbidden` で断る。現行の案内の代わりに、エージェントの会話と入力欄を出す |
| `reload` | 同じ | 開いている画面を、いまの版で起動し直す |
| `list` | 違う | 状態の名前がエージェントのものになる。担当を親の下に出す。`--json` も受け付ける。meme-flow が開いていない製品の会話は出ない |
| `project add` | 違う | `--json` も受け付ける。`--help` は標準出力に出して 0 で終わる。登録先は meme-flow の config.json。**要判断**: meme-workflow の設定(`projects.json`)を読むか。いまは読まない |
| `project assign` | 違う | 無い ID は `not_found`。現行は無いセッションにも Note を作る。`--json` も受け付ける。Note は持たないので、Note にある `project:` の指定は読まない |
| `project clear` | 違う | `project assign` と同じ |
| `project list` | 違う | 照会なので、ID をその場で登録しない。設定の項目は `orchestrator` と `worker` が無く、`skills` がある |
| `project show` | 違う | `project list` と同じ |
| `project current` | 違う | 設定の項目は `project list` と同じ。親の中では、meme-flow が開いた製品の画面の中と確かめられたときだけ `reason` が `parent` になる |
| `parent open` | 違う | 製品を省くと、現行と同じ Claude Code。製品がすぐ終われば失敗にする。話題は持たないので `--context` は無い |
| `session list` | 違う | 項目がエージェントの記録の形になる。製品のペインと会話の ID は `session` の中に出る |
| `session show` | 違う | `session list` と同じ。依頼・質問・承認・実行の履歴も出る |
| `session handoff` | 違う | 指示は依頼のイベントとして残る。`--provider` を足した。省くと、現行と同じく、製品の中からは同じ製品、端末からは Claude Code。起動に失敗しても依頼を残し、同じ `--request-id` でやり直せる |
| `worker start` | 違う | 話題の代わりに `--cwd` から Project を決める。`--for` と `--task` を足した。`--task-report` は、読み直した結果の JSON を受け取る |
| `worker list` | 違う | 話題ではなく、Project か親で絞る(`--project`、`--parent-session`) |
| `worker result` | 違う | 項目の違い(`context_id` が無い、など)だけ |
| `worker wait` | 違う | `--include-events` を足した |
| `worker send` | 違う | `--for` と `--task` を足した。本人が止めた担当へのものは、保存だけする。頼めるのは、所有する親と本人だけ |
| `worker stop` | 違う | 止められるのは、所有する親と本人だけ |
| `report` | 違う | 話題ではなく、親へのイベントとして残る |
| `ask` | 違う | 話題ではなく、親への質問として残る |
| `events` | 違う | 話題(context)ではなく、エージェントごとに読む(`--agent`)。`wait` を足した |
| `events ack` | 違う | `--through` で読んだ位置を進めるのは同じ。`--context` の代わりに `--agent` を指定する。製品の中の親が自分の分を ack すると、届いた依頼を受け取ったことにもなる |
| `skills list` | 同じ | 参照文書の名前も同じ |
| `skills get` | 違う | 引数と出し方は同じ。中身は、話題と Note ではなく、依頼とイベントで書いた meme-flow の手順 |
| `skills install` | 違う | skill の入口に加えて、新着を親に渡す hook を、Claude Code の `settings.json` と Codex の `hooks.json` に入れる。`--remove` で外す。Codex の指示のファイルと承認の規則は書かないので、`--codex-parent` は無い |
| `doctor` | 違う | 製品と tmux は場所だけを見る。管理プロセス、モデルの設定、呼び出し元、結果の分からない操作、hook が入っているか(`hooks`)、開いている親に届けられるか(`delivery`)を足した。skill の入口は見ない |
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
