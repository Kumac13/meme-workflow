//! 担当(Sub)と、その試行の記録。

use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, ValueRef};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, named_params, params};
use serde_json::{Value, json};

use super::flow::{Caps, Mine, OPEN, accepted, cancel, close, deliver_request, new_request, own_request, refuse_deep, tell_halted, work};
use super::{Claim, Draft, Event, NATIVE, Sent, Store, agent_id, deliver, event, event_row, exists, guard, insert, render, set_state};
use crate::types::*;
use crate::worker::task::{Completion, Reading};

/// 終わっていない試行の状態。
const ACTIVE: &str = "('starting','running','stopping','unknown')";
pub(crate) const INPUTS_CHANGED: &str = "worker_inputs_changed";
const UNLAUNCHED: &str = "state='failed' AND error='launch_failed' AND exit_code IS NULL";
// 起動できなかった試行を挟んでも、非ゼロ終了で止まった依頼は明示的な続行を待つ。
const AFTER_NONZERO_EXIT: &str = "coalesce((
    SELECT state='failed' AND error='nonzero_exit' AND exit_code<>0 FROM dispatches
    WHERE request=r.id AND worker_id=r.agent_id
      AND NOT (state='failed' AND error IS 'launch_failed' AND exit_code IS NULL)
    ORDER BY rowid DESC LIMIT 1
),false)";
const LAUNCH_RETRY: &str = "launch-retry:";

/// 試行の状態。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchState {
    Starting,
    Running,
    /// 停止を頼んだ。まだ終わっていない
    Stopping,
    /// 見届けるプロセスを確かめられない。失敗とは限らないので、場所の予約は残す
    Unknown,
    Succeeded,
    WaitingInput,
    Failed,
    Cancelled,
    /// 途中で終わった
    Interrupted,
}

const STATES: [(DispatchState, &str); 9] = [
    (DispatchState::Starting, "starting"),
    (DispatchState::Running, "running"),
    (DispatchState::Stopping, "stopping"),
    (DispatchState::Unknown, "unknown"),
    (DispatchState::Succeeded, "succeeded"),
    (DispatchState::WaitingInput, "waiting_input"),
    (DispatchState::Failed, "failed"),
    (DispatchState::Cancelled, "cancelled"),
    (DispatchState::Interrupted, "interrupted"),
];

impl ToSql for DispatchState {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(self.as_str().into())
    }
}

impl FromSql for DispatchState {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        let text = value.as_str()?;
        STATES.iter().find(|(_, name)| *name == text).map(|(state, _)| *state).ok_or(FromSqlError::InvalidType)
    }
}

impl DispatchState {
    pub fn as_str(self) -> &'static str {
        STATES.iter().find(|(state, _)| *state == self).map_or("", |(_, name)| name)
    }
    pub fn active(self) -> bool {
        matches!(self, Self::Starting | Self::Running | Self::Stopping | Self::Unknown)
    }
    /// 担当のエージェントとしての状態。
    fn agent(self) -> AgentState {
        match self {
            Self::Starting | Self::Running | Self::Stopping => AgentState::Running,
            Self::Unknown => AgentState::Unknown,
            Self::Succeeded | Self::WaitingInput => AgentState::Idle,
            Self::Failed | Self::Interrupted => AgentState::Failed,
            // 本人が止めた担当は、止めるよう頼んだときに stopped にしてある
            Self::Cancelled => AgentState::Idle,
        }
    }
}

/// 担当を所有する親。2つは確かめ方が違うので、ID が同じでも別のものとして扱う。
#[derive(Debug, Clone, PartialEq)]
pub enum Owner {
    /// meme-flow の親。知らせの宛先にもなる
    Agent(String),
    /// meme-flow の外の会話(Claude Code など)
    Session(String),
}

impl Owner {
    pub fn id(&self) -> &str {
        match self {
            Self::Agent(id) | Self::Session(id) => id,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Worker {
    pub id: String,
    pub project_id: String,
    /// 分からなければ None
    pub owner: Option<Owner>,
    pub cwd: String,
    pub provider: String,
    pub provider_id: Option<String>,
    pub model: String,
    pub mode: String,
}

/// 1回の試行と、それを行う担当。
#[derive(Debug, Clone)]
pub struct Dispatch {
    pub id: String,
    pub worker: Worker,
    pub tasks: Vec<i64>,
    pub for_event: Option<String>,
    pub for_request: Option<String>,
    /// この試行で進める、担当の側の依頼
    request: Option<String>,
    digest: String,
    pub prompt: String,
    pub title: Option<String>,
    pub checkout: String,
    pub state: DispatchState,
    pub pid: Option<i64>,
    pub(crate) launch_pending: bool,
    token_hash: Option<String>,
    pub report: Option<String>,
    pub question: Option<String>,
    pub result: Option<String>,
    pub error: Option<String>,
    pub exit_code: Option<i64>,
    pub(crate) request_event: Option<String>,
    report_event: Option<String>,
    question_event: Option<String>,
    pub end_event: Option<String>,
    pub stop_requested_at: Option<String>,
    pub ended_at: Option<String>,
    pub received_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

// 親が引き継がれると agents.owner_id が変わるので、試行には写さず、いつもここから読む
const WORKER: &str = "SELECT w.*, w.id AS worker_id, a.owner_id AS parent_agent FROM workers w LEFT JOIN agents a ON a.id=w.id";
const DISPATCH: &str = "SELECT d.*, w.project_id,w.cwd,w.provider,w.provider_id,w.mode,w.model,w.parent_session, a.owner_id AS parent_agent,
    (l.dispatch_id IS NOT NULL AND l.attempted_at IS NULL) AS launch_pending,
    (SELECT json_group_array(task) FROM (SELECT task FROM dispatch_tasks WHERE dispatch_id=d.id ORDER BY task)) AS tasks
    FROM dispatches d JOIN workers w ON w.id=d.worker_id LEFT JOIN agents a ON a.id=w.id LEFT JOIN dispatch_launches l ON l.dispatch_id=d.id";

fn worker_row(r: &Row) -> rusqlite::Result<Worker> {
    let agent = r.get::<_, Option<String>>("parent_agent")?.map(Owner::Agent);
    let session = r.get::<_, Option<String>>("parent_session")?.map(Owner::Session);
    Ok(Worker {
        id: r.get("worker_id")?,
        project_id: r.get("project_id")?,
        owner: agent.or(session),
        cwd: r.get("cwd")?,
        provider: r.get("provider")?,
        provider_id: r.get("provider_id")?,
        model: r.get("model")?,
        mode: r.get("mode")?,
    })
}

fn dispatch_row(r: &Row) -> rusqlite::Result<Dispatch> {
    let tasks: String = r.get("tasks")?;
    Ok(Dispatch {
        id: r.get("id")?,
        worker: worker_row(r)?,
        tasks: serde_json::from_str(&tasks).unwrap_or_default(),
        for_event: r.get("for_event")?,
        for_request: r.get("for_request")?,
        request: r.get("request")?,
        digest: r.get("digest")?,
        prompt: r.get("prompt")?,
        title: r.get("title")?,
        checkout: r.get("checkout")?,
        state: r.get("state")?,
        pid: r.get("pid")?,
        launch_pending: r.get("launch_pending")?,
        token_hash: r.get("token_hash")?,
        report: r.get("report")?,
        question: r.get("question")?,
        result: r.get("result")?,
        error: r.get("error")?,
        exit_code: r.get("exit_code")?,
        request_event: r.get("request_event")?,
        report_event: r.get("report_event")?,
        question_event: r.get("question_event")?,
        end_event: r.get("end_event")?,
        stop_requested_at: r.get("stop_requested_at")?,
        ended_at: r.get("ended_at")?,
        received_at: r.get("received_at")?,
        created_at: r.get("created_at")?,
        updated_at: r.get("updated_at")?,
    })
}

/// 担当を頼んだ親の起動。製品 CLI ではコマンド開始後に届いた訂正も区別する。
#[derive(Debug, Clone)]
pub enum ParentRun {
    Native(Claim),
    Product { claim: Claim, started_after: i64 },
}

/// 試行を始める予約。確かめ終わった値だけを入れる。
pub struct Reservation<'a> {
    pub by: &'a Principal,
    pub parent_run: Option<&'a ParentRun>,
    /// CLI が製品のペインで確かめた会話
    pub task_conversation: Option<&'a str>,
    /// 依頼キーを分ける送り手
    pub sender: &'a str,
    /// 担当を所有する親
    pub owner: Option<&'a Owner>,
    pub project_id: &'a str,
    /// 続きを頼む担当。None なら新しく作る
    pub worker: Option<&'a str>,
    pub provider: &'a str,
    pub model: &'a str,
    pub mode: &'a str,
    pub cwd: &'a str,
    pub checkout: &'a str,
    pub request_id: &'a str,
    pub digest: &'a str,
    pub prompt: &'a str,
    pub title: Option<&'a str>,
    /// 親の、どのイベントか依頼のためか
    pub for_id: Option<&'a str>,
    /// 担当に届いているものだけで続けるとき、その依頼。新しい依頼は作らない
    pub pending: Option<&'a str>,
    pub tasks: &'a [i64],
    /// Task を確かめた結果。所有する親のセッション内で使う
    pub readings: &'a [Reading],
    /// 1つの親が同時に動かせる数
    pub limit: i64,
}

/// 試行の終わり方。
pub struct Ending {
    pub conversation: Option<String>,
    pub result: Option<String>,
    pub question: Option<String>,
    pub artifacts: Vec<(String, String)>,
    pub error: Option<String>,
    /// 製品が、終わりまで出力した
    pub complete: bool,
    pub code: Option<i64>,
}

fn busy(message: &str) -> Error {
    Error { code: "busy", message: message.into(), retryable: true }
}

fn dispatch(db: &Connection, id: &str) -> Result<Dispatch> {
    db.query_row(&format!("{DISPATCH} WHERE d.id=?"), [id], dispatch_row).optional()?.ok_or_else(|| Error::not_found("Unknown dispatch"))
}

/// 同じ送り手から、同じ依頼キーで受け付けた試行。内容が違えば競合。
fn same_request(db: &Connection, sender: &str, request_id: &str, digest: &str) -> Result<Option<Dispatch>> {
    let sql = format!("{DISPATCH} WHERE d.sender=? AND d.request_id=?");
    match db.query_row(&sql, [sender, request_id], dispatch_row).optional()? {
        Some(d) if d.digest != digest => Err(Error::conflict("Request ID already used with different input")),
        found => Ok(found),
    }
}

impl Store {
    pub fn project_root(&self, project_id: &str) -> Result<String> {
        let found = self.db.query_row("SELECT root FROM projects WHERE id=?", [project_id], |r| r.get(0)).optional()?;
        found.ok_or_else(|| Error::not_found("Project is no longer configured"))
    }

    pub fn worker(&self, id: &str) -> Result<Worker> {
        let found = self.db.query_row(&format!("{WORKER} WHERE w.id=?"), [id], worker_row).optional()?;
        found.ok_or_else(|| Error::not_found("Unknown worker"))
    }

    pub fn dispatch(&self, id: &str) -> Result<Dispatch> {
        dispatch(&self.db, id)
    }

    pub fn same_request(&self, sender: &str, request_id: &str, digest: &str) -> Result<Option<Dispatch>> {
        same_request(&self.db, sender, request_id, digest)
    }

    /// Project か親(meme-flow の親か、外の会話の ID)で絞った試行。古い順。
    pub fn dispatches(&self, project_id: Option<&str>, parent: Option<&str>) -> Result<Vec<Dispatch>> {
        let sql = format!("{DISPATCH} WHERE (?1 IS NULL OR w.project_id=?1) AND (?2 IS NULL OR ?2 IN (a.owner_id,w.parent_session)) ORDER BY d.rowid");
        let mut query = self.db.prepare_cached(&sql)?;
        Ok(query.query_map([project_id, parent], dispatch_row)?.collect::<rusqlite::Result<_>>()?)
    }

    /// 終わっていない試行と、起動を試してからの秒数。起動の記録が無ければ、作られてからの秒数。
    pub fn active_dispatches(&self) -> Result<Vec<(Dispatch, i64)>> {
        let sql = DISPATCH.replacen("SELECT ", "SELECT strftime('%s','now')-strftime('%s',coalesce(l.attempted_at,d.created_at)) AS age, ", 1);
        let mut query = self.db.prepare_cached(&format!("{sql} WHERE d.state IN {ACTIVE} ORDER BY d.rowid"))?;
        Ok(query.query_map([], |r| Ok((dispatch_row(r)?, r.get("age")?)))?.collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn reserved_dispatches(&self) -> Result<Vec<Dispatch>> {
        let mut query = self.db.prepare_cached(&format!("{DISPATCH} WHERE d.state='starting' AND d.pid IS NULL AND launch_pending ORDER BY d.rowid"))?;
        Ok(query.query_map([], dispatch_row)?.collect::<rusqlite::Result<_>>()?)
    }

    /// 試行を予約する。確かめと予約は、1つのトランザクションで行う。新しく作ったら true。
    /// keep が偽なら、予約できるかを試すだけで、予約は残さない。
    pub fn reserve(&mut self, r: &Reservation, keep: bool) -> Result<(Dispatch, bool)> {
        let (now, caps) = (now_ms(), self.caps);
        let tx = self.tx()?;
        if let Some(run) = r.parent_run {
            check_worker_order(&tx, run, r.for_id, r.worker)?;
        }
        if let Some(previous) = same_request(&tx, r.sender, r.request_id, r.digest)? {
            return Ok((previous, false));
        }
        let parent = match r.owner {
            Some(Owner::Agent(id)) => Some(id.as_str()),
            _ => None,
        };
        if let Some(parent) = parent
            && !is_parent(&tx, parent)?
        {
            return Err(Error::forbidden("Only a parent can have workers"));
        }
        if let Some(parent) = parent {
            check_grant(&tx, r, parent)?;
        }
        let origin = r.for_id.map(|id| origin(&tx, id, parent)).transpose()?;
        let checks = check_tasks(&tx, r, now)?;
        let taken = |sql: &str, value: &str| -> Result<i64> {
            let sql = format!("SELECT count(*) FROM dispatches d JOIN workers w ON w.id=d.worker_id LEFT JOIN agents a ON a.id=w.id WHERE d.state IN {ACTIVE} AND {sql}");
            Ok(tx.query_row(&sql, [value], |r| r.get(0))?)
        };
        if let Some(worker) = r.worker {
            // 手動で止めた担当を動かせるのは、本人だけ
            if parent.is_some() && *r.by != Principal::Human && exists(&tx, worker)? == AgentState::Stopped {
                return Err(Error::new(STOPPED, "This worker was stopped by the user"));
            }
            if taken("d.worker_id=?", worker)? > 0 {
                return Err(busy("Worker is running"));
            }
            let missing_id: bool = tx.query_row("SELECT provider_id IS NULL FROM workers WHERE id=?", [worker], |r| r.get(0))?;
            if missing_id && !(r.request_id.starts_with(LAUNCH_RETRY) && unlaunched(&tx, worker, r.pending)?) {
                return Err(Error::new("resume_failed", "Missing conversation ID. See worker list and worker result for handoff"));
            }
        }
        if r.mode == "edit" && taken("w.mode='edit' AND d.checkout=?", r.checkout)? > 0 {
            return Err(Error { retryable: true, ..Error::conflict("Checkout already has an editor") });
        }
        // 親が分からない起動は、どの親の数にも入れられないので止めない
        let active = match r.owner {
            Some(Owner::Agent(id)) => taken("a.owner_id=?", id)?,
            Some(Owner::Session(id)) => taken("w.parent_session=?", id)?,
            None => 0,
        };
        if active >= r.limit {
            return Err(busy("Parent session parallel limit reached"));
        }
        let (for_event, mine) = origin.unzip();
        let mine = mine.flatten();
        let mine = mine.as_deref().map(|request| Mine { request, caps });
        let resume = match (r.pending, r.worker, &mine) {
            (None, Some(worker), Some(mine)) => {
                let sql = format!("SELECT r.id {UNREAD} AND r.for_request=?2 AND e.kind='correction'
                    AND {AFTER_NONZERO_EXIT} ORDER BY e.seq DESC LIMIT 1");
                tx.query_row(&sql, params![worker, mine.request], |row| row.get::<_, String>(0)).optional()?
            }
            _ => None,
        };
        // 質問への答えは、新しい依頼を作らない
        let asked = r.worker.map(|id| open_question(&tx, id)).transpose()?.flatten()
            .filter(|q| resume.as_deref().map_or(!q.waits_for_send, |request| q.request == request));
        if let (Some(mine), Some(parent), None, None) = (&mine, parent, r.pending.or(resume.as_deref()), &asked)
            && let Some(e) = refuse_deep(&tx, parent, mine, now)?
        {
            tx.commit()?;
            return Err(e);
        }
        let worker = match r.worker {
            Some(id) => id.to_string(),
            None => {
                let id = new_id();
                let session = match r.owner {
                    Some(Owner::Session(id)) => Some(id),
                    _ => None,
                };
                tx.execute(
                    "INSERT INTO workers(id,project_id,parent_session,cwd,provider,model,mode) VALUES(?,?,?,?,?,?,?)",
                    params![id, r.project_id, session, r.cwd, r.provider, r.model, r.mode],
                )?;
                if let Some(parent) = parent {
                    create_agent(&tx, r, &id, parent, now)?;
                }
                id
            }
        };
        let (request, asked) = match (r.pending, parent) {
            (Some(request), _) => (Some(work(&tx, request)?.id), None),
            (None, Some(_)) => {
                let (request, event) = ask_worker(&tx, r, &worker, mine, resume.as_deref(), asked.as_ref(), now)?;
                (Some(request), Some(event))
            }
            (None, None) => (None, None),
        };
        let id = new_id();
        tx.execute(
            "INSERT INTO dispatches(id,worker_id,sender,request_id,digest,prompt,title,checkout,for_event,for_request,request,request_event,state)
             VALUES(:id,:worker,:sender,:key,:digest,:prompt,:title,:checkout,:for_event,(SELECT for_request FROM requests WHERE id=:request),:request,:event,'starting')",
            named_params! {":id": id, ":worker": worker, ":sender": r.sender, ":key": r.request_id, ":digest": r.digest, ":prompt": r.prompt,
                ":title": r.title, ":checkout": r.checkout, ":for_event": for_event, ":request": request, ":event": asked},
        )?;
        tx.execute("INSERT INTO dispatch_launches(dispatch_id) VALUES(?)", [&id])?;
        for (task, check) in &checks {
            let c = check.as_ref();
            tx.execute(
                "INSERT INTO dispatch_tasks(dispatch_id,task,issuer,state_before,read_at,version,used_at) VALUES(?,?,?,?,?,?,?)",
                params![id, task, c.map(|c| &c.issuer), c.map(|c| &c.before), c.map(|c| c.read_at), c.and_then(|c| c.version.as_ref()), c.map(|c| c.used_at)],
            )?;
            if let Some(event) = &asked {
                tx.execute("INSERT INTO event_tasks VALUES(?,?)", params![event, task])?;
            }
        }
        if parent.is_some() {
            set_state(&tx, &worker, AgentState::Running, "", now)?;
        }
        let made = dispatch(&tx, &id)?;
        if keep {
            tx.commit()?;
        }
        Ok((made, true))
    }

    /// 起動をまだ試していない予約を、1つの呼び出しだけが引き受ける。
    /// この書き込みの後に止まったら、起動の有無が分からないので試し直さない。
    pub(crate) fn begin_dispatch_launch(&mut self, id: &str) -> Result<bool> {
        let changed = self.db.execute(
            "UPDATE dispatch_launches SET attempted_at=CURRENT_TIMESTAMP WHERE dispatch_id=? AND attempted_at IS NULL
             AND EXISTS(SELECT 1 FROM dispatches WHERE id=? AND state='starting' AND pid IS NULL)",
            params![id, id],
        )?;
        Ok(changed != 0)
    }

    /// 見届けるプロセスが、試行を引き受ける。ほかが引き受けたか、始まる前に止められていれば None。
    pub fn claim_dispatch(&mut self, id: &str, pid: u32, token_hash: &str) -> Result<Option<Dispatch>> {
        let tx = self.tx()?;
        let changed = tx.execute(
            "UPDATE dispatches SET state='running',pid=?,token_hash=?,updated_at=CURRENT_TIMESTAMP WHERE id=? AND state='starting' AND pid IS NULL",
            params![pid, token_hash, id],
        )?;
        let claimed = dispatch(&tx, id)?;
        if changed == 0 {
            return Ok(None);
        }
        if claimed.worker.mode == "edit" && expired_launch_evidence(&tx, &claimed)? {
            return Err(Error::new("task_evidence_expired", "Task evidence expired before the worker started"));
        }
        tx.execute("UPDATE requests SET state='working',updated_at=? WHERE id=? AND state='accepted'", params![now_ms(), claimed.request])?;
        tx.commit()?;
        Ok(Some(claimed))
    }

    /// この試行の依頼に届いて、まだ入力に入れていないもの(質問への返事や訂正など)。受け付けた順の (ID, 文)。
    /// ほかの依頼に届いたものは、その依頼を進める試行に渡す。
    pub fn worker_inputs(&self, d: &Dispatch) -> Result<Vec<(String, String)>> {
        Ok(worker_input_events(&self.db, d)?.into_iter().map(|e| (e.id.clone(), render(&e, &d.worker.id))).collect())
    }

    /// 動かす理由のある担当の、次に進める依頼。続ける試行が無くなった担当は、休止に戻す。
    pub fn pending_workers(&mut self) -> Result<Vec<Pending>> {
        let now = now_ms();
        let tx = self.tx()?;
        let runnable = super::strings(&tx, "SELECT a.id FROM agents a JOIN workers w ON w.id=a.id WHERE a.state='runnable' ORDER BY a.state_since,a.rowid", [])?;
        let mut out = vec![];
        for id in runnable {
            // 起動失敗後は、同じ依頼の最新の訂正をキーにして、一度だけ続きを予約する。
            let sql = format!("WITH pending AS (
                SELECT r.id AS request,e.id AS event,e.body,e.kind,e.seq,coalesce((
                    SELECT {UNLAUNCHED} FROM dispatches WHERE request=r.id AND worker_id=?1 ORDER BY rowid DESC LIMIT 1
                ),false) AS unlaunched {UNREAD} AND NOT {AFTER_NONZERO_EXIT}
            ) SELECT request,event,body,CASE WHEN unlaunched THEN '{LAUNCH_RETRY}' ELSE 'pending:' END || event AS key
            FROM pending p WHERE NOT unlaunched OR (kind='correction'
                AND seq=(SELECT max(seq) FROM pending WHERE request=p.request AND kind='correction')
                AND NOT EXISTS(SELECT 1 FROM dispatches WHERE request=p.request AND sender='program' AND request_id='{LAUNCH_RETRY}' || p.event))
            ORDER BY seq LIMIT 1");
            let row = |r: &Row| Ok(Pending { worker: id.clone(), request: r.get(0)?, event: r.get(1)?, text: r.get(2)?, key: r.get(3)? });
            match tx.query_row(&sql, [&id], row).optional()? {
                Some(found) => out.push(found),
                None => set_state(&tx, &id, AgentState::Idle, "", now)?,
            }
        }
        tx.commit()?;
        Ok(out)
    }

    /// 届いたもので続けられなかった。その依頼を失敗として終わらせ、親に伝える。
    pub fn refuse_pending(&mut self, p: &Pending, why: &str) -> Result<()> {
        let now = now_ms();
        let tx = self.tx()?;
        let owner: Option<String> = tx.query_row("SELECT owner_id FROM agents WHERE id=?", [&p.worker], |r| r.get(0))?;
        if let (Ok(one), Some(owner)) = (work(&tx, &p.request), owner) {
            let text = format!("Worker {} did not read event {}: {why}\n\nTo go on, give it the input again with worker_send (worker send in the CLI).", p.worker, p.event);
            let from = Principal::Agent { id: p.worker.clone() };
            let draft = Draft {
                to: Some(&owner),
                request: one.for_request.as_deref(),
                reply_to: Some(&one.event),
                ..Draft::new(&from, Channel::Manager, EventKind::Failed, &p.worker, &text)
            };
            let told = insert(&tx, &draft, now)?;
            finish_request(&tx, &p.worker, &one.id, RequestState::Failed, &told, now)?;
            deliver(&tx, &told, &owner, &owner, true, now)?;
        }
        Ok(tx.commit()?)
    }

    /// 手動で止められている担当への依頼を、保存だけする。本人が再開した後に、担当の入力になる。
    #[allow(clippy::too_many_arguments)]
    pub fn save_for_worker(&mut self, by: &Principal, worker: &str, key: &str, digest: &str, text: &str, tasks: &[i64], for_id: Option<&str>, parent_run: Option<&ParentRun>) -> Result<Sent> {
        let (now, caps) = (now_ms(), self.caps);
        let tx = self.tx()?;
        if let Some(run) = parent_run {
            check_worker_order(&tx, run, for_id, Some(worker))?;
        }
        let key = saved_key(key);
        if let Some(sent) = accepted(&tx, by, &key, digest)? {
            return Ok(sent);
        }
        let mine = for_id.map(|id| origin(&tx, id, agent_id(by))).transpose()?.and_then(|(_, request)| request);
        let mine = mine.as_deref().map(|request| Mine { request, caps });
        if let (Some(mine), Some(parent)) = (&mine, agent_id(by))
            && let Some(e) = refuse_deep(&tx, parent, mine, now)?
        {
            tx.commit()?;
            return Err(e);
        }
        let channel = if agent_id(by).is_some() { Channel::Runtime } else { Channel::Cli };
        let draft = Draft { key: Some(&key), digest, ..Draft::new(by, channel, EventKind::Request, "", text) };
        let sent = deliver_request(&tx, draft, worker, None, tasks, mine, now)?;
        tx.commit()?;
        Ok(sent)
    }

    /// 前に save_for_worker で保存したもの。
    pub fn saved_for_worker(&self, by: &Principal, key: &str, digest: &str) -> Result<Option<Sent>> {
        accepted(&self.db, by, &saved_key(key), digest)
    }

    /// 親のツール呼び出しで始めた試行か、保存した依頼。どちらも無ければ (None, None) で、何も始めていない。
    pub fn begun_by_call(&self, seq: i64) -> Result<(Option<Dispatch>, Option<Event>)> {
        let agent: String = self.db.query_row("SELECT agent_id FROM tool_calls WHERE seq=?", [seq], |r| r.get(0))?;
        let (sender, key) = (Principal::Agent { id: agent }.key(), call_key(seq));
        let found = self.db.query_row(&format!("{DISPATCH} WHERE d.sender=? AND d.request_id=?"), [&sender, &key], dispatch_row).optional()?;
        let saved: Option<String> =
            self.db.query_row("SELECT id FROM events WHERE sender=? AND request_key=?", [&sender, &saved_key(&key)], |r| r.get(0)).optional()?;
        Ok((found, saved.map(|id| event(&self.db, &id)).transpose()?))
    }

    /// 親のツールが、どの依頼のために担当を使うか。省けるのは、開いている依頼が1つのときか、担当の質問に答えるとき。
    pub fn request_of_call(&self, parent: &str, asked: Option<&str>, worker: Option<&str>) -> Result<Option<String>> {
        match own_request(&self.db, parent, asked) {
            Err(e) if asked.is_none() => match worker.map(|id| open_question(&self.db, id)).transpose()?.flatten().filter(|q| !q.waits_for_send) {
                Some(question) => Ok(question.theirs),
                None => Err(e),
            },
            found => found.map(Some),
        }
    }

    pub(crate) fn product_worker_run(&self, claim: Claim) -> Result<ParentRun> {
        let started_after = self.db.query_row("SELECT coalesce(max(seq),0) FROM events", [], |r| r.get(0))?;
        Ok(ParentRun::Product { claim, started_after })
    }

    pub(crate) fn check_worker_order(&self, run: &ParentRun, for_id: Option<&str>, worker: Option<&str>) -> Result<()> {
        check_worker_order(&self.db, run, for_id, worker)
    }

    /// 書く担当を準備する前に、そうしてよいかを確かめ、for_id(親のイベントか依頼)が属する、親の依頼を返す。規則は、予約のときと同じ。
    pub fn request_for_worker(&self, by: &Principal, parent: &str, for_id: Option<&str>) -> Result<Option<String>> {
        if *by != Principal::Human && !may_write(&self.db, parent)? {
            return Err(Error::forbidden("This parent cannot write without the user's approval, so it cannot prepare a worktree"));
        }
        Ok(for_id.map(|id| origin(&self.db, id, Some(parent))).transpose()?.and_then(|(_, request)| request))
    }

    /// これから製品を起動する。依頼と届いていたものを、担当の入力に入れたことにする。返すのは、ここで新しく入れたもの。
    pub fn worker_presented(&mut self, d: &Dispatch, inputs: &[String]) -> Result<Vec<String>> {
        let (now, mut new) = (now_ms(), vec![]);
        let tx = self.tx()?;
        check_worker_launch(&tx, d, inputs)?;
        for event in inputs.iter().chain(&d.request_event) {
            if tx.execute("UPDATE deliveries SET presented_at=? WHERE event_id=? AND agent_id=? AND presented_at IS NULL", params![now, event, d.worker.id])? == 1 {
                new.push(event.clone());
            }
        }
        tx.commit()?;
        Ok(new)
    }

    /// 提示の確定後にもう一度照合する。呼び出し側は製品の起動が返るまで書き込みロックを持つ。
    pub(crate) fn lock_worker_launch(&mut self, d: &Dispatch) -> Result<Transaction<'_>> {
        let tx = self.tx()?;
        check_worker_launch(&tx, d, &[])?;
        Ok(tx)
    }

    /// 起動できなかった。worker_presented で入れたことにしたものを戻す。
    pub fn worker_not_presented(&mut self, d: &Dispatch, events: &[String]) -> Result<()> {
        let tx = self.tx()?;
        for event in events {
            tx.execute("UPDATE deliveries SET presented_at=NULL WHERE event_id=? AND agent_id=?", params![event, d.worker.id])?;
        }
        Ok(tx.commit()?)
    }

    /// 動いている担当の会話の ID を、終わりを待たずに残す。
    pub fn save_conversation(&mut self, d: &Dispatch, conversation: &str) -> Result<()> {
        self.db.execute("UPDATE workers SET provider_id=? WHERE id=? AND provider_id IS NULL", params![conversation, d.worker.id])?;
        Ok(())
    }

    /// 担当からの報告か質問。実行中の試行の資格を持つものだけを受け付け、親への知らせにする。
    pub fn worker_says(&mut self, id: &str, token: &str, question: bool, body: &str) -> Result<()> {
        let (now, caps) = (now_ms(), self.caps);
        let tx = self.tx()?;
        let refused = || Error::forbidden("This report requires the active runner's credentials");
        let d = dispatch(&tx, id).map_err(|e| if e.code == "not_found" { refused() } else { e })?;
        // 見届けるプロセスを確かめられない間も、担当は動いていて、資格は確かめられる
        if !matches!(d.state, DispatchState::Running | DispatchState::Unknown) || token.is_empty() || d.token_hash.as_deref() != Some(&digest(token.as_bytes())) {
            return Err(refused());
        }
        let (field, before) = if question { ("question", &d.question) } else { ("report", &d.report) };
        // 同じ内容の送り直しは、1回だけ伝える
        if before.as_deref() != Some(body) {
            tx.execute(&format!("UPDATE dispatches SET {field}=? WHERE id=?"), params![body, id])?;
            if question {
                ask(&tx, &d, body, caps, now)?;
            } else if let Some(event) = tell(&tx, &d, EventKind::Progress, None, &format!("{}\n\n{body}", heading(&d, "reported")), false, now)? {
                tx.execute("UPDATE dispatches SET report_event=? WHERE id=?", params![event, id])?;
            }
        }
        Ok(tx.commit()?)
    }

    /// 止めるよう頼む。終わったことは、見届けるプロセスが別に記録する。
    /// 本人が止めたなら(manual)、担当はその後、本人が再開するまで動かない。
    pub fn stop_dispatch(&mut self, id: &str, manual: bool) -> Result<Dispatch> {
        let tx = self.tx()?;
        if ask_to_stop(&tx, "id=?", id)? && manual {
            let (worker, now) = (dispatch(&tx, id)?.worker.id, now_ms());
            if external(&tx, &worker)? {
                tell_halted(&tx, &worker, "The user stopped it", now)?;
                set_state(&tx, &worker, AgentState::Stopped, "", now)?;
            }
        }
        let d = dispatch(&tx, id)?;
        tx.commit()?;
        Ok(d)
    }

    /// 終わりを記録し、親に知らせる。pid は、この終わりを見たときの見届けるプロセス。
    /// すでに終わっているか、見届けるプロセスが替わっていれば、何もせずに false。
    pub fn end_dispatch(&mut self, id: &str, pid: Option<i64>, end: &Ending) -> Result<bool> {
        let (now, caps) = (now_ms(), self.caps);
        let tx = self.tx()?;
        let d = dispatch(&tx, id)?;
        if !d.state.active() || d.pid != pid {
            return Ok(false);
        }
        let mut error = end.error.clone();
        match (&d.worker.provider_id, &end.conversation) {
            (Some(before), now) if now.as_ref() != Some(before) => error = error.or(Some("resume_failed".into())),
            (None, Some(conversation)) => {
                tx.execute("UPDATE workers SET provider_id=? WHERE id=?", params![conversation, d.worker.id])?;
            }
            (None, None) if end.code.unwrap_or(0) == 0 && end.complete => error = error.or(Some("missing_provider_id".into())),
            _ => {}
        }
        let (mut result, mut question) = (end.result.clone(), d.question.clone().or(end.question.clone()));
        // 止めるよう頼んだときには、もう終わりまで出力していた。止めたことは変わらないが、できたものは残す
        let finished = end.complete && error.is_none();
        let state = if d.state == DispatchState::Stopping {
            error = None;
            if !finished {
                (result, question) = (None, None);
            }
            DispatchState::Cancelled
        } else if end.code.unwrap_or(0) != 0 || error.is_some() || !end.complete || (result.is_none() && question.is_none()) {
            let why = error.get_or_insert_with(|| if end.code.unwrap_or(0) != 0 { "nonzero_exit".into() } else { "missing_result".into() });
            if matches!(why.as_str(), "interrupted" | "runner_lost") { DispatchState::Interrupted } else { DispatchState::Failed }
        } else if question.is_some() {
            DispatchState::WaitingInput
        } else {
            DispatchState::Succeeded
        };
        tx.execute(
            "UPDATE dispatches SET state=?,error=?,result=?,question=?,exit_code=?,token_hash=NULL,
             ended_at=CURRENT_TIMESTAMP,updated_at=CURRENT_TIMESTAMP WHERE id=?",
            params![state, error, result, question, end.code, id],
        )?;
        let good = matches!(state, DispatchState::Succeeded | DispatchState::WaitingInput);
        if good || (state == DispatchState::Cancelled && finished) {
            for (reference, version) in &end.artifacts {
                tx.execute("INSERT INTO artifacts VALUES(?,?,?)", params![id, reference, version])?;
            }
        }
        if good {
            tx.execute("UPDATE deliveries SET received_at=?1 WHERE agent_id=?2 AND presented_at IS NOT NULL AND received_at IS NULL", params![now, d.worker.id])?;
        }
        // 動いている間に、同じ依頼への訂正が届いていれば、この結果は前の前提で書かれている。依頼は開いたままにして、続きで終わらせる
        let more = state == DispatchState::Succeeded && unread(&tx, &d.worker.id, d.request.as_deref())?;
        // 起動失敗で未提示に戻った訂正と、非ゼロ終了まで入力に入らなかった訂正は同じ依頼に残す。
        let correction_waits = state == DispatchState::Failed
            && match error.as_deref() {
                Some("launch_failed") => end.code.is_none(),
                Some("nonzero_exit") => d.for_request.is_some(),
                _ => false,
            }
            && tx.query_row(&format!("SELECT EXISTS(SELECT 1 {UNREAD} AND r.id=?2 AND e.kind='correction')"), params![d.worker.id, d.request], |r| r.get::<_, bool>(0))?;
        let told = tell_end(&tx, &d, state, error.as_deref(), result.as_deref(), question.as_deref(), more || correction_waits, caps, now)?;
        tx.execute("UPDATE dispatches SET end_event=? WHERE id=?", params![told, id])?;
        let request = match state {
            _ if more || correction_waits => None,
            DispatchState::Succeeded => Some(RequestState::Done),
            DispatchState::WaitingInput => None,
            DispatchState::Cancelled => Some(RequestState::Cancelled),
            _ => Some(RequestState::Failed),
        };
        if let (Some(mine), Some(request), Some(told)) = (&d.request, request, &told) {
            finish_request(&tx, &d.worker.id, mine, request, told, now)?;
        }
        sync_agent(&tx, &d.worker.id, state, error.as_deref().unwrap_or_default(), now)?;
        tx.commit()?;
        Ok(true)
    }

    /// 見届けるプロセスを、確かめられなくなったか、また確かめられた。lasting 秒続けて確かめられなければ、親に知らせる。
    pub fn observe_dispatch(&mut self, seen: &Dispatch, known: bool, lasting: i64) -> Result<()> {
        let state = if known { DispatchState::Running } else { DispatchState::Unknown };
        let now = now_ms();
        let tx = self.tx()?;
        // 停止を頼んだものは、終わりが分かるまでそのまま
        if seen.state != DispatchState::Stopping && seen.state != state {
            tx.execute(
                "UPDATE dispatches SET state=?,updated_at=CURRENT_TIMESTAMP WHERE id=? AND state=? AND pid IS ?",
                params![state, seen.id, seen.state, seen.pid],
            )?;
        }
        // 本人がエージェントとして止めたか、確かめられない間に依頼が取り消された
        let unwanted = "id=? AND (EXISTS(SELECT 1 FROM agents a WHERE a.id=worker_id AND a.state='stopped')
            OR EXISTS(SELECT 1 FROM requests r WHERE r.id=request AND r.state='cancelled'))";
        ask_to_stop(&tx, unwanted, &seen.id)?;
        let d = dispatch(&tx, &seen.id)?;
        if d.state.active() {
            sync_agent(&tx, &d.worker.id, d.state, "", now)?;
        }
        // 一時的に確かめられないだけのことがある。続いたときだけ、1回伝える
        let sql = "SELECT state='unknown' AND strftime('%s','now')-strftime('%s',updated_at)>=? FROM dispatches WHERE id=?";
        if tx.query_row(sql, params![lasting, d.id], |r| r.get(0))?
            && let Some(Owner::Agent(parent)) = &d.worker.owner
        {
            let (from, key) = (Principal::Agent { id: d.worker.id.clone() }, format!("unknown:{}", d.id));
            if accepted(&tx, &from, &key, "")?.is_none() {
                let body = format!("{}\n\nIt may still be working. Do not start the same work again until it ends.", heading(&d, "cannot be observed"));
                let id = insert(&tx, &Draft { key: Some(&key), ..draft(&d, &from, parent, EventKind::Monitor, None, &body) }, now)?;
                deliver(&tx, &id, parent, parent, true, now)?;
            }
        }
        Ok(tx.commit()?)
    }

    /// 所有する親が、終わった試行を自分で読んだ。読んだのが誰かは、呼ぶ側が確かめる。
    pub fn receive_dispatch(&mut self, id: &str) -> Result<()> {
        let sql = format!("UPDATE dispatches SET received_at=CURRENT_TIMESTAMP WHERE id=? AND received_at IS NULL AND state NOT IN {ACTIVE}");
        self.db.execute(&sql, [id])?;
        Ok(())
    }

    /// 終わりの知らせを、親が処理し終えた時刻。受領(received_at)とは別に進む。
    pub fn end_handled_at(&self, d: &Dispatch) -> Result<Option<i64>> {
        let sql = "SELECT handled_at FROM deliveries WHERE event_id=? AND agent_id=?";
        let parent = d.worker.owner.as_ref().map(Owner::id);
        Ok(self.db.query_row(sql, params![d.end_event, parent], |r| r.get(0)).optional()?.flatten())
    }

    pub fn artifacts(&self, dispatch: &str) -> Result<Value> {
        self.rows("SELECT ref,version FROM artifacts WHERE dispatch_id=? ORDER BY rowid", [dispatch])
    }

    /// 親に届いて、まだ入力に入っていないもの。前に返したものは除く。
    pub fn arrivals(&mut self, parent: &str) -> Result<Vec<Event>> {
        let tx = self.tx()?;
        let events: Vec<Event> = {
            let sql = format!(
                "{} WHERE d.agent_id=?1 AND d.presented_at IS NULL AND e.seq>coalesce((SELECT seq FROM worker_waits WHERE agent_id=?1),0) ORDER BY e.seq",
                super::EVENT
            );
            tx.prepare_cached(&sql)?.query_map([parent], event_row)?.collect::<rusqlite::Result<_>>()?
        };
        if let Some(last) = events.last() {
            tx.execute("INSERT INTO worker_waits VALUES(?,?) ON CONFLICT(agent_id) DO UPDATE SET seq=excluded.seq", params![parent, last.seq])?;
        }
        tx.commit()?;
        Ok(events)
    }

    /// meme-flow の親か。
    pub fn is_parent(&self, id: &str) -> Result<bool> {
        is_parent(&self.db, id)
    }

    pub(crate) fn issue_task_start(&mut self, owner: &Owner, task: i64, claim: Option<&Claim>, conversation: Option<&str>) -> Result<String> {
        let tx = self.tx()?;
        if let Some(claim) = claim {
            if claim.agent.runner == NATIVE { guard(&tx, claim)?; } else { super::external::guard(&tx, claim)?; }
        }
        if let Some((claim, seen)) = claim.zip(conversation) {
            let changed = tx.execute(
                "UPDATE external_sessions AS x SET conversation_id=?2
                 WHERE x.agent_id=?1 AND (x.conversation_id IS NULL OR x.conversation_id=?2)
                   AND NOT EXISTS(SELECT 1 FROM external_sessions o WHERE o.agent_id<>?1 AND o.provider=x.provider AND o.conversation_id=?2)",
                params![claim.agent.id, seen],
            )?;
            if changed == 0 {
                return Err(Error::stale());
            }
        }
        let issuer = task_issuer(&tx, owner, conversation)?
            .ok_or_else(|| Error::forbidden("Cannot tell which parent session will read the Task"))?;
        let ticket = new_id();
        tx.execute("INSERT INTO task_start_tickets(ticket,task,issuer,issued_at) VALUES(?,?,?,?)", params![ticket, task, issuer, now_ms()])?;
        tx.commit()?;
        Ok(ticket)
    }

    /// 予約と同じ DB に、確認された最新の完了時刻を残す。
    pub fn record_task_completion(&mut self, completion: &Completion) -> Result<()> {
        let observed_at = read_time(&self.db, &completion.observed_at, now_ms())?;
        self.db.execute(
            "INSERT INTO task_completions(task,observed_at) VALUES(?,?)
             ON CONFLICT(task) DO UPDATE SET observed_at=max(observed_at,excluded.observed_at)",
            params![completion.task, observed_at],
        )?;
        Ok(())
    }
}

fn is_parent(db: &Connection, id: &str) -> Result<bool> {
    Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM agents WHERE id=? AND role<>'sub')", [id], |r| r.get(0))?)
}

/// 親への訂正と同時に、同じ依頼のために予約された担当の入力に原文を残す。
pub(super) fn forward_correction(db: &Connection, request: &str, source: &str, draft: &Draft, now: i64) -> Result<()> {
    let mut query = db.prepare_cached(&format!(
        "SELECT r.id,r.agent_id,r.event_id FROM requests r WHERE r.for_request=? AND r.state IN {OPEN}
         AND EXISTS(SELECT 1 FROM dispatches d WHERE d.request=r.id AND d.worker_id=r.agent_id AND d.for_request=r.for_request)
         ORDER BY r.rowid"
    ))?;
    let recipients = query.query_map([request], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (request, worker, original) in recipients {
        let forwarded = Draft {
            to: Some(&worker),
            about: &worker,
            request: Some(&request),
            corrects: Some(&original),
            reply_to: Some(source),
            key: None,
            ..draft.clone()
        };
        let id = insert(db, &forwarded, now)?;
        db.execute("INSERT INTO event_tasks SELECT ?1,task FROM event_tasks WHERE event_id=?2", params![id, source])?;
        deliver(db, &id, &worker, &worker, true, now)?;
    }
    Ok(())
}

/// 親が判断してから、使う依頼への訂正や取消が届いていれば予約しない。
fn check_worker_order(db: &Connection, run: &ParentRun, for_id: Option<&str>, worker: Option<&str>) -> Result<()> {
    let (claim, request, started_after) = match run {
        ParentRun::Native(claim) => {
            guard(db, claim)?;
            (claim, for_id.map(String::from), None)
        }
        ParentRun::Product { claim, started_after } => {
            super::external::guard(db, claim)?;
            let request = match for_id {
                Some(id) => origin(db, id, Some(&claim.agent.id))?.1,
                // --for を省いて質問に答えるときは、担当の依頼を続ける。
                None => match worker.map(|id| open_question(db, id)).transpose()?.flatten() {
                    Some(question) => work(db, &question.request)?.for_request,
                    None => None,
                },
            };
            (claim, request, Some(*started_after))
        }
    };
    let changed: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM deliveries d JOIN events e ON e.id=d.event_id
         WHERE d.agent_id=?1 AND e.request_id=?2 AND d.moved_at IS NULL AND e.kind IN ('correction','cancel')
         AND CASE WHEN ?3 IS NULL THEN d.presented_run IS NULL ELSE d.received_at IS NULL OR e.seq>?3 END)",
        params![claim.agent.id, request, started_after],
        |r| r.get(0),
    )?;
    if changed {
        return Err(Error::new("request_changed", "Not executed: the request was corrected or cancelled. Read the new input and decide again."));
    }
    Ok(())
}

/// 依頼の元。イベントか依頼の ID から、親のイベントと、それが属する親の依頼を決める。前の親から引き継いだものも使える。
fn origin(db: &Connection, id: &str, parent: Option<&str>) -> Result<(String, Option<String>)> {
    let Some(parent) = parent else {
        return Err(Error::new("invalid", "--for needs a meme-flow parent"));
    };
    let found: Option<(String, Option<String>)> = db
        .query_row(
            "SELECT e.id,(SELECT id FROM requests r WHERE r.agent_id=?2 AND (r.id=e.request_id OR r.event_id=e.id) ORDER BY r.rowid DESC LIMIT 1)
             FROM events e WHERE e.id=coalesce((SELECT event_id FROM requests WHERE id=?1 AND agent_id=?2),?1) AND (?2 IN (e.to_agent,e.from_agent,e.about_agent)
                OR EXISTS(SELECT 1 FROM deliveries d WHERE d.event_id=e.id AND d.agent_id=?2 AND d.moved_at IS NULL)
                OR EXISTS(SELECT 1 FROM requests r WHERE r.agent_id=?2 AND r.event_id=e.id))",
            [id, parent],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (event, request) = found.ok_or_else(|| Error::not_found("Unknown event or request of this parent"))?;
    if let Some(request) = &request
        && db.query_row("SELECT state='cancelled' FROM requests WHERE id=?", [request], |r| r.get(0))?
    {
        return Err(Error::conflict("This request was cancelled"));
    }
    Ok((event, request))
}

/// 承認を求めずに、書く担当を動かしてよい親か。
/// 製品の親には、meme-flow の権限を付けない(空)。担当を動かすコマンドを許すかは、製品の側で決まる。Master は調整だけで、書かせない。
fn may_write(db: &Connection, parent: &str) -> Result<bool> {
    let allowed = "SELECT EXISTS(SELECT 1 FROM agents a, json_each(a.permissions) p WHERE a.id=?1 AND p.value='write')
        OR EXISTS(SELECT 1 FROM agents WHERE id=?1 AND role='parent' AND runner<>?2 AND permissions='[]')";
    Ok(db.query_row(allowed, [parent, NATIVE], |r| r.get(0))?)
}

/// 書く権限の無い親は、読むだけの担当しか動かせない。始めるときも、続きも、届いたもので続けるときも、ここを通る。本人が頼んだものは別。
fn check_grant(db: &Connection, r: &Reservation, parent: &str) -> Result<()> {
    if r.mode == "read-only" || *r.by == Principal::Human || may_write(db, parent)? {
        return Ok(());
    }
    if let (Some(request), Some(worker)) = (r.pending, r.worker) {
        let others = format!("SELECT EXISTS(SELECT 1 {UNREAD} AND r.id=?2 AND e.origin<>'human')");
        if !db.query_row(&others, [worker, request], |r| r.get::<_, bool>(0))? {
            return Ok(());
        }
    }
    Err(Error::forbidden("This parent cannot write without the user's approval, so it can only use workers with mode read-only. Ask the user to give this work to the worker"))
}

/// 始める前に Task を確かめた記録。
struct Check {
    issuer: String,
    before: String,
    /// 読んだ時刻と、初めて使った時刻(ミリ秒)
    read_at: i64,
    used_at: i64,
    version: Option<String>,
}

fn task_issuer(db: &Connection, owner: &Owner, seen: Option<&str>) -> Result<Option<String>> {
    let Owner::Agent(id) = owner else {
        return Ok(Some(format!("{}:{}", Principal::Program.key(), owner.id())));
    };
    let runner: String = db.query_row("SELECT runner FROM agents WHERE id=?", [id], |r| r.get(0))?;
    let agent = Principal::Agent { id: id.clone() }.key();
    if runner == NATIVE {
        return Ok(Some(agent));
    }
    let conversation: Option<String> = db.query_row(
        "SELECT conversation_id FROM external_sessions WHERE agent_id=?", [id], |r| r.get(0),
    ).optional()?.flatten();
    Ok(conversation.filter(|id| seen.is_none_or(|value| value == id)).map(|id| format!("{agent}:{id}")))
}

/// 予約から起動までの間に、Task の完了が確認されたり、親が替わったりしていないか。
fn expired_launch_evidence(db: &Connection, dispatch: &Dispatch) -> Result<bool> {
    let issuer = dispatch.worker.owner.as_ref().map(|owner| task_issuer(db, owner, None)).transpose()?.flatten();
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM dispatch_launches l JOIN dispatch_tasks t ON t.dispatch_id=l.dispatch_id
         LEFT JOIN task_completions c ON c.task=t.task WHERE l.dispatch_id=?1
           AND (?2 IS NULL OR t.issuer IS NOT ?2 OR t.read_at<=c.observed_at
                OR NOT EXISTS(SELECT 1 FROM task_start_tickets s WHERE (s.task,s.issuer,s.read_at)=(t.task,t.issuer,t.read_at))))",
        params![dispatch.id, issuer],
        |r| r.get(0),
    )?)
}

fn worker_input_events(db: &Connection, d: &Dispatch) -> Result<Vec<Event>> {
    let sql = format!(
        "{} WHERE d.agent_id=?1 AND d.presented_at IS NULL AND d.handled_at IS NULL AND e.id IS NOT ?2 AND (e.request_id IS NULL OR e.request_id=?3) ORDER BY e.seq",
        super::EVENT
    );
    let mut query = db.prepare_cached(&sql)?;
    Ok(query.query_map(params![d.worker.id, d.request_event, d.request], event_row)?.collect::<rusqlite::Result<_>>()?)
}

fn check_worker_launch(db: &Connection, d: &Dispatch, inputs: &[String]) -> Result<()> {
    let current = dispatch(db, &d.id)?;
    let stopped: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM agents WHERE id=? AND state='stopped')", [&d.worker.id], |r| r.get(0))?;
    if current.state != DispatchState::Running || current.pid != d.pid || stopped {
        return Err(Error::new("interrupted", "The worker was stopped before launch"));
    }
    if current.worker.mode == "edit" && expired_launch_evidence(db, &current)? {
        return Err(Error::new("task_evidence_expired", "Task evidence expired before the worker started"));
    }
    if !worker_input_events(db, &current)?.iter().map(|e| &e.id).eq(inputs) {
        return Err(Error::new(INPUTS_CHANGED, "Worker inputs changed before launch"));
    }
    Ok(())
}

/// 関連する Task と、その照合。続きの試行は、前の試行の Task を引き継ぐ。edit では、すべての Task に照合が要る。
/// 同じ親のセッションでは照合を共有できる。完了の観測時刻以前の照合は、保存済みでも渡し直しても使えない。
fn check_tasks(db: &Connection, r: &Reservation, now: i64) -> Result<Vec<(i64, Option<Check>)>> {
    let mut tasks: Vec<i64> = r.tasks.to_vec();
    if let Some(worker) = r.worker {
        let sql = "SELECT task FROM dispatch_tasks WHERE dispatch_id=(SELECT id FROM dispatches WHERE worker_id=? ORDER BY rowid DESC LIMIT 1)";
        tasks.extend(db.prepare(sql)?.query_map([worker], |r| r.get::<_, i64>(0))?.collect::<rusqlite::Result<Vec<_>>>()?);
    }
    tasks.sort_unstable();
    tasks.dedup();
    if r.mode != "edit" || tasks.is_empty() {
        return Ok(tasks.into_iter().map(|task| (task, None)).collect());
    }
    // 本人が頼んだ続きも、担当を所有する親のセッションに属する。
    let owner = r.owner.ok_or_else(|| Error::forbidden("Cannot tell which parent session read the Task"))?;
    let issuer = task_issuer(db, owner, r.task_conversation)?.ok_or_else(|| Error::forbidden("Cannot tell which parent session read the Task"))?;
    let transferred_at: Option<i64> = match owner {
        Owner::Agent(id) => db.query_row("SELECT max(state_since) FROM agents WHERE transferred_to=?", [id], |r| r.get(0))?,
        Owner::Session(_) => None,
    };
    let mut checks = vec![];
    for task in tasks {
        let reading = r.readings.iter().find(|reading| reading.task == task);
        let read_at = reading.map(|reading| read_time(db, &reading.read_at, now)).transpose()?;
        let completed: Option<i64> = db.query_row("SELECT observed_at FROM task_completions WHERE task=?", [task], |r| r.get(0)).optional()?;
        if let (Some(reading), Some(at)) = (reading, read_at) {
            let issued: Option<(i64, Option<i64>)> = db.query_row(
                "SELECT issued_at,read_at FROM task_start_tickets WHERE ticket=? AND task=? AND issuer=?",
                params![reading.ticket, task, issuer], |r| Ok((r.get(0)?, r.get(1)?)),
            ).optional()?;
            if !issued.is_some_and(|(issued, previous)| issued <= at && transferred_at.is_none_or(|last| issued > last)
                && previous.is_none_or(|previous| previous == at))
            {
                return Err(Error::conflict(format!("This reading of Task {task} is not from this session. Get a ticket before reading it")));
            }
            db.execute("UPDATE task_start_tickets SET read_at=? WHERE ticket=? AND read_at IS NULL", params![at, reading.ticket])?;
        }
        let used = db
            .query_row(
                "SELECT t.issuer,t.state_before,t.read_at,t.used_at,t.version FROM dispatch_tasks t
                 WHERE t.task=?1 AND t.issuer=?2 AND t.read_at=coalesce(?3,t.read_at) AND (?4 IS NULL OR t.read_at>?4)
                   AND EXISTS(SELECT 1 FROM task_start_tickets s WHERE (s.task,s.issuer,s.read_at)=(t.task,t.issuer,t.read_at)
                              AND (?5 IS NULL OR s.issued_at>?5) AND (?6 IS NULL OR s.ticket=?6))
                 ORDER BY t.read_at DESC,t.rowid DESC LIMIT 1",
                params![task, issuer, read_at, completed, transferred_at, reading.map(|r| &r.ticket)],
                |r| Ok(Check { issuer: r.get(0)?, before: r.get(1)?, read_at: r.get(2)?, used_at: r.get(3)?, version: r.get(4)? }),
            )
            .optional()?;
        if let Some(used) = used {
            checks.push((task, Some(used)));
            continue;
        }
        if completed.is_some_and(|end| read_at.is_none_or(|read| read <= end)) {
            return Err(Error::conflict(format!("Task {task} was confirmed done. A reading from before or at completion cannot be used for edit")));
        }
        let (Some(reading), Some(read_at)) = (reading, read_at) else {
            return Err(Error::new("invalid", format!("Run worker task-start --task {task}, read the Task in this session, then pass --task-next {task} --task-report JSON")));
        };
        checks.push((task, Some(Check { issuer: issuer.clone(), before: reading.before.clone(), read_at, used_at: now, version: reading.version.clone() })));
    }
    Ok(checks)
}

/// 読んだ時刻(ミリ秒)。
fn read_time(db: &Connection, text: &str, now: i64) -> Result<i64> {
    // ユリウス日をミリ秒に直す
    let read_at: Option<i64> = db.query_row("SELECT CAST(round((julianday(?)-2440587.5)*86400000) AS INTEGER)", [text], |r| r.get(0))?;
    let read_at = read_at.ok_or_else(|| Error::new("invalid", "read_at of --task-report is not a date and time"))?;
    if read_at > now {
        return Err(Error::new("invalid", "read_at of --task-report is in the future. Write it in UTC, or with its offset"));
    }
    Ok(read_at)
}

/// 担当のエージェントとしての行。meme-flow の親が所有する担当にだけある。
fn create_agent(db: &Connection, r: &Reservation, worker: &str, parent: &str, now: i64) -> Result<()> {
    let permissions = match r.mode {
        "edit" => json!(["read", "write", "shell"]),
        "inspect" => json!(["read", "shell"]),
        "task" => json!(["read", "task"]),
        _ => json!(["read"]),
    };
    db.execute(
        "INSERT INTO agents(id,project_id,role,owner_id,title,runner,model,cwd,permissions,state,state_since,created_at)
         VALUES(?,?,'sub',?,?,?,?,?,?,'running',?,?)",
        params![worker, r.project_id, parent, r.title.unwrap_or_default(), r.provider, r.model, r.cwd, permissions.to_string(), now, now],
    )?;
    Ok(())
}

/// 担当への依頼を記録する。返すのは (担当の側の依頼, イベント)。mine は、頼んだ親の依頼。
/// 質問で止まっていた担当への続きは、その質問への答えになり、質問した依頼の続きになる。
fn ask_worker(db: &Connection, r: &Reservation, worker: &str, mine: Option<Mine>, resume: Option<&str>, asked: Option<&Open>, now: i64) -> Result<(String, String)> {
    let request = resume.or_else(|| asked.map(|q| q.request.as_str())).map_or_else(new_id, str::to_owned);
    let channel = if agent_id(r.by).is_some() { Channel::Runtime } else { Channel::Cli };
    let draft = Draft {
        to: Some(worker),
        request: Some(&request),
        reply_to: asked.map(|q| q.event.as_str()),
        digest: r.digest,
        ..Draft::new(r.by, channel, if asked.is_some() { EventKind::Reply } else { EventKind::Request }, worker, r.prompt)
    };
    let id = insert(db, &draft, now)?;
    match asked {
        None if resume.is_none() => new_request(db, &request, worker, &id, None, mine, now)?,
        None => {}
        Some(q) => {
            db.execute("UPDATE questions SET state='answered',answer_event=? WHERE event_id=?", params![id, q.event])?;
            // 親の側では、質問に答える依頼が終わる
            if let Some(Ok(theirs)) = q.theirs.as_deref().map(|id| work(db, id)) {
                close(db, &theirs, RequestState::Done, Some(&id), now)?;
            }
        }
    }
    // すぐにこの試行の入力になるので、担当を動かす予約はしない
    db.execute("INSERT INTO deliveries(event_id,agent_id,original_agent,stored_at,scheduled_at) VALUES(?,?,?,?,?)", params![id, worker, worker, now, now])?;
    Ok((request, id))
}

/// 答えを待っている、担当の質問。
struct Open {
    event: String,
    /// 質問した担当の依頼
    request: String,
    /// 質問に答える、親の側の依頼
    theirs: Option<String>,
    waits_for_send: bool,
}

fn open_question(db: &Connection, worker: &str) -> Result<Option<Open>> {
    let sql = format!("SELECT q.event_id,q.request_id,e.request_id,{AFTER_NONZERO_EXIT}
        FROM questions q JOIN events e ON e.id=q.event_id JOIN requests r ON r.id=q.request_id
        WHERE q.asker=? AND q.state='open' ORDER BY q.rowid DESC LIMIT 1");
    Ok(db.query_row(&sql, [worker], |r| Ok(Open { event: r.get(0)?, request: r.get(1)?, theirs: r.get(2)?, waits_for_send: r.get(3)? })).optional()?)
}

/// 担当の依頼を終わらせる。途中で取り消されて、もう終わっていることもある。まだ読んでいないものも、もう担当の入力にはしない。
fn finish_request(db: &Connection, worker: &str, request: &str, state: RequestState, result: &str, now: i64) -> Result<()> {
    if let Ok(one) = work(db, request) {
        close(db, &one, state, Some(result), now)?;
    }
    db.execute(
        "UPDATE deliveries SET handled_at=?1,outcome=(SELECT state FROM requests WHERE id=?2)
         WHERE agent_id=?3 AND handled_at IS NULL AND event_id IN (SELECT id FROM events WHERE request_id=?2)",
        params![now, request, worker],
    )?;
    Ok(())
}

/// 届いていて、まだ入力に入れていない、担当を動かす理由になるもの。?1 は担当。
const UNREAD: &str = "FROM deliveries d JOIN events e ON e.id=d.event_id JOIN requests r ON r.id=e.request_id
    WHERE d.agent_id=?1 AND d.presented_at IS NULL AND d.handled_at IS NULL AND d.moved_at IS NULL
    AND r.state IN ('accepted','working','waiting_reply') AND e.kind NOT IN ('progress','cancel')";

fn unread(db: &Connection, worker: &str, request: Option<&str>) -> Result<bool> {
    Ok(db.query_row(&format!("SELECT EXISTS(SELECT 1 {UNREAD} AND (?2 IS NULL OR r.id=?2) AND NOT {AFTER_NONZERO_EXIT})"), params![worker, request], |r| r.get(0))?)
}

fn unlaunched(db: &Connection, worker: &str, request: Option<&str>) -> Result<bool> {
    let sql = format!("SELECT {UNLAUNCHED} FROM dispatches WHERE worker_id=? AND request=? ORDER BY rowid DESC LIMIT 1");
    Ok(db.query_row(&sql, params![worker, request], |r| r.get(0)).optional()?.unwrap_or(false))
}

/// 試行の状態を、担当のエージェントとしての状態に写す。本人が止めたものは、本人が再開するまで変えない。
fn sync_agent(db: &Connection, worker: &str, state: DispatchState, failure: &str, now: i64) -> Result<()> {
    let before: Option<AgentState> = db.query_row("SELECT state FROM agents WHERE id=?", [worker], |r| r.get(0)).optional()?;
    let Some(before) = before.filter(|s| *s != AgentState::Stopped) else { return Ok(()) };
    let after = if !state.active() && unread(db, worker, None)? { AgentState::Runnable } else { state.agent() };
    if before == after { Ok(()) } else { set_state(db, worker, after, failure, now) }
}

/// 外部の CLI で動く担当か。
pub(super) fn external(db: &Connection, agent: &str) -> Result<bool> {
    Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM agents a JOIN workers w ON w.id=a.id WHERE a.id=?)", [agent], |r| r.get(0))?)
}

/// 終わっていない試行が、この依頼を進めているか。終わりは、その試行の知らせとして親に届く。
pub(super) fn in_progress(db: &Connection, request: &str) -> Result<bool> {
    Ok(db.query_row(&format!("SELECT EXISTS(SELECT 1 FROM dispatches WHERE request=? AND state IN {ACTIVE})"), [request], |r| r.get(0))?)
}

/// 取り消された依頼のために動いている試行に、止まるよう頼む。終わったことは、見届けるプロセスが別に記録する。
pub(super) fn stop_cancelled(db: &Connection, request: &str) -> Result<()> {
    ask_to_stop(db, "request=?", request).map(drop)
}

fn ask_to_stop(db: &Connection, condition: &str, value: &str) -> Result<bool> {
    let sql = format!(
        "UPDATE dispatches SET state='stopping',stop_requested_at=CURRENT_TIMESTAMP,error=NULL,updated_at=CURRENT_TIMESTAMP
         WHERE state IN ('starting','running') AND {condition}"
    );
    Ok(db.execute(&sql, [value])? > 0)
}

/// 担当に届いていて、続きを始める理由になるもの。
#[derive(Debug, Clone)]
pub struct Pending {
    pub worker: String,
    pub request: String,
    pub event: String,
    pub text: String,
    pub key: String,
}

/// 手動で止めた担当に続きを頼んだときの、エラーの種類。
pub const STOPPED: &str = "stopped";

/// 親のツール呼び出しから決める依頼キー。同じ呼び出しでは、担当を1つしか始めない。
pub fn call_key(seq: i64) -> String {
    format!("call:{seq}")
}

fn saved_key(key: &str) -> String {
    format!("worker:{key}")
}

fn heading(d: &Dispatch, what: &str) -> String {
    format!("[dispatch {}] {} {what}", d.id, d.title.as_deref().unwrap_or("(untitled)"))
}

/// 担当から親への知らせ。request で、それを頼んだ元の親の依頼に結ぶ。
fn draft<'a>(d: &'a Dispatch, from: &'a Principal, parent: &'a str, kind: EventKind, reply_to: Option<&'a str>, body: &'a str) -> Draft<'a> {
    Draft { to: Some(parent), request: d.for_request.as_deref(), reply_to, ..Draft::new(from, Channel::Runtime, kind, &d.worker.id, body) }
}

/// 親に知らせる。meme-flow の親がいなければ、何もしない(試行の記録には残っている)。
/// reply_to を省けば、担当への依頼に結ぶ。wake でないものは、届けるだけで親を動かさない。
#[allow(clippy::too_many_arguments)]
fn tell(db: &Connection, d: &Dispatch, kind: EventKind, reply_to: Option<&str>, body: &str, wake: bool, now: i64) -> Result<Option<String>> {
    let Some(Owner::Agent(parent)) = &d.worker.owner else { return Ok(None) };
    let from = Principal::Agent { id: d.worker.id.clone() };
    let asked: Option<String> = db.query_row("SELECT event_id FROM requests WHERE id=?", [&d.request], |r| r.get(0)).optional()?;
    let id = insert(db, &draft(d, &from, parent, kind, reply_to.or(asked.as_deref()), body), now)?;
    deliver(db, &id, parent, parent, wake, now)?;
    Ok(Some(id))
}

/// 担当の質問を、親の側の依頼として届ける。親がその依頼に答えると、担当の続きの入力になる。前の質問は、新しいものに替える。
fn ask(db: &Connection, d: &Dispatch, body: &str, caps: Caps, now: i64) -> Result<Option<String>> {
    let text = format!("{}\n\n{body}", heading(d, "asks"));
    let (Some(Owner::Agent(parent)), Some(mine)) = (&d.worker.owner, &d.request) else { return Ok(None) };
    let Ok(mine) = work(db, mine) else { return tell(db, d, EventKind::Question, None, &text, true, now) };
    let from = Principal::Agent { id: d.worker.id.clone() };
    if let Some(before) = open_question(db, &d.worker.id)? {
        db.execute("UPDATE questions SET state='cancelled' WHERE event_id=?", [&before.event])?;
        if let Some(Ok(theirs)) = before.theirs.as_deref().map(|id| work(db, id)) {
            let replaced = Draft::new(&from, Channel::Runtime, EventKind::Cancel, "", "The worker asked another question instead.");
            cancel(db, replaced, &theirs, false, now)?;
        }
    }
    let theirs = new_id();
    let event = insert(db, &Draft { request: Some(&theirs), ..draft(d, &from, parent, EventKind::Question, Some(&mine.event), &text) }, now)?;
    new_request(db, &theirs, parent, &event, None, Some(Mine { request: &mine.id, caps }), now)?;
    deliver(db, &event, parent, parent, true, now)?;
    db.execute(
        "INSERT INTO questions(event_id,request_id,asker,answerer,step,state) VALUES(?,?,?,?,'continue','open')",
        params![event, mine.id, d.worker.id, parent],
    )?;
    db.execute("UPDATE requests SET state='waiting_reply',updated_at=? WHERE id=?", params![now, mine.id])?;
    db.execute("UPDATE dispatches SET question_event=? WHERE id=?", params![event, d.id])?;
    Ok(Some(event))
}

/// 終わりを親に伝える。more なら、同じ依頼に未提示の入力が残っている。
#[allow(clippy::too_many_arguments)]
fn tell_end(
    db: &Connection,
    d: &Dispatch,
    state: DispatchState,
    error: Option<&str>,
    result: Option<&str>,
    question: Option<&str>,
    more: bool,
    caps: Caps,
    now: i64,
) -> Result<Option<String>> {
    let head = heading(d, state.as_str());
    match state {
        DispatchState::Succeeded => {
            // 途中の報告と同じなら、本文を繰り返さずに元を指す
            let (reply_to, body) = match &d.report_event {
                Some(event) if d.report.as_deref() == result => (Some(event.as_str()), format!("The report is event {event}.")),
                _ => (None, result.unwrap_or_default().to_string()),
            };
            // 本人が止めていれば、続きは再開を待つ。ほかに知らせるものが無いので、親を起こす
            let halted = more && exists(db, &d.worker.id)? == AgentState::Stopped;
            let (kind, note) = match (more, halted) {
                (false, _) => (EventKind::Completed, ""),
                (true, false) => (EventKind::Progress, "\n\nIt goes on with the input that arrived meanwhile."),
                (true, true) => (EventKind::Monitor, "\n\nMore input arrived meanwhile, but the user stopped this worker. The request stays open until the user resumes it."),
            };
            tell(db, d, kind, reply_to, &format!("{head}\n\n{body}{note}"), !more || halted, now)
        }
        DispatchState::WaitingInput => match &d.question_event {
            // 質問は、もう届いている
            Some(event) => tell(db, d, EventKind::Monitor, Some(event), &format!("{head}\n\nIt ended with the question in event {event}."), false, now),
            None => ask(db, d, question.unwrap_or_default(), caps, now),
        },
        DispatchState::Cancelled => {
            let made = result.or(question);
            // 本人が依頼を取り消したことは、そのときに親へ伝えてある。終わったことは、試行の記録に残る
            let sql = "SELECT EXISTS(SELECT 1 FROM events e JOIN requests r ON r.event_id=e.reply_to
                WHERE r.id=? AND r.state='cancelled' AND e.kind='failed' AND e.origin='program')";
            if made.is_none() && db.query_row(sql, [&d.request], |r| r.get(0))? {
                return Ok(None);
            }
            // 依頼を取り消した側は、もう知っている
            let open = d.request.as_deref().is_some_and(|id| work(db, id).is_ok());
            let note = made.map(|text| format!("\n\nIt had already finished when it was stopped. What it returned:\n\n{text}")).unwrap_or_default();
            tell(db, d, EventKind::Monitor, None, &format!("{head}{note}"), open, now)
        }
        _ => {
            let error = error.unwrap_or_default();
            let hint = crate::worker::hint(error).unwrap_or_default();
            let note = match (more, error) {
                (true, "nonzero_exit") => "\n\nThe unread correction stays open for worker send on this worker and parent request.",
                (true, _) => "\n\nThe request stays open with its unread correction.",
                (false, _) => "",
            };
            tell(db, d, EventKind::Failed, None, format!("{head}: {error}\n\n{hint}{note}").trim_end(), true, now)
        }
    }
}
