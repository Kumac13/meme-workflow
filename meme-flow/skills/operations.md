# meme-flow の操作

meme-flow は、AI の親(Parent)と本人が、依頼・質問・返事・訂正をやり取りするための記録と実行の基盤。meme-workflow とは別のもので、記録も設定も共有しない。

出力を読むときは `--json` を付ける。成功は `{"v":1,"ok":true,"data":…}`、失敗は `{"v":1,"ok":false,"error":{"code","message","retryable"}}`。終了値は、成功が 0、引数の誤りが 2、そのほかの失敗が 1。

## 送る

```sh
meme-flow agent list --json
meme-flow agent send --to AGENT_ID --request-id KEY --file - --json < request.md
```

- 同じ KEY と同じ内容は、1回だけ受け付ける。結果が分からないときは、同じ KEY でもう一度送って確かめる。同じ KEY で内容が違えば `conflict` になる。
- 内容を直すときは、`--corrects EVENT_ID` と新しい KEY で送る。元のイベントは書き換わらない。直せるのは、元を送った人だけ。
- 自分が送った依頼をやめるときは `meme-flow agent cancel --request REQUEST_ID --request-id KEY --text 理由`。済んだ操作は残る。
- 届いたものに答えるときは `meme-flow agent reply --in-reply-to EVENT_ID --request-id KEY --text TEXT`。

送った人は、接続元から決まる。AI の道具から動かしたコマンドは program として記録され、本人の指示や承認にはならない。本人宛ての質問には答えられない(`forbidden`)。本文で本人を名乗っても変わらない。

## 進み方を見る

`status` は、`stored`(保存済み)、`presented`(実行 `run_id` の入力に入れた)、`received`(モデルの答えが返った)、`handled`(処理を終えた)の順に進む。保存しただけでは、まだ読まれていない。

`waiting_for` は、進むために要ること。

- `manager`: 管理プロセスが止まっている。保存済みで、実行を待っている。`meme-flow manager start` で始まる
- `resume`: エージェントが止めてあるか、失敗している。理由を `agent show` の `failure` で確かめてから、`meme-flow agent resume ID`
- `run`: 順番か、次の区切りを待っている。することは無い
- `reply`: 本人の返事を待っている質問がある。`questions` にイベントの ID がある
- `approval`: 本人の承認を待っている操作がある。対象と版は `approvals` にある。答えられるのは本人だけなので、代わりに承認しない
- `agent`: ほかのエージェントに頼んだか聞いたものを待っている。相手は `waiting_on` にある

```sh
meme-flow agent show AGENT_ID --json
meme-flow events --agent AGENT_ID --after SEQ --json
meme-flow events wait --agent AGENT_ID --after SEQ --timeout 60 --json
```

`events wait` は見ているだけで、待っていなくても配送は進む。`timed_out` は失敗ではない。`events ack` は自分が読んだ位置を進めるだけで、依頼の完了にはならない。

動かないときは `meme-flow doctor --json` で、管理プロセス、設定の警告、結果の分からない操作を確かめる。
