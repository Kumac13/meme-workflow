# 担当を決める

直接答えられるなら委任は不要。短い独立調査は標準サブエージェント、後で同じ担当に戻す作業は独立 Worker を選ぶ。両方に同じ作業を出さない。人に依頼票、工程の選択、子 Task の作成や巡回を求めない。

親が「何を知ると判断が変わるか、なぜ必要か、対象版・範囲と資料、許された変更、返す証拠、いったん止める条件」をまとめる。実装では試行錯誤を担当に任せ、親は変更と検証結果を読む。Worker には孫 Worker を作らせない。

`worker start --context ID --cwd PATH --prompt-file - --request-id KEY` の標準入力に依頼を渡す。許可された Project 内の実パスを指定する。既定は read-only。実装依頼があり許された場合のみ --mode edit を使う。同じ checkout の並行編集は避ける。Desktop では親の製品が CLI に伝わらないので、明示指定も worker.provider 設定もなければ --provider codex を渡す。製品をまたいでモデル名を流用しない。
作業は fable や astra にさせない。担当のモデルにこの2つは指定できない(起動を拒否する)。Claude の担当は指定が無ければ opus で動く。標準サブエージェントに任せるときも、fable 以外のモデルを指定する。

worker_id と dispatch_id を区別し、応答が途切れたら同じ内容・同じ KEY で照合する。今必要な結果だけ `worker wait DISPATCH_ID --timeout 30` で待つ。timed_out なら継続中。後着分は次の発話で events を読む。定期ポーリング、親や承認欄への自動入力、OS 通知は禁止。停止が必要なら `worker stop DISPATCH_ID` 後に終了を確認する。unknown は成功扱いせず doctor で確認する。

担当には結論、根拠と対象版、反例、未解決事項、変更、検証を必要な範囲で求める。実行中の本人だけが `report --file -` または `ask --file -` を使う。書き込めなければ最終応答に `{"result":"結論","artifacts":[{"ref":"相対パス","version":"対象版"}]}` または `{"question":"判断に必要な問い"}` を返す。
