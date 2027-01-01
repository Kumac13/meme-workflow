-- 製品の親に新着を渡して動かすための記録。1つの親に1行で、run_id が替われば最初から数え直す
CREATE TABLE IF NOT EXISTS external_push(
    agent_id TEXT PRIMARY KEY REFERENCES agents,
    run_id TEXT NOT NULL REFERENCES runs,            -- この起動で hook が動いた。動いたことの無い起動には、知らせを送らない
    continued INTEGER NOT NULL DEFAULT 0,            -- 終わる直前に、続けて引き止めた回数
    wake_id TEXT, sent_at INTEGER,                   -- 最後に送った知らせ
    arrived_at INTEGER,                              -- それで始まった発言が、いま動いている
    attempts INTEGER NOT NULL DEFAULT 0,             -- 届いたと確かめられないまま送った回数
    told INTEGER NOT NULL DEFAULT 0);                -- 届かないことを、本人に知らせた
-- 次の hook が動いただけでは、受領にしないもの。hook が途中までしか見せていないか、`events` で出したもの(すぐ後の hook は、モデルが読む前に動く)か、
-- Codex のツールの後の hook が見せたもの
CREATE TABLE IF NOT EXISTS external_unproven(
    event_id TEXT NOT NULL REFERENCES events(id), agent_id TEXT NOT NULL REFERENCES agents,
    whole INTEGER NOT NULL,                          -- 0: 途中まで。ack と返信でも受領にしない。1: `events` で全文。2: Codex のツールの後の hook で全文。ターンが終われば受領になる
    PRIMARY KEY(event_id,agent_id));
