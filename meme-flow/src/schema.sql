CREATE TABLE projects(
    id TEXT PRIMARY KEY, name TEXT NOT NULL, root TEXT UNIQUE NOT NULL);

-- エージェント。ID はプロセスや製品の会話 ID から独立している
CREATE TABLE agents(
    id TEXT PRIMARY KEY, project_id TEXT NOT NULL REFERENCES projects,
    role TEXT NOT NULL CHECK(role IN ('master','parent','sub')),
    owner_id TEXT REFERENCES agents,
    title TEXT NOT NULL DEFAULT '', runner TEXT NOT NULL, model TEXT NOT NULL, cwd TEXT NOT NULL,
    permissions TEXT NOT NULL,                       -- JSON の並び
    state TEXT NOT NULL CHECK(state IN ('stopped','runnable','running','idle','failed','unknown')),
    state_since INTEGER NOT NULL,
    generation INTEGER NOT NULL DEFAULT 0,           -- 実行を始めるたびに増える。古い世代の書き込みは拒む
    failure TEXT NOT NULL DEFAULT '',
    transferred_to TEXT REFERENCES agents, forked_from TEXT REFERENCES agents,
    selected_at INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL,
    CHECK((role='sub') = (owner_id IS NOT NULL)));

-- 依頼。エージェントが引き受けた仕事の単位で、エージェントの状態とは別に進む
CREATE TABLE requests(
    id TEXT PRIMARY KEY, agent_id TEXT NOT NULL REFERENCES agents, event_id TEXT NOT NULL REFERENCES events(id),
    parent_id TEXT REFERENCES requests,
    state TEXT NOT NULL CHECK(state IN ('accepted','working','waiting_reply','done','failed','cancelled')),
    result_event TEXT REFERENCES events(id), created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
CREATE INDEX open_requests ON requests(agent_id,state);

-- 起きたこと。書き換えない。回答と訂正は、元を指す新しい行になる
CREATE TABLE events(
    seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT UNIQUE NOT NULL,
    sender TEXT NOT NULL,                            -- human / program / agent:<ID>
    origin TEXT NOT NULL, channel TEXT NOT NULL,
    from_agent TEXT REFERENCES agents, from_run TEXT REFERENCES runs,
    to_agent TEXT REFERENCES agents,                 -- NULL は、本人か、元の依頼を出したプログラム
    about_agent TEXT NOT NULL REFERENCES agents,     -- どのエージェントの履歴に出すか
    kind TEXT NOT NULL, request_id TEXT REFERENCES requests DEFERRABLE INITIALLY DEFERRED,
    reply_to TEXT REFERENCES events(id), corrects TEXT REFERENCES events(id),
    body TEXT NOT NULL, body_ref TEXT, request_key TEXT, digest TEXT NOT NULL, created_at INTEGER NOT NULL,
    UNIQUE(sender,request_key));
CREATE INDEX history ON events(about_agent,seq);
CREATE TABLE event_tasks(event_id TEXT NOT NULL REFERENCES events(id), task INTEGER NOT NULL, PRIMARY KEY(event_id,task));

-- 宛先ごとの配送。本人が見た位置(cursors)とも、依頼の完了(requests)とも別
CREATE TABLE deliveries(
    event_id TEXT NOT NULL REFERENCES events(id), agent_id TEXT NOT NULL REFERENCES agents,
    original_agent TEXT NOT NULL REFERENCES agents,  -- 引き継ぎの前の宛先
    stored_at INTEGER NOT NULL, scheduled_at INTEGER,
    presented_run TEXT REFERENCES runs, presented_at INTEGER,   -- 入力に入れた
    received_at INTEGER,                                        -- それを読んだモデルの答えが返った
    handled_at INTEGER, outcome TEXT, PRIMARY KEY(event_id,agent_id));
CREATE INDEX waiting ON deliveries(agent_id) WHERE presented_run IS NULL;

-- 返事を待つ質問。止まるのは request の、この工程だけ
CREATE TABLE questions(
    event_id TEXT PRIMARY KEY REFERENCES events(id), request_id TEXT NOT NULL REFERENCES requests,
    asker TEXT NOT NULL REFERENCES agents, answerer TEXT REFERENCES agents,
    step TEXT NOT NULL, state TEXT NOT NULL CHECK(state IN ('open','answered','cancelled')),
    answer_event TEXT REFERENCES events(id));
CREATE INDEX open_questions ON questions(asker,state);

-- 本人の承認。対象・操作・版のどれかが変われば効かない
CREATE TABLE approvals(
    event_id TEXT PRIMARY KEY REFERENCES events(id), agent_id TEXT NOT NULL REFERENCES agents,
    action TEXT NOT NULL, target TEXT NOT NULL, version TEXT NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('active','used','revoked')));

CREATE TABLE runs(
    id TEXT PRIMARY KEY, agent_id TEXT NOT NULL REFERENCES agents, generation INTEGER NOT NULL,
    parent_run_id TEXT REFERENCES runs, manager_id TEXT NOT NULL REFERENCES managers,
    state TEXT NOT NULL CHECK(state IN ('running','finished','failed','cancelled','interrupted')),
    started_at INTEGER NOT NULL, ended_at INTEGER, target_version TEXT NOT NULL DEFAULT '',
    result_event TEXT REFERENCES events(id), error TEXT NOT NULL DEFAULT '',
    partial TEXT NOT NULL DEFAULT '',                -- いま受け取っている途中の文
    input_tokens INTEGER NOT NULL DEFAULT 0, output_tokens INTEGER NOT NULL DEFAULT 0,
    UNIQUE(agent_id,generation));

-- モデルとの会話。events は、その入力に入れたイベントの ID
CREATE TABLE messages(
    seq INTEGER PRIMARY KEY AUTOINCREMENT, agent_id TEXT NOT NULL REFERENCES agents, run_id TEXT NOT NULL REFERENCES runs,
    role TEXT NOT NULL CHECK(role IN ('user','assistant')), blocks TEXT NOT NULL, events TEXT NOT NULL DEFAULT '[]',
    created_at INTEGER NOT NULL);
CREATE INDEX conversation ON messages(agent_id,seq);

CREATE TABLE tool_calls(
    seq INTEGER PRIMARY KEY AUTOINCREMENT, run_id TEXT NOT NULL REFERENCES runs, agent_id TEXT NOT NULL REFERENCES agents,
    message_seq INTEGER NOT NULL REFERENCES messages(seq), call_id TEXT NOT NULL,
    name TEXT NOT NULL, input TEXT NOT NULL, state TEXT NOT NULL, target TEXT NOT NULL DEFAULT '',
    target_version TEXT NOT NULL DEFAULT '', result TEXT NOT NULL DEFAULT '', started_at INTEGER, ended_at INTEGER);
CREATE INDEX calls ON tool_calls(agent_id,seq);

CREATE TABLE managers(
    id TEXT PRIMARY KEY, pid INTEGER NOT NULL, started_at INTEGER NOT NULL, stopped_at INTEGER,
    stop_requested INTEGER NOT NULL DEFAULT 0);
CREATE TABLE cursors(reader TEXT NOT NULL, agent_id TEXT NOT NULL REFERENCES agents, seq INTEGER NOT NULL, PRIMARY KEY(reader,agent_id));
CREATE TABLE views(name TEXT PRIMARY KEY, value TEXT NOT NULL);
