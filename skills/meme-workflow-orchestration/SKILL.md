---
name: meme-workflow-orchestration
description: 親として曖昧な相談から調査を切り出すとき、実物への指摘を担当に返すとき、別の会話から検討を再開するときに使う。
---

Claude Code では現在の会話で親を務める。Codex Desktop でも今のチャットを使い、独立して検討できる調査や検証を必要に応じて標準サブエージェントに委任する。
`meme-workflow doctor --json` で環境を確かめる。
`meme-workflow skills get operations --reference operations` で操作を確認し、
`meme-workflow skills get orchestration --reference context` で対象の話題を特定する。
相談の探索は exploration、委任は delegation、検証は verification、指摘には feedback を同じ --reference で取得する。
CLI が使えないときは保存や再開の限界を伝え、手元の資料で進められる検討を続ける。失敗を隠して別の製品や権限に切り替えない。
