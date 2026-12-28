#!/bin/bash
# 通しテスト(e2e)。使い捨ての tmux サーバーで、主な流れを1本ずつ動かす。
#   bash tests/e2e.sh                全部
#   bash tests/e2e.sh open edit      選んだものだけ
#   bash tests/e2e.sh -v open        確認を1つずつ出す
#   bash tests/e2e.sh --list         一覧
# このファイルのあるチェックアウトのコードを動かす。導入済みの meme-workflow は使わない。
exec python3 "$(dirname "$0")/e2e/run.py" "$@"
