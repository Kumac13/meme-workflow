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
    generation INTEGER NOT NULL DEFAULT 0,           -- 実行を始めるたびと、native を止めるたびに増える。古い世代の書き込みは拒む
    failure TEXT NOT NULL DEFAULT '',
    retry_at INTEGER NOT NULL DEFAULT 0,             -- 一時的な失敗の後、この時刻までは始めない
    transferred_to TEXT REFERENCES agents, forked_from TEXT REFERENCES agents,
    selected_at INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL,
    CHECK((role='sub') = (owner_id IS NOT NULL)));
-- Master は、状態の置き場ごとに1つ
CREATE UNIQUE INDEX one_master ON agents(role) WHERE role='master' AND transferred_to IS NULL;

-- 依頼。エージェントが引き受けた仕事の単位で、エージェントの状態とは別に進む
CREATE TABLE requests(
    id TEXT PRIMARY KEY, agent_id TEXT NOT NULL REFERENCES agents, event_id TEXT NOT NULL REFERENCES events(id),
    parent_id TEXT REFERENCES requests,              -- 終わった依頼への訂正や返信から続いたときの、前の依頼
    for_request TEXT REFERENCES requests,            -- 頼んだ側の依頼。これが終わるまで、頼んだ側は待つ
    waits_on TEXT REFERENCES requests,               -- 自分で「これが終わるまで進めない」と決めた相手の依頼
    returned INTEGER NOT NULL DEFAULT 0,             -- 答えないまま終わろうとして差し戻した回数
    state TEXT NOT NULL CHECK(state IN ('accepted','working','waiting_reply','done','failed','cancelled')),
    result_event TEXT REFERENCES events(id), created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
CREATE INDEX open_requests ON requests(agent_id,state);
CREATE INDEX asked_requests ON requests(for_request);

-- 起きたこと。書き換えない。回答と訂正は、元を指す新しい行になる
CREATE TABLE events(
    seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT UNIQUE NOT NULL,
    sender TEXT NOT NULL,                            -- human / program / agent:<ID>
    origin TEXT NOT NULL, channel TEXT NOT NULL,
    from_agent TEXT REFERENCES agents, from_run TEXT REFERENCES runs,
    to_agent TEXT REFERENCES agents,                 -- 送った時点の宛先。NULL は、本人か、元の依頼を出したプログラム
    about_agent TEXT NOT NULL REFERENCES agents,     -- どのエージェントの履歴に出すか
    kind TEXT NOT NULL,
    request_id TEXT REFERENCES requests DEFERRABLE INITIALLY DEFERRED,   -- 受け取る側の依頼
    reply_to TEXT REFERENCES events(id), corrects TEXT REFERENCES events(id),
    body TEXT NOT NULL, body_ref TEXT, request_key TEXT, digest TEXT NOT NULL, created_at INTEGER NOT NULL,
    notice TEXT NOT NULL DEFAULT '',                 -- meme-flow の知らせの種類。古くなったものを、読まれる前に取り下げるために使う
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
    handled_at INTEGER, outcome TEXT,                           -- 依頼の終わり方。依頼の無いものは read
    moved_at INTEGER,                                           -- 別のエージェントへ引き継いだか、古くなって取り下げた。この行はもう使わない
    PRIMARY KEY(event_id,agent_id));
-- 有効な配送は、1つのイベントに1つ
CREATE UNIQUE INDEX one_delivery ON deliveries(event_id) WHERE moved_at IS NULL;
CREATE INDEX waiting ON deliveries(agent_id) WHERE presented_run IS NULL AND moved_at IS NULL;

-- 返事を待つ質問。request_id は聞いた側の依頼で、止まるのはその工程だけ。答える側の依頼は、イベントの request_id
CREATE TABLE questions(
    event_id TEXT PRIMARY KEY REFERENCES events(id), request_id TEXT NOT NULL REFERENCES requests,
    asker TEXT NOT NULL REFERENCES agents, answerer TEXT REFERENCES agents,      -- answerer の NULL は本人
    step TEXT NOT NULL, state TEXT NOT NULL CHECK(state IN ('open','answered','cancelled')),
    answer_event TEXT REFERENCES events(id));
CREATE INDEX open_questions ON questions(asker,state);
CREATE INDEX waiting_questions ON questions(request_id,state);

-- 本人の承認。対象・操作・版・中身のどれかが変われば効かない。1回だけ使える
CREATE TABLE approvals(
    event_id TEXT PRIMARY KEY REFERENCES events(id), -- 承認を求めたイベント
    agent_id TEXT NOT NULL REFERENCES agents, request_id TEXT REFERENCES requests,
    action TEXT NOT NULL, target TEXT NOT NULL, version TEXT NOT NULL, content TEXT NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('requested','active','refused','used','revoked')),
    answer_event TEXT REFERENCES events(id), used_by INTEGER REFERENCES tool_calls(seq));
CREATE INDEX agent_approvals ON approvals(agent_id,state);

CREATE TABLE runs(
    id TEXT PRIMARY KEY, agent_id TEXT NOT NULL REFERENCES agents, generation INTEGER NOT NULL,
    parent_run_id TEXT REFERENCES runs, manager_id TEXT NOT NULL REFERENCES managers,
    state TEXT NOT NULL CHECK(state IN ('running','finished','failed','cancelled','interrupted')),
    started_at INTEGER NOT NULL, ended_at INTEGER, observed_at INTEGER NOT NULL,    -- 動いていることを最後に確かめた時刻
    target_version TEXT NOT NULL DEFAULT '',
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
-- 会話の前に送っている指示とツール。会話が続く間は変えない
CREATE TABLE prefixes(
    agent_id TEXT PRIMARY KEY REFERENCES agents, system TEXT NOT NULL, tools TEXT NOT NULL,
    told TEXT NOT NULL);                             -- 最後に伝えた指示の部分。JSON の並び

CREATE TABLE tool_calls(
    seq INTEGER PRIMARY KEY AUTOINCREMENT, run_id TEXT NOT NULL REFERENCES runs, agent_id TEXT NOT NULL REFERENCES agents,
    message_seq INTEGER NOT NULL REFERENCES messages(seq), call_id TEXT NOT NULL,
    name TEXT NOT NULL, input TEXT NOT NULL, state TEXT NOT NULL, target TEXT NOT NULL DEFAULT '',
    target_version TEXT NOT NULL DEFAULT '', result TEXT NOT NULL DEFAULT '', started_at INTEGER, ended_at INTEGER);
CREATE INDEX calls ON tool_calls(agent_id,seq);

-- 新しい親への引き継ぎ。同じ request_key では、親を2つ作らない
CREATE TABLE handoffs(
    agent_id TEXT PRIMARY KEY REFERENCES agents,     -- 後継の親。作業場所は agents.cwd
    request_key TEXT NOT NULL UNIQUE, digest TEXT NOT NULL,
    event_id TEXT NOT NULL REFERENCES events(id),    -- 渡した依頼
    source_agent TEXT REFERENCES agents,             -- 引き継ぎ元。端末から始めたものは NULL
    unfinished TEXT NOT NULL,                        -- そのとき引き継ぎ元に残っていたもの(JSON)。受け持ちは移さない
    created_at INTEGER NOT NULL);

-- ツール呼び出しを通さない操作の結果。同じキーの再送には、依頼の状態を見ずに、これを返す
CREATE TABLE operations(
    agent_id TEXT NOT NULL REFERENCES agents, request_key TEXT NOT NULL, digest TEXT NOT NULL, result TEXT NOT NULL,
    created_at INTEGER NOT NULL, PRIMARY KEY(agent_id,request_key));

-- Master に知らせた異常。開いている間は、同じ異常で2回起動しない。解けたら閉じ、再発は新しい行になる
CREATE TABLE incidents(
    key TEXT NOT NULL, kind TEXT NOT NULL, event_id TEXT NOT NULL REFERENCES events(id), created_at INTEGER NOT NULL,
    told_at INTEGER,                                 -- Master が終えても残っていると、本人に知らせた
    closed_at INTEGER);
CREATE UNIQUE INDEX open_incident ON incidents(key) WHERE closed_at IS NULL;

CREATE TABLE managers(
    id TEXT PRIMARY KEY, pid INTEGER NOT NULL, started_at INTEGER NOT NULL, stopped_at INTEGER,
    stop_requested INTEGER NOT NULL DEFAULT 0);
CREATE TABLE cursors(reader TEXT NOT NULL, agent_id TEXT NOT NULL REFERENCES agents, seq INTEGER NOT NULL, PRIMARY KEY(reader,agent_id));
CREATE TABLE views(name TEXT PRIMARY KEY, value TEXT NOT NULL);
