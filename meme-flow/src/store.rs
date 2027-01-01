//! 記録と状態遷移。画面・CLI・Runtime は、ここの操作だけを使って DB を変える。

use std::fs::{self, DirBuilder, OpenOptions};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, named_params, params};
use serde::Serialize;
use serde_json::{Value, json};

use crate::config::{Paths, Project};
use crate::types::*;

pub mod worker;

const VERSION: i64 = 1;
/// "mflw"。ほかのプログラムの DB を開かない
const APPLICATION: i64 = 0x6d66_6c77;

pub struct Store {
    db: Connection,
}

#[derive(Debug, Clone, Serialize)]
pub struct Agent {
    pub id: String,
    pub project_id: String,
    pub project: String,
    pub role: Role,
    pub owner_id: Option<String>,
    pub title: String,
    pub runner: String,
    pub model: String,
    pub cwd: String,
    pub permissions: Vec<String>,
    pub state: AgentState,
    pub state_since: i64,
    pub generation: i64,
    pub failure: String,
    pub open_questions: i64,
    pub unread: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Event {
    pub seq: i64,
    pub id: String,
    pub kind: EventKind,
    pub origin: Origin,
    pub channel: Channel,
    pub from_agent: Option<String>,
    pub to_agent: Option<String>,
    pub request_id: Option<String>,
    pub reply_to: Option<String>,
    pub corrects: Option<String>,
    pub body: String,
    pub created_at: i64,
    pub tasks: Vec<i64>,
    pub delivery: Option<Delivery>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Delivery {
    pub stored_at: i64,
    pub scheduled_at: Option<i64>,
    pub presented_run: Option<String>,
    pub presented_at: Option<i64>,
    pub received_at: Option<i64>,
    pub handled_at: Option<i64>,
    pub outcome: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Request {
    pub id: String,
    pub event_id: String,
    pub state: RequestState,
    pub body: String,
    pub result_event: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct Question {
    pub event_id: String,
    pub request_id: String,
    pub step: String,
    pub body: String,
}

/// エージェントへ送るもの。
#[derive(Debug, Clone, Default)]
pub struct Send {
    pub to: String,
    /// 同じ送り手の同じキーは、1回だけ受け付ける
    pub key: String,
    pub text: String,
    pub corrects: Option<String>,
    pub tasks: Vec<i64>,
}

/// 受け付けた結果。
#[derive(Debug, Clone, Serialize)]
pub struct Sent {
    pub event: Event,
    /// 前に受け付けた同じ内容だった
    pub duplicate: bool,
    /// 宛先がエージェントのとき、いつその入力になるか
    pub applies: Option<Applies>,
}

/// 実行の権利。generation が合う間だけ、この実行として書ける。
#[derive(Debug, Clone)]
pub struct Claim {
    pub run: String,
    pub agent: Agent,
}

/// 実行する前に記録した、モデルのツール呼び出し。
#[derive(Debug, Clone)]
pub struct Call {
    pub seq: i64,
    pub id: String,
    pub name: String,
    pub input: Value,
}

pub enum Finish {
    /// 休止に移った
    Idle,
    /// 確定の前に新しい入力が届いていた。続けて処理する
    MoreInput,
}

const AGENT: &str = "SELECT a.*, p.name AS project,
    (SELECT count(*) FROM questions q WHERE q.asker=a.id AND q.state='open') AS open_questions,
    (SELECT count(*) FROM events e WHERE e.about_agent=a.id AND e.to_agent IS NULL
        AND e.seq > coalesce((SELECT seq FROM cursors WHERE reader='human' AND agent_id=a.id),0)) AS unread
    FROM agents a JOIN projects p ON a.project_id=p.id";

fn agent_row(r: &Row) -> rusqlite::Result<Agent> {
    let permissions: String = r.get("permissions")?;
    Ok(Agent {
        id: r.get("id")?,
        project_id: r.get("project_id")?,
        project: r.get("project")?,
        role: r.get("role")?,
        owner_id: r.get("owner_id")?,
        title: r.get("title")?,
        runner: r.get("runner")?,
        model: r.get("model")?,
        cwd: r.get("cwd")?,
        permissions: serde_json::from_str(&permissions).unwrap_or_default(),
        state: r.get("state")?,
        state_since: r.get("state_since")?,
        generation: r.get("generation")?,
        failure: r.get("failure")?,
        open_questions: r.get("open_questions")?,
        unread: r.get("unread")?,
    })
}

const EVENT: &str = "SELECT e.*, d.stored_at, d.scheduled_at, d.presented_run, d.presented_at, d.received_at, d.handled_at, d.outcome,
    (SELECT json_group_array(task) FROM event_tasks t WHERE t.event_id=e.id) AS tasks
    FROM events e LEFT JOIN deliveries d ON d.event_id=e.id";

fn event_row(r: &Row) -> rusqlite::Result<Event> {
    let tasks: String = r.get("tasks")?;
    let delivery = match r.get::<_, Option<i64>>("stored_at")? {
        None => None,
        Some(stored_at) => Some(Delivery {
            stored_at,
            scheduled_at: r.get("scheduled_at")?,
            presented_run: r.get("presented_run")?,
            presented_at: r.get("presented_at")?,
            received_at: r.get("received_at")?,
            handled_at: r.get("handled_at")?,
            outcome: r.get("outcome")?,
        }),
    };
    Ok(Event {
        seq: r.get("seq")?,
        id: r.get("id")?,
        kind: r.get("kind")?,
        origin: r.get("origin")?,
        channel: r.get("channel")?,
        from_agent: r.get("from_agent")?,
        to_agent: r.get("to_agent")?,
        request_id: r.get("request_id")?,
        reply_to: r.get("reply_to")?,
        corrects: r.get("corrects")?,
        body: r.get("body")?,
        created_at: r.get("created_at")?,
        tasks: serde_json::from_str(&tasks).unwrap_or_default(),
        delivery,
    })
}

/// 新しいイベントの中身。to が None のものは、本人(か、元の依頼を出したプログラム)に向けたもの。
struct Draft<'a> {
    from: &'a Principal,
    run: Option<&'a str>,
    channel: Channel,
    to: Option<&'a str>,
    about: &'a str,
    kind: EventKind,
    request: Option<&'a str>,
    reply_to: Option<&'a str>,
    corrects: Option<&'a str>,
    body: &'a str,
    key: Option<&'a str>,
    digest: &'a str,
}

impl Store {
    pub fn open(paths: &Paths) -> Result<Store> {
        DirBuilder::new().recursive(true).mode(0o700).create(&paths.state)?;
        let path = paths.db();
        // SQLite が作る -wal と -shm は、この権限を引き継ぐ
        OpenOptions::new().create(true).append(true).mode(0o600).open(&path)?;
        let mut db = Connection::open(&path)?;
        db.busy_timeout(Duration::from_secs(10))?;
        db.pragma_update(None, "foreign_keys", true)?;
        let version = |db: &Connection| db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0));
        if version(&db)? == 0 {
            db.pragma_update(None, "journal_mode", "wal")?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            if version(&tx)? == 0 {
                tx.execute_batch(include_str!("schema.sql"))?;
                tx.pragma_update(None, "application_id", APPLICATION)?;
                tx.pragma_update(None, "user_version", VERSION)?;
            }
            tx.commit()?;
        }
        if db.pragma_query_value(None, "application_id", |r| r.get::<_, i64>(0))? != APPLICATION {
            return Err(Error::new("unsupported", "This is not a meme-flow database"));
        }
        if version(&db)? > VERSION {
            return Err(Error::new("unsupported", "State was written by a newer meme-flow"));
        }
        db.execute_batch(include_str!("worker/schema.sql"))?;
        Ok(Store { db })
    }

    fn tx(&mut self) -> Result<Transaction<'_>> {
        Ok(self.db.transaction_with_behavior(TransactionBehavior::Immediate)?)
    }

    // ---------- Project とエージェント ----------

    /// Project の ID。登録が無ければ作る。名前が変わっていれば直す。
    pub fn project_id(&mut self, project: &Project) -> Result<String> {
        let root = project.root.to_string_lossy();
        let found: Option<(String, String)> =
            self.db.query_row("SELECT id,name FROM projects WHERE root=?", [&root], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        if let Some((id, name)) = found
            && name == project.name
        {
            return Ok(id);
        }
        Ok(self.db.query_row(
            "INSERT INTO projects(id,name,root) VALUES(?,?,?) ON CONFLICT(root) DO UPDATE SET name=excluded.name RETURNING id",
            params![new_id(), project.name, root],
            |r| r.get(0),
        )?)
    }

    /// 親を作る。最初の入力が届くまで休止している。
    pub fn create_parent(&mut self, by: &Principal, project: &Project, model: &str, cwd: &Path, permissions: &[&str]) -> Result<Agent> {
        not_agent(by)?;
        let (project_id, id, now) = (self.project_id(project)?, new_id(), now_ms());
        self.db.execute(
            "INSERT INTO agents(id,project_id,role,runner,model,cwd,permissions,state,state_since,selected_at,created_at)
             VALUES(?,?,'parent','native',?,?,?,'idle',?,?,?)",
            params![id, project_id, model, cwd.to_string_lossy(), json!(permissions).to_string(), now, now, now],
        )?;
        self.agent(&id)
    }

    /// Project で最後に選んだ親。止めたものは含めない。
    pub fn last_parent(&mut self, project: &Project) -> Result<Option<Agent>> {
        let id = self.project_id(project)?;
        let sql = format!("{AGENT} WHERE a.project_id=? AND a.role='parent' AND a.state<>'stopped' ORDER BY a.selected_at DESC,a.rowid DESC LIMIT 1");
        Ok(self.db.query_row(&sql, [id], agent_row).optional()?)
    }

    pub fn select(&mut self, agent: &str) -> Result<()> {
        self.db.execute("UPDATE agents SET selected_at=? WHERE id=?", params![now_ms(), agent])?;
        Ok(())
    }

    pub fn agent(&self, id: &str) -> Result<Agent> {
        self.db.query_row(&format!("{AGENT} WHERE a.id=?"), [id], agent_row).optional()?.ok_or_else(|| Error::not_found("Unknown agent"))
    }

    pub fn agents(&self) -> Result<Vec<Agent>> {
        let mut query = self.db.prepare_cached(&format!("{AGENT} ORDER BY a.created_at,a.rowid"))?;
        Ok(query.query_map([], agent_row)?.collect::<rusqlite::Result<_>>()?)
    }

    /// 手動で止める。実行中なら、その実行の権利も無くなる。
    pub fn stop(&mut self, by: &Principal, id: &str) -> Result<Agent> {
        not_agent(by)?;
        let now = now_ms();
        let tx = self.tx()?;
        exists(&tx, id)?;
        tx.execute("UPDATE runs SET state='cancelled',ended_at=?,partial='' WHERE agent_id=? AND state='running'", params![now, id])?;
        set_state(&tx, id, AgentState::Stopped, "", now)?;
        tx.commit()?;
        self.agent(id)
    }

    /// 止めたものか、失敗したものを、続きから動けるようにする。残りが無ければ休止になる。
    pub fn resume(&mut self, by: &Principal, id: &str) -> Result<Agent> {
        not_agent(by)?;
        let now = now_ms();
        let tx = self.tx()?;
        let state = exists(&tx, id)?;
        if !matches!(state, AgentState::Stopped | AgentState::Failed | AgentState::Unknown) {
            return Err(Error::conflict(format!("Agent is {state}. Only stopped, failed or unknown agents can be resumed")));
        }
        let next = if unfinished(&tx, id)? { AgentState::Runnable } else { AgentState::Idle };
        tx.execute("UPDATE deliveries SET scheduled_at=? WHERE agent_id=? AND scheduled_at IS NULL", params![now, id])?;
        set_state(&tx, id, next, "", now)?;
        tx.commit()?;
        self.agent(id)
    }

    // ---------- イベント ----------

    /// 依頼か訂正を送る。保存と実行の予約は、1つのトランザクションで行う。
    pub fn send(&mut self, by: &Principal, channel: Channel, send: &Send) -> Result<Sent> {
        let digest = digest(json!([send.to, send.corrects, send.tasks, send.text]).to_string().as_bytes());
        check_text(&send.key, &send.text)?;
        if send.tasks.iter().any(|t| *t < 1) {
            return Err(Error::invalid("Expected positive task numbers"));
        }
        let tx = self.tx()?;
        if let Some(sent) = accepted(&tx, by, &send.key, &digest)? {
            return Ok(sent);
        }
        exists(&tx, &send.to)?;
        let now = now_ms();
        let mut draft = Draft {
            from: by,
            run: None,
            channel,
            to: Some(&send.to),
            about: &send.to,
            kind: EventKind::Request,
            request: None,
            reply_to: None,
            corrects: None,
            body: &send.text,
            key: Some(&send.key),
            digest: &digest,
        };
        let (request, previous);
        if let Some(corrects) = &send.corrects {
            let original = event(&tx, corrects)?;
            if original.to_agent.as_deref() != Some(&send.to) {
                return Err(Error::invalid("Correction must refer to an event sent to the same agent"));
            }
            if by.origin() != original.origin || original.from_agent.as_deref() != agent_id(by) {
                return Err(Error::forbidden("Only the sender can correct an event"));
            }
            draft.kind = EventKind::Correction;
            draft.corrects = Some(corrects);
            previous = original.request_id;
        } else {
            previous = None;
        }
        // 訂正は、元の依頼に結ぶ。元の依頼が終わっていれば、それに続く新しい依頼にする
        let open = match &previous {
            Some(id) => !tx.query_row("SELECT state FROM requests WHERE id=?", [id], |r| r.get::<_, RequestState>(0))?.finished(),
            None => false,
        };
        request = if open { previous.clone().unwrap_or_default() } else { new_id() };
        draft.request = Some(&request);
        let id = insert(&tx, &draft, now)?;
        if !open {
            tx.execute(
                "INSERT INTO requests(id,agent_id,event_id,parent_id,state,created_at,updated_at) VALUES(?,?,?,?,'accepted',?,?)",
                params![request, send.to, id, previous, now, now],
            )?;
        }
        for task in &send.tasks {
            tx.execute("INSERT OR IGNORE INTO event_tasks VALUES(?,?)", params![id, task])?;
        }
        tx.execute("UPDATE agents SET title=? WHERE id=? AND title=''", params![headline(&send.text), send.to])?;
        let applies = deliver(&tx, &id, &send.to, now)?;
        let event = event(&tx, &id)?;
        tx.commit()?;
        Ok(Sent { event, duplicate: false, applies: Some(applies) })
    }

    /// 届いたものに返事をする。質問への返事なら、待っていた工程を再開できるようにする。
    pub fn reply(&mut self, by: &Principal, channel: Channel, to_event: &str, key: &str, text: &str) -> Result<Sent> {
        let digest = digest(json!(["reply", to_event, text]).to_string().as_bytes());
        check_text(key, text)?;
        let tx = self.tx()?;
        if let Some(sent) = accepted(&tx, by, key, &digest)? {
            return Ok(sent);
        }
        let original = event(&tx, to_event)?;
        // 返事ができるのは、その宛先だけ。本人宛ての質問に、プログラムは答えられない
        match (&original.to_agent, by) {
            (None, Principal::Human) => {}
            (Some(to), Principal::Agent { id }) if to == id => {}
            (None, _) => return Err(Error::forbidden("Only the user can answer this. Use the TUI, or run this in a terminal")),
            _ => return Err(Error::forbidden("Only the agent that received this can reply to it")),
        }
        let question: Option<String> = tx.query_row("SELECT state FROM questions WHERE event_id=?", [to_event], |r| r.get(0)).optional()?;
        if let Some(state) = question.as_deref().filter(|s| *s != "open") {
            return Err(Error::conflict(format!("This question is already {state}")));
        }
        let now = now_ms();
        let about = original.from_agent.as_deref().or(original.to_agent.as_deref()).unwrap_or_default();
        let draft = Draft {
            from: by,
            run: None,
            channel,
            to: original.from_agent.as_deref(),
            about,
            kind: EventKind::Reply,
            request: original.request_id.as_deref(),
            reply_to: Some(to_event),
            corrects: None,
            body: text,
            key: Some(key),
            digest: &digest,
        };
        let id = insert(&tx, &draft, now)?;
        if question.is_some() {
            tx.execute("UPDATE questions SET state='answered',answer_event=? WHERE event_id=?", params![id, to_event])?;
            // ほかに待っている質問が無ければ、依頼は処理中に戻る
            tx.execute(
                "UPDATE requests SET state='working',updated_at=?1 WHERE state='waiting_reply'
                 AND id=(SELECT request_id FROM questions WHERE event_id=?2)
                 AND NOT EXISTS(SELECT 1 FROM questions q WHERE q.request_id=requests.id AND q.state='open')",
                params![now, to_event],
            )?;
        }
        if let Some(me) = agent_id(by) {
            tx.execute(
                "UPDATE requests SET state='done',result_event=?,updated_at=? WHERE event_id=? AND agent_id=? AND state IN ('accepted','working')",
                params![id, now, to_event, me],
            )?;
        }
        let applies = match &original.from_agent {
            Some(agent) => Some(deliver(&tx, &id, agent, now)?),
            None => None,
        };
        let event = event(&tx, &id)?;
        tx.commit()?;
        Ok(Sent { event, duplicate: false, applies })
    }

    pub fn event(&self, id: &str) -> Result<Event> {
        event(&self.db, id)
    }

    /// そのエージェントが受け取ったものと、出したもの。
    pub fn events(&self, agent: &str, after: i64) -> Result<Vec<Event>> {
        exists(&self.db, agent)?;
        let mut query = self.db.prepare_cached(&format!("{EVENT} WHERE (e.about_agent=?1 OR e.to_agent=?1 OR e.from_agent=?1) AND e.seq>?2 ORDER BY e.seq"))?;
        Ok(query.query_map(params![agent, after], event_row)?.collect::<rusqlite::Result<_>>()?)
    }

    /// 読んだ位置。読み手ごとに持つ。エージェントに提示した位置とも、依頼の完了とも別。
    pub fn cursor(&self, reader: &Principal, agent: &str) -> Result<i64> {
        let found = self.db.query_row("SELECT seq FROM cursors WHERE reader=? AND agent_id=?", params![reader.key(), agent], |r| r.get(0)).optional()?;
        Ok(found.unwrap_or(0))
    }

    pub fn ack(&mut self, reader: &Principal, agent: &str, through: i64) -> Result<i64> {
        exists(&self.db, agent)?;
        self.db.execute(
            "INSERT INTO cursors(reader,agent_id,seq) VALUES(?1,?2,
                coalesce((SELECT max(seq) FROM events WHERE (about_agent=?2 OR to_agent=?2 OR from_agent=?2) AND seq<=?3),0))
             ON CONFLICT(reader,agent_id) DO UPDATE SET seq=max(seq,excluded.seq)",
            params![reader.key(), agent, through],
        )?;
        self.cursor(reader, agent)
    }

    pub fn requests(&self, agent: &str) -> Result<Vec<Request>> {
        let mut query = self.db.prepare_cached("SELECT r.*, e.body FROM requests r JOIN events e ON r.event_id=e.id WHERE r.agent_id=? ORDER BY e.seq")?;
        let row = |r: &Row| {
            Ok(Request {
                id: r.get("id")?,
                event_id: r.get("event_id")?,
                state: r.get("state")?,
                body: r.get("body")?,
                result_event: r.get("result_event")?,
                created_at: r.get("created_at")?,
                updated_at: r.get("updated_at")?,
            })
        };
        Ok(query.query_map([agent], row)?.collect::<rusqlite::Result<_>>()?)
    }

    /// 本人の返事を待っている質問。
    pub fn open_questions(&self, agent: &str) -> Result<Vec<Question>> {
        let mut query = self.db.prepare_cached(
            "SELECT q.event_id,q.request_id,q.step,e.body FROM questions q JOIN events e ON q.event_id=e.id
             WHERE q.asker=? AND q.answerer IS NULL AND q.state='open' ORDER BY e.seq",
        )?;
        let row = |r: &Row| Ok(Question { event_id: r.get(0)?, request_id: r.get(1)?, step: r.get(2)?, body: r.get(3)? });
        Ok(query.query_map([agent], row)?.collect::<rusqlite::Result<_>>()?)
    }

    // ---------- 実行 ----------

    /// 実行できるエージェントを1つ選び、実行の権利を取る。最後に動いたのが古いものから選ぶ。
    pub fn claim(&mut self, manager: &str) -> Result<Option<Claim>> {
        let now = now_ms();
        let tx = self.tx()?;
        let Some(id) = tx
            .query_row(
                "SELECT id FROM agents a WHERE state='runnable' AND runner='native'
                 ORDER BY coalesce((SELECT max(started_at) FROM runs WHERE agent_id=a.id),0),state_since,rowid LIMIT 1",
                [],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        else {
            return Ok(None);
        };
        tx.execute("UPDATE agents SET generation=generation+1 WHERE id=?", [&id])?;
        set_state(&tx, &id, AgentState::Running, "", now)?;
        let run = new_id();
        tx.execute(
            "INSERT INTO runs(id,agent_id,generation,manager_id,state,started_at) SELECT ?,id,generation,?,'running',? FROM agents WHERE id=?",
            params![run, manager, now, id],
        )?;
        close_calls(&tx, &run, &id, now)?;
        let agent = tx.query_row(&format!("{AGENT} WHERE a.id=?"), [&id], agent_row)?;
        tx.commit()?;
        Ok(Some(Claim { run, agent }))
    }

    /// この実行がまだ有効か。止められたか、別の実行に替わっていれば Err(stale)。
    pub fn check(&self, claim: &Claim) -> Result<()> {
        guard(&self.db, claim)
    }

    /// まだ入力に入れていないものを、受け付けた順に取り込む。会話への追加と、提示の記録を同時に行う。
    pub fn take_in(&mut self, claim: &Claim) -> Result<Vec<Event>> {
        let now = now_ms();
        let tx = self.tx()?;
        guard(&tx, claim)?;
        let events: Vec<Event> = {
            let mut query = tx.prepare_cached(&format!("{EVENT} WHERE d.agent_id=? AND d.presented_run IS NULL ORDER BY e.seq"))?;
            query.query_map([&claim.agent.id], event_row)?.collect::<rusqlite::Result<_>>()?
        };
        if events.is_empty() {
            return Ok(events);
        }
        let mut blocks = vec![];
        for e in &events {
            let corrected = match &e.corrects {
                Some(id) => Some(event(&tx, id)?),
                None => None,
            };
            blocks.push(Block::Text { text: render(e, corrected.as_ref()) });
            tx.execute(
                "UPDATE deliveries SET presented_run=?,presented_at=?,scheduled_at=coalesce(scheduled_at,?) WHERE event_id=? AND agent_id=?",
                params![claim.run, now, now, e.id, claim.agent.id],
            )?;
            if let Some(request) = &e.request_id {
                tx.execute("UPDATE requests SET state='working',updated_at=? WHERE id=? AND agent_id=? AND state='accepted'", params![now, request, claim.agent.id])?;
            }
        }
        let ids: Vec<&str> = events.iter().map(|e| e.id.as_str()).collect();
        append(&tx, claim, "user", &blocks, &ids, now)?;
        tx.commit()?;
        Ok(events)
    }

    /// 会話を、モデルに渡す形で返す。
    pub fn conversation(&self, agent: &str) -> Result<Vec<Message>> {
        let mut query = self.db.prepare_cached("SELECT role,blocks FROM messages WHERE agent_id=? ORDER BY seq")?;
        let mut out: Vec<Message> = vec![];
        for row in query.query_map([agent], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
            let (role, blocks) = row?;
            let (assistant, blocks) = (role == "assistant", serde_json::from_str::<Vec<Block>>(&blocks)?);
            match out.last_mut() {
                // ツールの結果と、その後に届いた入力は、1つの入力にまとめる
                Some(last) if last.assistant == assistant => last.blocks.extend(blocks),
                _ => out.push(Message { assistant, blocks }),
            }
        }
        Ok(out)
    }

    /// モデルが返したものを残す。ツール呼び出しは、実行する前に「予定」として記録する。
    pub fn save_response(&mut self, claim: &Claim, blocks: &[Block], input_tokens: i64, output_tokens: i64) -> Result<Vec<Call>> {
        let now = now_ms();
        let tx = self.tx()?;
        guard(&tx, claim)?;
        let message = append(&tx, claim, "assistant", blocks, &[], now)?;
        let mut calls = vec![];
        for block in blocks {
            if let Block::ToolCall { id, name, input } = block {
                tx.execute(
                    "INSERT INTO tool_calls(run_id,agent_id,message_seq,call_id,name,input,state) VALUES(?,?,?,?,?,?,'planned')",
                    params![claim.run, claim.agent.id, message, id, name, input.to_string()],
                )?;
                calls.push(Call { seq: tx.last_insert_rowid(), id: id.clone(), name: name.clone(), input: input.clone() });
            }
        }
        tx.execute("UPDATE deliveries SET received_at=? WHERE presented_run=? AND received_at IS NULL", params![now, claim.run])?;
        tx.execute(
            "UPDATE runs SET partial='',input_tokens=input_tokens+?,output_tokens=output_tokens+? WHERE id=?",
            params![input_tokens, output_tokens, claim.run],
        )?;
        tx.commit()?;
        Ok(calls)
    }

    /// 受け取っている途中の文を、画面に出すために残す。
    pub fn save_partial(&mut self, claim: &Claim, text: &str) -> Result<()> {
        let tx = self.tx()?;
        guard(&tx, claim)?;
        tx.execute("UPDATE runs SET partial=? WHERE id=?", params![text, claim.run])?;
        Ok(tx.commit()?)
    }

    /// ツールの実行を始める。前提を変えうる入力が届いていれば、始めずに false を返す。判定と開始は1つのトランザクションで行う。
    pub fn begin_call(&mut self, claim: &Claim, call: &Call, target: &str, version: &str) -> Result<bool> {
        let now = now_ms();
        let tx = self.tx()?;
        guard(&tx, claim)?;
        let changed: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM deliveries d JOIN events e ON d.event_id=e.id WHERE d.agent_id=? AND d.presented_run IS NULL
                AND (e.kind IN ('correction','reply','cancel','approval') OR (e.kind='request' AND e.origin='human')))",
            [&claim.agent.id],
            |r| r.get(0),
        )?;
        let state = if changed { CallState::Held } else { CallState::Started };
        let result = if changed { HELD } else { "" };
        tx.execute(
            "UPDATE tool_calls SET state=?,target=?,target_version=?,result=?,started_at=? WHERE seq=? AND state='planned'",
            params![state, target, version, result, (!changed).then_some(now), call.seq],
        )?;
        tx.commit()?;
        Ok(!changed)
    }

    /// ツールの結果を残す。実行した事実は消えないので、途中で止められた実行からも受け付ける。
    pub fn end_call(&mut self, call: &Call, result: std::result::Result<&str, &str>) -> Result<()> {
        let (state, text) = match result {
            Ok(text) => (CallState::Succeeded, text),
            Err(text) => (CallState::Failed, text),
        };
        self.db.execute(
            "UPDATE tool_calls SET state=?,result=?,ended_at=? WHERE seq=? AND state IN ('planned','started')",
            params![state, text, now_ms(), call.seq],
        )?;
        Ok(())
    }

    /// 終わったツールの結果を、次の入力として会話に足す。
    pub fn save_results(&mut self, claim: &Claim) -> Result<()> {
        let tx = self.tx()?;
        guard(&tx, claim)?;
        close_calls(&tx, &claim.run, &claim.agent.id, now_ms())?;
        Ok(tx.commit()?)
    }

    /// 本人に質問する。止まるのは request の、この工程だけ。
    pub fn ask(&mut self, claim: &Claim, request: Option<&str>, step: &str, text: &str) -> Result<Event> {
        if text.trim().is_empty() || step.trim().is_empty() {
            return Err(Error::invalid("Give both the question and the step that needs the answer"));
        }
        let now = now_ms();
        let tx = self.tx()?;
        guard(&tx, claim)?;
        let request: String = tx
            .query_row(
                "SELECT id FROM requests WHERE agent_id=?1 AND state IN ('working','waiting_reply') AND (?2 IS NULL OR id=?2) ORDER BY rowid DESC LIMIT 1",
                params![claim.agent.id, request],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| Error::not_found("No open request with this ID"))?;
        let from = Principal::Agent { id: claim.agent.id.clone() };
        let draft = Draft {
            from: &from,
            run: Some(&claim.run),
            channel: Channel::Runtime,
            to: None,
            about: &claim.agent.id,
            kind: EventKind::Question,
            request: Some(&request),
            reply_to: None,
            corrects: None,
            body: text,
            key: None,
            digest: "",
        };
        let id = insert(&tx, &draft, now)?;
        tx.execute("INSERT INTO questions(event_id,request_id,asker,step,state) VALUES(?,?,?,?,'open')", params![id, request, claim.agent.id, step])?;
        tx.execute("UPDATE requests SET state='waiting_reply',updated_at=? WHERE id=?", params![now, request])?;
        let event = event(&tx, &id)?;
        tx.commit()?;
        Ok(event)
    }

    /// 最後の答えを確定して休止に移る。新着の確認と休止への遷移は、1つのトランザクションで行う。
    pub fn finish(&mut self, claim: &Claim, text: &str) -> Result<Finish> {
        let now = now_ms();
        let tx = self.tx()?;
        guard(&tx, claim)?;
        let me = &claim.agent.id;
        if tx.query_row("SELECT EXISTS(SELECT 1 FROM deliveries WHERE agent_id=? AND presented_run IS NULL)", [me], |r| r.get(0))? {
            return Ok(Finish::MoreInput);
        }
        // 本人とプログラムからの、処理中の依頼に答える。返事を待っている依頼は残す
        let answered: Vec<(String, String)> = {
            let mut query = tx.prepare(
                "SELECT r.id,r.event_id FROM requests r JOIN events e ON r.event_id=e.id
                 WHERE r.agent_id=? AND r.state='working' AND e.from_agent IS NULL ORDER BY e.seq",
            )?;
            query.query_map([me], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?
        };
        let mut result = None;
        if let Some((request, origin)) = answered.last() {
            let from = Principal::Agent { id: me.clone() };
            let draft = Draft {
                from: &from,
                run: Some(&claim.run),
                channel: Channel::Runtime,
                to: None,
                about: me,
                kind: EventKind::Reply,
                request: Some(request),
                reply_to: Some(origin),
                corrects: None,
                body: text,
                key: None,
                digest: "",
            };
            result = Some(insert(&tx, &draft, now)?);
        }
        for (request, _) in &answered {
            tx.execute("UPDATE requests SET state='done',result_event=?,updated_at=? WHERE id=?", params![result, now, request])?;
        }
        tx.execute("UPDATE deliveries SET handled_at=?,outcome='finished' WHERE agent_id=? AND handled_at IS NULL", params![now, me])?;
        tx.execute("UPDATE runs SET state='finished',ended_at=?,result_event=?,partial='' WHERE id=?", params![now, result, claim.run])?;
        set_state(&tx, me, AgentState::Idle, "", now)?;
        tx.commit()?;
        Ok(Finish::Idle)
    }

    /// 実行が失敗した。依頼は残したまま止め、本人に知らせる。
    pub fn fail(&mut self, claim: &Claim, message: &str) -> Result<()> {
        let now = now_ms();
        let tx = self.tx()?;
        guard(&tx, claim)?;
        let from = Principal::Program;
        let draft = Draft {
            from: &from,
            run: Some(&claim.run),
            channel: Channel::Manager,
            to: None,
            about: &claim.agent.id,
            kind: EventKind::Monitor,
            request: None,
            reply_to: None,
            corrects: None,
            body: message,
            key: None,
            digest: "",
        };
        insert(&tx, &draft, now)?;
        tx.execute("UPDATE runs SET state='failed',ended_at=?,error=?,partial='' WHERE id=?", params![now, message, claim.run])?;
        set_state(&tx, &claim.agent.id, AgentState::Failed, message, now)?;
        Ok(tx.commit()?)
    }

    /// 管理プロセスを止めるために、途中でやめた。次の起動で続きを行う。
    pub fn interrupt(&mut self, claim: &Claim) -> Result<()> {
        let now = now_ms();
        let tx = self.tx()?;
        guard(&tx, claim)?;
        tx.execute("UPDATE runs SET state='interrupted',ended_at=?,partial='' WHERE id=?", params![now, claim.run])?;
        set_state(&tx, &claim.agent.id, AgentState::Runnable, "", now)?;
        Ok(tx.commit()?)
    }

    // ---------- 管理プロセス ----------

    /// 管理プロセスを登録し、前の管理プロセスが残した実行を、続きから行えるようにする。ロックを取ってから呼ぶ。
    /// 始めた後に結果が残っていない操作を返す。
    pub fn start_manager(&mut self, id: &str, pid: u32) -> Result<Vec<(Call, String, String)>> {
        let now = now_ms();
        let tx = self.tx()?;
        tx.execute("UPDATE managers SET stopped_at=? WHERE stopped_at IS NULL", [now])?;
        tx.execute("INSERT INTO managers(id,pid,started_at) VALUES(?,?,?)", params![id, pid, now])?;
        tx.execute("UPDATE runs SET state='interrupted',ended_at=?,partial='' WHERE state='running'", [now])?;
        tx.execute("UPDATE agents SET state='runnable',state_since=? WHERE state='running'", [now])?;
        let calls = {
            let mut query = tx.prepare("SELECT seq,call_id,name,input,target,target_version FROM tool_calls WHERE state='started' ORDER BY seq")?;
            let row = |r: &Row| {
                let input: String = r.get(3)?;
                let call = Call { seq: r.get(0)?, id: r.get(1)?, name: r.get(2)?, input: serde_json::from_str(&input).unwrap_or_default() };
                Ok((call, r.get(4)?, r.get(5)?))
            };
            query.query_map([], row)?.collect::<rusqlite::Result<_>>()?
        };
        tx.commit()?;
        Ok(calls)
    }

    pub fn stop_manager(&mut self, id: &str) -> Result<()> {
        self.db.execute("UPDATE managers SET stopped_at=? WHERE id=?", params![now_ms(), id])?;
        Ok(())
    }

    /// 動いている管理プロセスに、止まるよう頼む。
    pub fn request_stop(&mut self) -> Result<()> {
        self.db.execute("UPDATE managers SET stop_requested=1 WHERE stopped_at IS NULL", [])?;
        Ok(())
    }

    pub fn stop_requested(&self, id: &str) -> Result<bool> {
        Ok(self.db.query_row("SELECT stop_requested FROM managers WHERE id=?", [id], |r| r.get(0))?)
    }

    /// 最後に始めた管理プロセスの (pid, 開始時刻)。
    pub fn last_manager(&self) -> Result<Option<(i64, i64)>> {
        Ok(self.db.query_row("SELECT pid,started_at FROM managers WHERE stopped_at IS NULL ORDER BY rowid DESC LIMIT 1", [], |r| Ok((r.get(0)?, r.get(1)?))).optional()?)
    }

    // ---------- 画面のための照会 ----------

    pub fn messages(&self, agent: &str) -> Result<Vec<(bool, Vec<Block>, Vec<String>)>> {
        let mut query = self.db.prepare_cached("SELECT role='assistant',blocks,events FROM messages WHERE agent_id=? ORDER BY seq")?;
        let rows = query.query_map([agent], |r| Ok((r.get(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
        rows.map(|row| {
            let (assistant, blocks, events) = row?;
            Ok((assistant, serde_json::from_str(&blocks)?, serde_json::from_str(&events)?))
        })
        .collect()
    }

    pub fn partial(&self, agent: &str) -> Result<String> {
        Ok(self.db.query_row("SELECT partial FROM runs WHERE agent_id=? AND state='running'", [agent], |r| r.get(0)).optional()?.unwrap_or_default())
    }

    /// 実行とツールの履歴。新しいものから limit 件を、古い順に返す。
    pub fn runs(&self, agent: &str, limit: i64) -> Result<Value> {
        self.rows(
            "SELECT * FROM (SELECT id,generation,parent_run_id,manager_id,state,started_at,ended_at,target_version,result_event,error,
             input_tokens,output_tokens FROM runs WHERE agent_id=? ORDER BY generation DESC LIMIT ?) ORDER BY generation",
            params![agent, limit],
        )
    }

    pub fn calls(&self, agent: &str, limit: i64) -> Result<Value> {
        self.rows(
            "SELECT * FROM (SELECT seq,run_id,call_id,name,state,target,target_version,result,started_at,ended_at FROM tool_calls
             WHERE agent_id=? ORDER BY seq DESC LIMIT ?) ORDER BY seq",
            params![agent, limit],
        )
    }

    fn rows(&self, sql: &str, params: impl rusqlite::Params) -> Result<Value> {
        let mut query = self.db.prepare_cached(sql)?;
        let names: Vec<String> = query.column_names().iter().map(|n| n.to_string()).collect();
        let rows = query.query_map(params, |r| {
            let mut out = serde_json::Map::new();
            for (i, name) in names.iter().enumerate() {
                let value = match r.get_ref(i)? {
                    rusqlite::types::ValueRef::Integer(n) => json!(n),
                    rusqlite::types::ValueRef::Text(t) => json!(String::from_utf8_lossy(t)),
                    _ => Value::Null,
                };
                out.insert(name.clone(), value);
            }
            Ok(Value::Object(out))
        })?;
        Ok(Value::Array(rows.collect::<rusqlite::Result<_>>()?))
    }

    pub fn view(&self, name: &str) -> Result<Option<String>> {
        Ok(self.db.query_row("SELECT value FROM views WHERE name=?", [name], |r| r.get(0)).optional()?)
    }

    pub fn save_view(&mut self, name: &str, value: &str) -> Result<()> {
        self.db.execute("INSERT INTO views VALUES(?,?) ON CONFLICT(name) DO UPDATE SET value=excluded.value", params![name, value])?;
        Ok(())
    }
}

const HELD: &str = "Not executed: new input arrived before this call. Read it below and decide again.";

fn not_agent(by: &Principal) -> Result<()> {
    match by {
        Principal::Agent { .. } => Err(Error::forbidden("Agents cannot open, stop or resume agents")),
        _ => Ok(()),
    }
}

fn agent_id(by: &Principal) -> Option<&str> {
    match by {
        Principal::Agent { id } => Some(id),
        _ => None,
    }
}

fn check_text(key: &str, text: &str) -> Result<()> {
    if key.trim().is_empty() {
        return Err(Error::invalid("Empty request ID"));
    }
    if text.trim().is_empty() {
        return Err(Error::invalid("Empty body"));
    }
    Ok(())
}

fn exists(db: &Connection, agent: &str) -> Result<AgentState> {
    db.query_row("SELECT state FROM agents WHERE id=?", [agent], |r| r.get(0)).optional()?.ok_or_else(|| Error::not_found("Unknown agent"))
}

fn event(db: &Connection, id: &str) -> Result<Event> {
    db.query_row(&format!("{EVENT} WHERE e.id=?"), [id], event_row).optional()?.ok_or_else(|| Error::not_found("Unknown event"))
}

/// 同じ送り手・同じキーで受け付けたもの。内容が違えば競合。
fn accepted(db: &Connection, by: &Principal, key: &str, digest: &str) -> Result<Option<Sent>> {
    let found: Option<(String, String)> = db
        .query_row("SELECT id,digest FROM events WHERE sender=? AND request_key=?", params![by.key(), key], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    match found {
        None => Ok(None),
        Some((id, before)) if before == digest => {
            let event = event(db, &id)?;
            let applies = match &event.to_agent {
                Some(agent) => Some(applies(exists(db, agent)?)),
                None => None,
            };
            Ok(Some(Sent { event, duplicate: true, applies }))
        }
        Some(_) => Err(Error::conflict("This request ID was already used with different content")),
    }
}

fn insert(db: &Connection, d: &Draft, now: i64) -> Result<String> {
    let id = new_id();
    db.execute(
        "INSERT INTO events(id,sender,origin,channel,from_agent,from_run,to_agent,about_agent,kind,request_id,reply_to,corrects,body,request_key,digest,created_at)
         VALUES(:id,:sender,:origin,:channel,:from,:run,:to,:about,:kind,:request,:reply,:corrects,:body,:key,:digest,:now)",
        named_params! {
            ":id": id, ":sender": d.from.key(), ":origin": d.from.origin(), ":channel": d.channel, ":from": agent_id(d.from), ":run": d.run,
            ":to": d.to, ":about": d.about, ":kind": d.kind, ":request": d.request, ":reply": d.reply_to, ":corrects": d.corrects,
            ":body": d.body, ":key": d.key, ":digest": d.digest, ":now": now,
        },
    )?;
    Ok(id)
}

fn applies(state: AgentState) -> Applies {
    match state {
        AgentState::Running => Applies::CurrentRun,
        AgentState::Idle | AgentState::Runnable => Applies::NextInput,
        AgentState::Stopped | AgentState::Failed | AgentState::Unknown => Applies::WaitingResume,
    }
}

/// 宛先に届け、動けるなら実行を予約する。止めてあるものは、保存だけする。
fn deliver(db: &Connection, event: &str, agent: &str, now: i64) -> Result<Applies> {
    let state = exists(db, agent)?;
    let applies = applies(state);
    let scheduled = (applies != Applies::WaitingResume).then_some(now);
    db.execute("INSERT INTO deliveries(event_id,agent_id,original_agent,stored_at,scheduled_at) VALUES(?,?,?,?,?)", params![event, agent, agent, now, scheduled])?;
    if state == AgentState::Idle {
        set_state(db, agent, AgentState::Runnable, "", now)?;
    }
    Ok(applies)
}

fn set_state(db: &Connection, agent: &str, state: AgentState, failure: &str, now: i64) -> Result<()> {
    db.execute("UPDATE agents SET state=?,state_since=?,failure=? WHERE id=?", params![state, now, failure, agent])?;
    Ok(())
}

/// 入力に入れていないもの、処理し終えていないもの、処理中の依頼のどれかが残っているか。
fn unfinished(db: &Connection, agent: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM deliveries WHERE agent_id=?1 AND handled_at IS NULL)
             OR EXISTS(SELECT 1 FROM requests WHERE agent_id=?1 AND state IN ('accepted','working'))",
        [agent],
        |r| r.get(0),
    )?)
}

fn guard(db: &Connection, claim: &Claim) -> Result<()> {
    let current: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM agents a JOIN runs r ON r.agent_id=a.id AND r.generation=a.generation
         WHERE a.id=? AND a.state='running' AND a.generation=? AND r.id=? AND r.state='running')",
        params![claim.agent.id, claim.agent.generation, claim.run],
        |r| r.get(0),
    )?;
    if current { Ok(()) } else { Err(Error::stale()) }
}

fn append(db: &Connection, claim: &Claim, role: &str, blocks: &[Block], events: &[&str], now: i64) -> Result<i64> {
    db.execute(
        "INSERT INTO messages(agent_id,run_id,role,blocks,events,created_at) VALUES(?,?,?,?,?,?)",
        params![claim.agent.id, claim.run, role, serde_json::to_string(blocks)?, json!(events).to_string(), now],
    )?;
    Ok(db.last_insert_rowid())
}

/// 最後の応答のツール呼び出しに結果が付いていなければ、記録にある結果を会話に足す。
/// 実行していないものと、結果が分からないものは、そのとおりに書く。
fn close_calls(db: &Connection, run: &str, agent: &str, now: i64) -> Result<()> {
    let last: Option<(i64, String)> =
        db.query_row("SELECT seq,role FROM messages WHERE agent_id=? ORDER BY seq DESC LIMIT 1", [agent], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    let Some((message, _)) = last.filter(|(_, role)| role == "assistant") else { return Ok(()) };
    db.execute(
        "UPDATE tool_calls SET state='held',result='Not executed: the run stopped before this call.' WHERE message_seq=? AND state='planned'",
        [message],
    )?;
    db.execute(
        "UPDATE tool_calls SET state='unknown',ended_at=?,result='Result unknown: the run stopped during this call. Check the target before deciding whether to do it again.'
         WHERE message_seq=? AND state='started'",
        params![now, message],
    )?;
    let blocks: Vec<Block> = {
        let mut query = db.prepare_cached("SELECT call_id,state,result FROM tool_calls WHERE message_seq=? ORDER BY seq")?;
        let row = |r: &Row| Ok(Block::ToolResult { id: r.get(0)?, error: r.get::<_, CallState>(1)? != CallState::Succeeded, text: r.get(2)? });
        query.query_map([message], row)?.collect::<rusqlite::Result<_>>()?
    };
    if !blocks.is_empty() {
        db.execute(
            "INSERT INTO messages(agent_id,run_id,role,blocks,created_at) VALUES(?,?,'user',?,?)",
            params![agent, run, serde_json::to_string(&blocks)?, now],
        )?;
    }
    Ok(())
}

/// イベントを、モデルに渡す文にする。原文はそのまま入れ、出所は記録から書く。
fn render(e: &Event, corrected: Option<&Event>) -> String {
    let from = match (&e.origin, &e.from_agent) {
        (Origin::Human, _) => "the user".to_string(),
        (_, Some(agent)) => format!("agent {agent} (not the user)"),
        _ => "a program (not the user)".to_string(),
    };
    let mut head = format!("[event {}] {} from {from}", e.id, e.kind);
    if let Some(request) = &e.request_id {
        head += &format!("; request {request}");
    }
    if let Some(original) = &e.reply_to {
        head += &format!("; answers event {original}");
    }
    if let Some(original) = corrected {
        head += &format!("; replaces what event {} said, where they differ", original.id);
    }
    if !e.tasks.is_empty() {
        head += &format!("; tasks {}", e.tasks.iter().map(|t| format!("#{t}")).collect::<Vec<_>>().join(" "));
    }
    format!("{head}\n\n{}", e.body)
}

/// 依頼の最初の意味のある行。一覧の題にする。
fn headline(text: &str) -> String {
    let line = text.lines().map(|l| l.trim().trim_start_matches('#').trim()).find(|l| !l.is_empty()).unwrap_or_default();
    line.chars().take(80).collect()
}

/// 利用者だけが読めるファイルを、途中の状態を見せずに書く。
pub fn write_whole(path: &Path, content: &[u8]) -> std::io::Result<()> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let draft = path.with_file_name(format!(".{name}.{}", new_id()));
    let written = fs::write(&draft, content).and_then(|()| {
        if let Ok(before) = fs::metadata(path) {
            fs::set_permissions(&draft, before.permissions())?;
        }
        fs::rename(&draft, path)
    });
    if written.is_err() {
        let _ = fs::remove_file(&draft);
    }
    written
}
