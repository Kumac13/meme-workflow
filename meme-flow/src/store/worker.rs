//! 担当(Sub)と、その試行の記録。

use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSql, ToSqlOutput, ValueRef};
use rusqlite::{Connection, OptionalExtension, Row, named_params, params};
use serde_json::{Value, json};

use super::{Draft, Event, Store, accepted, agent_id, deliver, event, event_row, insert, render, set_state};
use crate::types::*;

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

#[derive(Debug, Clone)]
pub struct Context {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub task: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct Worker {
    pub id: String,
    pub context_id: String,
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
    pub project_id: String,
    pub topic: String,
    pub task: Option<i64>,
    pub digest: String,
    pub prompt: String,
    pub title: Option<String>,
    pub history_seq: i64,
    pub checkout: String,
    pub state: DispatchState,
    pub pid: Option<i64>,
    token_hash: Option<String>,
    pub report: Option<String>,
    pub question: Option<String>,
    pub result: Option<String>,
    pub error: Option<String>,
    pub exit_code: Option<i64>,
    pub parent_session: Option<String>,
    pub parent_agent: Option<String>,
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

const DISPATCH: &str = "SELECT d.*, w.project_id,w.cwd,w.provider,w.provider_id,w.mode,w.model,c.task,c.title AS topic
    FROM dispatches d JOIN workers w ON w.id=d.worker_id JOIN contexts c ON c.id=d.context_id";

fn worker_row(r: &Row, id: &str) -> rusqlite::Result<Worker> {
    Ok(Worker {
        id: r.get(id)?,
        context_id: r.get("context_id")?,
        cwd: r.get("cwd")?,
        provider: r.get("provider")?,
        provider_id: r.get("provider_id")?,
        model: r.get("model")?,
        mode: r.get("mode")?,
    })
}

fn dispatch_row(r: &Row) -> rusqlite::Result<Dispatch> {
    Ok(Dispatch {
        id: r.get("id")?,
        worker: worker_row(r, "worker_id")?,
        project_id: r.get("project_id")?,
        topic: r.get("topic")?,
        task: r.get("task")?,
        digest: r.get("digest")?,
        prompt: r.get("prompt")?,
        title: r.get("title")?,
        history_seq: r.get("history_seq")?,
        checkout: r.get("checkout")?,
        state: r.get("state")?,
        pid: r.get("pid")?,
        token_hash: r.get("token_hash")?,
        report: r.get("report")?,
        question: r.get("question")?,
        result: r.get("result")?,
        error: r.get("error")?,
        exit_code: r.get("exit_code")?,
        parent_session: r.get("parent_session")?,
        parent_agent: r.get("parent_agent")?,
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
    pub context: &'a Context,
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
    pub parent_session: Option<&'a str>,
    /// Task の照合の記録
    pub task_report: Option<&'a str>,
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

/// 同じ依頼キーで受け付けた試行。内容が違えば競合。
fn same_request(db: &Connection, context: &str, request_id: &str, digest: &str) -> Result<Option<Dispatch>> {
    let sql = format!("{DISPATCH} WHERE d.context_id=? AND d.request_id=?");
    match db.query_row(&sql, [context, request_id], dispatch_row).optional()? {
        Some(d) if d.digest != digest => Err(Error::conflict("Request ID already used with different input")),
        found => Ok(found),
    }
}

impl Store {
    pub fn context(&self, id: &str) -> Result<Context> {
        let row = |r: &Row| Ok(Context { id: r.get(0)?, project_id: r.get(1)?, title: r.get(2)?, task: r.get(3)? });
        let found = self.db.query_row("SELECT id,project_id,title,task FROM contexts WHERE id=?", [id], row).optional()?;
        found.ok_or_else(|| Error::not_found("Unknown context"))
    }

    pub fn project_root(&self, project_id: &str) -> Result<String> {
        let found = self.db.query_row("SELECT root FROM projects WHERE id=?", [project_id], |r| r.get(0)).optional()?;
        found.ok_or_else(|| Error::not_found("Project is no longer configured"))
    }

    pub fn worker(&self, id: &str) -> Result<Worker> {
        let found = self.db.query_row("SELECT * FROM workers WHERE id=?", [id], |r| worker_row(r, "id")).optional()?;
        found.ok_or_else(|| Error::not_found("Unknown worker"))
    }

    pub fn dispatch(&self, id: &str) -> Result<Dispatch> {
        dispatch(&self.db, id)
    }

    pub fn same_request(&self, context: &str, request_id: &str, digest: &str) -> Result<Option<Dispatch>> {
        same_request(&self.db, context, request_id, digest)
    }

    /// 話題の試行。古い順。
    pub fn dispatches(&self, context: &str) -> Result<Vec<Dispatch>> {
        let mut query = self.db.prepare_cached(&format!("{DISPATCH} WHERE d.context_id=? ORDER BY d.rowid"))?;
        Ok(query.query_map([context], dispatch_row)?.collect::<rusqlite::Result<_>>()?)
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
        if let Some(previous) = same_request(&tx, &r.context.id, r.request_id, r.digest)? {
            return Ok((previous, false));
        }
        if let Some(entry) = r.task_report {
            check_task_report(&tx, r.context, entry, r.parent_session)?;
        }
        let taken = |sql: &str, value: &str| -> Result<i64> {
            let sql = format!("SELECT count(*) FROM dispatches d JOIN workers w ON w.id=d.worker_id WHERE d.state IN {ACTIVE} AND {sql}");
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
        if let Some(parent) = r.parent_session
            && taken("d.parent_session=?", parent)? >= r.limit
        {
            return Err(busy("Parent session parallel limit reached"));
        }
        let worker = match r.worker {
            Some(id) => id.to_string(),
            None => {
                let id = new_id();
                tx.execute(
                    "INSERT INTO workers(id,context_id,project_id,cwd,provider,model,mode) VALUES(?,?,?,?,?,?,?)",
                    params![id, r.context.id, r.context.project_id, r.cwd, r.provider, r.model, r.mode],
                )?;
                id
            }
        };
        let parent: Option<String> = tx.query_row("SELECT id FROM agents WHERE id=? AND role<>'sub'", [r.parent_session], |r| r.get(0)).optional()?;
        let asked = match &parent {
            Some(parent) => Some(request(&tx, r, &worker, parent, now)?),
            None => None,
        };
        let id = new_id();
        tx.execute(
            "INSERT INTO dispatches(id,worker_id,context_id,request_id,digest,prompt,title,checkout,parent_session,parent_agent,request_event,state,history_seq)
             VALUES(:id,:worker,:context,:key,:digest,:prompt,:title,:checkout,:session,:parent,:event,'starting',
                    (SELECT coalesce(max(seq),0) FROM entries WHERE context_id=:context))",
            named_params! {":id": id, ":worker": worker, ":context": r.context.id, ":key": r.request_id, ":digest": r.digest, ":prompt": r.prompt,
                ":title": r.title, ":checkout": r.checkout, ":session": r.parent_session, ":parent": parent, ":event": asked},
        )?;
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

    /// 見届けるプロセスを、確かめられなくなったか、また確かめられた。
    pub fn observe_dispatch(&mut self, seen: &Dispatch, known: bool) -> Result<()> {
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
        let lasting = "SELECT state='unknown' AND updated_at<=datetime('now','-15 seconds') FROM dispatches WHERE id=?";
        if tx.query_row(lasting, [&d.id], |r| r.get(0))?
            && let Some(parent) = &d.parent_agent
        {
            let (from, key) = (Principal::Agent { id: d.worker.id.clone() }, format!("unknown:{}", d.id));
            if accepted(&tx, &from, &key, "")?.is_none() {
                let body = format!("{}\n\nIt may still be working. Do not start the same work again until it ends.", heading(&d, "cannot be observed"));
                let id = insert(&tx, &Draft { key: Some(&key), ..draft(&d, &from, parent, EventKind::Monitor, d.request_event.as_deref(), None, &body) }, now)?;
                deliver(&tx, &id, parent, now)?;
            }
        }
        Ok(tx.commit()?)
    }

    /// 親が、終わった試行を自分で読んだ。別の親が読んでも記録しない。
    pub fn receive_dispatch(&mut self, id: &str, session: Option<&str>) -> Result<()> {
        self.db.execute(
            &format!("UPDATE dispatches SET received_at=CURRENT_TIMESTAMP WHERE id=? AND parent_session=? AND received_at IS NULL AND state NOT IN {ACTIVE}"),
            params![id, session],
        )?;
        Ok(())
    }

    /// 終わりの知らせを、親が処理し終えた時刻。受領(received_at)とは別に進む。
    pub fn end_handled_at(&self, d: &Dispatch) -> Result<Option<i64>> {
        let sql = "SELECT handled_at FROM deliveries WHERE event_id=? AND agent_id=?";
        Ok(self.db.query_row(sql, params![d.end_event, d.parent_agent], |r| r.get(0)).optional()?.flatten())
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
        Ok(self.db.query_row("SELECT EXISTS(SELECT 1 FROM agents WHERE id=? AND role<>'sub')", [id], |r| r.get(0))?)
    }
}

/// 親から担当への依頼を、イベントと依頼の記録にする。担当のエージェントが無ければ作る。
fn request(db: &Connection, r: &Reservation, worker: &str, parent: &str, now: i64) -> Result<String> {
    let permissions = match r.mode {
        "edit" => json!(["read", "write", "shell"]),
        "inspect" => json!(["read", "shell"]),
        "task" => json!(["read", "task"]),
        _ => json!(["read"]),
    };
    db.execute(
        "INSERT OR IGNORE INTO agents(id,project_id,role,owner_id,title,runner,model,cwd,permissions,state,state_since,created_at)
         VALUES(?,?,'sub',?,?,?,?,?,?,'running',?,?)",
        params![worker, r.context.project_id, parent, r.title.unwrap_or_default(), r.provider, r.model, r.cwd, permissions.to_string(), now, now],
    )?;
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
    if let Some(task) = r.context.task {
        db.execute("INSERT INTO event_tasks VALUES(?,?)", params![id, task])?;
    }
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
    format!("[dispatch {}] {} {what}", d.id, d.title.as_deref().unwrap_or(&d.topic))
}

/// 担当から親への知らせ。依頼は、試行の依頼に結ぶ。
fn draft<'a>(d: &'a Dispatch, from: &'a Principal, parent: &'a str, kind: EventKind, reply_to: Option<&'a str>, request: Option<&'a str>, body: &'a str) -> Draft<'a> {
    Draft {
        from,
        run: None,
        channel: Channel::Runtime,
        to: Some(parent),
        about: &d.worker.id,
        kind,
        request,
        reply_to,
        corrects: None,
        body,
        key: None,
        digest: "",
    }
}

/// 親に知らせる。meme-flow の親がいなければ、何もしない(試行の記録には残っている)。
fn tell(db: &Connection, d: &Dispatch, kind: EventKind, reply_to: Option<&str>, body: &str, now: i64) -> Result<Option<String>> {
    let Some(parent) = &d.parent_agent else { return Ok(None) };
    let request: Option<String> = db.query_row("SELECT id FROM requests WHERE event_id=?", [&d.request_event], |r| r.get(0)).optional()?;
    let from = Principal::Agent { id: d.worker.id.clone() };
    let id = insert(db, &draft(d, &from, parent, kind, reply_to, request.as_deref(), body), now)?;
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
        params![event, d.worker.id, d.parent_agent, d.request_event],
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

/// Task の照合の記録を確かめる。いまの Task の状態ではなく、親が再読して残した記録を見る。
fn check_task_report(db: &Connection, context: &Context, entry: &str, session: Option<&str>) -> Result<()> {
    struct Entry {
        seq: i64,
        id: String,
        speaker: String,
        kind: String,
        source: String,
        body: Value,
        corrected: bool,
    }
    let entries: Vec<Entry> = {
        let mut query = db.prepare(
            "SELECT seq,id,speaker,kind,coalesce(source,''),body,EXISTS(SELECT 1 FROM entries c WHERE c.supersedes=e.id)
             FROM entries e WHERE context_id=? AND speaker IN ('parent','task-worker','task-child') ORDER BY seq DESC",
        )?;
        let row = |r: &Row| {
            let body: String = r.get(5)?;
            let body = serde_json::from_str::<Value>(&body).ok().filter(Value::is_object).unwrap_or_default();
            Ok(Entry { seq: r.get(0)?, id: r.get(1)?, speaker: r.get(2)?, kind: r.get(3)?, source: r.get(4)?, body, corrected: r.get(6)? })
        };
        query.query_map([&context.id], row)?.collect::<rusqlite::Result<_>>()?
    };
    // 親の記録には、Task の再読のほかに動作確認の結果なども入る
    let mut reports = entries.iter().filter(|e| e.speaker != "parent" || e.body.get("phase").is_some());
    let latest = reports.next().filter(|e| e.id == entry && !e.corrected);
    let latest = latest.ok_or_else(|| Error::conflict("Expected the latest Task report in this context"))?;
    if latest.speaker == "parent" && session != Some(&latest.source) {
        return Err(Error::conflict("A parent's Task report must have the calling session as its source"));
    }
    let body = &latest.body;
    let before = ["inbox", "open", "next", "waiting", "scheduled", "someday"];
    if latest.kind != "verification"
        || latest.source.trim().is_empty()
        || body["contextId"] != context.id.as_str()
        || body["id"].as_i64() != context.task
        || body["phase"] != "start"
        || body["confirmed"] != true
        || !body["before"].as_str().is_some_and(|s| before.contains(&s))
        || body["after"] != "next"
    {
        return Err(Error::new("invalid", "Expected a verification of next for this Task and context"));
    }
    let ended = |e: &Entry| !e.corrected && e.body["id"].as_i64() == context.task && (e.body["after"] == "done" || e.body["after"] == "canceled");
    if reports.any(ended) {
        return Err(Error::conflict("Task already ended in this context"));
    }
    let used: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM dispatches d JOIN workers w ON w.id=d.worker_id WHERE d.context_id=? AND w.mode='edit' AND d.history_seq>=?)",
        params![context.id, latest.seq],
        |r| r.get(0),
    )?;
    if used { Err(Error::conflict("Read the Task again and record next before each edit")) } else { Ok(()) }
}
