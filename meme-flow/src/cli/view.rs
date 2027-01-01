//! 記録を、CLI の出力の形にする。受付 ID・対象・状態・保留理由・実行 ID は、どの出力でも同じ名前にする。

use std::io::Write;

use serde::Serialize;
use serde_json::ser::{Formatter, Serializer};
use serde_json::{Value, json};

use crate::manager::Status;
use crate::store::{Agent, Event, Request, Sent, Store};
use crate::types::*;

/// 終わった依頼と、実行と、ツールの履歴を出す数。残りの数も出す。
const RECENT: usize = 20;

/// 進むために要ること。manager は管理プロセスの起動、resume は agent resume、run は順番(待てば進む)、reply は返事。
fn waiting_for(state: AgentState, manager: &Status) -> Vec<&'static str> {
    let mut out = vec![];
    match state {
        AgentState::Stopped | AgentState::Failed | AgentState::Unknown => out.push("resume"),
        AgentState::Runnable if manager.running() => out.push("run"),
        AgentState::Runnable | AgentState::Running | AgentState::Idle => {}
    }
    if !manager.running() && state != AgentState::Idle {
        out.push("manager");
    }
    out
}

/// waiting_for を、次にすることの文にする。
pub fn note(agent: &Agent, manager: &Status) -> String {
    let steps: Vec<String> = waiting_for(agent.state, manager)
        .into_iter()
        .filter_map(|what| match what {
            "manager" => Some("the manager is stopped. Start it with: meme-flow manager start".to_string()),
            "resume" => Some(format!("the agent is {}. Resume it with: meme-flow agent resume {}", agent.state, agent.id)),
            _ => None,
        })
        .collect();
    if steps.is_empty() { String::new() } else { format!("Stored and waiting to run: {}", steps.join("; ")) }
}

fn with(base: impl Serialize, more: Value) -> Result<Value> {
    let mut base = serde_json::to_value(base)?;
    if let (Some(base), Value::Object(more)) = (base.as_object_mut(), more) {
        base.extend(more);
    }
    Ok(base)
}

pub fn agent(agent: &Agent, manager: &Status) -> Result<Value> {
    with(agent, json!({"waiting_for": waiting_for(agent.state, manager)}))
}

/// 依頼と、その状態。返事待ちなら、誰の何を待っているか(waiting_on)と、待ちの種類(wait)を付ける。
fn requests(store: &Store, found: &Agent, manager: &Status, list: &[Request]) -> Result<Vec<Value>> {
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
            _ => waiting_for(found.state, manager),
        };
        out.push(with(request, json!({"waiting_for": waiting, "questions": asked, "waiting_on": on, "wait": wait.map(|w| w.state)}))?);
    }
    Ok(out)
}

/// 終わっていない依頼。
pub fn open_requests(store: &Store, found: &Agent, manager: &Status) -> Result<Vec<Value>> {
    let open: Vec<Request> = store.requests(&found.id)?.into_iter().filter(|r| !r.state.finished()).collect();
    requests(store, found, manager, &open)
}

pub fn agent_detail(store: &Store, found: &Agent, manager: &Status) -> Result<Value> {
    let mut all = store.requests(&found.id)?;
    let finished = all.iter().filter(|r| r.state.finished()).count();
    let mut old = finished.saturating_sub(RECENT);
    all.retain(|r| {
        let skip = r.state.finished() && old > 0;
        old -= usize::from(skip);
        !skip
    });
    let more = json!({
        "manager": manager.state,
        "note": if found.state == AgentState::Idle { String::new() } else { note(found, manager) },
        "requests": requests(store, found, manager, &all)?,
        "omitted_requests": finished.saturating_sub(RECENT),
        "questions": store.open_questions(&found.id)?,
        "approvals": store.open_approvals(&found.id)?,
        "runs": store.runs(&found.id, RECENT as i64)?,
        "calls": store.calls(&found.id, RECENT as i64)?,
    });
    with(agent(found, manager)?, more)
}

/// 配送がどこまで進んだか。読んだ位置(ack)とも、依頼の完了とも別。
fn delivery(event: &Event, agent: Option<&Agent>, manager: &Status) -> Value {
    let (Some(d), Some(agent)) = (&event.delivery, agent) else { return json!({}) };
    let status = match d {
        _ if d.handled_at.is_some() => "handled",
        _ if d.received_at.is_some() => "received",
        _ if d.presented_run.is_some() => "presented",
        _ => "stored",
    };
    let mut waiting = if status == "stored" { waiting_for(agent.state, manager) } else { vec![] };
    if status == "stored" && waiting.is_empty() {
        waiting.push("run");
    }
    json!({"status": status, "waiting_for": waiting, "run_id": d.presented_run})
}

/// いま受け取るエージェント。引き継いだ後は、送った時点の宛先(to_agent)と違う。
fn receiver(store: &Store, event: &Event) -> Result<Option<Agent>> {
    event.delivery.as_ref().map(|d| store.agent(&d.agent_id)).transpose()
}

pub fn event(store: &Store, event: &Event, manager: &Status) -> Result<Value> {
    let request = event.request_id.as_deref().map(|id| store.request(id)).transpose()?;
    let moved = event.delivery.as_ref().filter(|d| d.agent_id != d.original_agent).map(|d| &d.agent_id);
    let more = json!({"request_state": request.map(|r| r.state), "transferred_to": moved, "approval": store.approval(&event.id)?});
    with(with(event, delivery(event, receiver(store, event)?.as_ref(), manager))?, more)
}

/// 受け付けた結果。同じキーで送り直したときも、いまの状態を返す。
pub fn sent(store: &Store, sent: &Sent, manager: &Status) -> Result<Value> {
    let event = &sent.event;
    let to = receiver(store, event)?;
    let progress = delivery(event, to.as_ref(), manager);
    let stored = progress["status"] == "stored";
    let base = json!({
        "event_id": event.id, "seq": event.seq, "request_id": event.request_id, "kind": event.kind, "origin": event.origin,
        "to": event.to_agent, "corrects": event.corrects, "reply_to": event.reply_to, "duplicate": sent.duplicate,
        "applies": sent.applies, "agent_state": to.as_ref().map(|a| a.state), "manager": manager.state,
    });
    let text = to.as_ref().filter(|_| stored).map(|a| note(a, manager)).unwrap_or_default();
    with(with(base, progress)?, json!({"note": text}))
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
