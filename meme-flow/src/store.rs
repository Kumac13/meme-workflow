//! 記録と状態遷移。画面・CLI・Runtime は、ここの操作だけを使って DB を変える。
//!
//! ここにはエージェントと実行の権利を置く。イベントと依頼の流れは flow、待ち・Master・交代は oversight。

use std::collections::HashMap;
use std::fs::{self, DirBuilder, File, OpenOptions, TryLockError};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Value, json};

use crate::config::{Paths, Project};
use crate::types::*;

pub mod external;
mod flow;
mod oversight;
mod prefix;
mod query;
mod recovery;
pub mod view;
pub mod worker;
pub mod worktree;

pub use flow::{Exchange, NewSub, Op};
pub use oversight::{Cycle, Handoff, NewMaster, Successor, Wait, WaitState};
pub use prefix::Prefix;
pub use recovery::WriteConfirmation;

use flow::{Caps, Draft, OPEN, deliver, fail_sub, insert, new_input, own_request, premise_changed, tell_halted, untell_halted};

const VERSION: i64 = 5;
/// "mflw"。ほかのプログラムの DB を開かない
const APPLICATION: i64 = 0x6d66_6c77;
/// 管理プロセスの中で動くもの。ほかの runner は、外部の CLI で動く担当
pub const NATIVE: &str = "native";
/// 一時的な失敗の後、次に始めるまでの間隔(ミリ秒)。使い切ったら失敗にする
const RETRY: [i64; 4] = [5_000, 20_000, 60_000, 180_000];
/// ほかのプロセスが書いている間、待つ時間。
const BUSY: Duration = Duration::from_secs(10);
/// そのエージェントと、交代してここへ移ってきた前の担い手。?1 にエージェントの ID を渡す。
const LINE: &str = "(WITH RECURSIVE line(id) AS (SELECT ?1 UNION SELECT a.id FROM agents a JOIN line ON a.transferred_to=line.id) SELECT id FROM line)";

pub struct Store {
    db: Connection,
    /// 管理プロセスが動いている間だけ持つロックのファイル。記録がまだ無ければ None
    lock: Option<PathBuf>,
    /// エージェントどうしの頼みごとの上限。開いたときの設定を使う
    caps: Caps,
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
    pub transferred_to: Option<String>,
    pub forked_from: Option<String>,
    /// 本人の返事を待っている質問の数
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
    pub from_run: Option<String>,
    pub to_agent: Option<String>,
    pub about_agent: String,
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
    /// いま受け取る側。引き継いだ後は original_agent と違う
    pub agent_id: String,
    pub original_agent: String,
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
    /// いま引き受けているエージェント
    pub agent_id: String,
    pub event_id: String,
    pub parent_id: Option<String>,
    pub for_request: Option<String>,
    pub waits_on: Option<String>,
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

/// 本人に求めた承認。
#[derive(Debug, Clone, Serialize)]
pub struct Approval {
    pub event_id: String,
    /// この承認を待っている依頼
    pub request_id: Option<String>,
    /// requested / active / refused / used / revoked
    pub state: String,
    pub action: String,
    pub target: String,
    pub version: String,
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
    /// いつ宛先の入力になるか。もう入力に入れたものでは None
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

#[derive(Debug, PartialEq)]
pub enum Finish {
    /// 休止に移った
    Idle,
    /// 確定の前に新しい入力が届いていたか、答えていない依頼を差し戻した。続けて処理する
    MoreInput,
}

/// 承認の要る操作を始めようとした結果。
#[derive(Debug, PartialEq)]
pub enum Begin {
    Started,
    Held,
    /// 本人に承認を求めたか、断られている。操作は行わない
    NotApproved,
}

/// 同時に動かす親の数と、依頼の連なりの深さ。担当は、親の数に入れない。
#[derive(Debug, Clone, PartialEq)]
pub struct Limits {
    pub running: usize,
    /// Project ごとの既定
    pub per_project: usize,
    /// 名前ごとに変えたもの
    pub projects: HashMap<String, usize>,
    /// 依頼や質問のために、さらに頼んだり聞いたりできる深さ。本人の依頼から直接頼むものが 1
    pub depth: usize,
    /// 1つの依頼のために同じ相手へ送る回数。超えたら本人に1回知らせる。止めはしない
    pub exchanges: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { running: 4, per_project: 2, projects: HashMap::new(), depth: 8, exchanges: 10 }
    }
}

const AGENT: &str = "SELECT a.*, p.name AS project,
    (SELECT count(*) FROM questions q WHERE q.asker=a.id AND q.answerer IS NULL AND q.state='open') AS open_questions,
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
        transferred_to: r.get("transferred_to")?,
        forked_from: r.get("forked_from")?,
        open_questions: r.get("open_questions")?,
        unread: r.get("unread")?,
    })
}

const EVENT: &str = "SELECT e.*, d.agent_id, d.original_agent, d.stored_at, d.scheduled_at, d.presented_run, d.presented_at, d.received_at,
    d.handled_at, d.outcome, (SELECT json_group_array(task) FROM event_tasks t WHERE t.event_id=e.id) AS tasks
    FROM events e LEFT JOIN deliveries d ON d.event_id=e.id AND d.moved_at IS NULL";

fn event_row(r: &Row) -> rusqlite::Result<Event> {
    let tasks: String = r.get("tasks")?;
    let delivery = match r.get::<_, Option<i64>>("stored_at")? {
        None => None,
        Some(stored_at) => Some(Delivery {
            agent_id: r.get("agent_id")?,
            original_agent: r.get("original_agent")?,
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
        from_run: r.get("from_run")?,
        to_agent: r.get("to_agent")?,
        about_agent: r.get("about_agent")?,
        request_id: r.get("request_id")?,
        reply_to: r.get("reply_to")?,
        corrects: r.get("corrects")?,
        body: r.get("body")?,
        created_at: r.get("created_at")?,
        tasks: serde_json::from_str(&tasks).unwrap_or_default(),
        delivery,
    })
}

const REQUEST: &str = "SELECT r.*, e.body FROM requests r JOIN events e ON r.event_id=e.id";

fn request_row(r: &Row) -> rusqlite::Result<Request> {
    Ok(Request {
        id: r.get("id")?,
        agent_id: r.get("agent_id")?,
        event_id: r.get("event_id")?,
        parent_id: r.get("parent_id")?,
        for_request: r.get("for_request")?,
        waits_on: r.get("waits_on")?,
        state: r.get("state")?,
        body: r.get("body")?,
        result_event: r.get("result_event")?,
        created_at: r.get("created_at")?,
        updated_at: r.get("updated_at")?,
    })
}

const APPROVAL: &str = "SELECT a.*, e.body FROM approvals a JOIN events e ON a.event_id=e.id";

fn approval_row(r: &Row) -> rusqlite::Result<Approval> {
    Ok(Approval {
        event_id: r.get("event_id")?,
        request_id: r.get("request_id")?,
        state: r.get("state")?,
        action: r.get("action")?,
        target: r.get("target")?,
        version: r.get("version")?,
        body: r.get("body")?,
    })
}

impl Store {
    pub fn open(paths: &Paths) -> Result<Store> {
        DirBuilder::new().recursive(true).mode(0o700).create(&paths.state)?;
        let path = paths.db();
        // SQLite が作る -wal と -shm は、この権限を引き継ぐ
        OpenOptions::new().create(true).append(true).mode(0o600).open(&path)?;
        let mut db = Connection::open(&path)?;
        db.busy_timeout(BUSY)?;
        db.pragma_update(None, "foreign_keys", true)?;
        // WAL への切り替えは、busy_timeout の間も待たずに混雑を返すことがある
        let until = Instant::now() + BUSY;
        let found = loop {
            match prepare(&mut db, paths) {
                Err(e) if e.retryable && Instant::now() < until => thread::sleep(Duration::from_millis(10)),
                done => break done?,
            }
        };
        if found > VERSION {
            return Err(Error::new("unsupported", "State was written by a newer meme-flow. Update meme-flow, or use another folder with MEME_FLOW_STATE_DIR"));
        }
        db.execute_batch(include_str!("worker/schema.sql"))?;
        Ok(Store { db, lock: Some(paths.lock()), caps: Caps::from(&crate::manager::limits(paths)) })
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
             VALUES(?,?,'parent',?,?,?,?,'idle',?,?,?)",
            params![id, project_id, NATIVE, model, cwd.to_string_lossy(), json!(permissions).to_string(), now, now, now],
        )?;
        self.agent(&id)
    }

    /// Project で最後に選んだ、管理プロセスが動かす親。止めたものは含めない。
    pub fn last_parent(&mut self, project: &Project) -> Result<Option<Agent>> {
        let id = self.project_id(project)?;
        let sql = format!("{AGENT} WHERE a.project_id=? AND a.role='parent' AND a.runner=? AND a.transferred_to IS NULL AND a.state<>'stopped' ORDER BY a.selected_at DESC,a.rowid DESC LIMIT 1");
        Ok(self.db.query_row(&sql, [id.as_str(), NATIVE], agent_row).optional()?)
    }

    pub fn select(&mut self, agent: &str) -> Result<()> {
        self.db.execute("UPDATE agents SET selected_at=? WHERE id=?", params![now_ms(), agent])?;
        Ok(())
    }

    pub fn agent(&self, id: &str) -> Result<Agent> {
        agent(&self.db, id)
    }

    pub fn agents(&self) -> Result<Vec<Agent>> {
        let mut query = self.db.prepare_cached(&format!("{AGENT} ORDER BY a.created_at,a.rowid"))?;
        Ok(query.query_map([], agent_row)?.collect::<rusqlite::Result<_>>()?)
    }

    /// 画面に出す状態。見ている管理プロセスが居ない間の「実行中」は、動いているか分からない。
    pub fn shown_state(&self, agent: &Agent) -> Result<AgentState> {
        Ok(if agent.state == AgentState::Running && !self.watched()? { AgentState::Unknown } else { agent.state })
    }

    /// 管理プロセスが動いているか。pid ではなく、ロックで確かめる。
    fn watched(&self) -> Result<bool> {
        let Some(path) = &self.lock else { return Ok(false) };
        let file = match File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        match file.try_lock_shared() {
            Ok(()) => Ok(false),
            Err(TryLockError::WouldBlock) => Ok(true),
            Err(TryLockError::Error(e)) => Err(e.into()),
        }
    }

    /// 手動で止める。実行中なら、その実行の権利も無くなる。頼んで待っているエージェントには、止まったと知らせる。
    pub fn stop(&mut self, by: &Principal, id: &str) -> Result<Agent> {
        not_agent(by)?;
        let now = now_ms();
        let tx = self.tx()?;
        tell_halted(&tx, id, "The user stopped it", now)?;
        tx.execute("UPDATE runs SET state='cancelled',ended_at=?,partial='' WHERE agent_id=? AND state='running'", params![now, id])?;
        // 世代を進めて、すぐに再開しても、止める前の接続と続いて見えないようにする
        tx.execute("UPDATE agents SET generation=generation+1 WHERE id=? AND runner=?", params![id, NATIVE])?;
        set_state(&tx, id, AgentState::Stopped, "", now)?;
        tx.commit()?;
        self.agent(id)
    }

    /// 止めたものか、失敗したものを、続きから動けるようにする。残りが無ければ休止になる。
    pub fn resume(&mut self, by: &Principal, id: &str) -> Result<Agent> {
        not_agent(by)?;
        let now = now_ms();
        let tx = self.tx()?;
        let found = agent(&tx, id)?;
        if let Some(next) = found.transferred_to {
            return Err(Error::conflict(format!("This agent was transferred to {next}")));
        }
        if !matches!(found.state, AgentState::Stopped | AgentState::Failed | AgentState::Unknown) {
            return Err(Error::conflict(format!("Agent is {}. Only stopped, failed or unknown agents can be resumed", found.state)));
        }
        // 観測できなくなっていた実行は、ここで手放す
        tx.execute("UPDATE runs SET state='interrupted',ended_at=?,partial='' WHERE agent_id=? AND state='running'", params![now, id])?;
        let next = if unfinished(&tx, id)? { AgentState::Runnable } else { AgentState::Idle };
        tx.execute("UPDATE deliveries SET scheduled_at=? WHERE agent_id=? AND scheduled_at IS NULL AND moved_at IS NULL", params![now, id])?;
        tx.execute("UPDATE agents SET retry_at=0 WHERE id=?", [id])?;
        set_state(&tx, id, next, "", now)?;
        untell_halted(&tx, id, now)?;
        tx.commit()?;
        self.agent(id)
    }

    // ---------- 照会 ----------

    pub fn event(&self, id: &str) -> Result<Event> {
        event(&self.db, id)
    }

    /// そのエージェントが受け取ったものと、出したもの。引き継いだものも含む。
    pub fn events(&self, agent: &str, after: i64) -> Result<Vec<Event>> {
        exists(&self.db, agent)?;
        let mut query = self
            .db
            .prepare_cached(&format!("{EVENT} WHERE (e.about_agent=?1 OR e.to_agent=?1 OR e.from_agent=?1 OR d.agent_id=?1) AND e.seq>?2 ORDER BY e.seq"))?;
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
                coalesce((SELECT max(seq) FROM events WHERE seq<=?3 AND (about_agent=?2 OR to_agent=?2 OR from_agent=?2
                    OR id IN (SELECT event_id FROM deliveries WHERE agent_id=?2 AND moved_at IS NULL))),0))
             ON CONFLICT(reader,agent_id) DO UPDATE SET seq=max(seq,excluded.seq)",
            params![reader.key(), agent, through],
        )?;
        self.cursor(reader, agent)
    }

    pub fn requests(&self, agent: &str) -> Result<Vec<Request>> {
        let mut query = self.db.prepare_cached(&format!("{REQUEST} WHERE r.agent_id=? ORDER BY e.seq"))?;
        Ok(query.query_map([agent], request_row)?.collect::<rusqlite::Result<_>>()?)
    }

    pub fn request(&self, id: &str) -> Result<Request> {
        self.db.query_row(&format!("{REQUEST} WHERE r.id=?"), [id], request_row).optional()?.ok_or_else(|| Error::not_found("Unknown request"))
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

    /// 本人の承認を待っている操作。
    pub fn open_approvals(&self, agent: &str) -> Result<Vec<Approval>> {
        let mut query = self.db.prepare_cached(&format!("{APPROVAL} WHERE a.agent_id=? AND a.state='requested' ORDER BY e.seq"))?;
        Ok(query.query_map([agent], approval_row)?.collect::<rusqlite::Result<_>>()?)
    }

    /// 承認を求めたイベントなら、その操作・対象・版と、いまの状態。
    pub fn approval(&self, event: &str) -> Result<Option<Approval>> {
        Ok(self.db.query_row(&format!("{APPROVAL} WHERE a.event_id=?"), [event], approval_row).optional()?)
    }

    // ---------- 実行 ----------

    /// 実行できる親(か Master)を1つ選び、実行の権利を取る。同時実行数は見ない。
    pub fn claim(&mut self, manager: &str) -> Result<Option<Claim>> {
        self.claim_within(manager, &Limits { running: usize::MAX, per_project: usize::MAX, ..Limits::default() })
    }

    /// 同時実行数の中で、実行できる親(か Master)を1つ選び、実行の権利を取る。最後に動いたのが古いものから選ぶ。
    pub fn claim_within(&mut self, manager: &str, limits: &Limits) -> Result<Option<Claim>> {
        let tx = self.tx()?;
        let mut busy: HashMap<String, usize> = HashMap::new();
        // 止めた親の操作も、終わるまでは動いている
        let active = "SELECT p.name FROM agents a JOIN projects p ON a.project_id=p.id WHERE a.role<>'sub' AND a.runner=?
             AND (a.state='running' OR EXISTS(SELECT 1 FROM tool_calls WHERE agent_id=a.id AND state='started'))";
        for project in strings(&tx, active, [NATIVE])? {
            *busy.entry(project).or_default() += 1;
        }
        if busy.values().sum::<usize>() >= limits.running {
            return Ok(None);
        }
        for id in waiting(&tx, "a.role<>'sub' AND a.runner=?", NATIVE)? {
            let found = agent(&tx, &id)?;
            let limit = limits.projects.get(&found.project).copied().unwrap_or(limits.per_project);
            if busy.get(&found.project).copied().unwrap_or(0) < limit {
                let claim = start_run(&tx, manager, &id)?;
                tx.commit()?;
                return Ok(Some(claim));
            }
        }
        Ok(None)
    }

    /// runner で動かす担当を1つ選び、実行の権利を取る。limit は、担当の同時実行数。親の枠は使わない。
    pub fn claim_sub(&mut self, manager: &str, runner: &str, limit: usize) -> Result<Option<Claim>> {
        let tx = self.tx()?;
        let running: i64 = tx.query_row("SELECT count(*) FROM agents WHERE role='sub' AND state IN ('running','unknown')", [], |r| r.get(0))?;
        if running as usize >= limit {
            return Ok(None);
        }
        let Some(id) = waiting(&tx, "a.role='sub' AND a.runner=?", runner)?.into_iter().next() else { return Ok(None) };
        let claim = start_run(&tx, manager, &id)?;
        tx.commit()?;
        Ok(Some(claim))
    }

    /// この実行がまだ有効か。止められたか、別の実行に替わっていれば Err(stale)。
    pub fn check(&self, claim: &Claim) -> Result<()> {
        guard(&self.db, claim)
    }

    /// 動いていることを確かめた。観測できないとしていたものは、実行中に戻す。
    pub fn observe(&mut self, claim: &Claim) -> Result<()> {
        let now = now_ms();
        let tx = self.tx()?;
        if exists(&tx, &claim.agent.id)? == AgentState::Unknown && current(&tx, claim)? {
            set_state(&tx, &claim.agent.id, AgentState::Running, "", now)?;
        }
        guard(&tx, claim)?;
        tx.execute("UPDATE runs SET observed_at=? WHERE id=?", params![now, claim.run])?;
        Ok(tx.commit()?)
    }

    /// 動いているかどうかが分からなくなった。終わったとは決めず、実行の権利も残す。
    pub fn unobservable(&mut self, claim: &Claim, reason: &str) -> Result<()> {
        let tx = self.tx()?;
        guard(&tx, claim)?;
        set_state(&tx, &claim.agent.id, AgentState::Unknown, reason, now_ms())?;
        Ok(tx.commit()?)
    }

    /// まだ入力に入れていないものを、受け付けた順に取り込む。会話への追加と、どの実行に入れたかの記録を同時に行う。
    /// モデルに渡ったかは、まだ分からない。渡った証拠が届いたら presented で残す。届く前に落ちても、会話にあるので次の実行でもう一度渡る。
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
            blocks.push(Block::Text { text: render(e, &claim.agent.id) });
            tx.execute(
                "UPDATE deliveries SET presented_run=?,scheduled_at=coalesce(scheduled_at,?) WHERE event_id=? AND agent_id=?",
                params![claim.run, now, e.id, claim.agent.id],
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

    /// 入力に入れたものを、モデルが取り込んだと記録する。
    pub fn presented(&mut self, claim: &Claim) -> Result<()> {
        let tx = self.tx()?;
        guard(&tx, claim)?;
        tx.execute(
            "UPDATE deliveries SET presented_at=? WHERE agent_id=? AND presented_run IS NOT NULL AND presented_at IS NULL AND moved_at IS NULL",
            params![now_ms(), claim.agent.id],
        )?;
        Ok(tx.commit()?)
    }

    /// 開いている依頼について、もう入力に入れたものの原文。会話が要約されても、本人の言葉と訂正を失わないために渡し直す。
    pub fn originals(&self, agent: &str) -> Result<Vec<String>> {
        let mut query = self.db.prepare_cached(&format!(
            "{EVENT} WHERE d.agent_id=? AND d.moved_at IS NULL AND d.presented_run IS NOT NULL AND e.kind NOT IN ('progress','monitor')
             AND e.request_id IN (SELECT id FROM requests WHERE state IN {}) ORDER BY e.seq",
            flow::OPEN
        ))?;
        let events: Vec<Event> = query.query_map([agent], event_row)?.collect::<rusqlite::Result<_>>()?;
        Ok(events.iter().map(|e| render(e, agent)).collect())
    }

    /// 会話を、モデルに渡す形で返す。
    pub fn conversation(&self, agent: &str) -> Result<Vec<Message>> {
        conversation(&self.db, agent)
    }

    /// モデルが返したものを残す。ツール呼び出しは、実行する前に「予定」として記録する。
    pub fn save_response(&mut self, claim: &Claim, blocks: &[Block], input_tokens: i64, output_tokens: i64) -> Result<Vec<Call>> {
        let tx = self.tx()?;
        guard(&tx, claim)?;
        let calls = record_response(&tx, claim, blocks, input_tokens, output_tokens, now_ms())?;
        tx.commit()?;
        Ok(calls)
    }

    /// 要約後に原文を読まずに出した応答と、再判断を促す入力を同時に残す。
    /// 応答だけで保存すると、再開時にその文を返事として確定しうる。
    pub fn return_summarized(&mut self, claim: &Claim, blocks: &[Block], input_tokens: i64, output_tokens: i64) -> Result<()> {
        let now = now_ms();
        let tx = self.tx()?;
        guard(&tx, claim)?;
        let calls = record_response(&tx, claim, blocks, input_tokens, output_tokens, now)?;
        if calls.is_empty() {
            let text = concat!(
                "[meme-flow] Your last text was held because the conversation had been summarized before you answered. ",
                "Read the exact words of what is still open, then answer again."
            ).into();
            append(&tx, claim, "user", &[Block::Text { text }], &[], now)?;
        } else {
            for call in &calls {
                tx.execute("UPDATE tool_calls SET state='held',result=? WHERE seq=?", params![SUMMARIZED, call.seq])?;
            }
            close_calls(&tx, &claim.run, &claim.agent.id, now)?;
        }
        Ok(tx.commit()?)
    }

    /// 提示したものを、相手が受け取ったと記録する。外部の CLI が入力を受け取ったときに使う。モデルの応答を残すときは要らない。
    pub fn receive(&mut self, claim: &Claim) -> Result<()> {
        let tx = self.tx()?;
        guard(&tx, claim)?;
        received(&tx, claim, now_ms())?;
        Ok(tx.commit()?)
    }

    /// 受け取っている途中の文を、画面に出すために残す。
    pub fn save_partial(&mut self, claim: &Claim, text: &str) -> Result<()> {
        let tx = self.tx()?;
        guard(&tx, claim)?;
        tx.execute("UPDATE runs SET partial=?,observed_at=? WHERE id=?", params![text, now_ms(), claim.run])?;
        Ok(tx.commit()?)
    }

    /// ツールの実行を始める。前提を変えうる入力が届いていれば、始めずに false を返す。判定と開始は1つのトランザクションで行う。
    pub fn begin_call(&mut self, claim: &Claim, call: &Call, target: &str, version: &str) -> Result<bool> {
        let tx = self.tx()?;
        guard(&tx, claim)?;
        let going = if premise_changed(&tx, &claim.agent.id)? {
            hold_call(&tx, call)?;
            false
        } else {
            !hold_blocked_write(&tx, call, target, version)? && start_call(&tx, call, target, version)?
        };
        tx.commit()?;
        Ok(going)
    }

    /// 本人の承認が要る操作を始める。同じ操作・対象・版・中身への、まだ使っていない承認があるときだけ始め、その承認を使い切る。
    /// 無ければ本人に承認を求める。shown は、本人に見せる操作の中身。
    /// 求めと承認は依頼ごとに持つ。同じ依頼の同じ操作・対象に、版か中身を変えて求め直したら、答えの無い前の求めは無効にする。
    /// 依頼への訂正は、その依頼の承認待ちと未使用の承認を無効にする。
    /// 断りは、同じ依頼の同じ操作・対象なら、版や中身を変えても効く。その依頼への本人の訂正か返信があれば、もう一度求められる。
    pub fn begin_approved(&mut self, claim: &Claim, call: &Call, target: &str, version: &str, content: &str, shown: &str) -> Result<Begin> {
        let now = now_ms();
        let tx = self.tx()?;
        guard(&tx, claim)?;
        let me = &claim.agent.id;
        if premise_changed(&tx, me)? {
            hold_call(&tx, call)?;
            tx.commit()?;
            return Ok(Begin::Held);
        }
        if hold_blocked_write(&tx, call, target, version)? {
            tx.commit()?;
            return Ok(Begin::Held);
        }
        let held = |reason: &str| -> Result<()> {
            hold_target_call(&tx, call, target, version, reason)
        };
        let named = call.input["request_id"].as_str().filter(|s| !s.is_empty());
        let request = match own_request(&tx, me, named) {
            Ok(request) => Some(request),
            Err(e) if e.code == "not_found" && named.is_none() => None,
            // どの依頼のための承認か決められないまま求めると、承認を待っている依頼が分からなくなる
            Err(e) => {
                held(&format!("Not executed: {}", e.message))?;
                tx.commit()?;
                return Ok(Begin::NotApproved);
            }
        };
        let content = digest(content.as_bytes());
        let refused: bool = tx.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM approvals p JOIN events n ON p.answer_event=n.id
                 WHERE p.agent_id IN {LINE} AND p.request_id IS ?2 AND p.action=?3 AND p.target=?4 AND p.state='refused'
                 AND NOT EXISTS(SELECT 1 FROM events e WHERE e.request_id=?2 AND e.origin='human' AND e.kind IN ('correction','reply') AND e.seq>n.seq))"
            ),
            params![me, request, call.name, target],
            |r| r.get(0),
        )?;
        let found: Option<(String, String)> = tx
            .query_row(
                "SELECT event_id,state FROM approvals WHERE agent_id=? AND request_id IS ? AND action=? AND target=? AND version=? AND content=?
                 AND state IN ('requested','active') ORDER BY rowid DESC LIMIT 1",
                params![me, request, call.name, target, version, content],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let reason = match found {
            _ if refused => "Not executed: the user refused this operation on this target for this request, whatever the version or content. \
                 It can be asked for again only after the user corrects or replies to this request."
                .to_string(),
            Some((event, state)) if state == "active" => {
                if !start_call(&tx, call, target, version)? {
                    return Ok(Begin::Held);
                }
                tx.execute("UPDATE approvals SET state='used',used_by=? WHERE event_id=?", params![call.seq, event])?;
                tx.commit()?;
                return Ok(Begin::Started);
            }
            Some((event, _)) => format!("Not executed: still waiting for the user to approve it (event {event})."),
            None => {
                let from = Principal::Agent { id: me.clone() };
                let draft = Draft { run: Some(&claim.run), request: request.as_deref(), ..Draft::new(&from, Channel::Runtime, EventKind::Approval, me, shown) };
                let event = insert(&tx, &draft, now)?;
                tx.execute(
                    "UPDATE approvals SET state='revoked' WHERE agent_id=? AND request_id IS ? AND action=? AND target=? AND state='requested'",
                    params![me, request, call.name, target],
                )?;
                tx.execute(
                    "INSERT INTO approvals(event_id,agent_id,request_id,action,target,version,content,state) VALUES(?,?,?,?,?,?,?,'requested')",
                    params![event, me, request, call.name, target, version, content],
                )?;
                if let Some(request) = &request {
                    tx.execute("UPDATE requests SET state='waiting_reply',updated_at=? WHERE id=?", params![now, request])?;
                }
                format!("Not executed: asked the user to approve it (event {event}). After the approval arrives, call it again with exactly the same input.")
            }
        };
        held(&reason)?;
        tx.commit()?;
        Ok(Begin::NotApproved)
    }

    /// ツールの結果を残す。実行した事実は消えないので、途中で止められた実行からも受け付ける。
    pub fn end_call(&mut self, call: &Call, result: std::result::Result<&str, &str>) -> Result<()> {
        let (state, text) = match result {
            Ok(text) => (CallState::Succeeded, text),
            Err(text) => (CallState::Failed, text),
        };
        self.db.execute(
            // 結果不明の書き込みも、成功を確認できれば確定する。
            "UPDATE tool_calls SET state=?1,result=?2,ended_at=?3 WHERE seq=?4
             AND (state IN ('planned','started') OR (state='unknown' AND name='write_file' AND ?1='succeeded'))",
            params![state, text, now_ms(), call.seq],
        )?;
        Ok(())
    }

    /// 始めた後の結果が分からない。成功とも失敗とも決めない。
    pub fn lose_call(&mut self, call: &Call) -> Result<()> {
        self.db.execute(
            "UPDATE tool_calls SET state='unknown',ended_at=?,result=? WHERE seq=? AND state='started'",
            params![now_ms(), LOST, call.seq],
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

    /// 実行が失敗した。依頼は残したまま止め、本人と、頼んで待っているエージェントに知らせる。担当の依頼は、任せた親に失敗として返す。
    pub fn fail(&mut self, claim: &Claim, message: &str) -> Result<()> {
        let tx = self.tx()?;
        guard(&tx, claim)?;
        fail_run(&tx, claim, message, now_ms())?;
        Ok(tx.commit()?)
    }

    /// 一時的な失敗でやめた。間を置いて、続きから自動で始める。続けて失敗していれば、失敗にする。
    pub fn defer(&mut self, claim: &Claim, message: &str) -> Result<()> {
        let tx = self.tx()?;
        guard(&tx, claim)?;
        retry(&tx, claim, message, true, now_ms())?;
        Ok(tx.commit()?)
    }

    /// 実行していたスレッドが、終わり方を記録せずに無くなった。まだこの実行のままなら、続きから始められるようにする。
    pub fn recover_run(&mut self, claim: &Claim, message: &str) -> Result<()> {
        let now = now_ms();
        let tx = self.tx()?;
        tx.execute("UPDATE tool_calls SET state='unknown',ended_at=?,result=? WHERE run_id=? AND state='started'", params![now, LOST, claim.run])?;
        if guard(&tx, claim).is_ok() {
            retry(&tx, claim, message, false, now)?;
        }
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

    /// 管理プロセスを登録し、前の管理プロセスの中で動いていた実行を、続きから行えるようにする。ロックを取ってから呼ぶ。
    /// 外部の CLI で動く担当は、管理プロセスが落ちても動いているので、変えない。
    /// 始めた後に結果が残っていない操作と、以前に結果不明だった書き込みを返す。
    /// 呼ぶ側は、照合できた結果を end_call で確定し、照合できなかった操作を lose_call で不明のまま残す。
    pub fn start_manager(&mut self, id: &str, pid: u32) -> Result<Vec<(Call, String, String)>> {
        let now = now_ms();
        let tx = self.tx()?;
        tx.execute("UPDATE managers SET stopped_at=? WHERE stopped_at IS NULL", [now])?;
        tx.execute("INSERT INTO managers(id,pid,started_at) VALUES(?,?,?)", params![id, pid, now])?;
        tx.execute(
            "UPDATE runs SET state='interrupted',ended_at=?,partial='' WHERE state='running' AND agent_id IN (SELECT id FROM agents WHERE runner=?)",
            params![now, NATIVE],
        )?;
        tx.execute("UPDATE agents SET state='runnable',state_since=? WHERE state='running' AND runner=?", params![now, NATIVE])?;
        let calls = {
            let mut query = tx.prepare(
                "SELECT seq,call_id,name,input,target,target_version FROM tool_calls
                 WHERE state='started' OR (name='write_file' AND state='unknown') ORDER BY seq",
            )?;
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
            "SELECT * FROM (SELECT id,generation,parent_run_id,manager_id,state,started_at,ended_at,observed_at,target_version,result_event,error,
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
/// 自分の記録を1回に読める文字数。
const REREAD: usize = 20_000;
const SUMMARIZED: &str = "Not executed: the conversation had been summarized before this call, so words of the user may have been missed. Read the exact words of what is still open again, then decide again.";
const LOST: &str = "Result unknown: the run stopped during this call. Check the target before deciding whether to do it again.";

/// 新しい DB なら表を作り、古い DB なら直して、版を返す。
fn prepare(db: &mut Connection, paths: &Paths) -> Result<i64> {
    let version = |db: &Connection| db.pragma_query_value(None, "user_version", |r| r.get::<_, i64>(0));
    if version(db)? == 0 {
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
    if (1..VERSION).contains(&version(db)?) {
        // 前の版の管理プロセスが使っている表を、動いている間に変えない。直し終わるまで、新しいものも始めさせない
        let Some(_lock) = crate::manager::acquire(paths)? else {
            let pid: Option<i64> = db.query_row("SELECT pid FROM managers WHERE stopped_at IS NULL ORDER BY rowid DESC LIMIT 1", [], |r| r.get(0)).optional()?;
            let how = pid.map_or(String::new(), |pid| format!(" with: kill {pid}"));
            return Err(Error::conflict(format!("The manager of an older meme-flow is still running, so its records were left as they are. Stop it{how}, then run this again")));
        };
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let old = version(&tx)?;
        if old == 1 {
            upgrade(&tx)?;
        }
        if old < 3 {
            forget_push(&tx)?;
        }
        if old < 4 {
            tx.execute_batch(RUNTIME)?;
        }
        if old < 5 {
            revoke_legacy_approvals(&tx)?;
            tx.pragma_update(None, "user_version", VERSION)?;
        }
        tx.commit()?;
    }
    Ok(version(db)?)
}

/// 版3までには無い、native の実行が使う所。schema.sql と同じ形にする。
const RUNTIME: &str = "ALTER TABLE runs ADD COLUMN partial TEXT NOT NULL DEFAULT '';
    CREATE TABLE prefixes(agent_id TEXT PRIMARY KEY REFERENCES agents, system TEXT NOT NULL, tools TEXT NOT NULL, told TEXT NOT NULL);";

/// 版4までに残った、同じ依頼の訂正より前に求めた承認を取り消す。
fn revoke_legacy_approvals(db: &Connection) -> Result<()> {
    let mut query = db.prepare(
        "WITH corrections AS (SELECT request_id,max(seq) AS seq FROM events WHERE kind='correction' GROUP BY request_id)
         UPDATE approvals SET state='revoked' WHERE state IN ('requested','active') AND EXISTS (
             SELECT 1 FROM corrections c JOIN events asked ON asked.id=approvals.event_id
             WHERE c.request_id=approvals.request_id AND c.seq>asked.seq
         ) RETURNING request_id",
    )?;
    let affected = query.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    let now = now_ms();
    for request in affected {
        flow::release(db, &request, now)?;
    }
    Ok(())
}

/// 版1の DB を版2にする。その時の接続で動いていた native の親は止める。続きは、本人が再開したときに始まる。版2に無い所を除き、依頼の無い仕事でも worktree を記録できるようにする。
fn upgrade(db: &Connection) -> Result<()> {
    let (now, native) = (now_ms(), "agent_id IN (SELECT id FROM agents WHERE runner=?)");
    db.execute(&format!("UPDATE tool_calls SET state='unknown',ended_at=?,result=? WHERE state='started' AND {native}"), params![now, LOST, NATIVE])?;
    db.execute(&format!("UPDATE runs SET state='interrupted',ended_at=? WHERE state='running' AND {native}"), params![now, NATIVE])?;
    db.execute("UPDATE agents SET state='stopped',state_since=? WHERE runner=? AND state<>'stopped'", params![now, NATIVE])?;
    db.execute_batch("DROP TABLE prefixes; ALTER TABLE runs DROP COLUMN partial;")?;
    let old: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='worktrees')", [], |r| r.get(0))?;
    if old {
        db.execute_batch("ALTER TABLE worktrees RENAME TO worktrees_1")?;
        db.execute_batch(include_str!("worker/schema.sql"))?;
        let columns = "id,agent_id,request_id,path,main,branch,head,state,tries,retry_at,note";
        db.execute_batch(&format!("INSERT INTO worktrees({columns}) SELECT {columns} FROM worktrees_1; DROP TABLE worktrees_1;"))?;
    }
    Ok(())
}

/// 版2までの、新着を製品の親に自動で渡していた記録を除く。途中までしか見せていないものは、まだ見せていないことに戻す。
fn forget_push(db: &Connection) -> Result<()> {
    let partly: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='external_unproven')", [], |r| r.get(0))?;
    if partly {
        db.execute(
            "UPDATE deliveries SET presented_run=NULL,presented_at=NULL WHERE received_at IS NULL AND handled_at IS NULL
             AND EXISTS(SELECT 1 FROM external_unproven u WHERE u.event_id=deliveries.event_id AND u.agent_id=deliveries.agent_id AND u.whole=0)",
            [],
        )?;
    }
    Ok(db.execute_batch("DROP TABLE IF EXISTS external_unproven; DROP TABLE IF EXISTS external_push;")?)
}

/// エージェントの操作は、実行の権利を確かめる act か act_with_key だけから受ける。
fn not_agent(by: &Principal) -> Result<()> {
    match by {
        Principal::Agent { .. } => Err(Error::forbidden("Agents can only act through their current run")),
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

fn agent(db: &Connection, id: &str) -> Result<Agent> {
    db.query_row(&format!("{AGENT} WHERE a.id=?"), [id], agent_row).optional()?.ok_or_else(|| Error::not_found("Unknown agent"))
}

fn event(db: &Connection, id: &str) -> Result<Event> {
    db.query_row(&format!("{EVENT} WHERE e.id=?"), [id], event_row).optional()?.ok_or_else(|| Error::not_found("Unknown event"))
}

fn strings(db: &Connection, sql: &str, params: impl rusqlite::Params) -> Result<Vec<String>> {
    let mut query = db.prepare_cached(sql)?;
    Ok(query.query_map(params, |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
}

fn set_state(db: &Connection, agent: &str, state: AgentState, failure: &str, now: i64) -> Result<()> {
    db.execute("UPDATE agents SET state=?,state_since=?,failure=? WHERE id=?", params![state, now, failure, agent])?;
    Ok(())
}

/// 実行できるもの。最後に動いたのが古いものから並べる。
/// 止めた実行の操作がまだ終わっていないものは、その結果が残るまで始めない。
fn waiting(db: &Connection, condition: &str, runner: &str) -> Result<Vec<String>> {
    strings(
        db,
        &format!(
            "SELECT id FROM agents a WHERE a.state='runnable' AND ({condition}) AND a.retry_at<=?
             AND NOT EXISTS(SELECT 1 FROM tool_calls WHERE agent_id=a.id AND state='started')
             ORDER BY coalesce((SELECT max(started_at) FROM runs WHERE agent_id=a.id),0),state_since,rowid"
        ),
        params![runner, now_ms()],
    )
}

fn start_run(db: &Connection, manager: &str, id: &str) -> Result<Claim> {
    let now = now_ms();
    db.execute("UPDATE agents SET generation=generation+1,retry_at=0 WHERE id=?", [id])?;
    set_state(db, id, AgentState::Running, "", now)?;
    let run = new_id();
    db.execute(
        "INSERT INTO runs(id,agent_id,generation,parent_run_id,manager_id,state,started_at,observed_at)
         SELECT ?1,a.id,a.generation,(SELECT e.from_run FROM requests r JOIN events e ON r.event_id=e.id WHERE r.agent_id=a.id AND a.role='sub' ORDER BY e.seq DESC LIMIT 1),
         ?2,'running',?3,?3 FROM agents a WHERE a.id=?4",
        params![run, manager, now, id],
    )?;
    close_calls(db, &run, id, now)?;
    Ok(Claim { run, agent: agent(db, id)? })
}

/// 続きから動かす理由があるか。返事を待っているだけの依頼は含めない。
fn unfinished(db: &Connection, agent: &str) -> Result<bool> {
    let working: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM requests WHERE agent_id=? AND state IN ('accepted','working'))", [agent], |r| r.get(0))?;
    let unread: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM deliveries WHERE agent_id=? AND moved_at IS NULL AND presented_run IS NOT NULL AND received_at IS NULL)",
        [agent],
        |r| r.get(0),
    )?;
    Ok(working || unread || new_input(db, agent, "e.kind<>'progress'")?)
}

/// claim の実行が、そのエージェントの最新の、終わっていない実行か。
fn current(db: &Connection, claim: &Claim) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM agents a JOIN runs r ON r.agent_id=a.id AND r.generation=a.generation
         WHERE a.id=? AND a.generation=? AND r.id=? AND r.state='running')",
        params![claim.agent.id, claim.agent.generation, claim.run],
        |r| r.get(0),
    )?)
}

fn guard(db: &Connection, claim: &Claim) -> Result<()> {
    if exists(db, &claim.agent.id)? == AgentState::Running && current(db, claim)? { Ok(()) } else { Err(Error::stale()) }
}

/// 提示済みで、まだ受領していないものを受領にする。前の実行が提示したものも、会話に入っているので含む。
fn received(db: &Connection, claim: &Claim, now: i64) -> Result<()> {
    db.execute(
        "UPDATE deliveries SET presented_at=coalesce(presented_at,?1),received_at=?1 WHERE agent_id=?2 AND presented_run IS NOT NULL AND received_at IS NULL AND moved_at IS NULL",
        params![now, claim.agent.id],
    )?;
    Ok(())
}

fn start_call(db: &Connection, call: &Call, target: &str, version: &str) -> Result<bool> {
    Ok(db.execute(
        "UPDATE tool_calls SET state='started',target=?,target_version=?,started_at=? WHERE seq=? AND state='planned'",
        params![target, version, now_ms(), call.seq],
    )? == 1)
}

/// 対象ごとに、開始の記録から版の確認・置換・結果の記録まで、他の書き込みを入れない。
/// 判定と開始は同じ即時トランザクションで行う。結果が不明なら照合できるまで対象を空けない。
fn hold_blocked_write(db: &Connection, call: &Call, target: &str, version: &str) -> Result<bool> {
    if call.name != "write_file" {
        return Ok(false);
    }
    let previous: Option<(i64, CallState)> = db.query_row(
        "SELECT seq,state FROM tool_calls WHERE name='write_file' AND target=? AND state IN ('started','unknown')
         ORDER BY state='unknown' DESC,seq LIMIT 1",
        [target],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()?;
    let reason = match previous {
        Some((seq, CallState::Unknown)) => format!("Not executed: write #{seq} has an unknown result and must be reconciled before writing again. See `meme-flow write-recovery show {seq}`."),
        Some((_, CallState::Started)) => "Not executed: another write to this file is in progress. Read it again after that write finishes.".into(),
        _ => return Ok(false),
    };
    hold_target_call(db, call, target, version, &reason)?;
    Ok(true)
}

fn hold_target_call(db: &Connection, call: &Call, target: &str, version: &str, reason: &str) -> Result<()> {
    db.execute(
        "UPDATE tool_calls SET state='held',target=?,target_version=?,result=? WHERE seq=? AND state='planned'",
        params![target, version, reason, call.seq],
    )?;
    Ok(())
}

fn hold_call(db: &Connection, call: &Call) -> Result<()> {
    db.execute("UPDATE tool_calls SET state='held',result=? WHERE seq=? AND state='planned'", params![HELD, call.seq])?;
    Ok(())
}

fn fail_run(db: &Connection, claim: &Claim, message: &str, now: i64) -> Result<()> {
    let me = &claim.agent;
    let draft = Draft { run: Some(&claim.run), ..Draft::new(&Principal::Program, Channel::Manager, EventKind::Monitor, &me.id, message) };
    insert(db, &draft, now)?;
    if me.role == Role::Sub {
        fail_sub(db, claim, message, now)?;
    } else {
        tell_halted(db, &me.id, &format!("Its run failed: {message}"), now)?;
    }
    db.execute("UPDATE runs SET state='failed',ended_at=?,error=?,partial='' WHERE id=?", params![now, message, claim.run])?;
    set_state(db, &me.id, AgentState::Failed, message, now)
}

/// 間を置いて続きを行う。続けて RETRY の回数を超えたら、失敗にする。
/// progressed なら、モデルの応答を受け取れた実行から数え直す。終わり方の分からない実行は、同じ所で落ち続けうるので数え直さない。
fn retry(db: &Connection, claim: &Claim, message: &str, progressed: bool, now: i64) -> Result<()> {
    let me = &claim.agent.id;
    let failures: i64 = db.query_row(
        "SELECT count(*) FROM runs WHERE agent_id=?1 AND state='interrupted' AND error<>''
         AND generation > coalesce((SELECT max(generation) FROM runs WHERE agent_id=?1 AND id<>?2 AND NOT (state='interrupted' AND error<>'')),0)
         AND (NOT ?3 OR generation >= coalesce((SELECT max(r.generation) FROM runs r JOIN messages m ON m.run_id=r.id
             WHERE r.agent_id=?1 AND m.agent_id=?1 AND m.role='assistant'),0))",
        params![me, claim.run, progressed],
        |r| r.get(0),
    )?;
    let Some(delay) = RETRY.get(failures as usize) else { return fail_run(db, claim, message, now) };
    db.execute("UPDATE runs SET state='interrupted',ended_at=?,error=?,partial='' WHERE id=?", params![now, message, claim.run])?;
    db.execute("UPDATE agents SET retry_at=? WHERE id=?", params![now + delay, me])?;
    set_state(db, me, AgentState::Runnable, message, now)
}

fn conversation(db: &Connection, agent: &str) -> Result<Vec<Message>> {
    let mut query = db.prepare_cached("SELECT role,blocks FROM messages WHERE agent_id=? ORDER BY seq")?;
    let mut out: Vec<Message> = vec![];
    for row in query.query_map([agent], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (role, blocks) = row?;
        let (assistant, blocks) = (role == "assistant", serde_json::from_str::<Vec<Block>>(&blocks)?);
        if blocks.is_empty() {
            continue; // 思考だけの応答から、思考を除いた
        }
        match out.last_mut() {
            // ツールの結果と、その後に届いた入力は、1つの入力にまとめる
            Some(last) if last.assistant == assistant => last.blocks.extend(blocks),
            _ => out.push(Message { assistant, blocks }),
        }
    }
    Ok(out)
}

/// 応答と、応答に含まれる操作の予定を記録する。
fn record_response(db: &Transaction<'_>, claim: &Claim, blocks: &[Block], input_tokens: i64, output_tokens: i64, now: i64) -> Result<Vec<Call>> {
    let message = append(db, claim, "assistant", blocks, &[], now)?;
    let mut calls = vec![];
    for block in blocks {
        if let Block::ToolCall { id, name, input } = block {
            db.execute(
                "INSERT INTO tool_calls(run_id,agent_id,message_seq,call_id,name,input,state) VALUES(?,?,?,?,?,?,'planned')",
                params![claim.run, claim.agent.id, message, id, name, input.to_string()],
            )?;
            calls.push(Call { seq: db.last_insert_rowid(), id: id.clone(), name: name.clone(), input: input.clone() });
        }
    }
    received(db, claim, now)?;
    db.execute(
        "UPDATE runs SET partial='',observed_at=?,input_tokens=input_tokens+?,output_tokens=output_tokens+? WHERE id=?",
        params![now, input_tokens, output_tokens, claim.run],
    )?;
    Ok(calls)
}

/// エージェント自身の会話を、古い順の番号の範囲で、1件ずつ JSON の行にして返す。長ければ offset 文字目から切り、続きの読み方を付ける。
fn reread(db: &Connection, agent: &str, after: usize, through: Option<usize>, offset: usize) -> Result<String> {
    let messages = conversation(db, agent)?;
    let through = through.unwrap_or(messages.len()).min(messages.len());
    let (mut lines, mut reading) = (vec![], vec![]);
    for (n, message) in messages.iter().enumerate().map(|(i, m)| (i + 1, m)).take(through) {
        for block in &message.blocks {
            let line = match block {
                Block::Text { text } if message.assistant => json!({"message": n, "you": text}),
                Block::Text { text } => json!({"message": n, "input": text}),
                Block::ToolCall { id, name, input } => {
                    if name == "events" {
                        reading.push(id);
                    }
                    json!({"message": n, "call": name, "id": id, "arguments": input})
                }
                // 前に読み返したものまで載せると、読むたびに長くなって終わらない
                Block::ToolResult { id, .. } if reading.contains(&id) => json!({"message": n, "result": "(left out: an earlier reading of this record)", "id": id}),
                Block::ToolResult { id, text, error } => json!({"message": n, "result": text, "id": id, "error": error}),
                Block::Opaque { .. } => continue,
            };
            if n > after {
                lines.push(line.to_string());
            }
        }
    }
    if lines.is_empty() {
        return Ok(format!("Nothing in this range. Your conversation has messages 1 to {}.", messages.len()));
    }
    let whole = lines.join("\n");
    let (total, end) = (whole.chars().count(), offset.saturating_add(REREAD));
    let mut out: String = whole.chars().skip(offset).take(REREAD).collect();
    if end < total {
        out += &format!("\n[cut here: {end} of {total} characters were shown. For the rest, call events with after {after}, through {through}, offset {end}]");
    }
    Ok(out)
}

fn append(db: &Connection, claim: &Claim, role: &str, blocks: &[Block], events: &[&str], now: i64) -> Result<i64> {
    db.execute(
        "INSERT INTO messages(agent_id,run_id,role,blocks,events,created_at) VALUES(?,?,?,?,?,?)",
        params![claim.agent.id, claim.run, role, serde_json::to_string(blocks)?, json!(events).to_string(), now],
    )?;
    Ok(db.last_insert_rowid())
}

/// 最後の応答のツール呼び出しに結果が付いていなければ、記録にある結果を会話に足す。実行していないものは、そのとおりに書く。
fn close_calls(db: &Connection, run: &str, agent: &str, now: i64) -> Result<()> {
    let last: Option<(i64, String)> =
        db.query_row("SELECT seq,role FROM messages WHERE agent_id=? ORDER BY seq DESC LIMIT 1", [agent], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    let Some((message, _)) = last.filter(|(_, role)| role == "assistant") else { return Ok(()) };
    db.execute(
        "UPDATE tool_calls SET state='held',result='Not executed: the run stopped before this call.' WHERE message_seq=? AND state='planned'",
        [message],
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
/// 終わりの印は、送り手が先に知れないイベント ID を含むので、本文では偽れない。
fn render(e: &Event, me: &str) -> String {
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
        if e.kind == EventKind::Correction {
            head += &format!("; forwarded from correction event {original}; apply where it changes this worker's assignment");
        } else {
            head += &format!("; answers event {original}");
        }
    }
    if let Some(original) = &e.corrects {
        head += &format!("; replaces what event {original} said, where they differ");
    }
    if let Some(d) = e.delivery.as_ref().filter(|d| d.original_agent != me) {
        head += &format!("; taken over from agent {}", d.original_agent);
    }
    if !e.tasks.is_empty() {
        head += &format!("; tasks {}", e.tasks.iter().map(|t| format!("#{t}")).collect::<Vec<_>>().join(" "));
    }
    format!("{head}\n\n{}\n\n[end event {}]", e.body, e.id)
}

/// 途中の状態を見せずに、ファイル全体を書く。前のファイルがあれば、その権限を引き継ぐ。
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
