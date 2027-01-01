//! 製品の CLI で動く親と、その会話・ペイン・プロセスの対応。表は、最初に使うときに作る。

use std::path::Path;

use rusqlite::{OptionalExtension, Row, params};

use super::{AGENT, Agent, Store, agent_row, not_agent, unfinished};
use crate::config::Project;
use crate::external::command::Start;
use crate::external::tmux::Place;
use crate::external::{Provider, Seen, Status};
use crate::types::*;

/// 起動を引き受けたまま、終わりを記録せずに落ちたとみなす時間。
const ABANDONED_MS: i64 = 30_000;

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
        launched_at: r.get("launched_at")?,
        status: Status::parse(&named("status")?).unwrap_or(Status::Unknown),
        exit: r.get("exit_status")?,
    })
}

/// 起動の予約。確かめ終わった値だけを入れる。
pub struct Reserve<'a> {
    pub project: &'a Project,
    pub start: &'a Start,
    /// 起動を決めたときに見た記録。None なら新しい親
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

    /// Project で最後に選んだ、runner(native か製品の名前)の親。native は、止めたものを含めない。製品のものは、終わっていても続けられるので含める。
    pub fn last_parent_on(&self, root: &Path, runner: &str) -> Result<Option<Agent>> {
        let sql = format!(
            "{AGENT} WHERE p.root=? AND a.role='parent' AND a.runner=? AND a.transferred_to IS NULL AND (a.runner<>'native' OR a.state<>'stopped')
             ORDER BY a.selected_at DESC,a.rowid DESC LIMIT 1"
        );
        Ok(self.db.query_row(&sql, params![root.to_string_lossy(), runner], agent_row).optional()?)
    }

    /// 起動を引き受ける。新しい親なら作る。ほかが先に引き受けていれば busy。返すのは、引き受けた印。
    pub fn reserve_external(&mut self, by: &Principal, r: &Reserve) -> Result<String> {
        not_agent(by)?;
        let busy = || Error { code: "busy", message: "Another command is opening this parent. Try again".into(), retryable: true };
        let (project, start, now, token) = (self.project_id(r.project)?, r.start, now_ms(), new_id());
        let last = if r.before.is_none() && r.last { self.last_parent_on(&r.project.root, start.provider.as_str())? } else { None };
        if last.is_some() {
            return Err(busy());
        }
        self.db.execute_batch(include_str!("../external/schema.sql"))?;
        let tx = self.tx()?;
        match r.before {
            Some(before) => {
                let taken = tx.execute(
                    "UPDATE external_sessions SET launch=?1,launched_at=?2,status='starting',exit_status=NULL,conversation_id=?3
                     WHERE agent_id=?4 AND pane IS ?5 AND pid IS ?6 AND (launch IS NULL OR launched_at<?2-?7)",
                    params![token, now, start.conversation, start.agent, before.pane, before.pid, ABANDONED_MS],
                )?;
                if taken == 0 {
                    return Err(busy());
                }
                tx.execute("UPDATE agents SET model=?,selected_at=? WHERE id=?", params![start.model, now, start.agent])?;
            }
            None => {
                tx.execute(
                    "INSERT INTO agents(id,project_id,role,runner,model,cwd,permissions,state,state_since,selected_at,created_at)
                     SELECT ?1,?2,'parent',?3,?4,?5,'[]','idle',?6,?6,?6
                     WHERE NOT ?7 OR NOT EXISTS(SELECT 1 FROM agents WHERE project_id=?2 AND role='parent' AND runner=?3 AND transferred_to IS NULL)",
                    params![start.agent, project, start.provider.as_str(), start.model, r.project.root.to_string_lossy(), now, r.last],
                )?;
                if tx.changes() == 0 {
                    return Err(busy());
                }
                tx.execute(
                    "INSERT INTO external_sessions(agent_id,provider,conversation_id,launch,launched_at,status) VALUES(?,?,?,?,?,'starting')",
                    params![start.agent, start.provider.as_str(), start.conversation, token, now],
                )?;
            }
        }
        tx.commit()?;
        Ok(token)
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

    pub fn launched(&mut self, agent: &str, token: &str, place: &Place, pid: Option<u32>, started: &str) -> Result<()> {
        self.db.execute(
            "UPDATE external_sessions SET launch=NULL,socket=?,pane=?,pid=?,pid_started=? WHERE agent_id=? AND launch=?",
            params![place.socket, place.pane, pid, started, agent, token],
        )?;
        Ok(())
    }

    /// 見えた状態を残す。before を見た後に開き直されていれば、何もしない。
    pub fn observed(&mut self, agent: &str, before: &External, seen: &Seen) -> Result<()> {
        let now = now_ms();
        let tx = self.tx()?;
        let current = tx.execute(
            "UPDATE external_sessions SET status=?,exit_status=?,observed_at=? WHERE agent_id=? AND pane IS ? AND pid IS ? AND launched_at=?",
            params![seen.status.as_str(), seen.exit, now, agent, before.pane, before.pid, before.launched_at],
        )?;
        if current == 0 {
            return Ok(());
        }
        if let Some(conversation) = &seen.conversation {
            // ほかの親の会話を中で開いたときは、対応を変えない。同じ会話を、二重に登録しない
            tx.execute(
                "UPDATE external_sessions SET conversation_id=?1 WHERE agent_id=?2 AND conversation_id IS NOT ?1
                 AND NOT EXISTS(SELECT 1 FROM external_sessions o WHERE o.provider=external_sessions.provider AND o.conversation_id=?1)",
                params![conversation, agent],
            )?;
        }
        let state = match seen.status.agent() {
            AgentState::Idle if unfinished(&tx, agent)? => AgentState::Runnable,
            state => state,
        };
        if seen.status.open() {
            tx.execute("UPDATE deliveries SET scheduled_at=? WHERE agent_id=? AND scheduled_at IS NULL", params![now, agent])?;
        }
        tx.execute("UPDATE agents SET state=?1,state_since=?2,failure='' WHERE id=?3 AND state<>?1", params![state, now, agent])?;
        Ok(tx.commit()?)
    }

    /// 製品の中の親が、自分に届いたものを seq まで読んだ。答えの要らないものは、読めば終わる。
    pub fn external_read(&mut self, agent: &str, through: i64) -> Result<()> {
        if self.external(agent)?.is_none() {
            return Ok(());
        }
        let now = now_ms();
        let tx = self.tx()?;
        let read = "agent_id=?2 AND event_id IN (SELECT id FROM events WHERE seq<=?3)";
        tx.execute(
            &format!("UPDATE deliveries SET presented_at=coalesce(presented_at,?1),received_at=coalesce(received_at,?1) WHERE {read}"),
            params![now, agent, through],
        )?;
        tx.execute(
            &format!("UPDATE deliveries SET handled_at=?1,outcome='read' WHERE {read} AND handled_at IS NULL AND NOT EXISTS(
                SELECT 1 FROM events e JOIN requests r ON r.id=e.request_id WHERE e.id=event_id AND r.agent_id=?2)"),
            params![now, agent, through],
        )?;
        tx.execute(
            "UPDATE requests SET state='working',updated_at=?1 WHERE agent_id=?2 AND state='accepted' AND event_id IN (SELECT id FROM events WHERE seq<=?3)",
            params![now, agent, through],
        )?;
        Ok(tx.commit()?)
    }

    /// 製品の中の親が、依頼に答えた。その依頼に届いていた訂正も、済んだことになる。
    pub fn external_answered(&mut self, agent: &str) -> Result<()> {
        if self.external(agent)?.is_some() {
            self.db.execute(
                "UPDATE deliveries SET presented_at=coalesce(presented_at,?1),received_at=coalesce(received_at,?1),handled_at=?1,
                    outcome=(SELECT r.state FROM events e JOIN requests r ON r.id=e.request_id WHERE e.id=event_id)
                 WHERE agent_id=?2 AND handled_at IS NULL AND event_id IN (
                    SELECT e.id FROM events e JOIN requests r ON r.id=e.request_id WHERE r.agent_id=?2 AND r.state IN ('done','failed','cancelled'))",
                params![now_ms(), agent],
            )?;
        }
        Ok(())
    }
}
