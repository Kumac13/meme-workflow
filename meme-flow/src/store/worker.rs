//! 担当(Sub)と、その試行の記録。

use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, ValueRef};
use rusqlite::{Connection, OptionalExtension, Row, named_params, params};
use serde_json::{Value, json};

use super::{Draft, Event, Store, accepted, agent_id, deliver, event, event_row, insert, render, set_state};
use crate::types::*;
use crate::worker::task::Reading;

/// 終わっていない試行の状態。
const ACTIVE: &str = "('starting','running','stopping','unknown')";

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
            Self::Cancelled => AgentState::Stopped,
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
    digest: String,
    pub prompt: String,
    pub title: Option<String>,
    pub checkout: String,
    pub state: DispatchState,
    pub pid: Option<i64>,
    token_hash: Option<String>,
    pub report: Option<String>,
    pub question: Option<String>,
    pub result: Option<String>,
    pub error: Option<String>,
    pub exit_code: Option<i64>,
    request_event: Option<String>,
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
    (SELECT json_group_array(task) FROM (SELECT task FROM dispatch_tasks WHERE dispatch_id=d.id ORDER BY task)) AS tasks
    FROM dispatches d JOIN workers w ON w.id=d.worker_id LEFT JOIN agents a ON a.id=w.id";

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
        digest: r.get("digest")?,
        prompt: r.get("prompt")?,
        title: r.get("title")?,
        checkout: r.get("checkout")?,
        state: r.get("state")?,
        pid: r.get("pid")?,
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

/// 試行を始める予約。確かめ終わった値だけを入れる。
pub struct Reservation<'a> {
    pub by: &'a Principal,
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
    pub tasks: &'a [i64],
    /// Task を読み直した結果と、それを出した送り手(接続元が分からなければ None)
    pub readings: &'a [Reading],
    pub issuer: Option<&'a str>,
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

    /// 終わっていない試行と、作られてからの秒数。
    pub fn active_dispatches(&self) -> Result<Vec<(Dispatch, i64)>> {
        let sql = DISPATCH.replacen("SELECT ", "SELECT strftime('%s','now')-strftime('%s',d.created_at) AS age, ", 1);
        let mut query = self.db.prepare_cached(&format!("{sql} WHERE d.state IN {ACTIVE} ORDER BY d.rowid"))?;
        Ok(query.query_map([], |r| Ok((dispatch_row(r)?, r.get("age")?)))?.collect::<rusqlite::Result<_>>()?)
    }

    /// 試行を予約する。確かめと予約は、1つのトランザクションで行う。新しく作ったら true。
    pub fn reserve(&mut self, r: &Reservation) -> Result<(Dispatch, bool)> {
        let now = now_ms();
        let tx = self.tx()?;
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
        let origin = r.for_id.map(|id| origin(&tx, id, parent)).transpose()?;
        let checks = check_tasks(&tx, r, now)?;
        let taken = |sql: &str, value: &str| -> Result<i64> {
            let sql = format!("SELECT count(*) FROM dispatches d JOIN workers w ON w.id=d.worker_id LEFT JOIN agents a ON a.id=w.id WHERE d.state IN {ACTIVE} AND {sql}");
            Ok(tx.query_row(&sql, [value], |r| r.get(0))?)
        };
        if let Some(worker) = r.worker {
            if taken("d.worker_id=?", worker)? > 0 {
                return Err(busy("Worker is running"));
            }
            if tx.query_row("SELECT provider_id IS NULL FROM workers WHERE id=?", [worker], |r| r.get(0))? {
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
        let asked = parent.map(|_| request(&tx, r, &worker, now)).transpose()?;
        let id = new_id();
        let (for_event, for_request) = origin.unzip();
        tx.execute(
            "INSERT INTO dispatches(id,worker_id,sender,request_id,digest,prompt,title,checkout,for_event,for_request,request_event,state)
             VALUES(:id,:worker,:sender,:key,:digest,:prompt,:title,:checkout,:for_event,:for_request,:event,'starting')",
            named_params! {":id": id, ":worker": worker, ":sender": r.sender, ":key": r.request_id, ":digest": r.digest, ":prompt": r.prompt,
                ":title": r.title, ":checkout": r.checkout, ":for_event": for_event, ":for_request": for_request.flatten(), ":event": asked},
        )?;
        for (task, reading) in &checks {
            let (issuer, used) = (r.issuer.filter(|_| reading.is_some()), reading.as_ref().map(|_| now));
            let (reading, read_at) = reading.as_ref().map(|(reading, at)| (*reading, *at)).unzip();
            tx.execute(
                "INSERT INTO dispatch_tasks(dispatch_id,task,issuer,state_before,read_at,version,used_at) VALUES(?,?,?,?,?,?,?)",
                params![id, task, issuer, reading.map(|r| &r.before), read_at, reading.and_then(|r| r.version.as_ref()), used],
            )?;
            if let Some(event) = &asked {
                tx.execute("INSERT INTO event_tasks VALUES(?,?)", params![event, task])?;
            }
        }
        sync_agent(&tx, &worker, DispatchState::Starting, "", now)?;
        let made = dispatch(&tx, &id)?;
        tx.commit()?;
        Ok((made, true))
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
        if let Some(event) = &claimed.request_event {
            tx.execute("UPDATE requests SET state='working',updated_at=? WHERE event_id=? AND state='accepted'", params![now_ms(), event])?;
        }
        tx.commit()?;
        Ok(Some(claimed))
    }

    /// 前の試行の後に担当へ届いて、まだ入力に入れていないもの(質問への返事など)。受け付けた順の (ID, 文)。
    pub fn worker_inputs(&self, d: &Dispatch) -> Result<Vec<(String, String)>> {
        let sql = format!("{} WHERE d.agent_id=?1 AND d.presented_at IS NULL AND e.id IS NOT ?2 ORDER BY e.seq", super::EVENT);
        let mut query = self.db.prepare_cached(&sql)?;
        let events: Vec<Event> = query.query_map(params![d.worker.id, d.request_event], event_row)?.collect::<rusqlite::Result<_>>()?;
        events
            .into_iter()
            .map(|e| {
                let corrected = e.corrects.as_deref().map(|id| event(&self.db, id)).transpose()?;
                Ok((e.id.clone(), render(&e, corrected.as_ref())))
            })
            .collect()
    }

    /// 製品を起動した。この時点で、依頼と届いていたものが担当の入力になる。
    pub fn worker_presented(&mut self, d: &Dispatch, inputs: &[String]) -> Result<()> {
        let now = now_ms();
        let tx = self.tx()?;
        for event in inputs.iter().chain(&d.request_event) {
            tx.execute("UPDATE deliveries SET presented_at=? WHERE event_id=? AND agent_id=? AND presented_at IS NULL", params![now, event, d.worker.id])?;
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
        let now = now_ms();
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
                ask(&tx, &d, body, now)?;
            } else if let Some(event) = tell(&tx, &d, EventKind::Progress, d.request_event.as_deref(), &format!("{}\n\n{body}", heading(&d, "reported")), now)? {
                tx.execute("UPDATE dispatches SET report_event=? WHERE id=?", params![event, id])?;
            }
        }
        Ok(tx.commit()?)
    }

    /// 止めるよう頼む。終わったことは、見届けるプロセスが別に記録する。
    pub fn stop_dispatch(&mut self, id: &str) -> Result<Dispatch> {
        let tx = self.tx()?;
        tx.execute(
            "UPDATE dispatches SET state='stopping',stop_requested_at=CURRENT_TIMESTAMP,error=NULL,updated_at=CURRENT_TIMESTAMP
             WHERE id=? AND state IN ('starting','running')",
            [id],
        )?;
        let d = dispatch(&tx, id)?;
        tx.commit()?;
        Ok(d)
    }

    /// 終わりを記録し、親に知らせる。pid は、この終わりを見たときの見届けるプロセス。
    /// すでに終わっているか、見届けるプロセスが替わっていれば、何もせずに false。
    pub fn end_dispatch(&mut self, id: &str, pid: Option<i64>, end: &Ending) -> Result<bool> {
        let now = now_ms();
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
        let state = if d.state == DispatchState::Stopping {
            (error, result, question) = (None, None, None);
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
        if good {
            for (reference, version) in &end.artifacts {
                tx.execute("INSERT INTO artifacts VALUES(?,?,?)", params![id, reference, version])?;
            }
        }
        let told = tell_end(&tx, &d, state, error.as_deref(), result.as_deref(), question.as_deref(), now)?;
        tx.execute("UPDATE dispatches SET end_event=? WHERE id=?", params![told, id])?;
        if let Some(asked) = &d.request_event {
            let request = match state {
                DispatchState::Succeeded => RequestState::Done,
                DispatchState::WaitingInput => RequestState::WaitingReply,
                DispatchState::Cancelled => RequestState::Cancelled,
                _ => RequestState::Failed,
            };
            // 質問にはもう返事が届いていることがある。そのときは、待ちに戻さない
            tx.execute(
                "UPDATE requests SET state=?1,result_event=?2,updated_at=?3 WHERE event_id=?4 AND NOT (?1='waiting_reply'
                 AND EXISTS(SELECT 1 FROM questions WHERE request_id=requests.id AND state='answered')
                 AND NOT EXISTS(SELECT 1 FROM questions WHERE request_id=requests.id AND state='open'))",
                params![request, told, now, asked],
            )?;
            if good {
                tx.execute(
                    "UPDATE deliveries SET received_at=?1,handled_at=?1,outcome=?2 WHERE agent_id=?3 AND presented_at IS NOT NULL AND handled_at IS NULL",
                    params![now, state, d.worker.id],
                )?;
            }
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
        let d = dispatch(&tx, &seen.id)?;
        if d.state.active() {
            // 管理プロセスの起動が、担当の状態を書き換えることがある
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
                let id = insert(&tx, &Draft { key: Some(&key), ..draft(&d, &from, parent, EventKind::Monitor, d.request_event.as_deref(), &body) }, now)?;
                deliver(&tx, &id, parent, now)?;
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
}

fn is_parent(db: &Connection, id: &str) -> Result<bool> {
    Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM agents WHERE id=? AND role<>'sub')", [id], |r| r.get(0))?)
}

/// 依頼の元。イベントか依頼の ID から、親のイベントと、それが属する親の依頼を決める。
fn origin(db: &Connection, id: &str, parent: Option<&str>) -> Result<(String, Option<String>)> {
    let Some(parent) = parent else {
        return Err(Error::new("invalid", "--for needs a meme-flow parent"));
    };
    let found = db.query_row(
        "SELECT e.id,(SELECT id FROM requests r WHERE r.agent_id=?2 AND (r.id=e.request_id OR r.event_id=e.id) ORDER BY r.rowid DESC LIMIT 1)
         FROM events e WHERE e.id=coalesce((SELECT event_id FROM requests WHERE id=?1 AND agent_id=?2),?1) AND ?2 IN (e.to_agent,e.from_agent,e.about_agent)",
        [id, parent],
        |r| Ok((r.get(0)?, r.get(1)?)),
    );
    found.optional()?.ok_or_else(|| Error::not_found("Unknown event or request of this parent"))
}

/// 読み直した結果と、読んだ時刻(ミリ秒)。
type Check<'a> = (&'a Reading, i64);

/// 関連する Task と、その照合。続きの試行は、前の試行の Task を引き継ぐ。edit では、すべての Task に新しい照合が要る。
/// いまの Task の状態は見ない。親が読み直したという記録だけを確かめる。
fn check_tasks<'a>(db: &Connection, r: &Reservation<'a>, now: i64) -> Result<Vec<(i64, Option<Check<'a>>)>> {
    let mut tasks: Vec<i64> = r.tasks.to_vec();
    if let Some(worker) = r.worker {
        let sql = "SELECT task FROM dispatch_tasks WHERE dispatch_id=(SELECT id FROM dispatches WHERE worker_id=? ORDER BY rowid DESC LIMIT 1)";
        tasks.extend(db.prepare(sql)?.query_map([worker], |r| r.get::<_, i64>(0))?.collect::<rusqlite::Result<Vec<_>>>()?);
    }
    tasks.sort_unstable();
    tasks.dedup();
    if r.mode != "edit" {
        return Ok(tasks.into_iter().map(|task| (task, None)).collect());
    }
    let mut checks = vec![];
    for task in tasks {
        let reading = r.readings.iter().find(|reading| reading.task == task);
        let missing = || Error::new("invalid", format!("Read Task {task} to verify next, then pass --task-next {task} --task-report JSON"));
        let reading = reading.ok_or_else(missing)?;
        if r.issuer.is_none() {
            return Err(Error::forbidden("Cannot tell who read the Task. Run this from a parent that can be identified"));
        }
        // ユリウス日をミリ秒に直す
        let sql = "SELECT CAST(round((julianday(?)-2440587.5)*86400000) AS INTEGER)";
        let read_at: Option<i64> = db.query_row(sql, [&reading.read_at], |r| r.get(0))?;
        let read_at = read_at.ok_or_else(|| Error::new("invalid", "read_at of --task-report is not a date and time"))?;
        // 進んだ時刻を受け付けると、後の照合がすべて古いものになる
        if read_at > now + 60_000 {
            return Err(Error::new("invalid", "read_at of --task-report is in the future. Write it in UTC, or with its offset"));
        }
        // 前の edit に使った照合と、それより前に読んだものは、誰のものでも使えない
        let last: Option<i64> = db.query_row("SELECT max(used_at) FROM dispatch_tasks WHERE task=?", [task], |r| r.get(0))?;
        if last.is_some_and(|last| read_at <= last) {
            return Err(Error::conflict(format!("Read Task {task} again and record next before each edit")));
        }
        checks.push((task, Some((reading, read_at))));
    }
    Ok(checks)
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

/// 担当への依頼を、イベントと依頼の記録にする。
fn request(db: &Connection, r: &Reservation, worker: &str, now: i64) -> Result<String> {
    // 質問で止まっていた担当への続きは、その質問への答えになる
    let asked: Option<String> =
        db.query_row("SELECT event_id FROM questions WHERE asker=? AND state='open' ORDER BY rowid DESC LIMIT 1", [worker], |r| r.get(0)).optional()?;
    let request = new_id();
    let draft = Draft {
        from: r.by,
        run: None,
        channel: if agent_id(r.by).is_some() { Channel::Runtime } else { Channel::Cli },
        to: Some(worker),
        about: worker,
        kind: EventKind::Request,
        request: Some(&request),
        reply_to: asked.as_deref(),
        corrects: None,
        body: r.prompt,
        key: None,
        digest: r.digest,
    };
    let id = insert(db, &draft, now)?;
    db.execute(
        "INSERT INTO requests(id,agent_id,event_id,state,created_at,updated_at) VALUES(?,?,?,'accepted',?,?)",
        params![request, worker, id, now, now],
    )?;
    db.execute("INSERT INTO deliveries(event_id,agent_id,original_agent,stored_at,scheduled_at) VALUES(?,?,?,?,?)", params![id, worker, worker, now, now])?;
    db.execute("UPDATE questions SET state='answered',answer_event=? WHERE asker=? AND state='open'", params![id, worker])?;
    Ok(id)
}

fn sync_agent(db: &Connection, worker: &str, state: DispatchState, failure: &str, now: i64) -> Result<()> {
    let before: Option<AgentState> = db.query_row("SELECT state FROM agents WHERE id=?", [worker], |r| r.get(0)).optional()?;
    match before {
        Some(before) if before != state.agent() => set_state(db, worker, state.agent(), failure, now),
        _ => Ok(()),
    }
}

fn heading(d: &Dispatch, what: &str) -> String {
    format!("[dispatch {}] {} {what}", d.id, d.title.as_deref().unwrap_or("(untitled)"))
}

/// 担当から親への知らせ。reply_to で試行の依頼に、request で、それを頼んだ元の親の依頼に結ぶ。
fn draft<'a>(d: &'a Dispatch, from: &'a Principal, parent: &'a str, kind: EventKind, reply_to: Option<&'a str>, body: &'a str) -> Draft<'a> {
    Draft {
        from,
        run: None,
        channel: Channel::Runtime,
        to: Some(parent),
        about: &d.worker.id,
        kind,
        request: d.for_request.as_deref(),
        reply_to,
        corrects: None,
        body,
        key: None,
        digest: "",
    }
}

/// 親に知らせる。meme-flow の親がいなければ、何もしない(試行の記録には残っている)。
fn tell(db: &Connection, d: &Dispatch, kind: EventKind, reply_to: Option<&str>, body: &str, now: i64) -> Result<Option<String>> {
    let Some(Owner::Agent(parent)) = &d.worker.owner else { return Ok(None) };
    let from = Principal::Agent { id: d.worker.id.clone() };
    let id = insert(db, &draft(d, &from, parent, kind, reply_to, body), now)?;
    deliver(db, &id, parent, now)?;
    Ok(Some(id))
}

/// 担当の質問を、親に答えてもらう質問として残す。前の質問は、新しいものに替える。
fn ask(db: &Connection, d: &Dispatch, body: &str, now: i64) -> Result<Option<String>> {
    let text = format!("{}\n\n{body}", heading(d, "asks"));
    let Some(event) = tell(db, d, EventKind::Question, d.request_event.as_deref(), &text, now)? else { return Ok(None) };
    db.execute("UPDATE questions SET state='cancelled' WHERE asker=? AND state='open'", [&d.worker.id])?;
    db.execute(
        "INSERT INTO questions(event_id,request_id,asker,answerer,step,state) SELECT ?,id,?,?,'continue','open' FROM requests WHERE event_id=?",
        params![event, d.worker.id, d.worker.owner.as_ref().map(Owner::id), d.request_event],
    )?;
    db.execute("UPDATE requests SET state='waiting_reply',updated_at=? WHERE event_id=?", params![now, d.request_event])?;
    db.execute("UPDATE dispatches SET question_event=? WHERE id=?", params![event, d.id])?;
    Ok(Some(event))
}

fn tell_end(db: &Connection, d: &Dispatch, state: DispatchState, error: Option<&str>, result: Option<&str>, question: Option<&str>, now: i64) -> Result<Option<String>> {
    let head = heading(d, state.as_str());
    let asked = d.request_event.as_deref();
    match state {
        DispatchState::Succeeded => {
            // 途中の報告と同じなら、本文を繰り返さずに元を指す
            let (reply_to, body) = match &d.report_event {
                Some(event) if d.report.as_deref() == result => (Some(event.as_str()), format!("The report is event {event}.")),
                _ => (asked, result.unwrap_or_default().to_string()),
            };
            tell(db, d, EventKind::Completed, reply_to, &format!("{head}\n\n{body}"), now)
        }
        DispatchState::WaitingInput => match &d.question_event {
            Some(event) => {
                let body = format!("{head}\n\nIt ended with the question in event {event}. The answer becomes its input with the next worker send.");
                tell(db, d, EventKind::Monitor, Some(event), &body, now)
            }
            None => ask(db, d, question.unwrap_or_default(), now),
        },
        DispatchState::Cancelled => tell(db, d, EventKind::Monitor, asked, &head, now),
        _ => {
            let error = error.unwrap_or_default();
            let hint = crate::worker::hint(error).unwrap_or_default();
            tell(db, d, EventKind::Failed, asked, format!("{head}: {error}\n\n{hint}").trim_end(), now)
        }
    }
}
