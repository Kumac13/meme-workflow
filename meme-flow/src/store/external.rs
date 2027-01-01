//! 製品の CLI で動く親と、その会話・ペイン・プロセスの対応。表は、最初に使うときに作る。

use std::path::Path;

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::Serialize;
use serde_json::json;

use super::flow::{self, OPEN, Op};
use super::{AGENT, Agent, Claim, Event, Sent, Store, agent, agent_row, event, exists, not_agent, unfinished};
use crate::config::Project;
use crate::external::command::Start;
use crate::external::tmux::Place;
use crate::external::{Provider, Seen, Status};
use crate::types::*;

/// 起動を引き受けたまま、終わりを記録せずに落ちたとみなす時間。
const ABANDONED_MS: i64 = 30_000;
/// 製品の起動を記録する runs の、管理プロセスの欄に入れる名前。管理プロセスは、この実行を動かさない。
const EXTERNAL: &str = "external";

/// 製品の中の親がする操作。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Act<'a> {
    /// for_request は、どの自分の依頼のために頼むか。開いている依頼が1つなら省ける。1つも無ければ、結ばずに送る
    Send { to: &'a str, for_request: Option<&'a str>, corrects: Option<&'a str>, text: &'a str },
    /// 自分に届いた依頼・質問に答えて、終わらせる。done が偽なら、できなかったと答える
    Reply { to_event: &'a str, done: bool, text: &'a str },
    /// 自分が頼んだ依頼を取り消す
    Cancel { request: &'a str, text: &'a str },
    /// 自分の質問を取り下げる
    Withdraw { question: &'a str },
}

#[derive(Debug, Clone)]
pub struct External {
    pub agent: String,
    pub provider: Provider,
    pub conversation: Option<String>,
    pub socket: String,
    pub pane: Option<String>,
    pub pid: Option<u32>,
    pub pid_started: String,
    pub launching: bool,
    /// 最後の起動の実行
    pub run: Option<String>,
    pub launched_at: i64,
    /// 最後に記録した状態。いまの状態は external::observe で見る
    pub status: Status,
    pub exit: Option<i64>,
}

fn external_row(r: &Row) -> rusqlite::Result<External> {
    let named = |name: &str| r.get::<_, String>(name);
    Ok(External {
        agent: r.get("agent_id")?,
        provider: Provider::parse(&named("provider")?).ok_or(rusqlite::Error::InvalidQuery)?,
        conversation: r.get("conversation_id")?,
        socket: r.get("socket")?,
        pane: r.get("pane")?,
        pid: r.get("pid")?,
        pid_started: r.get("pid_started")?,
        launching: r.get::<_, Option<String>>("launch")?.is_some(),
        run: r.get("run_id")?,
        launched_at: r.get("launched_at")?,
        status: Status::parse(&named("status")?).unwrap_or(Status::Unknown),
        exit: r.get("exit_status")?,
    })
}

/// 起動の予約。確かめ終わった値だけを入れる。
pub struct Reserve<'a> {
    pub project: &'a Project,
    pub start: &'a Start,
    /// 起動を決めたときに見た記録。None なら、まだ一度も起動していない親(無ければ作る)
    pub before: Option<&'a External>,
    /// 「最後の親が無い」と見て作る。先にほかが作っていれば、作らない
    pub last: bool,
}

impl Store {
    fn has_externals(&self) -> Result<bool> {
        Ok(self.db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='external_sessions')", [], |r| r.get(0))?)
    }

    pub fn external(&self, agent: &str) -> Result<Option<External>> {
        if !self.has_externals()? {
            return Ok(None);
        }
        Ok(self.db.query_row("SELECT * FROM external_sessions WHERE agent_id=?", [agent], external_row).optional()?)
    }

    pub fn externals(&self) -> Result<Vec<External>> {
        if !self.has_externals()? {
            return Ok(vec![]);
        }
        let mut query = self.db.prepare_cached("SELECT * FROM external_sessions ORDER BY rowid")?;
        Ok(query.query_map([], external_row)?.collect::<rusqlite::Result<_>>()?)
    }

    pub(crate) fn another_parent_has(&self, external: &External, conversation: &str) -> Result<bool> {
        another_parent_has(&self.db, external, conversation)
    }

    /// Project で最後に選んだ、runner(native か製品の名前)の親。native は、止めたものを含めない。製品のものは、終わっていても続けられるので含める。
    pub fn last_parent_on(&self, root: &Path, runner: &str) -> Result<Option<Agent>> {
        let sql = format!(
            "{AGENT} WHERE p.root=? AND a.role='parent' AND a.runner=? AND a.transferred_to IS NULL AND (a.runner<>'native' OR a.state<>'stopped')
             ORDER BY a.selected_at DESC,a.rowid DESC LIMIT 1"
        );
        Ok(self.db.query_row(&sql, params![root.to_string_lossy(), runner], agent_row).optional()?)
    }

    /// 起動を引き受ける。新しい親なら作る。ほかが先に引き受けていれば busy。引き受けた印は start.run で、起動が済むとその実行の ID になる。
    pub fn reserve_external(&mut self, by: &Principal, r: &Reserve) -> Result<()> {
        not_agent(by)?;
        let busy = || Error { code: "busy", message: "Another command is opening this parent. Try again".into(), retryable: true };
        let (project, start, now, token) = (self.project_id(r.project)?, r.start, now_ms(), &r.start.run);
        let last = if r.before.is_none() && r.last { self.last_parent_on(&r.project.root, start.provider.as_str())? } else { None };
        if last.is_some() {
            return Err(busy());
        }
        self.db.execute_batch(include_str!("../external/schema.sql"))?;
        let tx = self.tx()?;
        match r.before {
            Some(before) => {
                // 前の会話の ID は、新しい会話の ID が分かるまで残す。起動できなければ、それを続けられる
                let taken = tx.execute(
                    "UPDATE external_sessions SET launch=?1,launched_at=?2,status='starting',exit_status=NULL,conversation_id=coalesce(?3,conversation_id)
                     WHERE agent_id=?4 AND pane IS ?5 AND pid IS ?6 AND (launch IS NULL OR launched_at<?2-?7)",
                    params![token, now, start.conversation, start.agent, before.pane, before.pid, ABANDONED_MS],
                )?;
                if taken == 0 {
                    return Err(busy());
                }
                tx.execute("UPDATE agents SET model=?,selected_at=? WHERE id=?", params![start.model, now, start.agent])?;
            }
            None => {
                // 引き継ぎで作った親は、起動する前から記録にある
                let handed = tx.execute("UPDATE agents SET model=?,selected_at=? WHERE id=?", params![start.model, now, start.agent])?;
                if handed == 0 {
                    tx.execute(
                        "INSERT INTO agents(id,project_id,role,runner,model,cwd,permissions,state,state_since,selected_at,created_at)
                         SELECT ?1,?2,'parent',?3,?4,?5,'[]','idle',?6,?6,?6
                         WHERE NOT ?7 OR NOT EXISTS(SELECT 1 FROM agents WHERE project_id=?2 AND role='parent' AND runner=?3 AND transferred_to IS NULL)",
                        params![start.agent, project, start.provider.as_str(), start.model, start.cwd.to_string_lossy(), now, r.last],
                    )?;
                    if tx.changes() == 0 {
                        return Err(busy());
                    }
                }
                let taken = tx.execute(
                    "INSERT INTO external_sessions(agent_id,provider,conversation_id,launch,launched_at,status) VALUES(?,?,?,?,?,'starting')
                     ON CONFLICT(agent_id) DO NOTHING",
                    params![start.agent, start.provider.as_str(), start.conversation, token, now],
                )?;
                if taken == 0 {
                    return Err(busy());
                }
            }
        }
        Ok(tx.commit()?)
    }

    /// 起動できなかった。作ったばかりの親は、何も動いていないので消す。
    pub fn release_external(&mut self, agent: &str, token: &str, created: bool) -> Result<()> {
        let tx = self.tx()?;
        if created {
            tx.execute("DELETE FROM external_sessions WHERE agent_id=? AND launch=?", params![agent, token])?;
            tx.execute("DELETE FROM agents WHERE id=?1 AND NOT EXISTS(SELECT 1 FROM external_sessions WHERE agent_id=?1)", [agent])?;
        } else {
            tx.execute("UPDATE external_sessions SET launch=NULL,status='ended' WHERE agent_id=? AND launch=?", params![agent, token])?;
        }
        Ok(tx.commit()?)
    }

    /// 起動が済んだ。遅れている間にほかが引き受け直していれば、失敗を返す。呼んだ側は、自分が開いたペインを閉じる。
    pub fn launched(&mut self, agent: &str, token: &str, place: &Place, pid: Option<u32>, started: &str) -> Result<()> {
        let now = now_ms();
        let tx = self.tx()?;
        let mine = tx.execute(
            "UPDATE external_sessions SET launch=NULL,socket=?,pane=?,pid=?,pid_started=? WHERE agent_id=? AND launch=?",
            params![place.socket, place.pane, pid, started, agent, token],
        )?;
        if mine == 0 {
            // 遅れている間に、印の付いたペインから見つかって、もう記録されていることがある
            let known: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM external_sessions WHERE agent_id=? AND run_id=?)", [agent, token], |r| r.get(0))?;
            return if known { Ok(()) } else { Err(Error::conflict("Another command opened this parent in the meantime, so this launch was closed")) };
        }
        tx.execute("INSERT OR IGNORE INTO managers(id,pid,started_at,stopped_at) VALUES(?1,0,?2,?2)", params![EXTERNAL, now])?;
        tx.execute("UPDATE runs SET state='interrupted',ended_at=? WHERE agent_id=? AND state='running'", params![now, agent])?;
        tx.execute("UPDATE agents SET generation=generation+1 WHERE id=?", [agent])?;
        tx.execute(
            "INSERT INTO runs(id,agent_id,generation,manager_id,state,started_at,observed_at) SELECT ?1,id,generation,?2,'running',?3,?3 FROM agents WHERE id=?4",
            params![token, EXTERNAL, now, agent],
        )?;
        tx.execute("UPDATE external_sessions SET run_id=? WHERE agent_id=?", params![token, agent])?;
        Ok(tx.commit()?)
    }

    /// ペインを開いてから記録するまでの間に落ちた起動。見つけたペインを、その起動のものとして残す。
    pub fn recover_launch(&mut self, before: &External, place: &Place, pid: Option<u32>, started: &str) -> Result<()> {
        let token: Option<String> = self
            .db
            .query_row("SELECT launch FROM external_sessions WHERE agent_id=? AND launched_at=?", params![before.agent, before.launched_at], |r| r.get(0))
            .optional()?
            .flatten();
        token.map_or(Ok(()), |token| self.launched(&before.agent, &token, place, pid, started))
    }

    /// 起動したときに分からなかった、プロセスの始まった時刻。
    pub fn external_started(&mut self, agent: &str, pid: u32, started: &str) -> Result<()> {
        self.db.execute("UPDATE external_sessions SET pid_started=? WHERE agent_id=? AND pid=? AND pid_started=''", params![started, agent, pid])?;
        Ok(())
    }

    /// 起動 run の中からの操作として書く権利。古い起動と、交代した後の親には渡さない。
    pub fn external_claim(&self, id: &str, run: &str) -> Result<Claim> {
        let claim = Claim { run: run.into(), agent: self.agent(id)? };
        let launching = self.has_externals()?
            && self.db.query_row("SELECT EXISTS(SELECT 1 FROM external_sessions WHERE agent_id=? AND launch=?)", [id, run], |r| r.get(0))?;
        if launching {
            return Err(Error { code: "busy", message: "This parent is being opened. Try again".into(), retryable: true });
        }
        guard(&self.db, &claim)?;
        Ok(claim)
    }

    /// 引き継ぎで渡した依頼か、Master に届いている依頼が、まだ終わっていないか。最初の発言で、それを読むように伝える。
    pub fn handed_over(&self, agent: &str) -> Result<bool> {
        let sql = format!(
            "SELECT EXISTS(SELECT 1 FROM handoffs h JOIN events e ON e.id=h.event_id JOIN requests r ON r.id=e.request_id WHERE h.agent_id=?1 AND r.state IN {OPEN})
                OR EXISTS(SELECT 1 FROM agents a JOIN requests r ON r.agent_id=a.id WHERE a.id=?1 AND a.role='master' AND r.state IN {OPEN})"
        );
        Ok(self.db.query_row(&sql, [agent], |r| r.get(0))?)
    }

    /// 引き継いだ親が、依頼を読む前に起動に失敗したままか。本人が止めたものは含めない。
    pub fn handoff_unstarted(&self, agent: &str) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM handoffs h JOIN events e ON e.id=h.event_id JOIN requests r ON r.id=e.request_id WHERE h.agent_id=?1 AND r.state='accepted')
                AND NOT EXISTS(SELECT 1 FROM runs WHERE agent_id=?1 AND state IN ('running','cancelled'))",
            [agent],
            |r| r.get(0),
        )?)
    }

    /// 見えた状態を残す。before を見た後に開き直されていれば、何もしない。
    /// 止めたか交代した後に、前に見た「開いている」で、動いていることに戻さない。
    /// 終わっていれば、頼んで待っているエージェントに知らせる。本人が止めたものは、Store::stop が知らせてある。
    pub fn observed(&mut self, id: &str, before: &External, seen: &Seen) -> Result<()> {
        let now = now_ms();
        let tx = self.tx()?;
        let ended = matches!(seen.status, Status::Ended | Status::Gone);
        if !ended && let Some(conversation) = seen.conversation.as_deref()
            && Some(conversation) != before.conversation.as_deref()
            && another_parent_has(&tx, before, conversation)?
        {
            // その会話の状態で、この親を動かしたり、配送を進めたりしない。
            return Ok(());
        }
        let current = tx.execute(
            "UPDATE external_sessions SET status=?,exit_status=?,observed_at=? WHERE agent_id=? AND pane IS ? AND pid IS ? AND launched_at=?",
            params![seen.status.as_str(), seen.exit, now, id, before.pane, before.pid, before.launched_at],
        )?;
        if current == 0 {
            return Ok(());
        }
        let running: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM runs WHERE id=? AND state='running')", [&before.run], |r| r.get(0))?;
        let moved = agent(&tx, id)?.transferred_to.is_some();
        if moved || !(running || ended) {
            return Ok(tx.commit()?);
        }
        if let Some(conversation) = &seen.conversation {
            // ほかの親の会話を中で開いたときは、対応を変えない。同じ会話を、二重に登録しない
            tx.execute(
                "UPDATE external_sessions SET conversation_id=?1 WHERE agent_id=?2 AND conversation_id IS NOT ?1
                 AND NOT EXISTS(SELECT 1 FROM external_sessions o WHERE o.provider=external_sessions.provider AND o.conversation_id=?1)",
                params![conversation, id],
            )?;
        }
        if ended {
            let (state, error) = match (seen.status, seen.exit) {
                (Status::Ended, None | Some(0)) => ("finished", String::new()),
                (Status::Ended, Some(exit)) => ("failed", format!("{} ended with status {exit}", before.provider.as_str())),
                _ => ("interrupted", String::new()),
            };
            let why = if error.is_empty() { format!("Its {} session has ended", before.provider.as_str()) } else { format!("Its run failed: {error}") };
            flow::tell_halted(&tx, id, &why, now)?;
            tx.execute("UPDATE runs SET state=?,error=?,ended_at=? WHERE id=? AND state='running'", params![state, error, now, before.run])?;
        } else {
            tx.execute("UPDATE runs SET observed_at=? WHERE id=? AND ?", params![now, before.run, seen.status.open()])?;
        }
        if seen.status == Status::Idle {
            // 発言を待っている間は、頼んだものの返事を待つ依頼は進まない。循環待ちは、これで見分ける
            for request in flow::ids(&tx, "SELECT id FROM requests WHERE agent_id=? AND state='working'", id)? {
                if flow::blocked(&tx, &request)? {
                    tx.execute("UPDATE requests SET state='waiting_reply',updated_at=? WHERE id=?", params![now, request])?;
                }
            }
        }
        let state = match seen.status.agent() {
            AgentState::Idle if unfinished(&tx, id)? => AgentState::Runnable,
            state => state,
        };
        if seen.status.open() {
            tx.execute("UPDATE deliveries SET scheduled_at=? WHERE agent_id=? AND scheduled_at IS NULL AND moved_at IS NULL", params![now, id])?;
            if matches!(exists(&tx, id)?, AgentState::Stopped | AgentState::Failed) {
                flow::untell_halted(&tx, id, now)?; // 開き直した
            }
        }
        tx.execute("UPDATE agents SET state=?1,state_since=?2,failure='' WHERE id=?3 AND state<>?1", params![state, now, id])?;
        Ok(tx.commit()?)
    }

    /// 製品の中の親に見せるもの。after より後のイベントと、番号に関わらず、まだ受け取っていない配送。
    /// 引き継いだものは、読んだ位置より前にある。見せたことは、ここで残す。
    pub fn external_show(&mut self, claim: &Claim, after: i64) -> Result<Vec<Event>> {
        const UNREAD: &str = "agent_id=? AND moved_at IS NULL AND received_at IS NULL";
        let (now, me) = (now_ms(), &claim.agent.id);
        let tx = self.tx()?;
        guard(&tx, claim)?;
        let unread = flow::ids(&tx, &format!("SELECT event_id FROM deliveries WHERE {UNREAD}"), me)?;
        tx.execute(
            &format!("UPDATE deliveries SET presented_run=?,presented_at=?,scheduled_at=coalesce(scheduled_at,?) WHERE {UNREAD}"),
            params![claim.run, now, now, me],
        )?;
        tx.commit()?;
        let mut found = self.events(me, after)?;
        for id in unread {
            if !found.iter().any(|e| e.id == id) {
                found.push(self.event(&id)?);
            }
        }
        found.sort_by_key(|e| e.seq);
        Ok(found)
    }

    /// 製品の中の親が、見せたものを seq まで読んだ。まだ見せていないものは、番号が前でも、受け取ったことにしない。
    /// 読んだだけでは、依頼は終わらない。終わっていない依頼に結んでいないものだけが、読めば終わる。
    pub fn external_read(&mut self, claim: &Claim, through: i64) -> Result<()> {
        let (now, me) = (now_ms(), &claim.agent.id);
        let tx = self.tx()?;
        guard(&tx, claim)?;
        tx.execute(
            "UPDATE deliveries SET received_at=?1
             WHERE agent_id=?2 AND moved_at IS NULL AND presented_run IS NOT NULL AND received_at IS NULL AND event_id IN (SELECT id FROM events WHERE seq<=?3)",
            params![now, me, through],
        )?;
        tx.execute(
            "UPDATE requests SET state='working',updated_at=?1 WHERE agent_id=?2 AND state='accepted' AND id IN (
                SELECT e.request_id FROM events e JOIN deliveries d ON d.event_id=e.id WHERE d.agent_id=?2 AND d.moved_at IS NULL AND d.received_at IS NOT NULL)",
            params![now, me],
        )?;
        settle(&tx, me, now)?;
        Ok(tx.commit()?)
    }

    /// 製品の中の親の操作を、起動 claim のものとして行う。同じ key の同じ操作は1回だけ行い、2回目からは前の結果を返す。
    /// 決まりは、管理プロセスが動かすエージェントの操作と同じ。返すのは、結果のイベントと、操作の結果の文。
    pub fn act_external(&mut self, claim: &Claim, key: &str, act: &Act) -> Result<(Sent, String)> {
        let (now, caps, me) = (now_ms(), self.caps, claim.agent.id.as_str());
        let mut tx = self.tx()?;
        guard(&tx, claim)?;
        let done = flow::once(&mut tx, claim, key, &json!(act), caps, now, |db| {
            Ok(match act {
                Act::Send { to, for_request, corrects, text } => {
                    Op::Request { to: to.to_string(), request: for_request.map(String::from), text: text.to_string(), corrects: corrects.map(String::from), tasks: vec![] }
                }
                Act::Reply { to_event, done, text } => {
                    let request = answerable(db, me, to_event)?;
                    if let Some(seq) = shown_only(db, me, &request)? {
                        return Err(Error::conflict(format!("Not answered: input about this request was shown but not acknowledged. Read it, run meme-flow events ack --agent {me} --through {seq}, and decide again")));
                    }
                    Op::Complete { request, done: *done, text: text.to_string() }
                }
                Act::Cancel { request, text } => Op::Cancel { request: request.to_string(), text: text.to_string() },
                Act::Withdraw { question } => Op::Withdraw { question: question.to_string() },
            })
        });
        if let Ok((_, false)) = done {
            settle(&tx, me, now)?;
        }
        tx.commit()?;
        let (text, duplicate) = done?;
        let id = match act {
            Act::Withdraw { question } => question.to_string(),
            _ => self.db.query_row("SELECT id FROM events WHERE from_agent=? AND request_key=?", [me, key], |r| r.get(0))?,
        };
        Ok((sent(&self.db, &id, duplicate)?, text))
    }
}

fn another_parent_has(db: &Connection, external: &External, conversation: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM external_sessions WHERE provider=? AND conversation_id=? AND agent_id<>?)",
        params![external.provider.as_str(), conversation, external.agent],
        |r| r.get(0),
    )?)
}

/// claim が、いま開いている起動か。製品が発言を待っている間も書けるので、エージェントの状態は見ない。
pub(super) fn guard(db: &Connection, claim: &Claim) -> Result<()> {
    if let Some(next) = agent(db, &claim.agent.id)?.transferred_to {
        return Err(Error { message: format!("This parent was transferred to {next}. Nothing was changed"), ..Error::stale() });
    }
    let current: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='external_sessions')",
        [],
        |r| r.get(0),
    )? && db.query_row(
        "SELECT EXISTS(SELECT 1 FROM external_sessions x JOIN agents a ON a.id=x.agent_id JOIN runs r ON r.id=x.run_id AND r.generation=a.generation
         WHERE a.id=? AND r.id=? AND r.state='running')",
        params![claim.agent.id, claim.run],
        |r| r.get(0),
    )?;
    if current {
        return Ok(());
    }
    Err(Error { message: "This session of the parent has ended or was opened again. Nothing was changed".into(), ..Error::stale() })
}

/// to_event に答えると終わる、自分の依頼。頼んだものの答えへの返信で、自分の依頼を終わらせない。
fn answerable(db: &Connection, me: &str, to_event: &str) -> Result<String> {
    let original = event(db, to_event)?;
    if original.delivery.as_ref().map(|d| d.agent_id.as_str()) != Some(me) {
        return Err(Error::forbidden("Only the agent that received this can reply to it"));
    }
    let starts: Option<String> = match &original.request_id {
        Some(request) => Some(db.query_row("SELECT event_id FROM requests WHERE id=?", [request], |r| r.get(0))?),
        None => None,
    };
    let (Some(request), Some(starts)) = (original.request_id, starts) else { return Err(Error::invalid("This event does not ask for an answer")) };
    if starts != to_event && !matches!(original.kind, EventKind::Request | EventKind::Correction | EventKind::Question) {
        return Err(Error::invalid(format!("This event does not ask for an answer. To finish the request it belongs to, reply to event {starts}")));
    }
    Ok(request)
}

/// 依頼 request に答える前に読むべきもので、見せただけで、読んだとはまだ言われていないものの、最後の seq。見せてもいないものは、flow が断る。
fn shown_only(db: &Connection, me: &str, request: &str) -> Result<Option<i64>> {
    Ok(db.query_row(
        "SELECT max(e.seq) FROM deliveries d JOIN events e ON d.event_id=e.id
         WHERE d.agent_id=?1 AND d.moved_at IS NULL AND d.presented_run IS NOT NULL AND d.received_at IS NULL AND d.handled_at IS NULL
         AND e.kind NOT IN ('progress','request','question') AND (e.request_id IS NULL OR e.request_id=?2)",
        [me, request],
        |r| r.get(0),
    )?)
}

fn sent(db: &Connection, id: &str, duplicate: bool) -> Result<Sent> {
    let event = event(db, id)?;
    let applies = match event.delivery.as_ref().filter(|d| d.presented_run.is_none() && d.handled_at.is_none()) {
        Some(d) => Some(flow::applies(db, &d.agent_id, exists(db, &d.agent_id)?)?),
        None => None,
    };
    Ok(Sent { event, duplicate, applies })
}

/// 終わっていない依頼に結んでいないものは、読んであれば処理済みにする。答えた依頼は、読んだ記録が無くても読んである。
fn settle(db: &Connection, me: &str, now: i64) -> Result<()> {
    db.execute(
        "UPDATE deliveries SET presented_run=coalesce(presented_run,(SELECT run_id FROM external_sessions WHERE agent_id=?1)),presented_at=coalesce(presented_at,?2),received_at=?2
         WHERE agent_id=?1 AND moved_at IS NULL AND received_at IS NULL AND event_id IN (
            SELECT e.id FROM events e JOIN requests r ON r.id=e.request_id WHERE r.agent_id=?1 AND r.state IN ('done','failed') AND e.kind IN ('request','question','correction'))",
        params![me, now],
    )?;
    db.execute(
        &format!(
            // requests にも event_id がある
            "UPDATE deliveries SET handled_at=?2,outcome=coalesce((SELECT r.state FROM events e JOIN requests r ON r.id=e.request_id WHERE e.id=deliveries.event_id),'read')
             WHERE agent_id=?1 AND moved_at IS NULL AND handled_at IS NULL AND received_at IS NOT NULL
             AND NOT EXISTS(SELECT 1 FROM events e JOIN requests r ON r.id=e.request_id WHERE e.id=deliveries.event_id AND r.state IN {OPEN})"
        ),
        params![me, now],
    )?;
    Ok(())
}
