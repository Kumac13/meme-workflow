-- 製品の CLI(Claude Code、Codex)で動く親。エージェントの ID と、製品の会話・ペイン・プロセスとの対応を持つ
CREATE TABLE IF NOT EXISTS external_sessions(
    agent_id TEXT PRIMARY KEY REFERENCES agents,
    provider TEXT NOT NULL CHECK(provider IN ('claude','codex')),
    conversation_id TEXT,                            -- 製品の会話の ID。Codex では、起動した後に分かる
    socket TEXT NOT NULL DEFAULT '', pane TEXT,      -- tmux サーバーと、その中のペイン
    pid INTEGER, pid_started TEXT NOT NULL DEFAULT '',   -- ペインの最初のプロセス。番号は使い回されるので、始まった時刻も持つ
    launch TEXT,                                     -- 起動を引き受けた印。起動が済むと NULL に戻り、run_id になる
    run_id TEXT REFERENCES runs,                     -- 最後の起動。1回の起動が1つの実行で、開いている間だけ、この親として書ける
    launched_at INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL, exit_status INTEGER, observed_at INTEGER NOT NULL DEFAULT 0,   -- 最後に見た状態
    UNIQUE(provider,conversation_id));

-- 製品の中の親がした操作。同じキーの再送には、前の結果(event_id)を返す
CREATE TABLE IF NOT EXISTS external_actions(
    agent_id TEXT NOT NULL REFERENCES agents, key TEXT NOT NULL, digest TEXT NOT NULL,
    event_id TEXT NOT NULL REFERENCES events(id), PRIMARY KEY(agent_id,key));
