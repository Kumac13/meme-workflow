//! 画面のための照会。読むだけで、何も変えない。

use std::collections::HashMap;

use rusqlite::{Row, params};
use serde_json::Value;

use super::{AGENT, Agent, Approval, EVENT, Event, OPEN, Question, Request, Store, agent_row, event_row};
use crate::types::*;

/// 一覧の1行になるエージェント。
#[derive(Debug, Clone)]
pub struct Seen {
    pub agent: Agent,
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

/// 会話に出す1つ。
#[derive(Debug, Clone)]
pub enum Said {
    /// 依頼・質問・返信・訂正・知らせ
    Event(Box<Event>),
    /// 途中で書いた文
    Text(String),
    Call { name: String, input: Value, state: CallState },
}

#[derive(Debug, Clone)]
pub struct Talk {
    pub said: Vec<(i64, Said)>,
    /// 受け取っている途中の文
    pub partial: String,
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
            Ok(Seen { agent: agent_row(r)?, root: r.get("root")?, request, tasks: serde_json::from_str(&tasks).unwrap_or_default(), approvals })
        };
        Ok(query.query_map([], row)?.collect::<rusqlite::Result<_>>()?)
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

    /// エージェントと、その Project のメインフォルダ。
    pub fn place(&self, agent: &str) -> Result<(Agent, String)> {
        let found = self.agent(agent)?;
        let root = self.db.query_row("SELECT root FROM projects WHERE id=?", [&found.project_id], |r| r.get(0))?;
        Ok((found, root))
    }

    /// ツールを実行している途中か。交代は、終わるまでできない。
    pub fn calling(&self, agent: &str) -> Result<bool> {
        Ok(self.db.query_row("SELECT EXISTS(SELECT 1 FROM tool_calls WHERE agent_id=? AND state='started')", [agent], |r| r.get(0))?)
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
        let (mut events, mut texts, mut calls): (Vec<_>, Vec<_>, Vec<_>) = (vec![], vec![], vec![]);
        {
            // ほかへ出した依頼と、引き継いだ質問は、相手や前のエージェントの履歴にある
            let mut query = self.db.prepare_cached(&format!(
                "{EVENT} WHERE e.id IN ({HISTORY} UNION SELECT event_id FROM questions WHERE asker=?1 AND state='open'
                     UNION SELECT r.event_id FROM requests r JOIN requests mine ON r.for_request=mine.id WHERE mine.agent_id=?1)
                 ORDER BY e.seq DESC LIMIT ?2"
            ))?;
            for event in query.query_map(params![agent, limit], event_row)? {
                events.push(event?);
            }
            // 実行の最後の文は、返信として events にもある
            let mut query = self.db.prepare_cached(
                "SELECT m.created_at,m.blocks,coalesce(e.body,'') FROM messages m JOIN runs r ON r.id=m.run_id LEFT JOIN events e ON e.id=r.result_event
                 WHERE m.agent_id=? AND m.role='assistant' ORDER BY m.seq DESC LIMIT ?",
            )?;
            for row in query.query_map(params![agent, limit], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))? {
                let (at, blocks, answer) = row?;
                let blocks: Vec<Block> = serde_json::from_str(&blocks)?;
                let text: Vec<&str> = blocks.iter().filter_map(|b| if let Block::Text { text } = b { Some(text.as_str()) } else { None }).collect();
                texts.push((at, text.join("\n").trim().to_string(), answer));
            }
            let mut query = self.db.prepare_cached(
                "SELECT coalesce(c.started_at,m.created_at),c.name,c.input,c.state FROM tool_calls c JOIN messages m ON m.seq=c.message_seq
                 WHERE c.agent_id=? ORDER BY c.seq DESC LIMIT ?",
            )?;
            for row in query.query_map(params![agent, limit], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get(3)?)))? {
                let (at, name, input, state) = row?;
                calls.push((at, Said::Call { name, input: serde_json::from_str(&input).unwrap_or_default(), state }));
            }
        }
        // 途中で切った並びの、いちばん古いものより前は、ほかの並びにあっても出さない
        let full = limit as usize;
        let cut = [
            (events.len() >= full).then(|| events.last().map(|e| e.created_at)).flatten(),
            (texts.len() >= full).then(|| texts.last().map(|t| t.0)).flatten(),
            (calls.len() >= full).then(|| calls.last().map(|c| c.0)).flatten(),
        ];
        let cut = cut.into_iter().flatten().max();
        let mut said: Vec<(i64, u8, Said)> = vec![];
        for event in events.into_iter().rev() {
            // 同じ時刻なら、届いたもの、書いた文、道具、出したものの順
            let incoming = event.to_agent.as_deref() == Some(agent) || event.delivery.as_ref().is_some_and(|d| d.agent_id == agent);
            said.push((event.created_at, if incoming { 0 } else { 3 }, Said::Event(Box::new(event))));
        }
        said.extend(texts.into_iter().rev().filter(|(_, text, answer)| !text.is_empty() && text != answer.trim()).map(|(at, text, _)| (at, 1, Said::Text(text))));
        said.extend(calls.into_iter().rev().map(|(at, call)| (at, 2, call)));
        said.sort_by_key(|(at, order, _)| (*at, *order));
        let said = said.into_iter().filter(|(at, ..)| cut.is_none_or(|c| *at >= c)).map(|(at, _, s)| (at, s)).collect();
        Ok(Talk { said, partial: self.partial(agent)?, older: cut.is_some() })
    }

    /// ID から、画面に出す題。
    pub fn titles(&self) -> Result<HashMap<String, String>> {
        // 交代したばかりで題の無いものは、前のエージェントの題で出す
        let mut query =
            self.db.prepare_cached("SELECT id,CASE WHEN title<>'' THEN title ELSE coalesce((SELECT b.title FROM agents b WHERE b.transferred_to=a.id LIMIT 1),'') END FROM agents a")?;
        let row = |r: &Row| {
            let (id, title): (String, String) = (r.get(0)?, r.get(1)?);
            let shown = if title.is_empty() { id.chars().take(8).collect() } else { title };
            Ok((id, shown))
        };
        Ok(query.query_map([], row)?.collect::<rusqlite::Result<_>>()?)
    }
}
