//! 記録を、CLI の出力の形にする。受付 ID・対象・状態・保留理由・実行 ID は、どの出力でも同じ名前にする。

use std::collections::HashMap;
use std::io::Write;

use serde::Serialize;
use serde_json::ser::{Formatter, Serializer};
use serde_json::{Value, json};

use crate::external::{DIFFERENT_CONVERSATION, Seen, Status as Session};
use crate::manager::Status;
use crate::store::external::External;
use crate::store::{Agent, Event, Request, Sent, Store};
use crate::types::*;

/// 終わった依頼と、実行と、ツールの履歴を出す数。残りの数も出す。
const RECENT: usize = 20;

/// 製品の CLI で動く親の、記録と、いま見えた状態。
pub type Sessions = HashMap<String, (External, Seen)>;

/// いま見えるもの。
pub struct Look {
    pub manager: Status,
    pub sessions: Sessions,
    /// エージェントごとの Store::shown_state
    pub states: HashMap<String, AgentState>,
}

impl Look {
    fn session(&self, agent: &Agent) -> Option<&(External, Seen)> {
        self.sessions.get(&agent.id)
    }

    /// 製品で動く親は、記録より、いま見える状態を優先する。
    pub fn state(&self, agent: &Agent) -> AgentState {
        match self.session(agent).filter(|_| agent.transferred_to.is_none()).map(|(external, seen)| parent_status(external, seen).agent()) {
            Some(AgentState::Idle) if agent.state == AgentState::Runnable => AgentState::Runnable,
            Some(state) => state,
            None => self.states.get(&agent.id).copied().unwrap_or(agent.state),
        }
    }

    /// 進むために要ること。manager は管理プロセスの起動、resume は agent resume、run は順番(待てば進む)、reply は返事、
    /// next_input は製品の中の親が events を読むこと、observe は製品の状態の確認。
    pub fn waiting_for(&self, agent: &Agent) -> Vec<&'static str> {
        let state = self.state(agent);
        if agent.transferred_to.is_some() {
            return vec![];
        }
        if let Some((external, seen)) = self.session(agent) {
            return match seen.status {
                Session::Ended | Session::Gone => vec!["resume"],
                _ if seen.different_conversation(external) => vec!["switch_conversation"],
                Session::Unknown => vec!["observe"],
                _ if state == AgentState::Runnable => vec!["next_input"],
                _ => vec![],
            };
        }
        if super::product(agent).is_some() {
            return vec!["resume"]; // 引き継ぎで作った後、まだ一度も開けていない
        }
        let mut out = vec![];
        // 管理プロセスが居ない間の「実行中」は、unknown と見せるが、管理プロセスを起動すれば続く
        match agent.state {
            AgentState::Stopped | AgentState::Failed | AgentState::Unknown => out.push("resume"),
            AgentState::Runnable if self.manager.running() => out.push("run"),
            AgentState::Runnable | AgentState::Running | AgentState::Idle => {}
        }
        if !self.manager.running() && state != AgentState::Idle {
            out.push("manager");
        }
        out
    }

    /// waiting_for を、次にすることの文にする。
    pub fn note(&self, agent: &Agent, waiting: &[&str]) -> String {
        let (id, state) = (&agent.id, self.state(agent));
        let steps: Vec<String> = waiting
            .iter()
            .filter_map(|what| match *what {
                "manager" => Some("the manager is stopped. Start it with: meme-flow manager start".to_string()),
                "resume" if self.session(agent).is_some() => Some(format!("the {} session is not open. Resume it with: meme-flow agent resume {id}", agent.runner)),
                "resume" => Some(format!("the agent is {state}. Resume it with: meme-flow agent resume {id}")),
                "next_input" => Some(format!("it is not given to {} automatically. It is read when that parent runs: meme-flow events --agent {id}", agent.runner)),
                "observe" => Some(format!("whether the {} session is open cannot be observed now", agent.runner)),
                "switch_conversation" => Some(DIFFERENT_CONVERSATION.to_string()),
                _ => None,
            })
            .collect();
        if steps.is_empty() { String::new() } else { format!("Stored and waiting to run: {}", steps.join("; ")) }
    }
}

fn parent_status(external: &External, seen: &Seen) -> Session {
    if !matches!(seen.status, Session::Ended | Session::Gone) && seen.different_conversation(external) { Session::Unknown } else { seen.status }
}

fn with(base: impl Serialize, more: Value) -> Result<Value> {
    let mut base = serde_json::to_value(base)?;
    if let (Some(base), Value::Object(more)) = (base.as_object_mut(), more) {
        base.extend(more);
    }
    Ok(base)
}

pub fn agent(agent: &Agent, look: &Look) -> Result<Value> {
    let mut value = with(agent, json!({"state": look.state(agent), "waiting_for": look.waiting_for(agent)}))?;
    if let Some((external, seen)) = look.session(agent) {
        value["session"] = json!({
            "provider": external.provider, "conversation_id": external.conversation, "status": parent_status(external, seen),
            "exit_status": seen.exit, "place": seen.place.as_ref().filter(|_| !seen.different_conversation(external)),
        });
        // 製品の中で、ほかの親の会話に切り替えている
        if seen.different_conversation(external) {
            value["session"]["open_conversation"] = json!(seen.conversation);
        }
    }
    Ok(value)
}

/// 依頼と、その状態。返事待ちなら、誰の何を待っているか(waiting_on)と、待ちの種類(wait)と、いつから待っているか(wait_since)を付ける。
fn requests(store: &Store, found: &Agent, look: &Look, list: &[Request]) -> Result<Vec<Value>> {
    let (questions, approvals, waits) = (store.open_questions(&found.id)?, store.open_approvals(&found.id)?, store.waits()?);
    let mut out = vec![];
    for request in list {
        let asked: Vec<&str> = questions.iter().filter(|q| q.request_id == request.id).map(|q| q.event_id.as_str()).collect();
        let user = |what: &str, event: &str| json!({"who": "user", "for": what, "event_id": event});
        let mut on: Vec<Value> = asked.iter().map(|e| user("reply", e)).collect();
        on.extend(approvals.iter().filter(|a| a.request_id.as_ref() == Some(&request.id)).map(|a| user("approval", &a.event_id)));
        let wait = waits.iter().find(|w| w.request_id == request.id);
        for other in wait.map(|w| w.on.as_slice()).unwrap_or_default() {
            let other = store.request(other)?;
            on.push(json!({"who": "agent", "for": "agent", "agent_id": other.agent_id, "request_id": other.id, "request_state": other.state}));
        }
        let waiting: Vec<&str> = match request.state {
            RequestState::WaitingReply => ["reply", "approval", "agent"].into_iter().filter(|what| on.iter().any(|o| o["for"] == *what)).collect(),
            state if state.finished() => vec![],
            _ => look.waiting_for(found),
        };
        out.push(with(request, json!({"waiting_for": waiting, "questions": asked, "waiting_on": on, "wait": wait.map(|w| w.state), "wait_since": wait.map(|w| w.since)}))?);
    }
    Ok(out)
}

/// 終わっていない依頼。
pub fn open_requests(store: &Store, found: &Agent, look: &Look) -> Result<Vec<Value>> {
    let open: Vec<Request> = store.requests(&found.id)?.into_iter().filter(|r| !r.state.finished()).collect();
    requests(store, found, look, &open)
}

pub fn agent_detail(store: &Store, found: &Agent, look: &Look) -> Result<Value> {
    let mut all = store.requests(&found.id)?;
    let finished = all.iter().filter(|r| r.state.finished()).count();
    let mut old = finished.saturating_sub(RECENT);
    all.retain(|r| {
        let skip = r.state.finished() && old > 0;
        old -= usize::from(skip);
        !skip
    });
    let more = json!({
        "manager": look.manager.state,
        "note": if look.state(found) == AgentState::Idle { String::new() } else { look.note(found, &look.waiting_for(found)) },
        "requests": requests(store, found, look, &all)?,
        "omitted_requests": finished.saturating_sub(RECENT),
        "questions": store.open_questions(&found.id)?,
        "approvals": store.open_approvals(&found.id)?,
        "runs": store.runs(&found.id, RECENT as i64)?,
        "calls": store.calls(&found.id, RECENT as i64)?,
    });
    with(agent(found, look)?, more)
}

/// 配送がどこまで進んだか。読んだ位置(ack)とも、依頼の完了とも別。
fn delivery(event: &Event, agent: Option<&Agent>, look: &Look) -> (&'static str, Vec<&'static str>) {
    let (Some(d), Some(agent)) = (&event.delivery, agent) else { return ("", vec![]) };
    let status = match d {
        _ if d.handled_at.is_some() => "handled",
        _ if d.received_at.is_some() => "received",
        _ if d.presented_at.is_some() => "presented",
        _ => "stored",
    };
    let mut waiting = if status == "stored" { look.waiting_for(agent) } else { vec![] };
    if status == "stored" && waiting.is_empty() {
        waiting.push(if look.session(agent).is_some() { "next_input" } else { "run" });
    }
    (status, waiting)
}

fn progress(event: &Event, status: &str, waiting: &[&str]) -> Value {
    match &event.delivery {
        Some(d) => json!({"status": status, "waiting_for": waiting, "run_id": d.presented_run}),
        None => json!({}),
    }
}

/// いま受け取るエージェント。引き継いだ後は、送った時点の宛先(to_agent)と違う。
fn receiver(store: &Store, event: &Event) -> Result<Option<Agent>> {
    event.delivery.as_ref().map(|d| store.agent(&d.agent_id)).transpose()
}

pub fn event(store: &Store, event: &Event, look: &Look) -> Result<Value> {
    let (status, waiting) = delivery(event, receiver(store, event)?.as_ref(), look);
    let request = event.request_id.as_deref().map(|id| store.request(id)).transpose()?;
    let moved = event.delivery.as_ref().filter(|d| d.agent_id != d.original_agent).map(|d| &d.agent_id);
    let more = json!({"request_state": request.map(|r| r.state), "transferred_to": moved, "approval": store.approval(&event.id)?});
    with(with(event, progress(event, status, &waiting))?, more)
}

/// 受け付けた結果。同じキーで送り直したときも、いまの状態を返す。
pub fn sent(store: &Store, sent: &Sent, look: &Look) -> Result<Value> {
    let event = &sent.event;
    let to = receiver(store, event)?;
    let (status, waiting) = delivery(event, to.as_ref(), look);
    // 製品の画面では、途中の実行に割り込ませない
    let applies = match to.as_ref().and_then(|a| look.session(a)) {
        Some((_, seen)) if matches!(seen.status, Session::Ended | Session::Gone) => Some(Applies::WaitingResume),
        Some(_) => Some(Applies::NextInput),
        None => sent.applies,
    };
    let base = json!({
        "event_id": event.id, "seq": event.seq, "request_id": event.request_id, "kind": event.kind, "origin": event.origin,
        "from": event.from_agent, "to": event.to_agent, "corrects": event.corrects, "reply_to": event.reply_to, "duplicate": sent.duplicate,
        "applies": applies, "agent_state": to.as_ref().map(|a| look.state(a)), "manager": look.manager.state,
    });
    let text = to.as_ref().filter(|_| status == "stored").map(|a| look.note(a, &waiting)).unwrap_or_default();
    with(with(base, progress(event, status, &waiting))?, json!({"note": text}))
}

/// 一覧の1行に出す文。制御文字は端末に渡さない。
pub fn line(text: &str) -> String {
    text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

/// 現行(Python の json.dumps)と同じ、区切りの後に空白の入る1行の JSON。
pub fn one_line(value: &Value) -> String {
    struct Spaced;
    impl Formatter for Spaced {
        fn begin_array_value<W: ?Sized + Write>(&mut self, w: &mut W, first: bool) -> std::io::Result<()> {
            w.write_all(if first { b"" } else { b", " })
        }
        fn begin_object_key<W: ?Sized + Write>(&mut self, w: &mut W, first: bool) -> std::io::Result<()> {
            w.write_all(if first { b"" } else { b", " })
        }
        fn begin_object_value<W: ?Sized + Write>(&mut self, w: &mut W) -> std::io::Result<()> {
            w.write_all(b": ")
        }
    }
    let mut out = vec![];
    // 書き先はメモリで、値は JSON なので、失敗しない
    let _ = value.serialize(&mut Serializer::with_formatter(&mut out, Spaced));
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Paths, Project};
    use crate::external::Provider;
    use crate::store::Send;

    /// 製品で動く親に送ったものが、いつ読まれるか。管理プロセスの起動は求めない。
    #[test]
    fn tells_when_a_product_reads_what_was_sent() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&Paths { state: dir.path().join("state"), config: dir.path().join("config") }).unwrap();
        let project = Project { name: "demo".into(), root: dir.path().into(), subdirs: vec![], default_model: String::new(), description: String::new(), skills: vec![] };
        let id = store.create_parent(&Principal::Human, &project, "m", dir.path(), &[]).unwrap().id;
        let stored = store.send(&Principal::Human, Channel::Cli, &Send { to: id.clone(), key: "k".into(), text: "t".into(), ..Send::default() }).unwrap();
        for (status, state, applies, waiting) in [
            (Session::Idle, "runnable", "next_input", "next_input"),
            (Session::Busy, "running", "next_input", "next_input"),
            (Session::Unknown, "unknown", "next_input", "observe"),
            (Session::Ended, "stopped", "waiting_resume", "resume"),
        ] {
            let external = External {
                agent: id.clone(), provider: Provider::Codex, conversation: None, socket: String::new(), pane: None, pid: None, pid_started: String::new(),
                launching: false, run: None, launched_at: 0, status, exit: None,
            };
            let seen = Seen { status, conversation: None, exit: None, place: None };
            let look = Look { manager: Status { state: "stopped", pid: None, started_at: None }, sessions: HashMap::from([(id.clone(), (external, seen))]), states: HashMap::new() };
            let shown = sent(&store, &stored, &look).unwrap();
            assert_eq!((&shown["status"], &shown["agent_state"]), (&json!("stored"), &json!(state)));
            assert_eq!((&shown["applies"], &shown["waiting_for"]), (&json!(applies), &json!([waiting])));
            assert!(!shown["note"].as_str().unwrap().contains("manager"), "{shown}");
        }
    }
}
