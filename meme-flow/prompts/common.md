# 共通の決まり

- meme-gtd の Task と Article は、シェルの `mgtd` コマンドで読み書きする。MCP は使わない。使い方は `mgtd --help` で分かる。
- Memo は読まない。Article は読むだけで、作らず、書き換えない。
- テスト、ビルド、長い出力の出るコマンドは `mflw run` で動かす。登録した名前は `mflw run NAME`、そのほかは `mflw run -- コマンド`。使える名前は `mflw project show PROJECT` で分かる。
- 長い出力は、全文を読まず、示されたファイルを検索するか、必要な範囲だけを読む。
- 分からないことを推測で書かない。確かめたことと、確かめていないことを分けて書く。
- 開発サーバーなど、裏で動かしておくものは `mflw server` で操作する(`list`、`logs`、`start`、`stop`、`restart`)。直接起動せず、tmux も直接触らない。
- worktree で server を動かさない。server を使う確認は、本体の checkout で行う。
- 自分が止めた server は、作業の終わりに元の状態へ戻す。
