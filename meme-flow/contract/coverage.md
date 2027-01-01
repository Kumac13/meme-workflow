# 現行の CLI との比較

現行(meme-workflow の 24bcfbc)のコマンド全部と、meme-flow の対応。1つの違いごとの理由は [differences.json](differences.json) にある。この表に無いコマンドと、もう無いコマンドは、tests/contract.rs が失敗にする。

- **同じ**: 引数・出力・終了値が同じ
- **違う**: 使えるが、意図した違いがある
- **未対応**: 作ることは決まっていて、まだ無い。呼ぶと `unsupported` になり、何も変わらない
- **要判断**: meme-flow に持たせるかを、本人がまだ決めていない。作っていない。呼ぶと引数の誤りになる

| 現行 | 対応 | 違いと理由、または誰の部分か |
| --- | --- | --- |
| `(引数なし)` | 未対応 | 画面の担当(src/tui)。入口の src/cli/screen.rs だけがある |
| `ui` | 未対応 | 画面の担当(src/tui) |
| `placeholder` | 未対応 | 画面の担当(src/tui) |
| `reload` | 未対応 | 画面の担当(src/tui) |
| `list` | 違う | 状態の名前がエージェントのものになる。担当を親の下に出す。`--json` も受け付ける。meme-flow が開いていない製品の会話は出ない |
| `project add` | 違う | `--json` も受け付ける。`--help` は標準出力に出して 0 で終わる。登録先は meme-flow の config.json |
| `project assign` | 違う | 無い ID は `not_found`。現行は無いセッションにも Note を作る。`--json` も受け付ける |
| `project clear` | 違う | `project assign` と同じ |
| `project list` | 違う | 照会なので、ID をその場で登録しない。設定の項目は `orchestrator` と `worker` が無く、`skills` がある |
| `project show` | 違う | `project list` と同じ |
| `project current` | 違う | 設定の項目は `project list` と同じ。親の中では、meme-flow が開いた製品の画面の中と確かめられたときだけ `reason` が `parent` になる |
| `parent open` | 違う | `--provider` を省くと、製品ではなく管理プロセスが動かす親になる。製品がすぐ終われば失敗にする。`--context` は要判断 |
| `session list` | 違う | 項目がエージェントの記録の形になる。製品のペインと会話の ID は `session` の中に出る |
| `session show` | 違う | `session list` と同じ。依頼・質問・承認・実行の履歴も出る |
| `session handoff` | 違う | 指示は依頼のイベントとして残る。`--provider` を足した。省くと、製品の中からは同じ製品、端末からは管理プロセスが動かす親。起動に失敗しても依頼を残し、同じ `--request-id` でやり直せる |
| `worker start` | 未対応 | 担当の実行の担当(src/worker) |
| `worker list` | 未対応 | 担当の実行の担当(src/worker) |
| `worker result` | 未対応 | 担当の実行の担当(src/worker) |
| `worker wait` | 未対応 | 担当の実行の担当(src/worker) |
| `worker send` | 未対応 | 担当の実行の担当(src/worker) |
| `worker stop` | 未対応 | 担当の実行の担当(src/worker) |
| `report` | 未対応 | 担当の実行の担当(src/worker) |
| `ask` | 未対応 | 担当の実行の担当(src/worker) |
| `events` | 違う | 話題(context)ではなく、エージェントごとに読む(`--agent`)。`wait` を足した。`--context` は要判断 |
| `skills list` | 同じ | 参照文書の名前も同じ |
| `skills get` | 違う | 引数と出し方は同じ。中身は、話題と Note ではなく、依頼とイベントで書いた meme-flow の手順 |
| `skills install` | 要判断 | 製品への導入の仕方 |
| `doctor` | 違う | 製品と tmux は場所だけを見る。管理プロセス、モデルの設定、呼び出し元、結果の分からない操作を足した。skill の導入は見ない |
| `adopt` | 要判断 | 画面の外の tmux のセッション名を変える |
| `path` | 要判断 | Note の場所を出す |
| `context create` | 要判断 | 話題 |
| `context list` | 要判断 | 話題 |
| `context show` | 要判断 | 話題 |
| `context history` | 要判断 | 話題 |
| `context append` | 要判断 | 話題 |
| `note show` | 要判断 | Note |
| `note write` | 要判断 | Note |
| `note set` | 要判断 | Note |
| `server add` | 要判断 | 開発サーバー |
| `server list` | 要判断 | 開発サーバー |
| `server start` | 要判断 | 開発サーバー |
| `server stop` | 要判断 | 開発サーバー |
| `server restart` | 要判断 | 開発サーバー |
| `server logs` | 要判断 | 開発サーバー |
| `server remove` | 要判断 | 開発サーバー |
| `server autostart` | 要判断 | 開発サーバー |
| `simulator create` | 要判断 | iOS シミュレータ |
| `simulator clone` | 要判断 | iOS シミュレータ |

## meme-flow で増えたコマンド

`manager start` / `status` / `stop`、`master open`、`agent list` / `show` / `stop` / `resume` / `send` / `reply` / `cancel` / `withdraw` / `approve`。
