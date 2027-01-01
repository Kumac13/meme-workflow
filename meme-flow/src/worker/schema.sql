-- 話題と、その記録。列は現行(meme-workflow)と同じ。Task の照合はここから読む
CREATE TABLE IF NOT EXISTS contexts(
    id TEXT PRIMARY KEY, project_id TEXT NOT NULL REFERENCES projects,
    title TEXT NOT NULL, task INTEGER, ack INTEGER NOT NULL DEFAULT 0,
    created_at TEXT DEFAULT CURRENT_TIMESTAMP, updated_at TEXT DEFAULT CURRENT_TIMESTAMP);
CREATE TABLE IF NOT EXISTS entries(
    seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT UNIQUE NOT NULL,
    context_id TEXT NOT NULL REFERENCES contexts, author TEXT, speaker TEXT,
    kind TEXT NOT NULL, body TEXT NOT NULL, source TEXT, version TEXT,
    supersedes TEXT REFERENCES entries(id), created_at TEXT DEFAULT CURRENT_TIMESTAMP);
CREATE INDEX IF NOT EXISTS entries_history ON entries(context_id,seq);
CREATE INDEX IF NOT EXISTS entries_corrections ON entries(supersedes);

-- 担当。meme-flow の親が持つ担当には、同じ ID の agents の行(role='sub')もある
CREATE TABLE IF NOT EXISTS workers(
    id TEXT PRIMARY KEY, context_id TEXT NOT NULL REFERENCES contexts, project_id TEXT NOT NULL REFERENCES projects,
    cwd TEXT NOT NULL, provider TEXT NOT NULL,
    provider_id TEXT,                                -- 製品の側の会話の ID。続きを頼むときに使う
    model TEXT NOT NULL, mode TEXT NOT NULL);

-- 試行。start と send のたびに1つできる
CREATE TABLE IF NOT EXISTS dispatches(
    id TEXT PRIMARY KEY, worker_id TEXT NOT NULL REFERENCES workers, context_id TEXT NOT NULL REFERENCES contexts,
    request_id TEXT NOT NULL, digest TEXT NOT NULL, prompt TEXT NOT NULL, title TEXT,
    history_seq INTEGER NOT NULL,                    -- 始めたときの entries の位置。Task の照合の使い回しを断るため
    checkout TEXT NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('starting','running','stopping','unknown',
                                        'succeeded','waiting_input','failed','cancelled','interrupted')),
    pid INTEGER, token_hash TEXT,                    -- 見届けるプロセスと、担当が report / ask に使う資格
    report TEXT, question TEXT, result TEXT, error TEXT, exit_code INTEGER,
    parent_session TEXT,                             -- 起動を頼んだ親。meme-flow の外の会話の ID でもよい
    parent_agent TEXT REFERENCES agents,             -- その親が meme-flow の親なら、知らせの宛先
    request_event TEXT REFERENCES events(id), report_event TEXT REFERENCES events(id),
    question_event TEXT REFERENCES events(id), end_event TEXT REFERENCES events(id),
    stop_requested_at TEXT, ended_at TEXT,           -- 停止を頼んだときと、実際に終わったとき
    received_at TEXT,                                -- 親が wait / result で読んだ。知らせを処理したこと(deliveries.handled_at)とは別
    created_at TEXT DEFAULT CURRENT_TIMESTAMP, updated_at TEXT DEFAULT CURRENT_TIMESTAMP,
    UNIQUE(context_id,request_id));
CREATE INDEX IF NOT EXISTS dispatches_state ON dispatches(state);
-- 同じ担当の試行は、同時に1つだけ
CREATE UNIQUE INDEX IF NOT EXISTS dispatches_active ON dispatches(worker_id)
    WHERE state IN ('starting','running','stopping','unknown');
CREATE TABLE IF NOT EXISTS artifacts(
    dispatch_id TEXT NOT NULL REFERENCES dispatches, ref TEXT NOT NULL, version TEXT);

-- worker wait --include-events で返した位置。同じ知らせで何度も返らないため。配送の記録は変えない
CREATE TABLE IF NOT EXISTS worker_waits(agent_id TEXT PRIMARY KEY REFERENCES agents, seq INTEGER NOT NULL);
