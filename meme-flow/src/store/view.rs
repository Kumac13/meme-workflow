//! 画面のための照会。読むだけで、何も変えない。

use std::collections::HashMap;

use rusqlite::{Row, params};

use super::{AGENT, Agent, Approval, EVENT, Event, OPEN, Question, Request, Store, agent_row, event_row};
use crate::types::*;

/// 一覧の1行になるエージェント。
#[derive(Debug, Clone)]
pub struct Seen {
    /// state は、記録のままではなく、画面に出す状態(shown_state)
    pub agent: Agent,
    /// 記録では実行中だが、管理プロセスが居ないので、動いているか分からない。管理プロセスが動けば、続きから始まる
    pub unwatched: bool,
    /// Project のメインフォルダ。設定の Project と結ぶのに使う
    pub root: String,
    /// 処理の済んでいない最後の依頼。無ければ、最後の依頼
    pub request: Option<RequestState>,
    pub tasks: Vec<i64>,
    /// 本人の承認を待っている操作の数
    pub approvals: i64,
}

/// 依頼先と、その依頼の状態。
#[derive(Debug, Clone)]
pub struct Called {
    pub agent: String,
    pub state: RequestState,
    pub body: String,
    pub at: i64,
}

/// 選んだエージェントの、いまの依頼のまわり。
#[derive(Debug, Clone)]
pub struct Situation {
    pub agent: String,
    pub request: Option<(RequestState, Event)>,
    /// 依頼に続けて届いた訂正と返信。古い順
    pub more: Vec<Event>,
    /// request のほかに、終わっていない依頼。古い順
    pub open: Vec<Request>,
    pub approvals: Vec<Approval>,
    pub questions: Vec<Question>,
    /// このエージェントが出した依頼。終わっていないものが先
    pub called: Vec<Called>,
    /// まだ入力に入れていないものの数
    pub waiting: i64,
}

/// 会話に出す依頼・質問・返信・訂正・知らせ。
#[derive(Debug, Clone)]
pub struct Talk {
    pub said: Vec<Event>,
    /// これより前がある
    pub older: bool,
}

/// 履歴にあるものと、前のエージェントから引き継いだもの。?1 はエージェント。
const HISTORY: &str = "SELECT id FROM events WHERE about_agent=?1
    UNION SELECT event_id FROM deliveries WHERE agent_id=?1 AND moved_at IS NULL AND EXISTS(SELECT 1 FROM agents WHERE transferred_to=?1)";

fn open(state: RequestState) -> bool {
    !state.finished()
}

impl Store {
    /// ほかの接続が DB を変えると変わる数。読み直すかを、中身を読まずに決めるのに使う。
    pub fn version(&self) -> Result<i64> {
        Ok(self.db.pragma_query_value(None, "data_version", |r| r.get(0))?)
    }

    pub fn overview(&self) -> Result<Vec<Seen>> {
        let sql = format!(
            "SELECT a.*, p.root, r.state AS request_state, (SELECT json_group_array(task) FROM event_tasks WHERE event_id=r.event_id) AS tasks,
                 (SELECT count(*) FROM approvals WHERE agent_id=a.id AND state='requested') AS approvals
             FROM ({AGENT}) a JOIN projects p ON p.id=a.project_id
             LEFT JOIN requests r ON r.rowid=(SELECT rowid FROM requests WHERE agent_id=a.id
                 ORDER BY state IN ('accepted','working','waiting_reply') DESC, rowid DESC LIMIT 1)
             ORDER BY a.created_at,a.id"
        );
        let mut query = self.db.prepare_cached(&sql)?;
        let row = |r: &Row| {
            let tasks: String = r.get("tasks")?;
            let (request, approvals) = (r.get("request_state")?, r.get("approvals")?);
            Ok(Seen { agent: agent_row(r)?, unwatched: false, root: r.get("root")?, request, tasks: serde_json::from_str(&tasks).unwrap_or_default(), approvals })
        };
        let mut all: Vec<Seen> = query.query_map([], row)?.collect::<rusqlite::Result<_>>()?;
        for seen in &mut all {
            let shown = self.shown_state(&seen.agent)?;
            (seen.unwatched, seen.agent.state) = (shown != seen.agent.state, shown);
        }
        Ok(all)
    }

    pub fn situation(&self, agent: &str) -> Result<Situation> {
        let mut requests = self.requests(agent)?;
        let at = requests.iter().rposition(|r| open(r.state)).or(requests.len().checked_sub(1));
        let (mut request, mut more) = (None, vec![]);
        if let Some(at) = at {
            let chosen = requests.remove(at);
            request = Some((chosen.state, self.event(&chosen.event_id)?));
            let mut query = self.db.prepare_cached(&format!("{EVENT} WHERE e.id IN ({HISTORY}) AND d.agent_id=?1 AND e.request_id=?2 AND e.id<>?3 ORDER BY e.seq"))?;
            more = query.query_map(params![agent, chosen.id, chosen.event_id], event_row)?.collect::<rusqlite::Result<_>>()?;
        }
        requests.retain(|r| open(r.state));
        let waiting = self.db.query_row("SELECT count(*) FROM deliveries WHERE agent_id=? AND presented_run IS NULL AND moved_at IS NULL", [agent], |r| r.get(0))?;
        Ok(Situation {
            agent: agent.to_string(),
            request,
            more,
            open: requests,
            approvals: self.open_approvals(agent)?,
            questions: self.open_questions(agent)?,
            called: self.called(agent)?,
            waiting,
        })
    }

    /// agent が、引き受けた依頼のために出した依頼。終わっていないものを先に、それぞれ新しい順。
    pub fn called(&self, agent: &str) -> Result<Vec<Called>> {
        let mut query = self.db.prepare_cached(&format!(
            "SELECT r.agent_id,r.state,e.body,e.created_at FROM requests mine JOIN requests r ON r.for_request=mine.id JOIN events e ON e.id=r.event_id
             WHERE mine.agent_id=? ORDER BY r.state IN {OPEN} DESC,r.rowid DESC LIMIT 50"
        ))?;
        let row = |r: &Row| Ok(Called { agent: r.get(0)?, state: r.get(1)?, body: r.get(2)?, at: r.get(3)? });
        Ok(query.query_map([agent], row)?.collect::<rusqlite::Result<_>>()?)
    }

    /// 終わっていない依頼の ID から、引き受けたエージェントと依頼の文。待っている相手を名前で出すのに使う。
    pub fn holders(&self) -> Result<HashMap<String, (String, String)>> {
        let mut query = self.db.prepare_cached(&format!("SELECT r.id,r.agent_id,substr(e.body,1,80) FROM requests r JOIN events e ON e.id=r.event_id WHERE r.state IN {OPEN}"))?;
        Ok(query.query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?.collect::<rusqlite::Result<_>>()?)
    }

    /// 本人が訂正できる、自分が出したもの。引き継いだものも含む。新しい順。
    pub fn own_events(&self, agent: &str, limit: i64) -> Result<Vec<Event>> {
        let mut query = self.db.prepare_cached(&format!(
            "{EVENT} WHERE e.id IN ({HISTORY}) AND d.agent_id=?1 AND e.origin='human' AND e.kind IN ('request','correction') ORDER BY e.seq DESC LIMIT ?2"
        ))?;
        Ok(query.query_map(params![agent, limit], event_row)?.collect::<rusqlite::Result<_>>()?)
    }

    /// 会話の、新しいものから limit 件ずつを、起きた順に返す。
    pub fn talk(&self, agent: &str, limit: i64) -> Result<Talk> {
        // ほかへ出した依頼と、引き継いだ質問は、相手や前のエージェントの履歴にある
        let mut query = self.db.prepare_cached(&format!(
            "{EVENT} WHERE e.id IN ({HISTORY} UNION SELECT event_id FROM questions WHERE asker=?1 AND state='open'
                 UNION SELECT r.event_id FROM requests r JOIN requests mine ON r.for_request=mine.id WHERE mine.agent_id=?1)
             ORDER BY e.seq DESC LIMIT ?2"
        ))?;
        let mut said: Vec<Event> = query.query_map(params![agent, limit], event_row)?.collect::<rusqlite::Result<_>>()?;
        let older = said.len() >= limit as usize;
        // 同じ時刻なら、届いたもの、出したものの順
        let outgoing = |e: &Event| e.to_agent.as_deref() != Some(agent) && e.delivery.as_ref().is_none_or(|d| d.agent_id != agent);
        said.reverse();
        said.sort_by_key(|e| (e.created_at, outgoing(e)));
        Ok(Talk { said, older })
    }

    /// ID から、画面に出す題。
    pub fn titles(&self) -> Result<HashMap<String, String>> {
        let mut query = self.db.prepare_cached("SELECT id,title FROM agents")?;
        let row = |r: &Row| {
            let (id, title): (String, String) = (r.get(0)?, r.get(1)?);
            let shown = if title.is_empty() { id.chars().take(8).collect() } else { title };
            Ok((id, shown))
        };
        Ok(query.query_map([], row)?.collect::<rusqlite::Result<_>>()?)
    }
}
