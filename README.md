# meme-workflow

Project と、その中の Claude Code と Codex のセッションを1つの画面で管理する。

- どの Project で、どのセッションが、何をしているかを一覧する。Codex の会話が出る条件は[Codex の会話](#codex-の会話)
- セッションごとの目的を md(Note)に持ち、画面で見て直す
- 選んだセッションの本物の tmux ペインを同じ画面に出し、そのまま入力する
- 裏で動かしておく [server](#server) を登録し、状態と出力を見て、起動・停止・再起動する

端末の窓は1枚にして、セッションの切り替えをこの画面で行う使い方を想定している。tmux セッションは裏側の置き場所で、一覧には出ない。

同じ Project で複数の話題を扱い、親との対話から調査や修正を担当に任せるためのローカル CLI と tmux 管理画面。
ユーザは親セッションとだけ話す。調査・実装・検証は裏の担当が行い、終わると親を起こす。親は指示を出し、結果がユーザとのやり取りに沿っているかを確かめ、git / gh と Task の操作を行う。
話題ごとに発言、仮説、根拠、訂正と試行結果を残す。親が交代しても、必要な記録だけを読み直せる。
Task 指定なしで利用できる。meme-gtd の Task を連携する場合だけ、親に使う製品(Claude Code か Codex)に meme-gtd の MCP を登録しておく。meme-workflow 自身の常駐サービスも要らない(登録した [server](#server) は、tmux の中で動かす)。

## 最初の設定

Python 3.9 以上で、チェックアウトしたディレクトリから実行する。動作時の依存は Python 標準ライブラリだけ。
TUI と担当には tmux と利用する製品の CLI が必要。各製品の認証と利用権限はその環境のものを使う。

```sh
python3 -m venv .venv
.venv/bin/python -m pip install --upgrade pip
.venv/bin/python -m pip install -e .
# fish でこのターミナルに反映する
source .venv/bin/activate.fish
meme-workflow doctor --json
meme-workflow skills install --agent both --dry-run
meme-workflow skills install --agent both
```

fish の別のターミナルでも使うには、PATH にある `~/.local/bin` に `.venv/bin/meme-workflow` へのリンクを置く。既存のコマンドがある場合は `type -a meme-workflow` で先に確認する。
`.venv/bin/python -m pip list --editable` で参照先がこのチェックアウトになっているか確認できる。
親のシェルからも同じ meme-workflow が PATH 上に見えるようにする。
一方だけなら both を claude または codex に替える。導入先は Claude の `~/.claude/skills/` と Codex の `~/.agents/skills/`。
手編集や同名の別 skill があれば競合箇所を確認する。全体設定や hook は自動変更しない。

### Codex の親に委任手順を読ませる

既存の利用者は先に親と担当が使う meme-workflow CLI をこの版に更新する。上記の editable 導入なら参照先のチェックアウトを更新し、それ以外なら更新版を入れ直す。古い CLI に skill だけを追加しても、新しいオプションは使えない。

CLI と Desktop の両方で、登録 Project での作業依頼を親から担当に渡す場合は、上の導入コマンドに `--codex-parent` を付ける。確認だけなら1行目まで。

```sh
meme-workflow skills install --agent both --codex-parent --dry-run
meme-workflow skills install --agent both --codex-parent
```

[Codex が起動時に読む AGENTS.md](https://developers.openai.com/codex/guides/agents-md/)（`$CODEX_HOME/AGENTS.md`、既定は `~/.codex/AGENTS.md`）に[親の入口](meme_workflow/codex_parent.md)を追記する。CLI とアプリで CODEX_HOME が異なるならそれぞれに導入する。既存の本文を残し、再導入時は印の間だけを更新する。管理部分の手編集・重複、Codex フォルダか両ファイルのシンボリックリンク、空でない AGENTS.override.md は競合として止める。config.toml と developer_instructions は変更しない。
承認の規則も使うので、導入は2段階になる。1回目は hook のファイル `$CODEX_HOME/hooks/meme-workflow-guard.py` だけを置く。**[登録と信頼](#codex-の-hook-の登録)を自分で行ってから、同じコマンドをもう一度実行すると**、規則 `$CODEX_HOME/rules/meme-workflow.rules` が入る。規則だけが先に働くと、確認が抜けるため。残りの手順は、導入の出力の `next` に出る。ほかの rules と hook のファイルには触れない。この2つを手で直していれば競合として止める。同名の skill が複数見えても CLI の同梱手順を読む。

導入後に始める新しいセッションで有効になる。管理画面の p・n、通常の CLI 起動、Desktop に共通。開いている会話には注入しない。そのまま続ける場合は親に「最初に `meme-workflow skills get orchestration --current-project` を読んで進めて」と伝える。登録外の場所や担当ではこのコマンドは空を返す。雑談や会話だけで答えられる質問では呼ばない。projects.json が壊れていればエラーで知らせる。登録済みの場所で空なら projects.json と作業ディレクトリ、コマンドが見つからなければ親から見える PATH を確認する。

### プロジェクトを作成する

**メインフォルダを1つ選ぶだけで登録できる。** サブフォルダは任意で、後からいくつでも追加できる。

1. tmux 内で `meme-workflow` を開き、**Shift + n** を押す。小文字の `n` は Claude Code と Codex の起動に使う。
2. カーソルのあるメインフォルダ欄(Primary folder)を `Ctrl-u` で空にして、作業するフォルダを入力する。例えば `~/work/demo` と入力すると、名前(Name)に `demo` が入る。
3. `Enter` でサブフォルダ欄(Additional folders)へ進む。名前を変えるときは `↑`、説明(Description)とモデル(Model)を入れるときは `↓` で移る。
4. サブフォルダの最後の空欄(Add folder)で **Enter** を押して保存する。登録時に Claude Code は起動しない。

コマンドで登録する場合は、メインフォルダに移動して次を実行する。以降は `demo` という名前で登録した例を使う。

```sh
meme-workflow project add "$PWD" --name demo
meme-workflow project current --json
```

### 更新版を既存の管理画面に反映する

管理画面を表示したまま、もう一度 `meme-workflow` を実行する。tmux の `:` からなら次のとおり。

```tmux
run-shell "~/.local/bin/meme-workflow"
```

動いている一覧のコードがいまのソース(パッケージの `*.py`)と違えば、左の一覧だけをその場で新しいコードに入れ替える。同じなら何も入れ替えない。
右側の置き場のペインが無くなっていたときは、ソースが同じでも一覧を入れ替え、置き場を作り直して左右2つに戻す。`meme-workflow reload` でも戻る。
置き場のペインの中身が別のプロセスに替わっていたとき(外からの `tmux respawn-pane` など)も同じように作り直す。替わったプロセスは止めず、ペインごと裏の新しい tmux セッションへ移す。
端末は管理画面に居続け、選んでいた Project と行、右に出しているペインとその中のプロセス、フォーカスはそのまま残る。
保存前のフォーム、番号や y/n を選んでいる途中の操作、NOTE のスクロール位置は引き継がない。フォームは先に保存するか Esc で取り消し、`e` で開いた Note のエディタも先に閉じる。

`meme-workflow reload` は、ソースが同じでも一覧を入れ替える。管理画面を表示していても、別のペインからでも実行できる。
左のペインが管理用の一覧だと確認できないときは入れ替えない。新しいコードの一覧がエラーで落ちたときは、エラーを左のペインに残す。直してからもう一度 `meme-workflow` を実行すると起動し直す。

## 親を開いて一度差し戻す

**Claude Code** では tmux 内で `meme-workflow` を実行し、Project 行で **p** を押す。
親に `担当への追加依頼がどう引き継がれるか調べて。変更はまだしないで` と伝える。親は担当を起動して発言を終え、担当が終わると自分で動き出して結果を確かめ、差し戻しや質問への回答をして、報告する。その間もユーザと話せる。
親を選び直すときも p を使う。CLI では `meme-workflow parent open --project demo`。
別の親を開くときは `--new`、話題を結び付けるときは `--context ID` を付ける。
親は、Project の窓のシェルに `MEME_WORKFLOW_PARENT_ID=… claude --session-id …`(再開時は `--resume …`)を打ち込んで起動する。シェルで `claude` を関数にしていれば、それを通る。Claude Code が終わると、[窓も閉じる](#claude-code-が終わった窓)。

**Codex CLI** を親にするときは、Project の `orchestrator` に `"provider": "codex"` を書いて **p** を押すか、`meme-workflow parent open --project demo --provider codex` を実行する。置き場と記録は Claude Code の親と同じで、違うのは次の点。

- 打ち込む行は `MEME_WORKFLOW_PARENT_ID=… codex -c 'tui.terminal_title=…' --sandbox read-only …`(再開時は `codex resume <ID> -c …`)。`-c` を付けた Codex は共有のデーモンを使わず、窓を閉じると作業も止まる
- 会話の ID は Codex が決めるので、題に出るまでの間、応答の `provider_id` は null になる
- Note は、会話の ID が分かった時点で作る
- `p` は、`orchestrator` の provider の親だけから、最後に選んだものを開く

### 親への指示

Claude Code の親として動く指示は [meme_workflow/parent_guide.md](meme_workflow/parent_guide.md) の1か所に書く。`p`、`n`、`f`、`R`、`r` で開く Claude Code に `--append-system-prompt-file` で渡し、下の権限を `--settings` で渡す。担当と Codex には渡さない(Codex の親には上記の AGENTS.md を使う)。
再開(`r` と、前の親を開き直す `p`)では、Claude Code が会話の最初に記録したシステムプロンプトを使い続けるので、引数の指示は届かない。その分と、手で起動したセッションには、[hook](#任意の-hook) が1回だけ渡す。

### 親に許可・禁止する操作

| | 操作 |
|---|---|
| 許可 | `meme-workflow` の全コマンド、`git` と `gh`、meme-gtd の Task の操作、Note の記入(`meme-workflow note`)、別のセッションへの連絡(Claude Code の `SendMessage` / `ListAgents`) |
| ユーザの許可が要る | 元に戻せない操作と main に入る操作: merge、main への直接 push、強制 push、リモートのブランチ削除、`reset --hard`、`restore`、`clean`、`stash drop` と、同じ結果になる書き方(`checkout -- パス`、`stash clear`、`push --delete`、`+refspec`、`gh api` での merge や ref の更新など) |
| 条件付き | ファイルを開くこと。文書、引き継ぎ文、Note、長すぎて保存された出力は制限なし。ほかは、担当の報告・変更の差分・ユーザの発言のどれかに出てきたものだけ |
| 禁止 | コードの編集、検索(Grep、Glob、`git grep`、`git ls-files`、`gh search code` など)、`meme-workflow`・`git`・`gh` 以外のシェルのコマンド |

#### Claude Code の親の権限

[parent_guard.py](meme_workflow/parent_guard.py) を `PreToolUse` の hook にした設定を、`--settings` で渡す(状態の保存先の `parent-settings-*.json`)。Claude Code 2.1.314 以降が要る。hook も、会話を開いた時点の写し(`parent-guard-*.py`)を指すので、本体の checkout を別のブランチに切り替えても、開いている親は止まらない。

- 効くのは、meme-workflow が開いた会話だけ。担当と、手で起動した会話には効かない。手で起動した Project の中の会話には、仕組みが無いことを指示と一緒に伝える
- 許可した操作は確認なしで通し、元に戻せない操作は、対象・消えるもの・戻し方を書いた確認画面を出す。利用者の設定に `Bash(git *)` や `Bash(gh *)` の許可があっても出る
- **main に入る操作は、説明付きの確認画面を出す。説明を作れなければ、確認画面を出さずに止める。** 説明は、何をどこに入れるか、何が変わるか、許可・拒否するとどうなるか、変更の量と戻し方、版と URL の順
- PR の「何が変わるか」は、本文の変更を述べた節(「何を変えたか」など)から取り、無ければ本文の先頭から取る。長ければ切り、切ったと書く。人が書いた文には、行の頭に `>` を付ける。手元の git では、新しく入るコミットの件名を出す
- 本文に変更の説明が無い、PR の情報を GitHub から取れない、OPEN でない、版が違う、のどれかなら止め、次にすることを返す
- 版や中身を示せない書き方(`gh api` での merge、`git push --all`、`git pull origin 名前:main`、ほかのコマンドとつないだもの)も止め、使う形を返す
- 止めたときは、次に何をすればよいかを理由に書く。hook が動かなければ、その操作は止まる
- シェルは、つないだコマンドを1つずつ見る。引用符付きの heredoc(`<<'EOF'`)は通し、変数、`$(…)`、`cd`、ファイルへのリダイレクトなどは止める
- ファイルの中身を読む git / gh(`git show REV:パス`、`git blame`、`gh api …/contents/…` など)は、ファイルを開くのと同じ条件で見る
- 報告・差分・発言との照合は、会話記録と担当の報告から行い、パスの末尾の一部(`workers.py` だけなど)でも一致とみなす
- 差分は、`git diff` や `gh pr diff` の出力。`git fetch` や `git add` のように、ファイルの中身を出さないものとつないでいてもよい
- main にいるときは、まだ main に入っていないものを入れる `merge`、`pull`、`rebase`、`cherry-pick`、`reset` も、main に入る操作として扱う。main の指す先を変える `checkout -B`、`switch -C`、`worktree add -B` なども同じ。origin の main を取り込むだけの `git pull --ff-only` は確認なしで通す
- 何も失わない `git restore --staged` と `git clean -n` は、確認なしで通す
- merge は `gh pr merge PRの完全なURL --match-head-commit 完全なSHA --merge` の形だけを受け付ける(方式は `--squash` か `--rebase` でもよい)
- 製品のサブエージェントには、許可が要る操作の、同じ説明付きの確認だけをかける(担当を起動できない間の代わりに使うため)
- Claude Code の自動メモリも Edit / Write で書くので、親では書けない
- 完全な隔離ではない。`git diff` で空の版と比べたり `git log -p` で履歴をたどったりして全体を読む、`meme-workflow server add … -- コマンド` で別のコマンドを動かす、同じ名前の別のファイルを開く、といった抜け道は残る

#### Codex の親の権限

起動時に `--sandbox read-only --ask-for-approval on-request -c 'approvals_reviewer="user"'` を渡す。meme-gtd を `config.toml` に登録していれば、その道具は確認なしで通す。

- ファイルの変更と、サンドボックスの外で動かすコマンドは、人が承認するまで動かない。下の `allow` に一致するものだけが、承認なしに動く
- 一致するのは、単純なコマンドだけ。heredoc、リダイレクト、変数、`git -C` などを含むと承認になる。親は、文を `--prompt` / `--text` の引数で渡し、場所を作業フォルダで指定する
- 閲覧と検索を止める仕組みは Codex に無い。指示だけで守る
- Desktop、手で起動した会話、共有のデーモンが持つ会話の再開には、起動時の引数が渡らないので効かない

`skills install --codex-parent` は、[hook の登録と信頼](#codex-の-hook-の登録)が済んでいれば、[codex_parent.rules](meme_workflow/codex_parent.rules) を `$CODEX_HOME/rules/meme-workflow.rules` に置く。**規則は、親だけでなく Codex のすべての会話と担当に効く。**

| 規則 | 対象 |
|---|---|
| `prompt`(承認を求める) | `gh pr merge`、`git merge --ff-only`、`git push origin main`(`master`、`HEAD:main`、`HEAD:master`、`-u` 付きも) |
| | `git push` と `git push origin` に続く `--force` / `-f` / `--force-with-lease` / `--delete` / `-d`。`git push` に続く `--mirror` / `--prune` / `--all` |
| | `git reset --hard`、`git restore --` / `.`、`git clean -f`、`git checkout --` / `.` / `-f`、`git stash drop` / `clear`、`git worktree remove --force`、`git submodule update --force` |
| | `git update-ref`、`git reflog expire` / `delete`、`git gc --prune=now`、`gh repo sync` / `delete`、`gh release delete` など |
| `allow`(サンドボックスの外で、承認なしに動かす) | `meme-workflow` |
| | `git` の `add` / `commit` / `fetch` / `push` / `rebase` / `stash` / `status` / `diff` / `log` / `show`、`git worktree add` / `list`、`git pull --ff-only`、`git restore --staged` |
| | `gh pr` の `create` / `edit` / `view` / `list` / `diff` / `checks` / `status` |

- 普通の会話では、`prompt` は `config.toml` の `approvals_reviewer` の相手(人か自動審査)に回る。ほかの rules で許可していても、`prompt` が優先する
- Codex の `edit` の担当は承認を求められない(`never`)ので、`prompt` に当たるコマンドは拒否される
- ほかの rules に `forbidden` があれば、そちらが優先する。`git push origin main` を `forbidden` にしていれば、承認も出ずに止まる

##### Codex の hook の登録

規則は前方一致なので、`git push origin 名前 --force` は `git push` の `allow` に一致し、承認なしで動く。hook は、元に戻せない操作のうち承認が出ない書き方(`git push origin +名前`、`git -C . reset --hard` など)を断り、承認が出る形を返す。`allow` に一致する `git rebase --exec` や `git diff --output` のように、サンドボックスの外で別のコマンドを動かしたりファイルを書いたりするものも断る。ほかのコマンドには何もしない。

- Codex の承認画面には、hook の文を出せない。そこで、親から main に入る操作(`gh pr merge`、手元の main への `git merge --ff-only`、`git push origin main` など)の承認を求めるときは、hook が作った説明が、親の1つの発言として会話に全文出ていなければ断り、出す文を返す。出ていれば `prompt` の承認に進める。普通の会話でも同じ
- **ユーザが「マージして」のように指示していれば、説明を求めずに `prompt` の承認に進める。** 指示は会話の記録から読む。番号(`PR #22`)があればその PR だけ、無ければ指示の後に最初に実行しようとした PR だけに効き、次の PR には使い回さない。「全部」などがあれば、その発言への対応の間は複数に効く。「まだマージしないで」で取り消される。「マージしていい?」のような質問は指示とみなさない
- 説明には版が入るので、版が変わると出し直しになる。`codex exec` とサブエージェントの会話は、発言がユーザの画面に出ないので断る
- 場所は、`cd`、`pushd`、サブシェル、`bash -c`、`env -C` まで追う。移動先を決められないとき(`cd "$D"`、`cd -` など)は、main に入りうる `push`、`merge`、`rebase` などだけを断り、作業フォルダ(`workdir`)で指定する形を案内する
- 変数を含む `git checkout "$b"` と、コメントやラベルを消す `gh api -X DELETE` は断らず、ふだんの承認に任せる。`DELETE` で断るのは、ref、ブランチ、リポジトリごとの削除だけ

**規則だけを入れて hook を動かさないと、確認が抜ける。** 次の順で導入する。

1. `meme-workflow skills install --agent codex --codex-parent` を実行する。hook のファイルが置かれ、規則はまだ入らない(ファイルより先に登録すると、Codex のシェルのコマンドがすべて止まる)。
2. `~/.codex/hooks.json` の `hooks` に足す(`PreToolUse` が既にあれば、その配列に足す)。

   ```json
   "PreToolUse": [
     { "matcher": "Bash",
       "hooks": [ { "type": "command", "command": "python3 -I ~/.codex/hooks/meme-workflow-guard.py --codex", "timeout": 10 } ] }
   ]
   ```

3. 新しく開いた Codex の `/hooks`(Desktop では設定の Hooks)で確認して信頼する。
4. `git push origin no-such-branch --delete` を実行させ、`[meme-workflow] リモートのブランチの削除。…` と断られることを確かめる。hook が働いていなくても、無いブランチなので何も消えない。
5. 1 のコマンドをもう一度実行する。登録と信頼の記録があれば、規則が入る。5 までは、許可が要る操作はどの書き方でも断られる。

登録を外したり、信頼を取り消したりして規則だけが残ると、`meme-workflow doctor` の `skills` に `"action": "unguarded"` と、することが出る。見るのは設定の記録だけで、実際に断るかは 4 で確かめる。

meme-workflow を更新して `skills install` をやり直したとき、登録の行は変わらないので、信頼し直さなくてよい。やめるときは、規則のファイルを消し、登録を外し、最後に hook のファイルを消す(登録が残ったまま hook のファイルを消すと、Codex のシェルのコマンドがすべて止まる)。

### PR の手順

1. 担当が変更・テスト・報告
2. 親が差分をレビューし、不足は差し戻す。`git add -A` の後に `git diff --cached` で、新しいファイルも読む
3. 親が commit・push・PR 作成と、Task へのリンク
4. 担当が、試せる作業版を準備する。サーバーが要るものは本体の checkout で動かし、worktree では起動しない
5. ユーザが動作確認。親は試せる場所・開き方、版、確認箇所と操作、期待動作、実測結果、未確認点を示して待つ。指摘は差し戻し、更新版で 4 からやり直す
6. ユーザが merge を指示したら、親は説明も質問も挟まずすぐに実行する。指示がまだなら、親が、どの PR を・どこに・何が変わるか・確認済みと未確認を会話で説明してから `gh pr merge URL --match-head-commit SHA --merge` を実行し、ユーザが確認画面(Claude Code では説明付き)で許可する。別の質問は挟まない。拒否されたら止め、同じ承認を求め直さない
7. 親が本体に取り込み、Task を完了にする

衝突の修正は、commit と push まで担当が行う。担当は merge しない(Claude Code の担当では `gh pr merge` を止める)。ユーザが動作を確かめたかは親が守る手順で、CLI は判定しない。動作確認のために、ユーザに承認を押させる操作はしない。

### Task を指定した作業

親は依頼・Note・話題の番号を照合し、対象別の完了条件、証拠と残件を記録する。番号だけなら親が本文とコメントを読み、対象が曖昧なら確定まで書き込まない。新しい話題では `context create --project demo --title 題 --task 123` のように指定し、別番号の話題を流用しない。

Task の読み書きは親が行う。`--mode task` の担当に頼む機能も残してある。

新しい Task は本人の明示依頼があるときだけ作る。話題の作成で Task は作らない。

1. 親は [Task 手順](skill-guides/task.md) に従い、セッションで着手するときに1回だけ Task を読み、必要なときだけ next にして、更新の応答で確かめる。応答が失敗・途絶・読めないときだけ読み直す。
2. 確認結果を同じ話題に記録し、Task 付き edit の `worker start` と `worker send` には `--task-next` と `--task-report` を指定する。CLI は保存した記録を照合する。MCP の照会や記録の真正性の検証は行わない。Task なしの依頼や、ファイルを変えない担当にはどちらも不要。
3. 新規・既存の各 PR の完全な URL を外部リンクと照合し、未登録分だけ追加してリンクの一覧で確かめる。全 PR の merge と、必要な反映などが済んだら、Task を1回読み、全件の URL・対象版・head/base・MERGED・日時・リンクを確認したときだけ一度閉じ、応答で done を確かめて記録する。部分 merge や担当の終了だけでは閉じない。done 後に edit を続けない。

Task 123 の例。CTX は話題 ID。REPORT は確認結果の JSON（例として `{"contextId":"話題ID","id":123,"phase":"start","before":"open","after":"next","confirmed":true}`）。値は実際に読んだものを使う。

```sh
printf '%s\n' "$REPORT" | meme-workflow context append "$CTX" --kind verification \
  --speaker parent --stdin --json
# 応答の data.entry_id を ENTRY に、用意した worktree を TREE に設定
meme-workflow worker start --context "$CTX" --cwd "$TREE" --mode edit --provider codex \
  --task-next 123 --task-report "$ENTRY" --request-id edit-01 --prompt-file - --json <<'EOF'
指定した修正を行い、検証結果を返して。
EOF
```

記録の source には、呼んだ会話の ID が入る。`--speaker parent` の記録は、同じ会話から `worker start` / `worker send` を呼んだときだけ受け付ける。`--mode task` の担当に確認させたときは、`--speaker task-worker --source 試行のID` で記録する。この記録も、担当を頼んだ会話だけが使える。

追加依頼や差し戻し、同じ Task の別の話題の担当にも、同じ会話の間は同じ ENTRY を使う。別の Task の記録、next を確かめていない記録、後に完了や next 以外の状態が記録された Task の記録は断る。WORKER は上の worker_id。応答が途絶えた同一依頼の照会だけは元のキーと入力をそのまま使う。

```sh
meme-workflow worker send "$WORKER" --task-next 123 --task-report "$ENTRY" \
  --request-id edit-02 --prompt-file - --json <<'EOF'
先ほどの検証で残った指摘を修正して。
EOF
```

### 担当が終わったとき

親は、ユーザの発言を待たずに担当の結果をつかみ、差し戻し・回答・報告まで進める。meme-workflow は、どの場合も親の入力欄に文字やキーを送らない。

**Claude Code の親**には、担当が完了・質問・失敗・停止・中断したとき、または状態を確認できないとき、別の会話からのメッセージ(送り手は `meme-workflow`)を送る。ユーザの発言としては出ない。

```
[meme-workflow] 担当「追加依頼の引き継ぎを調べる」が完了しました。次のコマンドを実行して結果を確かめ、ユーザに報告してください: meme-workflow worker result <ID>
```

- 宛先は `worker start` / `worker send` を呼んだ会話。`--parent-session セッションID`、Claude Code が Bash に渡す `CLAUDE_CODE_SESSION_ID`、Codex がコマンドに渡す `CODEX_SESSION_ID`、`CODEX_THREAD_ID` の順に、最初にあったもので決まる。どれも無ければ知らせない(応答の `parent_session` が null になる)
- 送り先は、Claude Code が会話ごとに開いている socket(`~/.claude/sessions/*.json` の `messagingSocketPath`)。会話を開き直すと変わるので、送る直前に引く。この項目の無い版の Claude Code には送れず、次の発言のときに hook が渡す
- 待機中ならすぐ動き出す。作業中や、承認・質問の画面の間も送り、親は区切りで読む。入力途中の文はそのまま残る。続けて終わった分は1通にまとめる
- 送れただけでは伝わったことにしない。親が読むと [hook](#任意の-hook) が動き、伝わったことを記録する。会話記録に受付(`queue-operation` の `enqueue`)があれば、読まれるまで送り直さない。受付が20秒無いときと、読まれる前に会話が閉じたときは送り直す。送るのは、1つの知らせにつき3回まで
- 送れなかった分は、ユーザの次の発言のときに hook が渡す。親が `worker wait` / `worker result` で先に読んだ分は知らせない
- 待つのは、親ごとに1つの裏のプロセス(`python -m meme_workflow.wake`)。モデルを呼ばず、窓も出さない。伝えるものが無くなるか、親がいなくなって60秒たつか、12時間たつと終わる

**Codex の親**には、その場では送らない。Codex に送ると次の発言になり、ユーザの操作なしにターンが始まってトークンを使うため。代わりに次の2つで受け取る。

- 親が、担当の動いている間はターンを終えずに `meme-workflow worker wait` で待ち、完了・質問・失敗を受け取る(手順は skill の「Codex の親が待つとき」)。待っている間も、ユーザの発言に答える
- ターンを終えた後に終わった分は保存しておき、ユーザが次に発言したときに [hook](#任意の-hook) が1回だけ渡す。先に `worker wait` / `worker result` で読んだ分は渡さない

### 作業のブランチがぶつかったとき

既定のブランチに変更が入ると、残りの作業のブランチとぶつかるかを裏で調べ(`conflicts.sweep`)、ぶつかればセッション同士で直す。ユーザには知らせず、画面にも出さない。

- 対象は、edit の担当がリンク worktree で動いたブランチのうち、既定のブランチに向けた PR が開いているもの。既定のブランチだけを fetch して `origin` のものと比べ、作業ツリーと作業のブランチは変えない
- 開いている PR は `gh` で調べる。既定のブランチかブランチの commit が変わったときに調べ直す。ぶつかっているブランチが push 済みなのに PR が見つからなければ、5分ごとにも調べ直す。`gh` で確かめられなければ、その回は知らせず、次の回で調べ直す
- 直すのは、残ったブランチの担当を動かしたセッション。2回続けて稼働中の一覧に居なければ終わったものとし、ぶつかった変更を取り込んだ側のセッションが直す。終わったか分からなければ送らない。どちらも終わっていれば、開き直した後に知らせる。知らせを読んだセッションが直す前に終わったときも、もう一方に引き継ぐ。宛先のセッションが終わった知らせは、いまも衝突していて PR が開いていると確かめ直してから渡す
- 直す担当の完了・質問・失敗は、「衝突を直した分は、ユーザに知らせず聞かず、結果を確かめる。ほかの依頼が入っていれば、その分は報告する」という文で親に届く。直す担当は、依頼に衝突 ID が入った edit の担当で、作業場所が直すブランチの担当と同じもの。代わりに直しても、その PR の持ち主にはならない。直したことは、その PR を受け持つセッションが次に報告するときに含める
- 知らせには、ファイル、両方のブランチと head、相手の変更の目的と報告を読むコマンド、直す手順が入る。両方の目的を満たすように直し、両立しなければ既定のブランチに入った変更に合わせて、その内容を報告に書く。渡し方は、担当が終わったときと同じ。Codex の親には、`worker wait` / `worker result` の応答の `conflicts` でも渡す
- 同じブランチと head には1回だけ知らせる。直す担当が終わった後も同じ変更とぶつかっていれば、もう1回だけ知らせる。担当が動いている間の途中の commit は数えない。読まれる前に衝突が無くなれば、知らせない

### 別のセッションに引き継ぐ

親に `引き継ぎして` と伝えると、親が指示文を書き、新しいセッションを起動して作業を始めさせる。指示文を貼る操作は要らない。
新しいセッションは担当ではなく、普通のセッション。一覧では親と同じ階層に並び、報告も質問もそこで直接受ける。元の親には結果が戻らず、終わっても知らせない。画面の選択と、いま居るペインは動かない。

親が実行するコマンドは次のとおり。端末からも使える。

```sh
meme-workflow session handoff --title '集計の重複を直す' --request-id fix-01 --prompt-file - --json <<'EOF'
目的: …
EOF
```

```json
{"v": 1, "ok": true, "data": {"session_id": "4b7e…", "title": "集計の重複を直す", "project": "demo", "cwd": "/Users/me/work/demo", "model": null, "pane": "%41", "state": "started", "source_session": "90c1…", "prompt_file": "/Users/me/.local/state/meme-workflow/handoffs/4b7e….md"}}
```

- `--project NAME`、`--cwd DIR`、`--model MODEL` は省ける。Project と場所は呼んだセッションと同じ、モデルは Project の `default_model` になる。応答の `model` は `--model` で指定した値
- 指示文は、引き継ぎ元のセッションと、報告と質問をユーザに直接行うことを先頭に付けて、状態の保存先の `handoffs/<新しいセッション ID>.md` に置く。起動の行に入れるのは、そのファイルを読んで始めるという1行だけ
- 窓は `n` / `f` と同じく `mw-<Project 名>` に作る。Claude Code がセッションとして登録されるまで、最大60秒待つ
- 起動しなければ `launch_failed`。シェルに最後に出ていた画面を message に入れ、残った窓を閉じる。60秒たっても起動の途中なら `timeout` で、窓は残る。同じコマンドをもう一度実行すると続きを待つ
- Project のメインフォルダとサブフォルダのうち、起動する場所の外にあって、Claude Code でまだ信頼していないものは渡さない(渡すと、信頼するかを聞かれて始まらない)。渡さなかったことは指示文の先頭に付く
- Codex の会話から呼ぶと、Codex CLI で始める。会話の ID は Codex が決めるので、ペインの題に出るまで待つ。`default_model` は使わず、`--model` が無ければ `n` で Codex を選んだときと同じ。Codex は渡したフォルダを信頼するか聞かないので、すべて渡す
- 同じ `--request-id` では二つ起動しない。`launch_failed` の後にやり直すときは新しい値にする
- 一覧の題は、Note の `# 目的` ができるまで `--title` の文になる

**Codex Desktop** では入口を導入後、demo の新しいチャットで
`担当への追加依頼がどう引き継がれるか調べて。変更はまだしないで`
と伝える。親は project current、context list、context show で対象を確かめ、会話ごとに話題 ID を保持する。
そのチャットは、Desktop が開いている間は一覧に出て、`Enter` で Desktop のそのチャットを開ける([Codex の会話](#codex-の会話))。一覧から Desktop のチャットに文を送る機能はない。tmux が使えないときも照会・記録と、環境で許可された製品のサブエージェントを使える。

**どちらも**、結果を読んでから「実行中の追加依頼も同じ担当に確認してもらって」と伝える。
以下は親が行う操作を手動で追う例。対象リポジトリで実行し、実際に CLI を使用できる製品を指定する。
各 ID は直前の JSON の data から取り出す。Codex CLI で試す場合は `--provider claude` を `--provider codex` に替える。

```sh
field() { python3 -c 'import json,sys; print(json.load(sys.stdin)["data"][sys.argv[1]])' "$1"; }
CTX=$(meme-workflow context create --project demo --title '担当への追加依頼' --json | field context_id)
printf '%s\n' '追加依頼で以前の作業をどう引き継ぐか。' |
  meme-workflow context append "$CTX" --kind question --source 'chat:1' --stdin
first=$(printf '%s\n' 'worker send の引き継ぎを調べ、コードの場所と対象版を添えて説明して。' |
  meme-workflow worker start --context "$CTX" --cwd "$PWD" --provider claude \
    --mode read-only --title '追加依頼の引き継ぎを調べる' --prompt-file - --request-id check-01 --json)
WORKER=$(printf '%s' "$first" | field worker_id)
D=$(printf '%s' "$first" | field dispatch_id)
meme-workflow worker wait "$D" --timeout 30 --json
meme-workflow worker result "$D" --json
meme-workflow events --context "$CTX" --after 0 --json
```

timed_out が true なら処理は続いている。結果が必要な時点で再び有限時間だけ待つ。
成功または質問待ちになり、内容を確認してから同じ担当に返す。

```sh
D2=$(printf '%s\n' '同じ版で実行中に追加依頼した場合も確認して。未確認点も教えて。' |
  meme-workflow worker send "$WORKER" --title '実行中の追加依頼を調べる' \
    --prompt-file - --request-id check-02 --json | field dispatch_id)
meme-workflow worker wait "$D2" --timeout 30 --json
meme-workflow worker result "$D2" --json
meme-workflow context show "$CTX" --json
meme-workflow events --context "$CTX" --json
```

前の試行は引き続き `worker result "$D"` で読める。依頼の原文も要る場合は `--include-prompt` を付ける。結果と対象版を照合し、判断の根拠を context append で記録する。
議論に反映したイベントの最後の番号を N として `meme-workflow events ack --context "$CTX" --through N` で既読にする。
Claude Code の親が閉じている間に終わった分は、管理画面から開き直すと届く。送れなかった分は、次の発言のときに hook が渡す。入力欄や承認の画面への自動入力、定期的なモデル呼び出し、通知を契機にした Task の自動完了は行わない。

## 話題と実行の管理

| 操作（meme-workflow に続ける） | 用途 |
|---|---|
| `project list` / `project show NAME` / `project current` | 設定を確認。親との明示的な対応、次に現在地の最長一致を使う |
| `context list --project NAME` / `context show ID` | 話題を探し、直近の要点と未確認事項を読む。作成時に任意で `--task NUMBER` を指定できる |
| `context history ID --after N --limit 20` | 要約後や省略範囲の原文を連番で追う |
| `context append ID --kind KIND --stdin` | UTF-8 で追記。`--stdin` の代わりに `--text '本文'` でもよい。出所は `--source REF`、訂正は `--supersedes ENTRY_ID` |
| `note show` / `note write --file -` / `note set` | 自分の [Note](#note) を読み書きする |
| `session list --project NAME` / `session show ID` | 親・担当・従来のセッションを確認 |
| `session handoff --title 題 --prompt-file - --request-id KEY` | 指示文を渡して、新しいセッションを始める。`--prompt '指示文'` でもよい |
| `worker wait DISPATCH_ID… --timeout 秒` | 終わるか質問で止まるまで待つ。複数の ID を渡すと、どれか1つで返る。`waiting` は、まだ受け取っていない担当 |
| `worker list --context ID` / `worker stop DISPATCH_ID` | 担当の確認と試行の停止要求。stopping 中はまだ終了していない |
| `server add` / `list` / `start` / `stop` / `restart` / `logs` / `remove` / `autostart` | [server](#server) の登録と操作 |
| `report --file -` / `ask --file -` | 実行中の担当から結果・質問を記録。書き込みできない場合は最終応答を使う |
| `skills list` / `skills get orchestration --full` / `skills get orchestration --reference verification` | 導入前でも同梱ガイドを参照 |
| `doctor` | モデルを呼ばずに実行環境、対応機能、保存先を確認 |

記録の種類は observation、hypothesis、decision、feedback、question、verification、summary。
AI が人間の発言を整理した記録には元発言への参照を付ける。
新しいコマンドの `--json` は stdout に v、ok と data または error を持つ JSON を1個返す。成功は 0、入力不正は 2、その他の失敗は 1。
同じ話題で同一依頼を再送するときは同じ request-id を使い、内容を変えるときは新しいキーにする。
`worker send` は同じ `worker_id`・作業場所・権限・モデルで新しい Claude Code または Codex の会話を起動する。`dispatch_id` と製品側の `provider_id` は試行ごとに変わる。前回の会話 ID が記録されなかった場合や、以前の版で作った担当にも使える。実行中の追加依頼は busy。

### 依頼の途中で担当の会話を交代する

runner は試行の途中も文脈量を監視する。Claude Code では `stream-json` の `assistant.message.usage` からキャッシュ込みの入出力を数え、Codex ではその会話の rollout にある `event_msg` → `token_count` の `last_token_usage` を読む。しきい値は 64,000 トークンを基準にし、Codex の有効ウィンドウの 55% がそれより小さければ、その値を使う。観測間のツール出力はバイト数から見積もり、使用量が見えない場合はツール件数も使う。 [Claude Code の hook](https://code.claude.com/docs/en/hooks)／[Codex の設定](https://learn.chatgpt.com/docs/config-file/config-reference)

担当が途中経過を返すたび、その試行だけの `session-notes/workers/<dispatch_id>.md` に目的、指示と訂正、完了、変更・外部操作、検証、残件、次の一手を保存する。交代の目安に達すると Claude Code のツール完了後の hook、または Codex が作業の区切りで読む状態ファイルが担当に合図を渡す。担当がツールや外部操作を完了させ、有効な Note を付けて正常終了した場合だけ、runner が同じ作業場所・権限・モデルで新しい会話を起動する。

新しい会話は Note の完了済みの結果を確認し、次の一手から進める。同じ話題の親または人間が `--supersedes` で記録した指示の訂正は、該当箇所に適用する。完了記録、検証、他の条件も引き継ぐ。進捗があれば回数にかかわらず交代できる。同じ進捗の繰り返し、作業の完了を観測できない区間が2回連続した場合、または実行中のツールが残る場合は交代を止める。完了報告、質問、停止、失敗があればそこで試行を終える。

`worker wait` と `worker result` に `rotation_count` と `rotations` が出る。各交代の前後の会話 ID、判定理由、観測値、しきい値が分かる。`worker result` には保存済みの担当 Note のパスも出る。試行 ID と親への終了通知は1つで、製品の会話履歴はそれぞれの ID で残る。

交代には担当の応答が必要になる。hook が無効な場合や、単一のモデル応答やツール出力で余裕を使い切った場合は、製品の自動圧縮より前に交代できないことがある。未完了の処理が残る状態では交代のための強制終了はしない。大きな出力を抑えるため、Claude Code の Bash 出力を 12,000 文字、Codex のツール出力の履歴を1件あたり 3,500 トークンに制限する。 [Claude Code の出力上限](https://code.claude.com/docs/en/env-vars)／[Codex のツール出力設定](https://learn.chatgpt.com/docs/config-file/config-reference#tool_output_token_limit)

### 担当の権限

| `--mode` | できること | Claude Code の起動 | Codex |
|---|---|---|---|
| `read-only`(既定) | ファイルを読む | `--restricted`、Read / Glob / Grep、`dontAsk` | sandbox `read-only` |
| `inspect` | 読む、Bash(git、テスト) | Read / Glob / Grep / Bash、`auto`。`gh pr merge` は拒否 | 対応しない(`unsupported`) |
| `edit` | 読む、Bash、ファイルの変更 | 上に Edit / Write を足す、`auto` | sandbox `workspace-write` |
| `task` | meme-gtd の Task の確認・更新・作成、ファイルを読む、PR の確認 | `--restricted`、Read / Glob / Grep / Bash(`gh pr view` と報告だけ)、`dontAsk` | 読むだけ。通信は `api.github.com` だけ |

`task` の担当が使える MCP は、meme-gtd の決まったツールだけ。接続の設定は、製品に登録した `meme-gtd` を使う(Claude Code は `~/.claude.json`、Codex は `codex mcp get meme-gtd`)。登録が無ければ起動しない。使えるツールは [gtd.py](meme_workflow/providers/gtd.py) にある。
ほかの mode では、Claude Code の担当は MCP を使わない。Codex の担当は制限せず、`edit` は利用者の Codex の設定(登録した MCP、ChatGPT の連携、plugins)のまま、`read-only` は `config.toml` を読まずに動く。
mode を強制できない環境では起動を拒否する。`auto` は Claude Code がコマンドを1つずつ判定する mode で、権限の確認を無効にするものではない。inspect は Edit / Write を持たないが、Bash からの書き込みを OS で止めるものではない。
担当に渡す依頼の先頭には、担当であること、dispatch_id と話題、道具の使い分け(Claude のみ)、テストの流し方と worktree でサーバーを起動しないこと(`inspect` と `edit` のみ)、質問と報告の返し方、報告に入れる証拠を付ける。`worker send` では最初と直近の依頼、直近の報告、前回の状態・質問・担当 Note を短く抜粋して引き継ぐ。保存する依頼の本文は元のままで、作った引き継ぎを次の引用元にはしない。
`edit` は、git の本体の checkout では起動を拒否する。worktree を作って `--cwd` に渡す(エラーにコマンドの形が出る)。前に本体で動かした edit の担当への `worker send` も同じ。git 管理外のフォルダでは、そのまま動く。`read-only` と `inspect` は本体でも動く。
同一 Git 作業ツリーでの並行編集はできない。表示先の変更はアクセス範囲を変えない。

`edit` の担当が使った worktree は、担当を動かしたセッションが全部終わると、裏で自動で消える。担当の終了では消えない。人が手で作り、`edit` の担当を動かしていない worktree と、Project のフォルダに登録した worktree には触れない。

- 使っているセッションには、引き継ぎ先(`session handoff`、`f`、`R`)と、その中を作業フォルダにしているか、道具で最後に触った worktree がそこである、開いている Claude Code と Codex の会話も数える。確かめられなければ消さない
- 未コミット・未追跡の変更、空のフォルダ、index の内容、rebase や merge の途中の状態、`.env` などの無視ファイルを保存し、保存したものがいまの内容と同じかを確かめてから消す。作り直せるもの(`.venv`、`node_modules`、`__pycache__` など)は保存しない
- ブランチと PR は残す
- セッションを再開すると、30秒ほどで同じ場所に変更ごと戻る。その場所で担当を動かしたときと、その場所で動いていたセッションを `r` や `f` で始めるときは、その場で戻してから始める
- プロセスが中を使っている、`git worktree lock` がある、中に別の git リポジトリがある、空きが足りない、写せない種類のファイル(ソケットなど)があるなど、保存できないときは消さず、裏でやり直す。理由は状態の保存先の `watch.log` に残る
- 30秒ごとに、上の衝突を調べてから片付ける。片方が失敗しても、もう片方は動く。調べるのは管理画面の一覧のプロセス。開いていない間は、Claude Code の親に担当の終わりを知らせる処理が代わる。どちらも動いていなければ、次に動いたときに消す。始まった後にソースが変わったら、受け持ちをやめて、新しいソースで始まったものに譲る
- 保存先は状態の保存先の `worktrees/`(ファイル)と、リポジトリの `refs/meme-workflow/saved/`(HEAD の commit と、index にしか無い内容。後でブランチを消しても戻せる)。戻すと消える

作業用の iOS シミュレータは、次のコマンドで作る。`xcrun simctl` と同じく、UDID だけを標準出力に返す。

```sh
meme-workflow simulator create 名前 機種 [OS]
meme-workflow simulator clone 元 新しい名前
```

- 台の名前の後ろに、作った担当か会話の印(`[mw:種類:ID]`)が付く。名前でなく UDID で指定する。担当でも会話でもない端末からは作れない
- 作った会話(担当なら親)と引き継ぎ先が全部終わり、そこから出した担当も動いていなければ、裏で自動で消える。起動中なら止めてから消す。Codex の会話では、さらに会話と台の両方を最後に使ってから48時間待つ
- 印の無い台と、終わりを確かめられない台には触れない。消せなかった理由は `watch.log` に残り、裏でやり直す
- `xcrun simctl create` / `clone` の直接の実行は、Claude の担当と、hook を登録した Codex の会話では断る。script のファイルの中のものまでは見ない。Codex の hook は写しなので、更新したら入れ直して信頼し直す

最終応答を構造化する場合の例は `{"result":"確認した内容","artifacts":[{"ref":"meme_workflow/workers.py","version":"v1"}]}`。質問は `{"question":"確認したい点"}`。
succeeded は担当が応答を返したことを示し、正しさは示さない。親は報告を Note と照らし、ユーザとのやり取りに沿っているかを確かめる。技術的な確認は担当が行う。

状態と依頼本文はローカルの `~/.local/state/meme-workflow/` に保存する。
`MEME_WORKFLOW_STATE_DIR` で変更できる。試験用に `MEME_WORKFLOW_CLAUDE_HOME` を指定すると既定の状態保存先もその配下になる。
tmux と親から同じ環境を使うこと。依頼や結果には機微な情報が含まれうるため、状態領域や Note を公開しない。

## 画面

左の一覧には、Project ごとにセッションと未処理イベント数が出る。親として開いたセッションには `Parent` が付く。
セッションの下には、そのセッションがいま任せている担当が、枝・題・状態だけで並ぶ。製品のサブエージェントも同じ形で出る。

```
オーケストレーションを直す    実装  F:309k  waiting   8s
├ 通しテスト3本の実行                          succeeded
├ 担当の画面を読めるようにする                   running
└ Orca の実装の調査                              running
```

- 担当の行は、親が何を任せているかを見せるだけで、選べない。右のペインにも出ない。担当の出力を見たいときは、親に聞くか `meme-workflow worker result DISPATCH_ID` を使う。追加の依頼も親に伝える
- 担当は、起動方法に関係なく、セッションの下に同じ字下げの1階層で並ぶ。担当がさらに使ったサブエージェントは出ない(`h` や `meme-workflow list` でも同じ)
- 起動した親がその Project の一覧に居ない担当は、枝を付けずに出る
- 担当の題は `worker start` / `worker send` の `--title`。無ければ、依頼の最初の意味のある行(先頭の「目的:」は除く)から作る。send で続きを頼むと新しい題に変わる。題を保存していない古い試行は、話題の題で出る
- 終わった担当(succeeded / failed / cancelled / interrupted、サブエージェントは done)は、既定では出ない。`h` ですべて出す
- 質問を残して終わった担当は、起動した会話が開いている間は `waiting_input` で出る。会話が閉じると、ほかの終わった担当と同じく既定では出ず、`h` では `succeeded` で出る。会話を開き直すと、また `waiting_input` で出る。変わるのは表示だけで、`worker result` / `worker send` は閉じている間も使える。会話が閉じているか分からないときは `waiting_input` のまま
- 担当の会話は、普通のセッションとしては一覧に出ない

一覧を見るだけでは既読にならない。右ペインから一覧に戻るには Ctrl-q を使う。

`meme-workflow` を実行すると、`meme-workflow` という名前の管理用の tmux セッションへ移る(無ければ作る)。中は左右2つのペイン。右の会話の[隣にペインを開く](#会話の隣にペインを開く)こともできる。

```
┌ LIST / NOTE ────────────┬ SESSION  C-j/C-k: …  back to list: C-q ┐
│ hr-data-analytics  idle │ ❯                                      │
│   [lookml] 集計を直す   │                                        │
│   PR を出す        実装 │                                        │
│   古い作業        ended │                                        │
│ meme-workflow      busy │                                        │
│   管理画面を作る   修正 │                                        │
│─ NOTE  #1067  実装 ─────│                                        │
│ # 目的                  │                                        │
│ 集計を直す              │                                        │
│ # いまの状況            │                                        │
│ ...                     │                                        │
│                         │                                        │
│ SESSIONS  hr-data-ana…  │                                        │
│ j/k: move  Enter/i: …   │                                        │
└─────────────────────────┴────────────────────────────────────────┘
```

| 場所 | 内容 |
|---|---|
| LIST(左の上) | Project と、その下の Claude Code セッション(稼働中と終了済み)と [Codex の会話](#codex-の会話)、そのセッションが任せている担当 |
| NOTE(左の下) | SESSIONS と INPUT では、選んだ行のセッションの Note。区切り線に Task 番号とステータス、幅に余りがあれば触っている worktree(`wt:名前`)と本体モデル・コンテキスト量(`fable 214k`)、その下に本文(冒頭の `---` の項目は除く)。PROJECTS では、選んでいる Project の設定(区切り線は `─ PROJECT`) |
| 左の一番下 | 知らせ、いま操作している階層、その階層で使えるキー |
| SESSION(右) | 選んだ行の本物の tmux ペイン。写しではなく、元の場所から借りてきたペインそのもの。画面の上から下まで使う |

LIST と NOTE は1つのプログラムが同じペインに描いている。NOTE と SESSION は、どちらも一覧で選んでいる行のものが出る。

大きさは画面から決まる。

- 左のペインの幅は画面の4分の1(44〜72桁)。残りが SESSION。画面の幅が変わると合わせ直す
- 左のペインの中は、一番下の案内を除いた行を LIST 45% : 区切り線 1 行 : NOTE 55% に分ける

NOTE に出るもの:

| 選んだ行 | NOTE |
|---|---|
| Note のあるセッション | Note の本文。`#` で始まる行は太字。収まらないときは区切り線の右端に行の位置(`1-25/48`) |
| Note の無いセッション | `No note yet. Press e to create and edit it.` |
| Claude Code も Codex も無いペイン(シェルなど) | `No Claude Code session`。同じ Project の別のセッションの Note は出さない |
| 行の無い Project | `No sessions here. Press n to start Claude Code or Codex.` |

### 一覧に出るもの

- 第1階層は Project(`projects.json` に書いたもの)。行の右端に、稼働中のセッションの要約(返事待ちが一番長いものの `idle`、無ければ `busy`、それも無ければ `waiting` と経過。ほかにもあれば `+N`)が出る。担当の会話は、稼働中のセッションが無いときだけ数える
- 第2階層は、その Project に入る Claude Code セッション。行には、目的(Note の `# 目的` の最初の行。無ければ Claude Code が付けた名前)、`status`、稼働(`busy` / `idle` / `waiting` / `ended`)、その状態になってからの時間が出る
- `waiting`(水色)は、発言を終えたセッションが起動した担当(starting / running / stopping)かサブエージェント(`running`)が動いていること。どちらも終わると `idle`(黄色)に戻る。承認や質問の画面で止まっているときは `idle` のまま
- メインフォルダの下の階層で動いているセッションは、行の先頭に `[client]` のように相対パスが付く
- 稼働中のセッションは、行の右端(稼働の左)に、本体モデルの頭文字とコンテキスト量が `F:214k` / `O:136k` のように出る。幅が足りなければ量だけ(`214k`)。量が分からないときは出ない
- コンテキスト量は、次のどちらかのときに赤で出る
  - `idle` が1時間以上続いていて、10万トークン以上(プロンプトキャッシュが切れていて、このまま発言すると大きな `cache_write` が起きる。`R` で入れ替える目安)
  - 20万トークン以上(稼働に関係なく)
- worktree(`<リポジトリ>/.claude/worktrees/<名前>`)を触っているセッションは、題名の後ろに `[wt:名前]` が付く。別のリポジトリの worktree なら `[wt:リポジトリ名/名前]`
- どの Project にも入らないセッションは `(other)` にまとまる
- 終了して Note だけ残ったセッションも、その cwd の Project の下に出る。既定では Project ごとに直近3件。`h` ですべて出す
- 登録した [server](#server) は、会話とは分けて、一覧の最後の `(servers)` にまとまる
- Claude Code の無いペイン(登録していない開発サーバーなど、コマンドが動いているもの)は、既定では出ない。`a` で出す。何も動いていないシェルと、登録した server のペインは、`a` でも出ない
- この画面で `n` で作った窓は、Claude Code が起動する前でも、起動に失敗したときも出る
- 会話の隣に開いたペインは、中で何が動いていても出ない
- 管理用の tmux セッション自身は出ない

### Codex の会話

ユーザが始めた Codex の会話(CLI と Desktop)は、Claude Code のセッションと同じ決まりで出る。稼働中の行の右端の、モデルとコンテキスト量も同じ場所に出る。頭文字は、`gpt-6.2-sol` なら `S`(sol)のように、モデルの系統から取る。担当として動いている会話(`codex exec`)は、担当の行にだけ出る。

```
Fix the build         S:87k  waiting   8s
└ 追加依頼の引き継ぎを調べる       running
```

- 開いている会話は、ペインの有無や、担当を起動したことがあるかに関わらず出る。開いているのは、ペインがあるか、会話のロック(`~/.codex/thread-writer-locks/<ID>.lock`)を Codex のアプリ、CLI、共有のデーモンのどれかが開いているとき
- 閉じた会話は、Note があれば `ended` で残る。Claude Code の終了済みと合わせて直近3件で、`h` ですべて出す。Codex でしまった(archive)会話は、閉じていれば出ない
- 1つの会話は1行。Note の `project:`、無ければ会話の cwd で決まる Project に出る。別の Project で起動した担当は、その Project に担当の行だけが出る
- `p` で開いた会話は、開いている間、cwd に関わらず、開いた Project に出る
- Desktop の会話で、cwd から Project が決まらないものは、最後に担当を起動した Project に出す。フォルダを選ばずに始めた会話の cwd は、Desktop が作ったフォルダ(`~/Documents/Codex/` の下)なので、これに当たる(ホームディレクトリを Project にしていても、そこには決めない)。`m` で選んだ Project が先
- 自動審査などの子の会話は出ない。前面で動いているコマンドが `codex` でないペインも、Codex の会話としては出さない

どのペインで動いているかは、題に会話の ID が出ていれば、それで分かる。ふつうに `codex` と打って起動した会話は、題(`会話の名前 | フォルダ`)に ID が出ないので、次のすべてに合う会話が1つだけのときに、そのペインの会話とする。決まらなければ、会話はペインの無い行として、ペインは `a` で出る「ただのペイン」として出る。

- 題に出ている名前と、ペインの作業ディレクトリが合う
- 会話のロックを、そのペインの Codex か、共有のデーモンが開いている
- 同じ会話を、別のペインでも開いていない

最初の発言をするまでと `/new` の直後は、題に名前が無いので出ない。

次の設定で起動すると、題に ID が出て、最初の発言の前から必ず出る。`n`、`r`、`p` で起動する Codex には、これが付く。

```sh
codex -c 'tui.terminal_title=["thread-id","run-state","activity"]'
```

- 状態は題から読む。`Ready` は `idle`、`Working` は `busy`、承認待ち(`Action Required`)は Claude Code と同じく `idle`。Codex が作業を止めずに質問を出したときも同じ題になるが、その発言が続いている間は、返事をするまで `busy`(この間に承認待ちで止まっても、記録から区別できないので `busy` のまま)。既定の題では、先頭のスピナーが `busy`。題に状態が無いときとペインの無い会話では、最新の発言が終わっているかで決める。ペインが無く、誰も開いていない会話は、発言の途中で強制終了したものも `ended`。開いているかは5秒に1回までしか調べない。調べられなかったときは `ended` に変えず、前の表示を保つ
- 発言を終えていて、起動した担当かサブエージェントが動いていれば `waiting`
- Codex のサブエージェント(`spawn_agent`)も、Claude Code のものと同じく、会話の行の下に枝・題・状態で出る。動いている間は `running`。終わったもの(`done`)は `h` のときだけ出る。サブエージェントがさらに起動したものは出ない。題は Codex が付けた名前(`/root/preflight` なら `preflight`)
- `Enter` / `i` は、ペインがあれば右に出して中に入る。ペインの無い、開いている Desktop の会話は、Codex のアプリでその会話を開く(`codex://threads/<ID>`)。ペインの無い CLI の会話(tmux の外で動いているもの、ペインが1つに決まらないもの)は、`This session is not in a tmux pane` と出る。閉じたものは、Claude Code と同じく `r` で再開してから開く
- Codex のアプリが開いている会話(ロックをアプリが持っているもの)は、CLI で始めたものも、ペインがあるものも、`Enter` / `i` でアプリの側を開く。その間は、CLI で開いても読むだけになるため。アプリが持っているかは5秒に1回までしか調べないので、開いた直後と閉じた直後は、前の動きになることがある
- `x` は、Codex CLI を終わらせる。tmux の外で動いているものも同じ。Codex のアプリか共有のデーモンだけが開いている会話は、1つのプロセスがほかの会話も持っているので閉じられない(`Not a Codex CLI session` / `This session is not in a tmux pane`)。ふつうに `codex` で起動した会話は共有のデーモンが持つので、作業中なら画面を閉じた後も続く
- `r` は、終わった会話を、元の作業ディレクトリの窓で `codex resume <ID>` に上の `-c` を付けて再開する。Desktop で始めた会話も同じ。開いている会話では `Only ended sessions can be resumed` と出る。共有のデーモンは画面を閉じた後も会話を開いたままにするので、ペインが無ければ `r` を受け、`-c` を付けずに再開する(付けると読むだけになる)。窓の置き場と、終わった窓の片付けは [Claude Code と同じ](#claude-code-が終わった窓)
- `e` / `m` は Claude Code のセッションと同じ。Note は `session-notes/<会話の ID>.md`。会話の ID の全体がまだ分からないとき(最初の発言の前など)は、`The ID of this session is not known yet` と出る
- `f` / `R` は、Codex CLI を起動して引き継ぐ。`R` は `x` で閉じられる会話だけ。共有のデーモンが持つ会話は、作業中なら画面を閉じても続くので、`R` を受けない
- 会話の隣に開いたペインは、Claude Code と同じく、Codex が終わると閉じる
- 会話の名前と最新の発言は Codex の DB から読む。Codex の内部の形式なので、版が変わって読めなくなると Codex の会話だけが出なくなる

## Project

1つのプロジェクトに、作業の中心となるメインフォルダを1つ登録する。メインフォルダ内のファイルは、それだけでプロジェクトに含まれる。

例えば `~/work/demo` で作業し、必要に応じてその中の `client` と別のリポジトリ `~/work/shared` も使う場合は、次のように登録できる。

```text
demo
  メインフォルダ       ~/work/demo
  サブフォルダ 1       client
  サブフォルダ 2       ~/work/shared
```

- **メインだけで使う**　サブフォルダを空のまま保存する。`n` では `~/work/demo` で起動する。
- **起動場所を増やす**　サブフォルダに `client` を追加する。`n` で `~/work/demo` と `~/work/demo/client` から選べる。
- **別のフォルダも一緒に使う**　サブフォルダに `~/work/shared` を追加する。このフォルダも同じプロジェクトで管理し、Claude Code には `--add-dir` で渡す。メインの外にあるフォルダは起動場所の選択肢には入らない。

### 画面から追加・編集する

プロジェクト行に移動すると、メインフォルダと登録済みの各サブフォルダが表示される。収まらないときは `J` / `K` でスクロールする。`e` で編集、`Shift + n` で新規作成を開く。

| 項目 | 入力する内容 |
|---|---|
| Name(プロジェクト名) | 作成時はメインフォルダ名を自動入力。別の名前にする場合は `Ctrl-u` で消してから入力する |
| Primary folder(メインフォルダ) | 必須。実在するフォルダを1つ指定する。作成時はこの欄から始まる。`(other)` から追加するときは、選択中のセッションの作業場所が初期値になることがある |
| Additional folders(サブフォルダ) | 任意。1行に1つ。最後の空欄に入力すると、その下に次の空欄ができる |
| Description(説明) | 任意。プロジェクトの用途など |
| Model(モデル) | 任意。小文字の `n` で起動する Claude Code に使用する |

`Tab` でフォルダ名を補完する。メインフォルダでは `/` や `~` で始まらない入力をホームから探す。サブフォルダでは同じ入力をメインフォルダから探す。候補が複数なら共通部分まで補い、候補を表示する。

`↑` と `↓` で項目を移動し、`Backspace` で1文字、`Ctrl-u` で欄全体を消す。サブフォルダを外すにはその行を空にする。サブフォルダの最後の空欄で `Enter` を押すと保存し、`Esc` で変更を取り消す。説明とモデルへは、その空欄から `↓` で移る。モデルで `Enter` を押すと、保存できる空欄に戻る。

既に登録されたメインフォルダや名前、存在しないフォルダは保存できない。名前を変えると Note の `project:` も更新される。設定ファイルに追加したほかの項目は維持される。

### 設定ファイル

Project は `projects.json` に書く。

| 場所 | 条件 |
|---|---|
| `~/.config/meme-workflow/projects.json` | 通常 |
| `$MEME_WORKFLOW_CLAUDE_HOME/projects.json` | 環境変数 `MEME_WORKFLOW_CLAUDE_HOME` があるとき(試験用) |

```json
{
  "version": 1,
  "projects": [
    {
      "name": "demo",
      "root": "~/work/demo",
      "subdirs": ["client", "~/work/shared"],
      "default_model": "fable"
    }
  ]
}
```

| 項目 | 内容 |
|---|---|
| `name` | 一覧に出す名前。無ければ `root` のディレクトリ名 |
| `root` | メインフォルダ（必須、1つ）。`~` を展開し、シンボリックリンクを解決して比べる |
| `description` | Project の説明。PROJECTS の階層で、フォルダ一覧の下に出る。無くてもよい |
| `subdirs` | サブフォルダの一覧（任意、複数可）。省略または `[]` ならメインのみ |
| `default_model` | `n` で Claude Code を起動するときに `--model` に渡す。無ければ付けない。`f` / `R` では、モデルの選択の `[1] default` になる |
| `orchestrator` | 親の provider（既定 claude）と任意の model。provider が codex なら、`p` は Codex CLI を起動し、`n` の問いの既定は Codex になる。どちらもこの model を `--model` に渡す（`default_model` は使わない） |
| `servers` | 登録した [server](#server) の並び。`server add` が書く。`id` は、動いているものとの対応に使うので変えない(手で足すときは書かなくてよい)。`port`(1〜65535 の整数、無くてもよい)は、一覧に出すポート番号 |
| `worker` | 担当の provider（既定は親と同じ）、model、command_prefix。一番上の階層(`projects` と同じ並び)に書くと、すべての Project の既定になる。同時に動かす数の `max_parallel` は、一番上の階層だけに書ける(下を参照)。model に fable と astra は使えない(起動を拒否する)。指定が無ければ、Claude の担当は opus、Codex の担当は gpt-6.2-sol(Codex の設定の `model` は使わない) |

例えば Project 内に `"worker": {"provider":"codex"}` を追加できる。担当の起動時は `--provider`、`--model` で指定できる。

1つの親セッションが同時に動かせる担当は5つまで。別の親の担当は数えず、同じ親の担当は別の Project で動いていても数える。超える `worker start` / `worker send` は busy で断る。`parent_session` が null になる起動は、親が分からないので数えず、断らない。
数を変えるときは、一番上の階層の `worker` に `max_parallel`(1以上の整数)を書く。Project の `worker` に書いても使わない。

```json
{
  "version": 1,
  "worker": { "max_parallel": 8 },
  "projects": []
}
```

担当は利用者のシェルを通らないので、シェルで `claude` を関数にして認証用のコマンドを付けていても、担当には付かない。同じものを `command_prefix` に、製品ごとに書く。秘密の値そのものは書かない。

```json
{
  "version": 1,
  "worker": { "command_prefix": { "claude": ["my-auth-wrapper", "exec", "--"] } },
  "projects": []
}
```

### Project の範囲

メインフォルダと、そこに含まれないサブフォルダが対象になる。`n` と `r` では、起動場所を含まない対象フォルダを Claude Code に `--add-dir` で渡す。

- セッションは cwd で振り分ける。cwd が範囲のどれかと同じか、その下にある Project のうち、一致したディレクトリが一番長いものに入る(入れ子の Project では内側が勝つ。同じ長さなら `projects.json` で先に書いたほう)
- メインフォルダの外で動いているセッションは、行の先頭に `[shared]` のようにそのディレクトリ名が付く
- cwd は、稼働中なら `~/.claude/sessions/*.json` の `cwd`、終了済みなら Note の冒頭の `cwd:`、それも無ければ会話記録(`~/.claude/projects/*/<セッション ID>.jsonl`)から取る
- ファイルが無ければ Project は空で、すべて `(other)` に入る
- JSON として読めないとき、`root` が存在しないとき、名前が重なるときは、画面の下に警告を出して動き続ける(読めないときは Project を空として扱う)
- 一覧は動いている間もファイルを読み直す。書き換えると1秒ほどで反映される

`project add` で指定できるのはメインフォルダと名前。説明、モデル、サブフォルダは画面の `e` から、または設定ファイルで追加できる。

## server

裏で動かしておくもの(開発サーバーなど)を「名前、Project、起動コマンド」の組で登録する。登録は `projects.json` に残り、止めても、マシンを再起動しても消えない。

```sh
meme-workflow server add mcp --project demo --port 3100 -- env API_URL=http://127.0.0.1:3000 node packages/mcp/dist/index.js
meme-workflow server start demo/mcp
```

- `--` の後が起動コマンド。プログラムと引数として、そのまま渡す。パイプや `&&` を使うときは `-- sh -c '…'` にする
- 動かすフォルダは Project のメインフォルダ。別の場所なら `--cwd DIR` を付ける
- worktree でサーバーを起動しない(確認用も、コマンドの直接実行も同じ)。サーバーを使う確認は本体の checkout で行う。worktree を作業場所にした登録と起動は `Servers do not run in a worktree (FOLDER). Use the main checkout: MAIN` で断る。`projects.json` に手で書いたものは、警告を出して行を残すが、起動しない(`stop` と `remove` はできる)。bare リポジトリと worktree だけの構成では、本体の checkout が無いので断らない。直接実行したコマンドは、止める仕組みが無い
- `--port N` は、一覧に出すポート番号(任意)。表示するだけで、コマンドには渡さず、実際に待ち受けているかも調べない。登録した後に足すか直すときは、`projects.json` のその server に `"port": 3100` のように書く
- 普段の端末と同じく、利用者の既定のシェルが設定を読んでから、コマンドを動かす
- 登録しただけでは起動しない

一覧では、最後の `(servers)` にまとまる。見出しの右には、止まっている数が出る。

```
 (servers)                            1 stopped
   demo/api                  :3000  running  1d
   demo/mcp         :3100  stopped (exit 1)  2m
   demo/job                         running 15h
```

- 状態の左の `:3000` は、登録した `port`。止まっていても出る。登録に無ければ出ない。幅が足りないときは省く
- 状態は `running`、`stopping`(止めるか起動し直すために、終わるのを待っている間)、`stopped` のどれか。右は、`running` か `stopped` になってからの時間。止まっても行は残る。自分から終わったときは終了コードも出る(シグナルで終わったものは 128 + 番号)。落ちても、自動では起動し直さない
- 行を選ぶと、右に出力が出る。止まった後も残る。右の中では prefix の後の `[` でさかのぼれる。打ったキーは server に届かない。残るのは tmux の画面の履歴だけで、ファイルには書かない

| `(servers)` の行でのキー | 動き |
|---|---|
| `Enter` / `i` | 右の出力に入る |
| `x` | 止める(y/n)。待っている間も一覧を操作できる。落ちたものは「自分で止めたもの」になる |
| `r` | 止まっている server を起動する |
| `R` | 起動し直す(y/n)。待っている間も一覧を操作できる。止まっていれば起動する |

| コマンド(`meme-workflow server` に続ける) | 内容 |
|---|---|
| `add NAME --project PROJECT [--cwd DIR] [--port N] -- COMMAND...` | 登録する |
| `list` | 登録したものと、いまの状態 |
| `start PROJECT/NAME` / `stop PROJECT/NAME` / `restart PROJECT/NAME` | 起動する / 止める / 起動し直す |
| `start --all` | 「動かしておくもの」で止まっているものを、登録順(`projects.json` に並んでいる順)に起動する |
| `logs PROJECT/NAME` | 出力を出す |
| `autostart install` / `autostart remove` | ログインしたときの[自動起動](#ログイン時の自動起動)を入れる / 外す |
| `remove PROJECT/NAME` | 登録を消す。動いていれば消さない。先に `stop` する |

- 起動したものは「動かしておくもの」、`stop` か `x` で止めたものは「自分で止めたもの」として覚える。まだ一度も起動していないものは、`start --all` でも起動しない
- 止めるときは終了シグナル(SIGTERM)を送り、10秒待つ。終わらなければ、`Not stopped:` か `Not restarted:` で始まる理由を出し、再起動では新しく起動しない。強制終了はしない
- 一覧の `x` / `R` は裏で待つ。一覧を閉じても、入れ替えても、最後まで進む。`stopping` の間は、同じ server の `x` / `r` / `R` を受け付けない。コマンドの `stop` / `restart` は、終わるまで待ってから結果を返す
- 動かす場所は `meme-workflow-server` という tmux セッション。ペインに付けた印で見分けるので、右に出している間も操作できる。tmux を直接操作しない

### ログイン時の自動起動

```sh
meme-workflow server autostart install
```

次に Mac にログインしたときから、「動かしておくもの」が自動で起動する(`start --all` と同じ)。自分で止めたものと、まだ一度も起動していないものは起動しない。

- 動くのはログインしたときの1回だけ。落ちたものを見張ったり、起動し直したりはしない
- `~/Library/LaunchAgents/meme-workflow.server-autostart.plist` を置くだけで、その場では何も起動しない。外すときは `meme-workflow server autostart remove`。動いている server はそのまま
- tmux の既定のシェルが設定を読んでから動かす。`install` は普段の tmux の中で行う。既定のシェルか、meme-workflow の置き場所を変えたら、もう一度 `install` する
- 結果は、状態の保存先の `autostart.log` に、ログインごとに日時付きで1行足す。起動したものは `started:`、起動できないものがあれば `failed:` とその理由。1つ起動できなくても、残りは起動する。起動した後に落ちたものは `server list` と `server logs` で見る

## 操作

操作する階層は3つ。同じキーが、階層ごとにその階層のものに対して効く。

```
PROJECTS ──Enter──▶ SESSIONS ──Enter / i──▶ INPUT
    ◀──────q──────          ◀───── Ctrl-q ─────
    ─────────────────i─────────────────▶
```

| キー | PROJECTS | SESSIONS |
|---|---|---|
| `j` / `k` | 一覧の次 / 前の行へ(Project の行もセッションの行も区別しない。担当の行は飛ばす。Project の行に来たら PROJECTS、セッションの行に来たら SESSIONS) | 同左 |
| `Enter` | SESSIONS へ | 右のペインに入って入力する |
| `i` | 右のペインに入って入力する | 右のペインに入って入力する |
| `q` | 管理用のセッションを離れ、直前の tmux セッションへ戻る | PROJECTS へ戻る |
| `p` | 最後に選んだ親を開く。いなければ作る | 親の行ならその親に切り替える |
| `n` | その Project で Claude Code か Codex CLI を新しく起動する。どちらにするかは、押した後に選ぶ | 同左 |
| `x` | — | Claude Code セッションを、この画面で起動した窓ごと閉じる(それ以外の行ではペインを閉じる) |
| `e` | Project の設定を直す | Note を `$EDITOR` で開く |
| `r` | — | 終了したセッションを再開する |
| `f` | — | 分岐(fork)。元のセッションを残したまま、その Note を引き継ぐ新しいセッションを起動する |
| `R`(Shift + r) | — | 入れ替え(rotate)。稼働中のセッションを閉じて、その Note を引き継ぐ新しいセッションを起動する |
| `o` | — | そのペインへ画面ごと切り替える([server](#server) の行では使えない) |
| `m` | — | セッションを別の Project の下へ移す(表示上の所属だけ) |
| `N` | 新しい Project を足す | 同左 |
| `h` | 終了済みを、直近3件だけ / すべて で切り替える。終わった担当は すべて のときだけ出る | 同左 |
| `a` | Claude Code の無いペイン(コマンドが動いているもの)を、出さない / 出す で切り替える | 同左 |
| `J` / `K` | NOTE を1行ずつ送る / 戻す | 同左 |
| `Ctrl-d` / `Ctrl-u` | NOTE を半分ずつ送る / 戻す | 同左 |
| `Ctrl-j` / `Ctrl-k` | 次 / 前の Project へ | 次 / 前の Project へ |
| prefix の後に `t` / `e` / `s` / `v` | 会話の隣に tig / vim / シェルを開く([詳しく](#会話の隣にペインを開く)) | 同左 |
| prefix の後に `h` / `j` / `k` / `l` | 左 / 下 / 上 / 右のペインへ移る([prefix の後のキー](#prefix-の後のキー)) | 同左 |

- `x` は確認が出る。`y` で確定、それ以外で取り消し
- `(servers)` の行では、`x` / `r` / `R` は [server](#server) を止める / 起動する / 起動し直すキーになる
- `g` / `G` で一覧の先頭 / 末尾の選べる行へ
- NOTE の送りは、選んでいる行が変わると先頭に戻る
- 終了済みの行や、tmux の外で動いているセッションの行を選んでいる間は、右には何も出ない

### 新しく作る(`n`)

- 押すと、左の一番下に `Start:   [1] Claude Code (default)   [2] Codex   Esc: cancel` と出る。番号で決める。`Enter` は `(default)` の付いたほうで、`orchestrator` の provider が codex の Project では Codex、ほかでは Claude Code。`Esc` で取り消し。選んでいる間、ほかのキーは受けない
- Codex を選んだときに `codex` が見つからなければ、`Codex CLI executable not found` と出て、何も起動しない
- メインの中のサブフォルダを登録している場合、`Dir:  [1] . (root)  [2] client` のように起動場所が表示される。`1` はメインフォルダ。番号を押すと起動し、`Esc` で取り消す。
- 選択肢がメインフォルダだけならそこで起動する。`(other)` ではホームディレクトリで起動する。
- 窓は、`mw-<Project 名>` という tmux セッション(無ければ作る)に `new-window` で作る。`(other)` は `mw-other`。この名前を利用者が意識する必要はない
- Claude Code を選ぶと、その窓のシェルに `claude`(`default_model` があれば `--model <値>`)を打ち込む。前に `MEME_WORKFLOW_GUIDE=…`、後ろに `--append-system-prompt-file …` が付く([親への指示](#親への指示))。行の最後には、終わった窓を片付けるコマンド(`; python … shells.py …`)が付く
- Codex を選ぶと、代わりに `codex -c 'tui.terminal_title=…'`(`orchestrator` の provider が codex で、model があれば `--model <値>`)を打ち込む。場所の選び方、窓の置き場、`--add-dir`、片付けは同じ
- 作った窓は右に出て、そのまま中に入る。選んでいる行もその窓に移るので、NOTE にはその窓のもの(Claude Code が起動するまでは `No Claude Code session`)が出る。Claude Code が起動すると、同じ行がそのセッションになる
- `r` も同じ仕組みで、元の作業ディレクトリの窓を作り、`claude --resume <セッション ID> …` を打ち込む。作業ディレクトリが分からない、または無くなっているセッションは再開しない
- `mw-*` 以外の tmux セッションで動いている Claude Code も、ペインが分かれば同じように右に出せる

### Claude Code が終わった窓

`n` / `r` / `f` / `R` / `p` と `session handoff` で作った窓は、Claude Code が終わると閉じる。`x`、`R`、中での `/exit`、異常終了のどれでも同じ。右に出していた窓なら、一覧に戻る。

次の窓は閉じない。

- 起動に失敗した窓。エラーが読めるように、シェルのまま一覧に残る。`x` か、中で `exit` を打つと閉じる。起動を一覧が見届ける前に終わったものと、見届けてから5秒のうちに異常終了したものを、失敗として扱う
- 利用者が自分で開いた窓やペイン。その中で `claude` を起動して終わっても閉じない
- Claude Code が終わって3秒たっても、ほかのプロセスがその端末で動いている窓
- Claude Code を `Ctrl-z` で止めてシェルに戻った窓や、終わる前に次の行を打ってあった窓

残った窓は、起動に失敗したものを除き、何も動いていない間は一覧に出ない。
窓を閉じると tmux セッションごと消える場合、それを直接映している端末(`o` で移ったとき)は、先に管理画面へ移す。

### 分岐(`f`)と入れ替え(`R`)

作業の途中で、Note の文脈だけを引き継いだ新しいセッションを、元と同じ製品(Claude Code か Codex)で起動する。Task 番号の無いセッション(調査、PR 起点の作業)でも、Note の無いセッションでも使える。

| キー | 元のセッション | 使いどころ |
|---|---|---|
| `f` | 残す(稼働中でも終了済みでもよい) | ここから別のセッション(別のモデルの作業者、別件の窓口)に切り出す |
| `R` | 閉じる(Note は残る)。稼働中のセッションだけ。終了済みでは `r` か `f` を案内する | 数時間〜数日空いて大きくなったセッションを、Note だけ引き継いだ新品に入れ替える(キャッシュ切れの大きな `cache_write` を避ける) |

- 押すと、左の一番下に `Model:  [1] default (fable)  [2] fable  [3] opus  [4] sonnet   Esc: cancel` と出る。`1` か `Enter` で Project の既定(`default_model`。無ければ Claude Code の既定で、`--model` を付けない)、`2`〜`4` でそのモデル。`Esc` で取り消し。選んでいる間、ほかのキーは受けない
- Codex の会話では、`[1] default (…)` は `n` で Codex を選んだときのモデル(指定が無ければ `codex default`)。続く番号は、Codex が選べるモデルの一覧(`~/.codex/models_cache.json`)から、系統ごとに1つずつ、一覧の順に出る。打ち込むコマンドは `codex '<引き継ぎの文>' -c 'tui.terminal_title=…' …`
- 起動する場所は、元のセッションの cwd(分からない、または無くなっていれば Project の `root`。`(other)` ではホームディレクトリ)。`subdirs` のある Project でも、ディレクトリは選ばせない
- 窓は `n` と同じく `mw-<Project 名>` に作り、右に出して中に入る。打ち込むコマンドは `claude '<引き継ぎの文>' --append-system-prompt-file … [--model <モデル>] [--add-dir ...]`(`--add-dir` は後ろの引数をいくつでもディレクトリとして取るので、文はオプションより前に置く)
- 引き継ぎの文は1行。Note の中身は埋め込まず、元のセッションの Note のパスを渡して読ませる。Task 番号と worktree が分かっていれば末尾に添える

  ```
  前セッション <ID> から分岐した新しいセッション(元のセッションは別に残っている)。引き継ぎ元の Note <パス> を読んで文脈を引き継ぎ、このセッションの Note を作成して、状況を簡潔に確認してから指示を待ってください。(task: #1099, worktree: fix-agg)
  ```

- Note の無いセッションでは、Note が無いことと、分かっていること(会話記録のパス、cwd、worktree)だけを渡す
- `R` を作業中(`busy`)のセッションで押すと、知らせの行が `Rotate (busy) = close it, ...` になる
- `R` は、元のセッションを閉じられなかったとき、終了シグナルを送って 5 秒待ってもプロセスが終わらないときは、新しいセッションを起動しない(2つ同時に動かさない)。後者は、終了した後にその行で `f` を押す
- 元のセッションが Note の `project:` で Project に入っていた(cwd だけではその Project に入らない)ときは、新しいセッションが起動した時点で、その Note にも同じ `project:` を書く。新しいセッションも同じ Project の下に出る

### 別の Project へ移す(`m`)

ホームディレクトリなど、Project の外で起動したセッションを、Project の下に出すための操作。

- SESSIONS でセッションの行を選んで `m` を押すと、左の一番下に `Move to:  [1] hr  [2] tools  [0] clear (use cwd)` と出る。番号で決める。`Esc` で取り消し
- 選んだ名前を、そのセッションの Note の冒頭の `project:` に書く(Note が無ければ雛形から作る)。`task:` / `status:` / `cwd:` と本文は変えない
- `[0]` を選ぶと `project:` の行を消し、cwd で決まる Project(無ければ `(other)`)に戻る。cwd だけで入る Project を選んだときも、`project:` は書かずに消す
- 変わるのは表示上の所属だけ。`r`(再開)は元の作業ディレクトリを使う
- 移した行は選んだままになり、一覧はその行が入った Project に付いていく
- `project:` に登録に無い名前が書かれている Note は、cwd で振り分けたうえで、NOTE の区切り線に `(unknown project: 名前)` と出る

コマンドでもできる。

```sh
meme-workflow project assign <セッション ID> <Project 名>
meme-workflow project clear <セッション ID>
```

### prefix の後のキー

管理画面の中では、tmux の prefix の後に効くキーは次のものだけになる。ほかのキー(分割、幅の変更、並べ替え、`c`、`z`、`x`、prefix をもう一度、など)は何も起こさず、右のペインにも一覧にも届かない。prefix は利用者の tmux の設定から読み、左の下の案内に出す。

| prefix の後 | 動き | 効く場所 |
|---|---|---|
| `t` / `e` / `s` / `v` | [会話の隣に tig / vim / シェルを開く](#会話の隣にペインを開く) | どこでも。開く場所は、いつも会話の隣(右側) |
| `q` | いまいる隣のペインを閉じる | 隣のペインにいるときだけ。会話と一覧では何も起きない |
| `h` / `j` / `k` / `l` | 左 / 下 / 上 / 右のペインへ移る | どこでも |
| `[` | コピーモード | 右(会話か、隣のペイン)にいるときだけ |

- 一覧は、マウスのホイールやドラッグでもコピーモードに入らない(入ると、抜けるまで一覧のキーが効かない)
- ペインの幅は、境界をマウスでドラッグして変える(tmux の `mouse on` のとき)
- 管理画面の外では、利用者の元の割り当てのまま動く。`t` だけは、そのペインのいまのフォルダで tig を隣に開く(tmux の既定の時計は出ない)

### 会話の隣にペインを開く

prefix の後に次のキーを押すと、選んでいる会話の隣にペインを開いて、その中に入る。一覧にいても、右の中にいても同じ。一覧のペインは分割しない。

| prefix の後 | 開くもの | 向き |
|---|---|---|
| `t` | `tig status` | 会話のペインの高さ × 1.5 が幅より大きければ下、そうでなければ横 |
| `e` | 変更中のファイル(未追跡を含み、vim の swap を除く)を vim で。1つならそのまま、2つ以上なら[左の画面で選ぶ](#vim-で開くファイルを選ぶ) | 同上 |
| `s` | シェル | 下 |
| `v` | シェル | 横 |

開くフォルダは4つとも同じで、最初に当てはまったものになる。

1. 隣に開いたシェルの中で押したら、そのシェルのいまのフォルダ
2. 会話に取り込み前の worktree があれば、その中で、最後に担当を動かしたもの(続きの依頼を出したものも含む)
3. 無ければ、会話を始めたフォルダ

ほかの worktree を見たいときは、`s` か `v` でシェルを開いて `cd` し、その中で `t` や `e` を押す。

取り込み前の worktree は、その会話が `worker start` / `worker send` で動かした担当の作業フォルダから求める。フォルダが残っているリンク worktree で、担当が動いている、未コミットの変更がある、本体に出ているブランチに入っていない commit がある、のどれかに当たるもの。

- ペインの上の枠に、開いたものと場所とブランチが出る。`tig   meme-workflow / wt:fix-agg (fix-agg)`、本体なら `tig   meme-workflow (main)`。開いた時点のもの
- `q` / `:q` / `exit` で終わるか、prefix の後の `q` で閉じるとペインごと消え、会話が元の大きさに戻る
- 別の会話へ移ると一緒に裏へ回り、戻ると、プロセスを保ったまま同じ配置で並ぶ。管理画面を離れたときも同じ
- 会話が終わると、隣のペインも閉じる。中で動いているコマンドも終わる
- 一覧に行は増えない
- git 管理外のフォルダでは tig と vim を開かない。動いていない会話の隣には開かない
- 開けなかったときは、理由(`Not a git repository`、`No changed files in …` など)が左の下に出る。右にいるときは、端末の一番下の行にも4秒出る(キーを押すと消える)
- 閉じる確認やモデル選びなど、ほかのことを選んでいる途中と、Note のエディタを開いている間は、開かずに、何の途中かを端末の一番下の行に出す

#### vim で開くファイルを選ぶ

変更中のファイルが2つ以上あるときは、左の画面が一覧から選ぶ画面に替わり、上から `[1] a.py`、`[2] b.py` のように並ぶ。右の中で押したときは、左へ移って選ぶ。

| キー | 動き |
|---|---|
| `j` / `k`(`↓` / `↑`)、`g` / `G` | 下 / 上へ動く、先頭 / 末尾へ |
| `Enter` | 選んでいるものを開く |
| `1`〜`9` | その番号のものをすぐ開く |
| `Esc` / `q` | やめる。右の中で押していたなら、会話の中へ戻る |
| `Ctrl-j` / `Ctrl-k` | やめて、次 / 前の Project へ移る |

選ぶ途中で右のペインへ移っても、選ぶ画面は出たままで、左へ戻ると続きから選べる。選ぶ画面を出したまま prefix の後の `t` / `e` / `s` / `v` を押すと、選ぶのをやめて、そのキーの動きをする。

### 右の中(INPUT)

右のペインに入っている間は、キーはすべてそのセッション(Claude Code やシェル)に届く([server](#server) には届かない)。次の3つと、[prefix とその後のキー](#prefix-の後のキー)だけは管理画面が受ける。

| キー | 動き |
|---|---|
| `Ctrl-q` | 一覧へ戻る(入る前にいた階層へ) |
| `Ctrl-j` / `Ctrl-k` | 次 / 前の Project へ。移った先でも右の中にいる。移った先に右へ出せるペインが無いとき(終了済みだけの Project など)は、一覧へ戻ってその Project の SESSIONS に居る |

右のペインの上の枠にも同じ案内が出ている。

### Project の切り替え(`Ctrl-j` / `Ctrl-k`)

どの階層でも、次 / 前の Project へ移る。すべての Project を順に巡る(`(other)` も含む)。階層は変わらない(右の中から、ペインの無い Project へ移ったときだけ SESSIONS になる)。移った先では、前に選んでいた行に関わらず、稼働中のセッションの一番上を選ぶ。稼働中のセッションが無い Project では、終了済みの一番上を選ぶ。

### 右のペインの仕組み

- 右のペインは、選んでいる間だけ元の場所から借りている(`tmux swap-pane`)。プロセスも履歴もそのまま
- 借りている間、元の場所には meme-workflow の置き場のペインが入っている
- 選択を変えると、前のペインは元の場所へ戻り、新しく選んだペインが右に入る
- 担当のペインは借りない
- 管理用のセッションを離れると(`q`、`o`)、借りていたペインは元の場所へ戻る。一覧のプログラムが終了したときも戻す
- 会話の隣のペインには、どの会話のものかの印を付ける。出していない間は `meme-workflow-side` という tmux セッションに置く。置くものが無くなると、このセッションも消える

### 管理画面が tmux に入れる設定

一覧のプログラムは、起動時に次を tmux に設定する。tmux を再起動すると消え、`meme-workflow` を開くとまた入る。

| 設定 | 範囲 | 内容 |
|---|---|---|
| `Ctrl-q`、`Ctrl-j`、`Ctrl-k` | プレフィックス無しのキー | 管理用のセッションの中でだけ上の動きをする。ほかの tmux セッションでは、キーはそのまま届く |
| `prefix`、`prefix2` | 管理用のセッション | `None`。tmux の prefix の表を使わない |
| 利用者の prefix のキー | プレフィックス無しのキー | 管理用のセッションの中でだけ、`meme-workflow` という専用のキーの表へ移る。[上のキー](#prefix-の後のキー)だけがそこにある。ほかの tmux セッションでは、元の prefix として動く |
| `t` | prefix の後のキー | そのペインのいまのフォルダで tig を隣に開く |
| `pane-mode-changed` の hook | 一覧のペイン | コピーモードに入ったら、すぐ抜ける |
| ペインの枠の名前 | 管理用のセッションのウィンドウ | `LIST / NOTE` と `SESSION`、戻り方、隣に開いたものの名前を枠に出す |

`~/.tmux.conf` を読み直して prefix や `t` の割り当てが変わっても、管理画面が動いていれば入れ直す。

管理用のセッションの中では、`Ctrl-q`、`Ctrl-j`、`Ctrl-k` は Claude Code やシェルに届かない。

ペインの並びが違う版(`LAYOUT`)で作られた管理用のセッションが残っているときは、`meme-workflow` を実行すると作り直す(一覧のプログラムも新しい版になる)。借りていたペインは先に元の場所へ戻す。並びが同じで一覧のコードだけが違うときは、一覧だけをその場で入れ替える。

## Note

セッションの目的を書く md。meme-workflow のディレクトリの中の `session-notes/<セッション ID>.md` に置く(`~/.claude` の中に置くと、Claude Code が書くたびに確認が出るため)。

```markdown
---
task: 1067
status: 実装
cwd: /Users/me/ghq/github.com/org/hr-data-analytics/lookml
---
# 目的
ワークフローの PR を出して Task に結ぶ

# やらないこと
- merge はしない

# いまの状況
- PR 作成済み、CI 待ち
```

| 項目 | 内容 |
|---|---|
| `task` | meme-gtd の Task 番号。無ければ空 |
| `status` | 検討 / 計画 / 実装 / 修正 |
| `project` | 登録済みの Project の名前。書くと、cwd に関係なくその Project の下に出る(ホームディレクトリで起動したセッションを Project に入れるとき)。登録に無い名前は無視する |
| `cwd` | セッションの作業ディレクトリ。終了した後に、どの Project の下に出すかを決める。無くてもよい(会話記録から探す) |
| `worktree` | 触っている worktree。名前、または `<リポジトリ>/.claude/worktrees/<名前>` のパス。書くと、会話記録から読み取ったものより優先して一覧と区切り線に出る。無くてもよい |
| `# 目的` | 最初の行が一覧に出る |

- `e` で開くと、md が無ければ雛形から作る。このとき、分かっている作業ディレクトリを `cwd:` に入れる。既にある Note は書き換えない
- Codex の会話でも同じ。ファイルの名前は Codex の会話の ID
- ユーザも Claude も Codex も同じファイルを直す。ユーザはエディタで、Claude と Codex は次の CLI で書く

  ```sh
  meme-workflow note show                                  # 読む。別のセッションのものは --session ID
  meme-workflow note set --status 修正 --worktree fix-01   # 項目だけ。--task もある。空の値で消す
  meme-workflow note write --status 実装 --file - <<'EOF'  # 本文の全体を置き換える。項目は指定したものだけ変わる
  # 目的
  …
  EOF
  ```

- 会話に最後に渡した後でユーザが1行でも書き換えていれば、CLI は上書きせず `conflict` で断る。担当からは書けない
- Note に経緯は積まない。20〜30 行以内の、現在のスナップショットに保つ(hook が Claude と Codex にそう伝える)

### いまできていないこと

- meme-gtd-workflow の skill は Note を書かない

### 任意の hook

既に登録されていれば、その設定を維持し、二重登録しない。

`hooks/note-sync.py` は、Note を Claude や Codex と同期する hook。Claude Code と Codex(CLI と Desktop)で同じスクリプトを使う。`UserPromptSubmit` と `PostToolUse` の両方に登録する(同じスクリプトが、標準入力の `hook_event_name` で動きを分ける)。担当の中では何もしない(Note を作らず、指示も渡さない)。

`UserPromptSubmit`(ユーザの発言のたび):

| Note の状態 | 動き |
|---|---|
| 無い | 発言の `cwd` が分かれば、雛形(`cwd:` 付き)を作り、パスと記入の指示(6 行)を渡す。`cwd` が分からなければ作成の指示を渡す(作られるまで毎回) |
| 雛形のまま(本文に、雛形の見出しと空行しか無い) | 記入の指示を渡す(記入されるまで毎回)。冒頭の項目だけをユーザが書いていれば、全文も1回渡す。`e` や `m` が作った雛形でも同じ |
| 前回渡したときから変わっている | 全文を渡す(人間が `e` / `m` やエディタで、外から書き換えたとき) |
| 変わっていない | 何も渡さない |

同じ `UserPromptSubmit` で、次の2つも渡す。どちらも失敗したときは何も出さず、ユーザの発言を止めない。

- 親として動く指示(Claude Code だけ。Codex には上記の AGENTS.md で渡す)。起動時に届いていないセッション(手で起動したものと、再開したもの)に1回だけ。`parent_guide.md` をそのまま読む。書き換えると、次の発言で新しいものをもう1回渡す。対象は、登録済みの Project の中(メインフォルダと、その外にあるサブフォルダ)で動いているセッションと、親として開かれたセッション
- 送れなかった担当の知らせ。1つにつき1回、一度に10件まで。発言が、送られてきた知らせそのものなら、伝わったことを記録する。まだ読まれていないだけの分は渡さない。DB が無い・壊れている・使用中(0.3 秒待つ)なら次の発言に回す

`PostToolUse`(`Write` / `Edit` / `MultiEdit` の後):

- `meme-workflow note` で書いたときは、CLI が印を最新にする。以下は、Edit などの道具で書いたときの動き
- Claude が書き換えたファイルがそのセッション自身の Note なら、何も出さずに、渡し済みの印(`session-notes/.state/<セッション ID>` の SHA-256)だけを最新にする。これで、Claude が自分で書いた Note が、次の発言で送り返されない
- 書き換えたファイルは `tool_input.file_path` で見る。`~`、相対パス(発言の `cwd` から見る)、シンボリックリンクは解決してから比べる
- ほかのファイル(ほかのセッションの Note を含む)を書き換えたときは、何もしない。Claude の作業中に人間が外から Note を書き換えた分を、次の発言で渡すため
- matcher に `Bash` を足すと(`"Write|Edit|MultiEdit|Bash"`)、コマンドに Note のファイル名(`<セッション ID>.md`)が出てくる Bash の後にも印を最新にする。Bash のたびに hook が動くので、Claude が Note を Bash で書くことがあるときだけ足す

登録は `~/.claude/settings.json` の `hooks` に、次の2つを足す。`PostToolUse` を登録しないと、Claude が Note を書くたびに、次の発言でその全文が Claude に送り返される。

```json
{
  "hooks": {
    "UserPromptSubmit": [
      { "hooks": [ { "type": "command", "command": "python3 -I ~/projects/meme-workflow/hooks/note-sync.py", "timeout": 10 } ] }
    ],
    "PostToolUse": [
      { "matcher": "Write|Edit|MultiEdit",
        "hooks": [ { "type": "command", "command": "python3 -I ~/projects/meme-workflow/hooks/note-sync.py", "timeout": 10 } ] }
    ]
  }
}
```

Codex では、`~/.codex/hooks.json` に次のように書く(CLI と Desktop に共通)。Codex はファイルを `apply_patch` で書き換えるので、`PostToolUse` の matcher が違う。

```json
{
  "hooks": {
    "UserPromptSubmit": [
      { "hooks": [ { "type": "command", "command": "python3 -I ~/projects/meme-workflow/hooks/note-sync.py", "timeout": 10 } ] }
    ],
    "PostToolUse": [
      { "matcher": "apply_patch",
        "hooks": [ { "type": "command", "command": "python3 -I ~/projects/meme-workflow/hooks/note-sync.py", "timeout": 10 } ] }
    ]
  }
}
```

- Codex は、確認の済んでいない hook を動かさない。CLI では `/hooks`、Desktop では設定の Hooks で、2つの hook を確認して信頼する。書き換えたときも、もう一度信頼する
- 登録と信頼の後に、始めるか開き直した会話から効く
- `meme-workflow note` は、状態の保存先と Note がサンドボックスの外にあるので、外で動かす。`skills install --codex-parent` の規則を入れていなければ、書くたびに承認か自動審査が入る

## 導入

```sh
uv tool install --editable ~/projects/meme-workflow   # ~/.local/bin/meme-workflow が入る
```

`--editable` なので、ソースを変えるとそのまま反映される。動いている一覧に反映するには、管理画面を表示したまま `meme-workflow` をもう一度実行する(「更新版を既存の管理画面に反映する」を参照)。

tmux のキーから開く(`~/.tmux.conf`。未設定):

```tmux
bind-key g run-shell "meme-workflow"
```

## コマンド

| コマンド | 内容 |
|---|---|
| `meme-workflow` | 管理用の tmux セッションへ移る(無ければ作る)。一覧のコードがいまのソースと違えば、一覧だけを入れ替える。tmux の中で実行する |
| `meme-workflow reload` | ソースが同じでも、左の一覧をその場で起動し直す |
| `meme-workflow list` | 一覧をテキストで出す(終了済みはすべて) |
| `meme-workflow project add <パス> [--name 名前]` | ディレクトリを Project として `projects.json` に足す。名前を省くとディレクトリ名。同じディレクトリ・同じ名前があるとき、ファイルが JSON として読めないときは足さない |
| `meme-workflow project assign <セッション ID> <Project 名>` | そのセッションを Project の下に出す(Note の `project:` に書く)。`projects.json` に無い名前なら、何も書かずに終了コード 1 |
| `meme-workflow project clear <セッション ID>` | `project:` を外す。`project assign <セッション ID> --clear` も同じ |
| `meme-workflow adopt` | 番号だけの名前の tmux セッションを、ディレクトリから付けた名前に変える(ホームは `home`、同名があれば `-2`、`-3`)。一覧の操作からは使わない |
| `meme-workflow adopt --dry` | 変える前に、新しい名前だけ出す |
| `meme-workflow path <セッション ID>` | そのセッションの Note のパスを出す |

`ui`、`placeholder` は、管理用のセッションの各ペインが内部で使う。

## 読んでいるもの

| 内容 | 場所 |
|---|---|
| Project | `~/.config/meme-workflow/projects.json` |
| tmux のペイン | `tmux list-panes -a` |
| Claude Code セッションの稼働(`busy` / `idle`)、ペイン、名前、cwd、メッセージを受ける socket | `~/.claude/sessions/*.json` |
| server を「動かしておくもの」か「自分で止めたもの」か | 状態の保存先の `workflow.db` |
| Note | `~/projects/meme-workflow/session-notes/*.md` |
| 終了したセッションの作業ディレクトリ(Note に `cwd:` が無いとき) | `~/.claude/projects/*/<セッション ID>.jsonl` |
| サブエージェントの題と状態 | `~/.claude/projects/*/<セッション ID>/subagents/agent-*.meta.json` と、同じ名前の `.jsonl` の末尾 |
| Codex の会話の題、cwd、最新の発言の状態 | `~/.codex/state_5.sqlite` と `~/.codex/thread_history_1.sqlite`(`CODEX_HOME` があればその中)。読み取り専用で、更新1回につき1回ずつ。`Action Required` のときの質問の有無は、もう1回読む |
| Codex のサブエージェントの題と状態 | 同じ2つの DB。最新の発言が終わっているか、6時間記録が進んでいないか、会話のロックを誰も開いていなければ、終わったとみなす |
| Codex の会話が開いているか、どのペインにあるか | `~/.codex/thread-writer-locks/` を開いているプロセス(`lsof`)と、`~/.codex/app-server-daemon/daemon.pid`。ペインの無い会話のロックのファイルがあるときと、Codex の会話で `Enter` / `i` / `r` / `x` / `R` を押したときだけ、5秒に1回まで |
| 会話が動かした担当の作業フォルダ | 状態の保存先の `workflow.db` |
| 稼働中のセッションの本体モデル、コンテキスト量、触っている worktree | `~/.claude/projects/*/<セッション ID>.jsonl` の末尾。Codex では、モデルは `state_5.sqlite`、ほかは会話記録(`rollout_path`)の末尾 |

Claude Code セッションが動いているかは、`~/.claude/sessions/` に記録があり、その pid のプロセスが生きていることで判断する。

サブエージェントは、`meta.json` の `finished` が真なら終わっている。止められたときや、セッションごと終わったときは、この印が付かない。印が無くても、次のものは終わったとみなす。

- セッションが動いていない、または最後の記録が、いまのプロセスの起動より前(前のプロセスと一緒に終わった)
- サブエージェントの会話記録が、最後の応答か中断(`[Request interrupted by user]`)で終わっている
- 記録が6時間進んでいない

会話記録からの読み取り:

- 本体モデルは、最後の assistant メッセージの `message.model`。コンテキスト量は、最後の assistant メッセージの `usage` の `input_tokens + cache_creation_input_tokens + cache_read_input_tokens`。サブエージェントの行は数えない
- worktree は、直近の tool の入力(ファイルパスやコマンド)にある `<リポジトリ>/.claude/worktrees/<名前>`。Note に `worktree:` があれば、そちらを使う
- 会話記録は先頭から読まない。末尾 128KB を逆順に見る(大きな tool の結果が続いて `usage` が見つからないときだけ、2MB まで広げる)。結果は(パス、更新時刻、大きさ)ごとに覚えていて、会話記録が変わるまで読み直さない
- worktree は、読んだ範囲にある一番新しいものを出す(別の worktree に移れば変わる)。サブエージェントの一時 worktree(名前が `agent-` で始まる)は拾わない。Edit / Write が書いている中身(`old_string` / `new_string` / `content` など)に出てくるパスも拾わない
- 末尾 128KB に worktree が1つも無いときは、その会話記録を初めて読むときに1回だけ、末尾 2MB まで広げて探す(実際の会話記録は1行が大きく、128KB には数ターン分しか入らない)。2回目からは、前に見つけたものを出し続ける
- worktree の表示が長いときは、先頭を切って後ろの名前を残す(`[wt:…a-interview-evaluations]`)

## 依存

依存は Python 標準ライブラリだけ(Python 3.9 以上)。tmux が必要。隣のペインには git、tig、vim を使う。

## テスト

壊れると、データを失うか、日常の操作が止まるものだけを確かめる。テストには一時ディレクトリと、隔離した tmux サーバーを使う。Node.js があれば Task 手順の実行例も偽の MCP で試す。

リポジトリのルートから実行する場合

```sh
python3 -m unittest discover -s tests                          # 単体テスト
python3 -m unittest discover -s tests -p test_servers.py       # 1ファイルだけ
bash tests/e2e.sh                                              # 通しテスト(全部を1本ずつ)
```

通しテストには、本物の tmux と画面を通さないと確かめられない流れだけを置く。画面の出し分けや入力の検査は単体テストで確かめる。

流れは `tests/e2e/flows/` に1本1ファイルで置く。ファイル名が名前になり、置くだけで集まる。先頭の docstring の1行目が `--list` に出る説明、`run(w)` が中身。

```sh
bash tests/e2e.sh open edit       # 選んだものだけ
bash tests/e2e.sh -v open         # 確認を1つずつ出す
bash tests/e2e.sh --list          # 一覧
```

通しテストは、`tests/e2e.sh` のあるチェックアウトのコードを動かす。導入済みの `meme-workflow` は使わない。
1本ごとに一時フォルダ、HOME、tmux サーバー、状態の置き場を分ける。会話を始める操作はせず、会話の行は登録の記録と `cat` のペインで作る。利用者の `~/.tmux.conf`、シェルの履歴、`~/.claude` は読み書きしない。
成功、失敗、中断のどれでも、作ったプロセスと一時フォルダを消す。失敗したときは、落ちた確認、期待した値と実際の値、全部のペインの画面を出す。

どのディレクトリからでも実行できる。

```sh
python3 -m unittest discover -s ~/projects/meme-workflow/tests
bash ~/projects/meme-workflow/tests/e2e.sh
```
