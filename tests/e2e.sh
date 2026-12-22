#!/bin/bash
# 管理画面の全操作を、専用の tmux サーバーで通しで確かめる。
#   bash tests/e2e.sh
# 利用者の ~/.tmux.conf を読み込む(キーの割り当てを実際と同じにするため)。
# シェルは /bin/sh、PATH は最小にして、`claude` と打っても本物が起動しないようにする。

BIN="$HOME/.local/bin/meme-workflow"
SOCK="mw-e2e-$$"
T=$(mktemp -d /tmp/mw-e2e.XXXXXX)
H="$T/home"
SID_A="aaaaaaaa-0000-0000-0000-000000000001"
SID_E="eeeeeeee-0000-0000-0000-000000000009"
mkdir -p "$H/sessions" "$H/session-notes" "$T/repo-a/sub1" "$T/repo-a/sub2" "$T/repo-b" "$T/repo-c" "$T/bin"
FAIL=0

S() { tmux -L "$SOCK" -f "$HOME/.tmux.conf" "$@"; }
ok() {  # ok "名前" 条件(0 なら OK)
    if [ "$2" = "0" ]; then echo "OK  $1"; else echo "NG  $1   ${3:-}"; FAIL=1; fi
}
has() { case "$1" in *"$2"*) echo 0 ;; *) echo 1 ;; esac; }
eq() { [ "$1" = "$2" ] && echo 0 || echo 1; }

printf 'echo EDITED >> "$1"\n' > "$T/bin/ed.sh"
# A の Note は NOTE の枠に収まらない長さにする(スクロールを確かめるため)
{ printf -- '---\ntask: 1067\nstatus: 実装\n---\n\n# 目的\n目的A\nNOTE-BODY-A\n'; for i in $(seq -w 1 80); do echo "ROW-$i"; done; } > "$H/session-notes/$SID_A.md"
# 終了済み。古いもの4件(alpha の root)と、新しい E(alpha の sub1。Note の cwd: で Project が決まる)
for i in 1 2 3 4; do
    OLD="$H/session-notes/0000000$i-0000-0000-0000-000000000000.md"
    printf -- '---\ncwd: %s\n---\n# 目的\n古い終了%s\n' "$T/repo-a" "$i" > "$OLD"
    touch -t "20200101000$i" "$OLD"
done
printf -- '---\ntask:\nstatus:\ncwd: %s\n---\n# 目的\n終了した目的\nNOTE-BODY-E\n' "$T/repo-a/sub1" > "$H/session-notes/$SID_E.md"
# cwd が分からない終了済み(どの Project にも入らない)
printf -- '# 目的\n場所不明の目的\nNOTE-BODY-O\n' > "$H/session-notes/99999999-0000-0000-0000-000000000009.md"
SID_C="cccccccc-0000-0000-0000-000000000003"   # beta で動いている Claude Code
# Project: alpha(subdirs と default_model あり)、beta(どちらも無し)
printf '{"version":1,"projects":[{"name":"alpha","root":"%s","subdirs":["sub1","sub2"],"default_model":"fable"},{"name":"beta","root":"%s"}]}\n' "$T/repo-a" "$T/repo-b" > "$H/projects.json"
cp "$H/projects.json" "$T/projects.ok"
SID_B="bbbbbbbb-0000-0000-0000-000000000002"   # 足したペインで後から起動する Claude Code

S new-session -d -s aa -x 330 -y 121 -c "$T/repo-a" "sh -c 'echo P-ONE; exec cat -v'"
S set -g default-shell /bin/sh
S set-environment -g PATH "/opt/homebrew/bin:/usr/bin:/bin"
S set-environment -g MEME_WORKFLOW_CLAUDE_HOME "$H"
S set-environment -g EDITOR "sh $T/bin/ed.sh"
S split-window -h -d -t "=aa:" -c "$T/repo-a" "sh -c 'echo P-TWO; exec cat -v'"
S new-session -d -s bb -x 330 -y 121 -c "$T" "sh -c 'echo P-BB; exec cat -v'"
S new-session -d -s zz-start -x 330 -y 121 "sleep 900"
A1=$(S list-panes -t "=aa:" -F '#{pane_id}' | head -1)
bash -c 'exec -a claude sleep 900' & C1=$!
echo "{\"pid\":$C1,\"sessionId\":\"$SID_A\",\"cwd\":\"$T/repo-a\",\"tmux\":\"x:@0.$A1\",\"name\":\"claude A1\",\"status\":\"idle\",\"statusUpdatedAt\":1}" > "$H/sessions/1.json"
BB1=$(S list-panes -t "=bb:" -F '#{pane_id}' | head -1)
bash -c 'exec -a claude sleep 900' & C3=$!
echo "{\"pid\":$C3,\"sessionId\":\"$SID_C\",\"cwd\":\"$T/repo-b\",\"tmux\":\"x:@0.$BB1\",\"name\":\"claude C\",\"status\":\"busy\",\"statusUpdatedAt\":1}" > "$H/sessions/3.json"
# 端末の大きさを 200x60 にして接続する
(script -q /dev/null sh -c "stty rows 60 cols 200; exec tmux -L $SOCK attach -t zz-start" >/dev/null 2>&1 &)
sleep 2

M=meme-workflow
open() { S run-shell -t zz-start "MEME_WORKFLOW_CLAUDE_HOME=$H EDITOR='sh $T/bin/ed.sh' $BIN"; sleep 3.5; UI=$(S show -v -t "=$M:" @mw_ui); PH=$(S show -v -t "=$M:" @mw_placeholder); }
CLN() { S list-clients -F '#{client_name}' | head -1; }
key() { S send-keys -K -c "$(CLN)" "$@"; sleep 1.5; }
screen() { S capture-pane -p -t "$UI"; }
note() { screen | sed -n -E '/^─ (NOTE|PROJECT)/,$p'; }      # 左のペインの、区切り線から下(NOTE か Project の設定と、キーの案内)
level() { screen | grep -E '^ (PROJECTS|SESSIONS|INPUT)' | tail -1 | sed 's/ *$//'; }
no() { has "$1" "$2" | tr 01 10; }               # 含まれていなければ OK
right() { B=$(S show -v -t "=$M:" @mw_borrowed); [ -n "$B" ] && S capture-pane -p -t "$B" | grep -v '^$' | tr '\n' ' '; }
active() { S display -p -t "=$M:" '#{pane_index}'; }
client() { S list-clients -F '#{client_session}' | head -1; }
where() { S list-panes -a -F '#{pane_id}@#{session_name}' | grep "^$1@" | cut -d@ -f2; }
count() { S list-panes -t "=$1:" 2>/dev/null | wc -l | tr -d ' '; }
sessions() { S list-sessions -F '#{session_name}' | tr '\n' ' '; }
windows() { S list-windows -t "=$1" 2>/dev/null | wc -l | tr -d ' '; }
borrowed() { S show -v -t "=$M:" @mw_borrowed; }
path_of() { S display -p -t "$1" '#{pane_current_path}'; }

echo "## 開く"
open
ok "管理用のセッションへ移る" "$(eq "$(client)" "$M")"
ok "ペインは左右の2つ" "$(eq "$(count $M)" 2)" "$(count $M)"
ok "画面は 200 桁" "$(eq "$(S display -p -t "=$M:" '#{window_width}')" 200)" "$(S display -p -t "=$M:" '#{window_width}')"
ok "左のペインの幅は画面の 1/4(200 桁なら 50)" "$(eq "$(S display -p -t "$UI" '#{pane_width}')" 50)" "$(S display -p -t "$UI" '#{pane_width}')"
ok "右のペインは画面の上から下まで" "$(eq "$(S display -p -t "$UI" '#{pane_height}')" "$(S display -p -t "$(S show -v -t "=$M:" @mw_borrowed)" '#{pane_height}')")"
ok "最初は PROJECTS" "$(has "$(level)" "PROJECTS")" "$(level)"
ok "一覧に Project と (other)" "$(eq "$(screen | grep -c -E '^ (alpha|beta|\(other\))')" 3)" "$(screen | head -10)"
ok "Project の行の右端に稼働の要約" "$(has "$(screen | grep '^ alpha')" "idle")" "$(screen | grep '^ alpha')"
ok "右下に最初のセッションの本物のペイン" "$(has "$(right)" "P-ONE")" "$(right)"
ok "一覧に Claude の行(目的・Task・ステータス)" "$(has "$(screen)" "目的A")"
ok "Claude 以外のペインは一覧に出さない" "$(no "$(screen)" "cat  ")" "$(screen | head -10)"
ok "終了済みは cwd の Project の下に出る(サブディレクトリの表示つき)" "$(has "$(screen)" "[sub1] 終了した目的")" "$(screen | head -10)"
ok "終了済みは Project ごとに直近の3件だけ" "$(eq "$(has "$(screen)" "古い終了4")$(has "$(screen)" "古い終了3")$(no "$(screen)" "古い終了2")$(no "$(screen)" "古い終了1")" 0000)" "$(screen | head -10)"
ok "cwd が分からないセッションは (other) の下" "$(has "$(screen)" "場所不明の目的")"
ok "キーの案内が切れずに出る" "$(has "$(screen)" "n: new claude")"
ok "PROJECTS では、一覧の下に Project の設定が出る" "$(eq "$(has "$(note | head -1)" "─ PROJECT")$(has "$(note)" "# alpha")$(has "$(note)" "  1  sub1")$(has "$(note)" "  2  sub2")$(has "$(note)" "モデル  fable")" 00000)" "$(note | head -8)"
ok "PROJECTS では、セッションの Note は出ない" "$(no "$(note)" "NOTE-BODY-A")" "$(note | head -4)"
ok "キーの案内に J/K" "$(has "$(screen)" "J/K: scroll note")"
ok "借りたペインの元の場所に置き場" "$(eq "$(where "$PH")" aa)"

echo "## PROJECTS"
key j;      ok "j: 次の行(alpha の最初のセッション)。SESSIONS になる" "$(eq "$(has "$(level)" "SESSIONS  alpha")$(has "$(note)" "NOTE-BODY-A")" 00)" "$(level) / $(note | head -3)"
key k;      ok "k: 前の行(alpha の Project の行)。PROJECTS に戻る" "$(eq "$(has "$(level)" "PROJECTS")$(has "$(note)" "# alpha")" 00)" "$(level) / $(note | head -3)"
key j; key j; key j; key j; key j
ok "j: alpha の最後の行(終了済み)の次は beta の Project の行" "$(eq "$(has "$(level)" "PROJECTS")$(has "$(note)" "# beta")$(has "$(right)" "P-BB")" 000)" "$(level) / $(note | head -3) / $(right)"
key j;      ok "j: beta のセッションの行" "$(eq "$(has "$(level)" "SESSIONS  beta")$(has "$(right)" "P-BB")" 00)" "$(level) / $(right)"
key k; key k
ok "k: beta の Project の行を越えて、alpha の最後の行(終了済み)へ" "$(eq "$(has "$(level)" "SESSIONS  alpha")$(has "$(note)" "古い終了3")$(borrowed)" 00)" "$(level) / $(borrowed)"
key G;      ok "G: 末尾の行((other) の終了済み)。その Note が出る" "$(eq "$(has "$(level)" "SESSIONS  (other)")$(has "$(note)" "NOTE-BODY-O")" 00)" "$(level) / $(note | head -3)"
ok "ペインに居ない行では、右に何も借りない" "$(eq "$(borrowed)" "")" "$(borrowed)"
key j;      ok "末尾で j: 動かない" "$(has "$(screen)" "No more rows")" "$(screen | tail -6)"
key g;      ok "g: 先頭の行(alpha の Project の行)。右は alpha で最後に選んだ行(終了済み)なので空" "$(eq "$(has "$(level)" "PROJECTS")$(has "$(note)" "# alpha")$(borrowed)" 00)" "$(level) / $(note | head -3) / $(borrowed)"
key j; key k
ok "j → k: alpha の最初のセッションを選んで Project の行に戻ると、右はそのセッション" "$(eq "$(has "$(level)" "PROJECTS")$(has "$(right)" "P-ONE")" 00)" "$(level) / $(right)"
key C-n;    ok "C-n は一覧で何もしない" "$(has "$(right)" "P-ONE")"
key C-j;    ok "C-j: 次の Project" "$(has "$(right)" "P-BB")" "$(right)"
ok "前のペインは元の場所へ戻る" "$(eq "$(where "$A1")" aa)"
key C-k;    ok "C-k: 前の Project" "$(has "$(right)" "P-ONE")" "$(right)"
key h;      ok "h: 終了済みをすべて出す" "$(has "$(screen)" "古い終了1")" "$(screen | head -12)"
ok "キーの案内が h の向きに合わせて変わる" "$(has "$(screen)" "h: recent ended")"
key h;      ok "h: 直近の3件に戻す" "$(no "$(screen)" "古い終了1")" "$(screen | head -12)"
key a;      ok "a: Claude 以外のペインも出す" "$(has "$(screen)" "cat  ")" "$(screen | head -12)"
key a;      ok "a: また隠す" "$(no "$(screen)" "cat  ")" "$(screen | head -12)"
key x;      ok "x: Project の階層では、セッションの階層へ案内する" "$(has "$(screen)" "Press Enter to open the project")"
key N;      ok "N: 新しい Project の入力欄が出る(メインフォルダ / 名前 / 説明 / モデル / サブフォルダ)" "$(eq "$(has "$(screen)" "プロジェクトを作成")$(has "$(screen)" "メインフォルダ（必須・1つ）")$(has "$(screen)" "名前")$(has "$(screen)" "説明")$(has "$(screen)" "サブフォルダ（任意・複数）")$(has "$(screen)" "モデル")" 000000)" "$(screen | head -16)"
key j;      ok "入力している間、j は文字として入る(一覧は動かない)" "$(eq "$(has "$(screen)" "~/j_")$(has "$(right)" "P-ONE")" 00)" "$(screen | tail -8)"
key Escape; ok "Esc: 取り消し(projects.json は変わらない)" "$(eq "$(has "$(screen)" "Cancelled")$(cmp -s "$H/projects.json" "$T/projects.ok"; echo $?)" 00)" "$(screen | tail -6)"
key e;      ok "e: Project の設定の入力欄が、いまの値で出る" "$(eq "$(has "$(screen)" "プロジェクトを編集")$(has "$(screen)" "alpha_")$(has "$(screen)" "  1  sub1")$(has "$(screen)" "  2  sub2")$(has "$(screen)" "モデル  fable")" 00000)" "$(screen | head -16)"
key Enter; key D; key Enter; key Enter; key Enter; key Enter; key Enter
ok "DESC に打って、最後の空の DIR の行で Enter: projects.json に description が入り、ほかの項目は残る" "$(eq "$(has "$(cat "$H/projects.json")" '"description": "D"')$(has "$(cat "$H/projects.json")" '"sub2"')$(has "$(cat "$H/projects.json")" '"fable"')$(has "$(cat "$H/projects.json")" '"beta"')" 0000)" "$(cat "$H/projects.json")"
ok "保存した後、Project の設定に description が出る" "$(eq "$(has "$(screen)" "Saved project")$(has "$(level)" "PROJECTS")" 00)" "$(note | head -4)"
cp "$T/projects.ok" "$H/projects.json"; sleep 2.5
ok "tmux セッションの名前は変えない" "$(has "$(sessions)" "aa ")" "$(sessions)"
key i;      ok "i: 右へ直接入る" "$(eq "$(active)" 1)" "$(level)"
ok "右にいる間は INPUT" "$(has "$(level)" "INPUT")" "$(level)"
key C-q;    ok "C-q: 一覧へ戻る(PROJECTS)" "$(has "$(level)" "PROJECTS")" "$(level) active=$(active)"

echo "## SESSIONS"
key Enter;  ok "Enter: SESSIONS へ" "$(has "$(level)" "SESSIONS  alpha")" "$(level)"
ok "SESSIONS では、一覧の下に選んだセッションの Note" "$(has "$(note)" "NOTE-BODY-A")" "$(note | head -4)"
ok "区切り線に Task 番号とステータス" "$(has "$(note | head -1)" "NOTE  #1067  実装")" "$(note | head -1)"
ok "Note の冒頭の項目(---)は出さない" "$(no "$(note)" "status:")"
ok "収まらない Note は行の位置を出す" "$(has "$(note | head -1)" " 1-")" "$(note | head -1)"
key J;      ok "J: Note を1行送る" "$(no "$(note)" "# 目的")" "$(note | head -3)"
ok "J では一覧の選択は動かない" "$(has "$(right)" "P-ONE")" "$(right)"
key K;      ok "K: Note を1行戻す" "$(has "$(note)" "# 目的")" "$(note | head -3)"
key C-d;    ok "C-d: Note を半分送る" "$(no "$(note)" "NOTE-BODY-A")" "$(note | head -3)"
key C-u;    ok "C-u: Note を半分戻す" "$(has "$(note)" "NOTE-BODY-A")" "$(note | head -3)"
key j;      ok "j: 次の行(終了済み)。Note がその行のものになる" "$(has "$(note)" "NOTE-BODY-E")" "$(note | head -3)"
key Enter;  ok "Enter: 終了済みは入れない知らせ" "$(has "$(screen)" "Press r to resume")"
key k;      ok "k: 前の行(右にまた出る)" "$(has "$(right)$(note)" "P-ONE")" "$(right)"
key a; key j
ok "a の後は、Claude 以外のペインも選べる(右が入れ替わる)" "$(has "$(right)" "P-TWO")" "$(right)"
ok "Claude 以外を選ぶと、同じ Project の Note は出ない" "$(no "$(note)" "NOTE-BODY-A")" "$(note | head -3)"
ok "Claude 以外を選ぶと No Claude Code session" "$(has "$(note)" "No Claude Code session")" "$(note | head -3)"
key e;      ok "e: Claude 以外では知らせを出す" "$(has "$(screen)" "Not a Claude Code session")"
key k;      ok "k: 前の行" "$(has "$(right)" "P-ONE")" "$(right)"
key Enter;  ok "Enter: 右の中へ" "$(eq "$(active)" 1)"
key h; key i
ok "中で打った文字が本物のペインに届く" "$(has "$(right)" "hi")" "$(right)"
key C-n; key C-p
ok "中で C-n / C-p がそのまま届く" "$(has "$(right)" "^N^P")" "$(right)"
key C-j;    ok "中で C-j: 隣の Project へ、中に居たまま" "$(eq "$(active)$(has "$(right)" "P-BB")" 10)" "$(level) $(right)"
key C-k;    ok "中で C-k: 戻る、中に居たまま" "$(eq "$(active)$(has "$(right)" "P-ONE")" 10)" "$(level) $(right)"
key C-k;    ok "中で C-k: ペインの無い Project((other))へは、一覧に戻って移る" "$(eq "$(active)$(has "$(level)" "SESSIONS  (other)")$(borrowed)" 00)" "$(active) $(level) $(borrowed)"
key C-j;    ok "一覧で C-j: 次の Project(alpha)へ、SESSIONS のまま" "$(eq "$(has "$(level)" "SESSIONS  alpha")$(has "$(right)" "P-ONE")" 00)" "$(level) $(right)"
key Enter;  ok "Enter: また右の中へ" "$(eq "$(active)" 1)"
key C-q;    ok "C-q: SESSIONS へ戻る" "$(has "$(level)" "SESSIONS  alpha")" "$(level)"
key j;      ok "戻った後も j で切り替えられる" "$(has "$(right)" "P-TWO")" "$(right)"
key k
key e; sleep 1
ok "e: Note を \$EDITOR で編集" "$(has "$(cat "$H/session-notes/$SID_A.md")" "EDITED")"
ok "編集の後も一覧が動いている" "$(has "$(level)" "SESSIONS")" "$(level)"
key x;      ok "x(Claude): 確認が出る" "$(has "$(screen)" "Close Claude Code session")"
key n;      ok "n で取り消し" "$(has "$(screen)" "Cancelled")"
key j; key x
ok "x(Claude 以外): 確認が出る" "$(has "$(screen)" "Close pane")"
key y; sleep 1
ok "y: そのペインだけ閉じる" "$(eq "$(count aa)" 1)" "$(count aa)"
ok "閉じた後、残った Claude のペインが右に出る" "$(has "$(right)" "P-ONE")" "$(right)"
key a
key o;      ok "o: そのペインへ画面ごと切り替える" "$(eq "$(client)" aa)" "$(client)"
ok "切り替えたら、借りたペインは元の場所" "$(eq "$(where "$A1")$(where "$PH")" "aa$M")" "$(where "$A1") $(where "$PH")"
open;       ok "開き直すと同じ階層に戻る" "$(has "$(level)" "SESSIONS  alpha")" "$(level)"

echo "## 新しく作る(n): subdirs のある Project"
key n;      ok "n: subdirs があれば、ディレクトリを選ばせる" "$(has "$(screen)" "[2] sub1")" "$(screen | tail -5)"
ok "選ぶ前は窓を作らない" "$(no "$(sessions)" "mw-alpha")" "$(sessions)"
key j;      ok "選んでいる間、ほかのキーは受けない" "$(has "$(screen)" "[2] sub1")" "$(screen | tail -5)"
key Escape; ok "Esc: 取り消し" "$(eq "$(has "$(screen)" "Cancelled")$(no "$(sessions)" "mw-alpha")" 00)" "$(sessions)"
key n; key 2; sleep 1
NEW=$(borrowed)
ok "2: tmux セッション mw-alpha に窓を作る" "$(eq "$(where "$PH")" "mw-alpha")" "$(sessions)"
ok "選んだディレクトリ(sub1)で開く" "$(has "$(path_of "$NEW")/" "/repo-a/sub1/")" "$(path_of "$NEW")"
ok "default_model を付けて claude と打つ" "$(has "$(right)" "claude --model fable")" "$(right)"
ok "作った後も管理画面に留まり、右の中にいる" "$(eq "$(client)$(active)" "${M}1")" "$(client) $(active)"
ok "n の直後、元からあるセッションの Note は出ない" "$(no "$(note)" "NOTE-BODY-A")" "$(note | head -3)"
ok "n の直後は No Claude Code session" "$(has "$(note)" "No Claude Code session")" "$(note | head -3)"
key C-q; sleep 1
ok "一覧へ戻っても、作った窓を選んだまま" "$(eq "$(borrowed)$(has "$(note)" "No Claude Code session")" "${NEW}0")" "$(note | head -3)"
ok "作った窓が一覧に出る(サブディレクトリの表示つき)" "$(eq "$(screen | grep -c -E '^   \[sub1\] (sh|bash) ')" 1)" "$(screen | head -8)"
# 作った窓で Claude Code が起動した(Note はまだ無い)
bash -c 'exec -a claude sleep 900' & C2=$!
echo "{\"pid\":$C2,\"sessionId\":\"$SID_B\",\"cwd\":\"$T/repo-a/sub1\",\"tmux\":\"x:@0.$NEW\",\"name\":\"claude B\",\"status\":\"idle\",\"statusUpdatedAt\":1}" > "$H/sessions/2.json"
sleep 2.5
ok "作った窓で claude が起動すると、同じ行がそのセッションになる" "$(has "$(screen)" "[sub1] claude B")" "$(screen | head -8)"
ok "Note が未作成なら No note yet" "$(has "$(note)" "No note yet")" "$(note | head -3)"
printf -- '---\ntask: 7\nstatus: 検討\n---\n# 目的\n目的B\nNOTE-BODY-B\n' > "$H/session-notes/$SID_B.md"
sleep 2.5
ok "Note ができると、そのセッションの Note に切り替わる" "$(has "$(note)" "NOTE-BODY-B")" "$(note | head -3)"
ok "区切り線もそのセッションのもの" "$(has "$(note | head -1)" "NOTE  #7  検討")" "$(note | head -1)"
key n; key 1; sleep 1
NEW2=$(borrowed)
ok "既にある mw-alpha には、窓を足す" "$(eq "$(windows mw-alpha)" 2)" "$(windows mw-alpha)"
ok "1: root で開く" "$(eq "$(basename "$(path_of "$NEW2")")" repo-a)" "$(path_of "$NEW2")"
ok "作った窓ごとに Note が切り替わる(前の窓の Note は出ない)" "$(no "$(note)" "NOTE-BODY-B")" "$(note | head -3)"
key C-q
# 後片付け: 作った窓と、そのセッションの記録を消す
S kill-pane -t "$NEW"; kill "$C2" 2>/dev/null; rm -f "$H/sessions/2.json" "$H/session-notes/$SID_B.md"
sleep 2.5
ok "ほかの窓が消えても、右のペインはそのまま" "$(eq "$(borrowed)" "$NEW2")" "$(borrowed) $NEW2"
S kill-pane -t "$NEW2"; sleep 2.5
ok "借りているペインが消えても、管理画面は2ペインのまま" "$(eq "$(count $M)" 2)" "$(count $M)"
ok "置き場を戻した後も、左のペインの幅は 50" "$(eq "$(S display -p -t "$UI" '#{pane_width}')" 50)" "$(S display -p -t "$UI" '#{pane_width}')"
ok "消えた後は、残っている Claude のペインと Note に戻る" "$(eq "$(has "$(right)" "P-ONE")$(has "$(note)" "NOTE-BODY-A")" 00)" "$(right) / $(note | head -3)"

echo "## 新しく作る(n / s): subdirs の無い Project"
key q;      ok "q: PROJECTS へ" "$(has "$(level)" "PROJECTS")" "$(level)"
key C-j
key n; sleep 1
NB=$(borrowed)
ok "n: subdirs が無ければ、選ばせずに root で開く" "$(eq "$(where "$PH")$(basename "$(path_of "$NB")")" "mw-betarepo-b")" "$(where "$PH") $(path_of "$NB")"
ok "default_model が無ければ claude だけを打つ" "$(eq "$(has "$(right)" "claude")$(no "$(right)" "--model")" 00)" "$(right)"
ok "作った後は右の中にいる" "$(eq "$(client)$(active)" "${M}1")" "$(client) $(active)"
ok "ほかのセッションの Note は出ない" "$(no "$(note)" "NOTE-BODY-")" "$(note | head -3)"
key C-q;    ok "C-q: 入る前の階層(PROJECTS)へ戻る" "$(has "$(level)" "PROJECTS")" "$(level)"
key s; sleep 1
NB2=$(borrowed)
ok "s: シェルの窓を足す(claude は打たない)" "$(eq "$(windows mw-beta)$(no "$(right)" "claude")" 20)" "$(windows mw-beta) $(right)"
key C-q
S kill-pane -t "$NB"; S kill-pane -t "$NB2"; sleep 2.5
ok "作った窓を消すと、その Project の Claude のペインに戻る" "$(has "$(right)" "P-BB")" "$(right)"
ok "消した後も管理画面は2ペイン" "$(eq "$(count $M)" 2)" "$(count $M)"

echo "## 終了済みのセッション"
key C-k; key Enter; key j
ok "終了済みの行を選ぶと、その Note が出る" "$(eq "$(has "$(level)" "SESSIONS  alpha")$(has "$(note)" "NOTE-BODY-E")" 00)" "$(level) / $(note | head -3)"
key r; sleep 1.5
RS=$(borrowed)
ok "r: Project の窓(mw-alpha)で再開のコマンドを打つ" "$(eq "$(where "$PH")$(has "$(right)" "claude --resume $SID_E")" "mw-alpha0")" "$(where "$PH") $(right)"
ok "再開する窓は、元の作業ディレクトリ(Note の cwd:)" "$(has "$(path_of "$RS")/" "/repo-a/sub1/")" "$(path_of "$RS")"
ok "再開の後は右の中にいる" "$(eq "$(active)" 1)" "$(level)"
key C-q
S kill-pane -t "$RS"; sleep 2.5
key q; key G
ok "G: (other) の終了済みの行(SESSIONS)" "$(has "$(level)" "SESSIONS  (other)")" "$(level)"
key r;      ok "cwd が分からない終了済みは再開しない(知らせを出す)" "$(has "$(screen)" "Could not find the directory")" "$(screen | tail -6)"
key q

echo "## コンテキスト量・モデル・worktree"
rightj() { B=$(borrowed); [ -n "$B" ] && S capture-pane -p -J -t "$B" | grep -v '^$' | tr '\n' ' '; }   # 折り返した行をつないで読む
mkdir -p "$H/projects/-e2e"
printf '{"type":"assistant","isSidechain":false,"message":{"model":"claude-opus-5-5","content":[{"type":"tool_use","id":"t","name":"Edit","input":{"file_path":"%s/.claude/worktrees/fix-agg/a.py"}}],"usage":{"input_tokens":4,"cache_creation_input_tokens":100000,"cache_read_input_tokens":113996}}}\n' "$T/repo-a" > "$H/projects/-e2e/$SID_A.jsonl"
key g; key j; sleep 1.5
ok "g → j: alpha の最初のセッション" "$(eq "$(has "$(level)" "SESSIONS  alpha")$(has "$(note)" "NOTE-BODY-A")" 00)" "$(level)"
ok "行の右端に、モデルの頭文字とコンテキスト量" "$(has "$(screen | grep '目的A')" "O:214k")" "$(screen | head -6)"
ok "20 万トークン以上のコンテキスト量は赤で出る" "$(S capture-pane -e -p -t "$UI" | grep 'O:214k' | grep -q -E $'\033\\[[0-9;]*31[;m][^\033]*O:214k' && echo 0 || echo 1)" "$(S capture-pane -e -p -t "$UI" | grep 'O:214k' | cat -v)"
ok "区切り線に、触っている worktree" "$(has "$(note | head -1)" "wt:fix-agg")" "$(note | head -1)"
ok "キーの案内に f と R" "$(eq "$(has "$(screen)" "f: fork")$(has "$(screen)" "R: rotate")" 00)" "$(screen | tail -6)"

echo "## 分岐(f)と入れ替え(R)"
W0=$(windows mw-alpha)
key j; key R
ok "R(終了済み): 入れ替えずに r か f を案内する" "$(eq "$(has "$(screen)" "Press r to resume")$(no "$(screen)" "Model:")" 00)" "$(screen | tail -6)"
key k; key f
ok "f: モデルを選ばせる" "$(eq "$(has "$(screen)" "Model:")$(has "$(screen)" "[1] default (fable)")$(has "$(screen)" "[3] opus")" 000)" "$(screen | tail -6)"
ok "選ぶ前は窓を作らない" "$(eq "$(windows mw-alpha)" "$W0")" "$(windows mw-alpha)"
key j;      ok "選んでいる間、ほかのキーは受けない" "$(eq "$(has "$(screen)" "[3] opus")$(has "$(note)" "NOTE-BODY-A")" 00)" "$(screen | tail -6)"
key Escape; ok "Esc: 取り消し" "$(eq "$(has "$(screen)" "Cancelled")$(windows mw-alpha)" "0$W0")" "$(windows mw-alpha)"
key f; key 3; sleep 1
FK=$(borrowed)
ok "f → 3: subdirs があってもディレクトリは選ばせず、同じ Project の窓(mw-alpha)を作る" "$(eq "$(where "$PH")$(no "$(screen)" "Dir:")" "mw-alpha0")" "$(where "$PH")"
ok "元のセッションと同じ cwd で開く" "$(eq "$(basename "$(path_of "$FK")")" repo-a)" "$(path_of "$FK")"
ok "選んだモデルと、Note を読ませる引き継ぎの文を付けて claude と打つ" "$(eq "$(has "$(rightj)" "claude '前セッション $SID_A から分岐")$(has "$(rightj)" "session-notes/$SID_A.md を読んで")$(has "$(rightj)" "(task: #1067")$(has "$(rightj)" "' --model opus")" 0000)" "$(rightj)"
ok "元のセッションは閉じない" "$(eq "$(kill -0 "$C1" 2>/dev/null; echo $?)$(where "$A1")" "0aa")" "$(where "$A1")"
ok "分岐の後は右の中にいる" "$(eq "$(client)$(active)" "${M}1")" "$(client) $(active)"
key C-q
# 分岐した窓で Claude Code が起動した(Note はまだ無い)
SID_F="ffffffff-0000-0000-0000-00000000000f"
bash -c 'exec -a claude sleep 900' & C4=$!
echo "{\"pid\":$C4,\"sessionId\":\"$SID_F\",\"cwd\":\"$T/repo-a\",\"tmux\":\"x:@0.$FK\",\"name\":\"claude F\",\"status\":\"idle\",\"statusUpdatedAt\":1}" > "$H/sessions/4.json"
sleep 2.5
ok "分岐した窓で claude が起動すると、同じ行がそのセッションになる(元のセッションの行も残る)" "$(eq "$(has "$(screen)" "claude F")$(has "$(screen)" "目的A")" 00)" "$(screen | head -8)"
key R;      ok "R: 何をするかの知らせと、モデルの選択が出る" "$(eq "$(has "$(screen)" 'Rotate = close it')$(has "$(screen)" "[1] default (fable)")" 00)" "$(screen | tail -6)"
key Escape; ok "Esc: 取り消し(セッションは閉じない)" "$(eq "$(has "$(screen)" "Cancelled")$(kill -0 "$C4" 2>/dev/null; echo $?)" 00)" "$(screen | tail -6)"
key R; key Enter; sleep 3
RT=$(borrowed)
ok "R → Enter: 元のセッションを閉じる" "$(kill -0 "$C4" 2>/dev/null && echo 1 || echo 0)"
ok "新しい窓を作り、右に出して中に入る" "$(eq "$([ -n "$RT" ] && [ "$RT" != "$FK" ] && echo 0 || echo 1)$(where "$PH")$(active)" "0mw-alpha1")" "$RT $FK $(where "$PH") $(active)"
ok "Project の既定のモデルと、続きの文を付けて claude と打つ(Note が無いセッションでも動く)" "$(eq "$(has "$(rightj)" "claude '前セッション $SID_F の続き")$(has "$(rightj)" "Note は無い")$(has "$(rightj)" "' --model fable")" 000)" "$(rightj)"
ok "入れ替えた窓も、元のセッションと同じ cwd" "$(eq "$(basename "$(path_of "$RT")")" repo-a)" "$(path_of "$RT")"
key C-q
# 後片付け: 作った窓と、そのセッションの記録を消す
S kill-pane -t "$FK"; S kill-pane -t "$RT"; kill "$C4" 2>/dev/null; rm -f "$H/sessions/4.json"
sleep 2.5
ok "作った窓を消すと、元のセッションのペインと Note に戻る" "$(eq "$(has "$(right)" "P-ONE")$(has "$(note)" "NOTE-BODY-A")$(count $M)" 002)" "$(right) / $(note | head -3)"
key q

echo "## projects.json が壊れたとき"
echo '{broken' > "$H/projects.json"; sleep 2.5
ok "壊れていても一覧は動き、警告を出す" "$(eq "$(has "$(screen)" "invalid JSON")$(has "$(level)" "PROJECTS")" 00)" "$(screen | tail -6)"
ok "壊れている間は、すべて (other) に入る" "$(eq "$(screen | grep -c -E '^ (alpha|beta)')$(has "$(screen)" "目的A")" 00)" "$(screen | head -10)"
cp "$T/projects.ok" "$H/projects.json"; sleep 2.5
ok "直すと Project に戻る" "$(eq "$(screen | grep -c -E '^ (alpha|beta)')" 2)" "$(screen | head -10)"

echo "## 離れる・壊れたとき"
key g
key q;      ok "q(PROJECTS): 管理画面を離れる" "$(has "$(client)" "$M" | tr 01 10)" "$(client)"
ok "離れたら、借りたペインは元の場所" "$(eq "$(where "$A1")$(where "$PH")" "aa$M")" "$(where "$A1") $(where "$PH")"
open;       ok "開き直すと右にまた出る" "$(eq "$(where "$A1")" "$M")" "$(where "$A1")"
S kill-pane -t "$A1"; sleep 2
ok "借りているペインが消えても、管理画面は2ペインのまま" "$(eq "$(count $M)" 2)" "$(count $M)"
ok "一覧が動いている" "$(has "$(level)" "PROJECTS")" "$(level)"
S kill-pane -t "$UI"; sleep 1.5
ok "一覧が落ちたら、置き場は管理画面に戻る" "$(eq "$(where "$PH")" "$M")" "$(where "$PH")"
ok "一覧が落ちても、端末は管理画面を映したまま" "$(eq "$(client)" "$M")" "$(client)"
NCL=$(S list-clients | wc -l | tr -d ' ')
open
ok "管理画面を映したまま開き直しても、端末は tmux から切り離されない" "$(eq "$(S list-clients | wc -l | tr -d ' ')" "$NCL")" "$(S list-clients | wc -l)"
ok "開き直すと作り直される" "$(eq "$(client)$(count $M)" "${M}2")" "$(client) $(count $M)"
key C-j;    ok "作り直した後も右にペインが出る" "$(has "$(right)" "P-BB")" "$(right)"
# 前の版(3ペイン)で作られた管理画面を映したまま開いたとき
S set-option -t "=$M:" @mw_layout 1
OLD_UI=$UI
open
ok "前の版の並べ方で作られていたら、作り直す" "$([ "$UI" != "$OLD_UI" ] && echo 0 || echo 1)" "$OLD_UI $UI"
ok "作り直しても、端末は tmux から切り離されない" "$(eq "$(S list-clients | wc -l | tr -d ' ')$(client)" "$NCL$M")" "$(S list-clients | wc -l) $(client)"
ok "作り直した後は左右の2ペイン" "$(eq "$(count $M)" 2)" "$(count $M)"

echo "## コマンド"
MEME_WORKFLOW_CLAUDE_HOME="$H" "$BIN" list >/dev/null 2>&1; ok "meme-workflow list" "$?"
MEME_WORKFLOW_CLAUDE_HOME="$H" "$BIN" path "$SID_A" >/dev/null 2>&1; ok "meme-workflow path" "$?"
MEME_WORKFLOW_CLAUDE_HOME="$H" "$BIN" project add "$T/repo-c" --name gamma >/dev/null 2>&1; ok "meme-workflow project add" "$?"
ok "projects.json に足され、元の Project は残る" "$(eq "$(has "$(cat "$H/projects.json")" '"gamma"')$(has "$(cat "$H/projects.json")" '"alpha"')" 00)" "$(cat "$H/projects.json")"
MEME_WORKFLOW_CLAUDE_HOME="$H" "$BIN" project add "$T/repo-c" >/dev/null 2>&1; RC=$?
ok "同じディレクトリは二度足さない" "$(eq "$RC" 1)" "$RC"
ok "一覧(list)に足した Project が出る" "$(has "$(MEME_WORKFLOW_CLAUDE_HOME="$H" "$BIN" list 2>/dev/null)" "gamma")"

S kill-server 2>/dev/null
kill "$C1" "$C3" "$C4" 2>/dev/null
rm -rf "$T"
echo
[ "$FAIL" = "0" ] && echo "ALL OK" || echo "FAILED"
exit "$FAIL"
