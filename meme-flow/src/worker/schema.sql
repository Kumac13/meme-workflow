-- 担当。Project と、所有する親に属する。親が meme-flow の親なら、同じ ID の agents の行(role='sub')があり、その owner_id が親
CREATE TABLE IF NOT EXISTS workers(
    id TEXT PRIMARY KEY, project_id TEXT NOT NULL REFERENCES projects,
    parent_session TEXT,                             -- 親が meme-flow の外の会話のとき、その ID。分からなければ NULL
    cwd TEXT NOT NULL, provider TEXT NOT NULL,
    provider_id TEXT,                                -- 製品の側の会話の ID。続きを頼むときに使う
    model TEXT NOT NULL, mode TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS workers_project ON workers(project_id);

-- 試行。start と send のたびに1つできる
CREATE TABLE IF NOT EXISTS dispatches(
    id TEXT PRIMARY KEY, worker_id TEXT NOT NULL REFERENCES workers,
    sender TEXT NOT NULL, request_id TEXT NOT NULL,  -- 送り手と、その送り手の付けた依頼キー
    digest TEXT NOT NULL, prompt TEXT NOT NULL, title TEXT, checkout TEXT NOT NULL,
    for_event TEXT REFERENCES events(id),            -- 親の、どのイベントのための依頼か。分からなければ NULL
    for_request TEXT REFERENCES requests,            -- そのイベントが属する、親の依頼
    request TEXT REFERENCES requests,                -- この試行で進める、担当の側の依頼。親が meme-flow の外なら NULL
    state TEXT NOT NULL CHECK(state IN ('starting','running','stopping','unknown',
                                        'succeeded','waiting_input','failed','cancelled','interrupted')),
    pid INTEGER, token_hash TEXT,                    -- 見届けるプロセスと、担当が report / ask に使う資格
    report TEXT, question TEXT, result TEXT, error TEXT, exit_code INTEGER,
    request_event TEXT REFERENCES events(id), report_event TEXT REFERENCES events(id),
    question_event TEXT REFERENCES events(id), end_event TEXT REFERENCES events(id),
    stop_requested_at TEXT, ended_at TEXT,           -- 停止を頼んだときと、実際に終わったとき
    received_at TEXT,                                -- 親が wait / result で読んだ。知らせを処理したこと(deliveries.handled_at)とは別
    created_at TEXT DEFAULT CURRENT_TIMESTAMP, updated_at TEXT DEFAULT CURRENT_TIMESTAMP,
    UNIQUE(sender,request_id));
CREATE INDEX IF NOT EXISTS dispatches_state ON dispatches(state);
CREATE INDEX IF NOT EXISTS dispatches_request ON dispatches(request);
-- 同じ担当の試行は、同時に1つだけ
CREATE UNIQUE INDEX IF NOT EXISTS dispatches_active ON dispatches(worker_id)
    WHERE state IN ('starting','running','stopping','unknown');

-- 予約と一緒に作り、プロセスの起動を試す前に attempted_at を記録する。旧版の試行には行が無い。
CREATE TABLE IF NOT EXISTS dispatch_launches(
    dispatch_id TEXT PRIMARY KEY REFERENCES dispatches, attempted_at TEXT);

-- 試行に関連する Task。edit では、始める前に Task を確かめた照合も、予約と同時に残す
CREATE TABLE IF NOT EXISTS dispatch_tasks(
    dispatch_id TEXT NOT NULL REFERENCES dispatches, task INTEGER NOT NULL,
    issuer TEXT,                                     -- 照合が属する親のセッション。照合が無ければ NULL
    state_before TEXT, read_at INTEGER, version TEXT,-- 始める前の状態、読んだ時刻(ミリ秒)、そのときの Task の版
    used_at INTEGER,                                 -- 照合を初めて使った時刻。続きで使い回しても変えない。これより前に読んだものを、別の送り手は使えない
    PRIMARY KEY(dispatch_id,task));
CREATE INDEX IF NOT EXISTS task_checks ON dispatch_tasks(task,used_at);

-- Task を読む前に、その親のセッションに発行する。最初に受け付けた照合の時刻を残す。
CREATE TABLE IF NOT EXISTS task_start_tickets(
    ticket TEXT PRIMARY KEY, task INTEGER NOT NULL, issuer TEXT NOT NULL,
    issued_at INTEGER NOT NULL, read_at INTEGER);
CREATE INDEX IF NOT EXISTS task_start_readings ON task_start_tickets(task,issuer,read_at);

-- 親が Task の done を最後に確認した時刻(ミリ秒)。以前の照合は、別の親も使えない。
CREATE TABLE IF NOT EXISTS task_completions(task INTEGER PRIMARY KEY, observed_at INTEGER NOT NULL);

CREATE TABLE IF NOT EXISTS artifacts(
    dispatch_id TEXT NOT NULL REFERENCES dispatches, ref TEXT NOT NULL, version TEXT);

-- meme-flow の親が、編集する担当のために作った worktree。ほかで作られたものは入れず、片付けもしない
CREATE TABLE IF NOT EXISTS worktrees(
    id TEXT PRIMARY KEY,
    agent_id TEXT NOT NULL REFERENCES agents, request_id TEXT REFERENCES requests,  -- 作った親と、その依頼。依頼の無い仕事なら NULL
    path TEXT NOT NULL UNIQUE, main TEXT NOT NULL,   -- 場所と、本体の checkout
    branch TEXT NOT NULL,                            -- 出しているブランチ(refs/heads/…)。無ければ空
    head TEXT NOT NULL,                              -- 作り始めた commit。片付けた後は、そのときの commit
    state TEXT NOT NULL CHECK(state IN ('making','ready','saving','saved')),
    tries INTEGER NOT NULL DEFAULT 0, retry_at INTEGER NOT NULL DEFAULT 0, note TEXT NOT NULL DEFAULT '',  -- 片付けか復元に失敗した回数と、次にやり直す時刻と、理由
    UNIQUE(request_id,main));

-- worker wait --include-events で返した位置。同じ知らせで何度も返らないため。配送の記録は変えない
CREATE TABLE IF NOT EXISTS worker_waits(agent_id TEXT PRIMARY KEY REFERENCES agents, seq INTEGER NOT NULL);
