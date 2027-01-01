//! 画面のための照会。読むだけで、何も変えない。

use std::collections::HashMap;

use rusqlite::{Row, params};
use serde_json::Value;

use super::{AGENT, Agent, EVENT, Event, Question, Store, agent_row, event_row};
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
    pub questions: Vec<Question>,
    /// このエージェントが出した依頼。新しい順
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
            "SELECT a.*, p.root, r.state AS request_state, (SELECT json_group_array(task) FROM event_tasks WHERE event_id=r.event_id) AS tasks
             FROM ({AGENT}) a JOIN projects p ON p.id=a.project_id
             LEFT JOIN requests r ON r.rowid=(SELECT rowid FROM requests WHERE agent_id=a.id
                 ORDER BY state IN ('accepted','working','waiting_reply') DESC, rowid DESC LIMIT 1)
             ORDER BY a.created_at,a.id"
        );
        let mut query = self.db.prepare_cached(&sql)?;
        let row = |r: &Row| {
            let tasks: String = r.get("tasks")?;
            Ok(Seen { agent: agent_row(r)?, root: r.get("root")?, request: r.get("request_state")?, tasks: serde_json::from_str(&tasks).unwrap_or_default() })
        };
        Ok(query.query_map([], row)?.collect::<rusqlite::Result<_>>()?)
    }

    pub fn situation(&self, agent: &str) -> Result<Situation> {
        let requests = self.requests(agent)?;
        let chosen = requests.iter().rev().find(|r| open(r.state)).or(requests.last());
        let (mut request, mut more) = (None, vec![]);
        if let Some(chosen) = chosen {
            request = Some((chosen.state, self.event(&chosen.event_id)?));
            let mut query = self.db.prepare_cached(&format!(
                "{EVENT} WHERE e.about_agent=?1 AND e.request_id=?2 AND e.to_agent=?1 AND e.id<>?3 ORDER BY e.seq"
            ))?;
            more = query.query_map(params![agent, chosen.id, chosen.event_id], event_row)?.collect::<rusqlite::Result<_>>()?;
        }
        let mut query = self.db.prepare_cached(
            "SELECT r.agent_id,r.state,e.body,e.created_at FROM requests r JOIN events e ON e.id=r.event_id
             WHERE e.from_agent=? ORDER BY r.rowid DESC LIMIT 20",
        )?;
        let called = query.query_map([agent], |r| Ok(Called { agent: r.get(0)?, state: r.get(1)?, body: r.get(2)?, at: r.get(3)? }))?;
        let called = called.collect::<rusqlite::Result<_>>()?;
        let waiting = self.db.query_row("SELECT count(*) FROM deliveries WHERE agent_id=? AND presented_run IS NULL", [agent], |r| r.get(0))?;
        Ok(Situation { agent: agent.to_string(), request, more, questions: self.open_questions(agent)?, called, waiting })
    }

    /// 本人が訂正できる、自分が出したもの。新しい順。
    pub fn own_events(&self, agent: &str, limit: i64) -> Result<Vec<Event>> {
        let mut query = self.db.prepare_cached(&format!(
            "{EVENT} WHERE e.about_agent=?1 AND e.to_agent=?1 AND e.origin='human' AND e.kind IN ('request','correction') ORDER BY e.seq DESC LIMIT ?2"
        ))?;
        Ok(query.query_map(params![agent, limit], event_row)?.collect::<rusqlite::Result<_>>()?)
    }

    /// 会話の、新しいものから limit 件ずつを、起きた順に返す。
    pub fn talk(&self, agent: &str, limit: i64) -> Result<Talk> {
        let (mut events, mut texts, mut calls): (Vec<_>, Vec<_>, Vec<_>) = (vec![], vec![], vec![]);
        {
            let mut query = self.db.prepare_cached(&format!("{EVENT} WHERE e.about_agent=? ORDER BY e.seq DESC LIMIT ?"))?;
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
            said.push((event.created_at, if event.to_agent.as_deref() == Some(agent) { 0 } else { 3 }, Said::Event(Box::new(event))));
        }
        said.extend(texts.into_iter().rev().filter(|(_, text, answer)| !text.is_empty() && text != answer.trim()).map(|(at, text, _)| (at, 1, Said::Text(text))));
        said.extend(calls.into_iter().rev().map(|(at, call)| (at, 2, call)));
        said.sort_by_key(|(at, order, _)| (*at, *order));
        let said = said.into_iter().filter(|(at, ..)| cut.is_none_or(|c| *at >= c)).map(|(at, _, s)| (at, s)).collect();
        Ok(Talk { said, partial: self.partial(agent)?, older: cut.is_some() })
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
