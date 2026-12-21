---
name: meme-workflow
description: ローカルの Project やセッション、話題の確認、記録、独立 Worker の実行・差し戻しに使う。
---

現在の環境で `meme-workflow doctor --json` を実行し、使う機能の対応を確認する。
`meme-workflow skills get operations --reference operations` で操作ガイドを読む。
記録には `--reference context`、依頼には `--reference delegation` も参照する。
CLI が見つからなければ PATH と導入先を確認する。利用できない操作や失敗は理由とともに伝え、記録や起動を済ませた扱いにしない。
