"""引き継ぎ(session handoff)で新しいセッションを始める
親の中にいるユーザの画面を動かさずに、指示文を読んで始める普通のセッションが一覧に増えること。
"""
import json

from harness import GUIDE, MANAGER, ctrl


def run(w):
    w.start()
    w.fixture()
    record = w.config / "sessions" / (w.sid_a + ".json")
    record.write_text(json.dumps(dict(json.loads(record.read_text()), status="busy")))      # 呼んでいる間、親は作業中
    w.open("開く", level="PROJECTS", right="P-ONE")
    w.keys("i")
    w.expect("行を選ばずに、親の中へ入る", inside=True, borrowed=w.pane_a)

    body = "目的: \"引用符\" と 'これ' と $(touch marker)\n\n# 事実\n2行目\n" + "長い文。" * 2000
    command = ("session", "handoff", "--title", "集計の直し", "--model", "opus", "--request-id", "h1", "--prompt-file", "-")
    result = w.cli(*command, body=body, CLAUDE_CODE_SESSION_ID=w.sid_a)
    call = w.launched("シェルが起動の行を受け取る", 1)
    w.until("登録されたセッションの ID とペインを返す", lambda: (result["session_id"], result["pane"], result["state"])
            == (call["sid"], call["pane"], "started"), (result, call))
    w.until("最初の発言は、指示文のパスを指す1行だけ。モデルと親としての指示が付く", lambda: call["args"][0]
            == "引き継ぎ: %s を読んで、そこに書かれた依頼を始めてください" % result["prompt_file"]
            and call["args"][1:4] == ["--session-id", call["sid"], "--append-system-prompt-file"]
            and call["args"][4].endswith(GUIDE) and call["args"][5:] == ["--model", "opus"], call)
    with open(result["prompt_file"], encoding="utf-8") as f:
        text = f.read()
    w.until("指示文はそのまま残り、先頭に引き継ぎ元が付く", lambda: text.endswith(body + "\n") and w.sid_a in text
            and "目的A" in text, text[:300])
    w.until("呼んだセッションと同じ場所で、親の印を付けずに起動する",
            lambda: call["cwd"] == str(w.a) and call["parent"] is None, call)
    w.expect("一覧に、題の付いた普通のセッションとして並ぶ。担当の枝は出ない", list=("集計の直し", "目的A"), no_list="└")
    w.until("窓は Project の tmux セッションにできる", lambda: w.homes().get(call["pane"]) == "mw-alpha")
    w.stays("ユーザは親の中に居たまま。右のペインも変わらない", lambda: w.option("@mw_borrowed") == w.pane_a
            and w.info("=%s:" % MANAGER, "pane_id") == w.pane_a and w.on() == MANAGER)
    again = w.cli(*command, body=body, CLAUDE_CODE_SESSION_ID=w.sid_a)
    w.until("同じ request-id では、二つ目を起動しない", lambda: again == result and len(w.launches()) == 1, again)

    w.keys(ctrl("j"), ctrl("k"))
    w.expect("新しいセッションに入って、直接話せる", inside=True, borrowed=call["pane"], right="CLAUDE-READY 1")
    w.keys("hi")
    w.expect("打った文字が届く", right="hi")
    w.note_file(call["sid"]).write_text("# 目的\n新しい目的\n")
    w.expect("Note の目的ができると、そちらを題にする", list="新しい目的", no_list="集計の直し")
