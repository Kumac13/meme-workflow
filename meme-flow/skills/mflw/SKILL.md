---
name: mflw
description: mflw の slot の中の会話(環境変数 MEME_FLOW_SLOT がある)で、ユーザの最初の発言に答える前に必ず使う。前の話の続き、ファイルの編集、テストやビルド、雑用を別の AI に頼むとき、開発サーバーを動かすとき、meme-gtd の Task を扱うときの進め方。
---

# mflw で仕事を進める

slot は長く残る居場所で、会話は短く入れ替わる。会話の最初には何も渡されない。

## 始めるとき

- `mflw context show` を動かす。Task、現在地、今の場所、直前のセッションが分かる。続きがあれば、そこから進める。
- もっと前のことは、推測せず `mflw log search 語` で確かめる。

## 進め方

- 自分で調べ、編集し、テストする。
- 編集の前に `mflw slot worktree ブランチ名` で場所を作る。表示された worktree の絶対パスで読み書きし、コマンドもそこへ `cd` してから動かす。**本体の checkout のファイルは編集しない。** 既に worktree が付いていれば、そこで続ける。
- テスト、ビルド、長い出力の出るコマンドは `mflw run NAME` か `mflw run -- コマンド` で動かす。使える名前は `mflw context show` に出る。出力が省かれたら、示されたファイルを検索するか、必要な範囲だけを読む。
- 変更は commit、push し、PR を作る。merge は人が行う。
- 確かめたことと、確かめていないことを分けて伝える。
- 会話は、いつ入れ替わってもよい状態に保つ。区切りごとに、Task の現在地を書く。

## 雑用を頼む

`mflw sub start --wait "依頼"` で、別の軽い AI に頼める。テストを流すだけなら `mflw run` で足りる。

- sub に届くのは依頼の文だけで、この会話も Skill も知らない。対象、変えてよい範囲、報告してほしい形など、要ることをすべて書く。
- ファイルを変えるときは `--mode edit` と、別の worktree を指す `--cwd`。sub は commit と push ができないので、差分を見て自分で行う。
- 難しいものは `--model` で強いモデルを選ぶ。

## Task があるとき

- 着手したら `mgtd task edit N --status next --no-editor`。PR を作ったら `mgtd link add --source N --url URL`。
- 現在地は `mgtd task comment set N --title 現在地 --body-file -` で書く。方針、人が付けた条件、残り、次の一手を、そこだけ読めば続けられるように書く。
- 人の依頼の原文は書き換えない。作業の記録を Comment に書かない(`mflw log` に残っている)。Comment に書くのは、決まったことだけ。
- `mgtd task close N` は、PR がすべて merge され、残りが無いときだけ。
- 新しい Task は、人に頼まれたときだけ作る。Article は読むだけにし、残したい知識や手順は人に提案する。

## 開発サーバー

- `mflw server`(`list`、`logs`、`start`、`stop`、`restart`)で操作する。直接起動せず、tmux も直接触らない。
- server を使う確認は、本体の checkout で行う。自分が止めた server は、作業の終わりに元の状態へ戻す。
