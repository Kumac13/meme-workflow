---
name: meme-workflow
description: ローカルの Project、セッション、話題を確認・記録するとき、または担当(Worker)の状態や結果を確認するとき、server を起動・停止・再起動するときに使う。作業を頼まれたときは meme-workflow-orchestration を使う。
---

作業依頼を受けた親は、対象を開く前に `meme-workflow skills get orchestration` を読む。担当は再委任しない。
`meme-workflow skills get operations --reference operations` で操作ガイドを読む。
記録には `--reference context`、担当への依頼には `--reference delegation` も読む。
server(裏で動かしておく開発サーバーなど)の起動・停止・再起動は `meme-workflow server …` で行い、tmux を直接操作しない。
worktree でサーバーを起動しない(確認用も、コマンドの直接実行も同じ)。サーバーを使う確認は本体の checkout で行う。
動かない機能があれば `meme-workflow doctor --json` で対応を確かめる。
親で CLI が見つからなければ、PATH と導入先の確認を標準サブエージェントに渡す。利用できない操作や失敗は理由とともに伝え、記録や起動を済ませた扱いにしない。
