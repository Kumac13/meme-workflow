//! イベントと依頼の流れ。送信・返信・訂正・取消・承認と、エージェントが自分の依頼を進める操作。

use rusqlite::{Connection, OptionalExtension, Row, named_params, params};
use serde_json::json;

use super::*;

/// 答えないまま終わろうとした依頼を、差し戻す回数の上限。
const RETURNS: i64 = 2;
pub(super) const OPEN: &str = "('accepted','working','waiting_reply')";
const REUSED: &str = "This request ID was already used with different content";
/// 依頼の連なりが深すぎるときのエラー。本人にも知らせる。
pub(super) const TOO_DEEP: &str = "too_deep";

/// エージェントどうしの頼みごとの上限。
#[derive(Clone, Copy)]
pub(super) struct Caps {
    /// 依頼のために、さらに頼める深さ。超えたら送らない
    depth: usize,
    /// 1つの依頼のために、同じ相手へ送る回数。超えたら本人に知らせるだけで、止めない
    exchanges: usize,
}

impl From<&Limits> for Caps {
    fn from(limits: &Limits) -> Self {
        Caps { depth: limits.depth, exchanges: limits.exchanges }
    }
}

/// 頼む側の依頼。
#[derive(Clone, Copy)]
pub(super) struct Mine<'a> {
    pub request: &'a str,
    pub caps: Caps,
}

/// 1つの依頼のために、あるエージェントへ送った依頼・質問・訂正の数。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Exchange {
    /// いまの担い手。交代していれば、前の担い手へ送ったものも数える
    pub agent_id: String,
    pub count: usize,
}

/// 新しいイベントの中身。to が None のものは、本人(か、元の依頼を出したプログラム)に向けたもの。
#[derive(Clone)]
pub(super) struct Draft<'a> {
    pub from: &'a Principal,
    pub run: Option<&'a str>,
    pub channel: Channel,
    pub to: Option<&'a str>,
    pub about: &'a str,
    pub kind: EventKind,
    pub request: Option<&'a str>,
    pub reply_to: Option<&'a str>,
    pub corrects: Option<&'a str>,
    pub body: &'a str,
    pub key: Option<&'a str>,
    pub digest: &'a str,
    /// meme-flow の知らせの種類
    pub notice: &'a str,
}

impl<'a> Draft<'a> {
    pub fn new(from: &'a Principal, channel: Channel, kind: EventKind, about: &'a str, body: &'a str) -> Self {
        Draft { from, run: None, channel, to: None, about, kind, request: None, reply_to: None, corrects: None, body, key: None, digest: "", notice: "" }
    }
}

/// エージェントに任せる新しい担当。実際に動かす方法は runner が決める。
#[derive(Debug, Clone, Default, Serialize)]
pub struct NewSub {
    pub title: String,
    pub runner: String,
    pub model: String,
    pub cwd: String,
    pub permissions: Vec<String>,
    pub text: String,
    pub tasks: Vec<i64>,
}

/// 実行中のエージェントが、記録の上で行う操作。request は、その操作が属する自分の依頼。開いているのが1つなら省ける。
#[derive(Debug, Clone, Serialize)]
pub enum Op {
    /// 質問する。to が None なら本人(担当なら、任せた親)
    Ask { to: Option<String>, request: Option<String>, step: String, text: String },
    /// 別のエージェントに頼む。corrects は、前に自分が送ったイベント
    Request { to: String, request: Option<String>, text: String, corrects: Option<String>, tasks: Vec<i64> },
    /// 依頼に答えて終わらせる。done が偽なら、できなかったと答える
    Complete { request: String, done: bool, text: String },
    /// 自分の依頼 request を、on が終わるまで止める
    Hold { request: String, on: String },
    /// 自分の質問か、まだ答えの無い承認の求めを取り下げる
    Withdraw { question: String },
    /// 自分が頼んだ依頼を取り消す
    Cancel { request: String, text: String },
    /// 担当を作って任せる
    Delegate { request: Option<String>, sub: NewSub },
    /// ほかのエージェントの一覧
    Agents,
    /// 自分の会話を読み返す。番号が after より後で through までを、offset 文字目から
    Events { after: usize, through: Option<usize>, offset: usize },
}

impl Op {
    /// この操作が属する、自分の依頼。
    fn request(&self) -> Option<&str> {
        match self {
            Op::Ask { request, .. } | Op::Request { request, .. } | Op::Delegate { request, .. } => request.as_deref(),
            _ => None,
        }
    }
}

/// 開いている依頼。
pub(super) struct Work {
    pub id: String,
    pub event: String,
    agent: String,
    state: RequestState,
    returned: i64,
    pub for_request: Option<String>,
    from_agent: Option<String>,
}

impl Store {
    /// 本人かプログラムが、依頼か訂正を送る。保存と実行の予約は、1つのトランザクションで行う。
    pub fn send(&mut self, by: &Principal, channel: Channel, send: &Send) -> Result<Sent> {
        not_agent(by)?;
        let digest = digest(json!([send.to, send.corrects, send.tasks, send.text]).to_string().as_bytes());
        check_text(&send.key, &send.text)?;
        let tx = self.tx()?;
        if let Some(sent) = accepted(&tx, by, &send.key, &digest)? {
            return Ok(sent);
        }
        let draft = Draft { key: Some(&send.key), digest: &digest, ..Draft::new(by, channel, EventKind::Request, "", &send.text) };
        let sent = deliver_request(&tx, draft, &send.to, send.corrects.as_deref(), &send.tasks, None, now_ms())?;
        tx.commit()?;
        Ok(sent)
    }

    /// 本人が、自分に向けたものに返事をする。質問への返事なら、待っていた工程を再開できるようにする。
    /// 質問でないものへの返事は、その依頼の続きになる。承認にはならない。
    pub fn reply(&mut self, by: &Principal, channel: Channel, to_event: &str, key: &str, text: &str) -> Result<Sent> {
        not_agent(by)?;
        let digest = digest(json!(["reply", to_event, text]).to_string().as_bytes());
        check_text(key, text)?;
        let tx = self.tx()?;
        if let Some(sent) = accepted(&tx, by, key, &digest)? {
            return Ok(sent);
        }
        let original = event(&tx, to_event)?;
        if original.to_agent.is_some() {
            return Err(Error::forbidden("Only the agent that received this can reply to it"));
        }
        if *by != Principal::Human {
            return Err(Error::forbidden("Only the user can answer this. Use the TUI, or run this in a terminal"));
        }
        let now = now_ms();
        let agent = resolve(&tx, original.from_agent.as_deref().unwrap_or(&original.about_agent))?;
        let question: Option<(String, String)> =
            tx.query_row("SELECT state,request_id FROM questions WHERE event_id=?", [to_event], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        let (request, fresh, previous) = match question {
            Some((state, _)) if state != "open" => return Err(Error::conflict(format!("This question is already {state}"))),
            Some((_, request)) => (request, false, None),
            None => continues(&tx, original.request_id.as_deref(), &agent)?,
        };
        let draft = Draft {
            to: Some(&agent),
            request: Some(&request),
            reply_to: Some(to_event),
            key: Some(key),
            digest: &digest,
            ..Draft::new(by, channel, EventKind::Reply, &agent, text)
        };
        let id = insert(&tx, &draft, now)?;
        if fresh {
            new_request(&tx, &request, &agent, &id, previous.as_deref(), None, now)?;
        }
        tx.execute("UPDATE questions SET state='answered',answer_event=? WHERE event_id=?", params![id, to_event])?;
        release(&tx, &request, now)?;
        let applies = deliver(&tx, &id, &agent, &agent, true, now)?;
        let event = event(&tx, &id)?;
        tx.commit()?;
        Ok(Sent { event, duplicate: false, applies: Some(applies) })
    }

    /// 本人かプログラムが、依頼を取り消す。その依頼のために頼んだものも取り消す。実行済みの操作は残る。
    pub fn cancel(&mut self, by: &Principal, channel: Channel, request: &str, key: &str, text: &str) -> Result<Sent> {
        not_agent(by)?;
        let digest = digest(json!(["cancel", request, text]).to_string().as_bytes());
        check_text(key, text)?;
        let tx = self.tx()?;
        if let Some(sent) = accepted(&tx, by, key, &digest)? {
            return Ok(sent);
        }
        let work = work(&tx, request)?;
        let origin = event(&tx, &work.event)?;
        if *by != Principal::Human && origin.origin != Origin::Program {
            return Err(Error::forbidden("Only the user or the sender can cancel a request"));
        }
        let draft = Draft { key: Some(key), digest: &digest, ..Draft::new(by, channel, EventKind::Cancel, "", text) };
        let sent = cancel(&tx, draft, &work, true, now_ms())?;
        tx.commit()?;
        Ok(sent)
    }

    /// 本人が、求められた承認に答える。効くのは、求めたときの対象・操作・版・中身に対して1回だけ。
    pub fn approve(&mut self, by: &Principal, channel: Channel, asked: &str, key: &str, granted: bool) -> Result<Sent> {
        if *by != Principal::Human {
            return Err(Error::forbidden("Only the user can approve. Use the TUI, or run this in a terminal"));
        }
        let text = if granted { "Approved" } else { "Refused" };
        let digest = digest(json!(["approve", asked, granted]).to_string().as_bytes());
        check_text(key, text)?;
        let tx = self.tx()?;
        if let Some(sent) = accepted(&tx, by, key, &digest)? {
            return Ok(sent);
        }
        let found: Option<(String, Option<String>, String)> = tx
            .query_row("SELECT agent_id,request_id,state FROM approvals WHERE event_id=?", [asked], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()?;
        let (agent, request, state) = found.ok_or_else(|| Error::not_found("This event does not ask for an approval"))?;
        if state != "requested" {
            return Err(Error::conflict(format!("This approval is already {state}")));
        }
        let now = now_ms();
        let draft = Draft {
            to: Some(&agent),
            request: request.as_deref(),
            reply_to: Some(asked),
            key: Some(key),
            digest: &digest,
            ..Draft::new(by, channel, EventKind::Approval, &agent, text)
        };
        let id = insert(&tx, &draft, now)?;
        tx.execute("UPDATE approvals SET state=?,answer_event=? WHERE event_id=?", params![if granted { "active" } else { "refused" }, id, asked])?;
        if !granted {
            // 断りは、同じ依頼の同じ操作・対象の全体に効く。前に承認して、まだ使っていないものも無効にする
            tx.execute(
                "UPDATE approvals SET state='revoked' WHERE state='active' AND (agent_id,ifnull(request_id,''),action,target)=
                     (SELECT agent_id,ifnull(request_id,''),action,target FROM approvals WHERE event_id=?)",
                [asked],
            )?;
        }
        if let Some(request) = &request {
            release(&tx, request, now)?;
        }
        let applies = deliver(&tx, &id, &agent, &agent, true, now)?;
        let event = event(&tx, &id)?;
        tx.commit()?;
        Ok(Sent { event, duplicate: false, applies: Some(applies) })
    }

    // ---------- 実行中のエージェントの操作 ----------

    /// 記録の上だけで済むツールを行う。前提を変えうる入力が届いていれば、行わずに false を返す。依頼を終わらせる操作では、その依頼についての入力だけを見る。
    /// 開始・本体・結果は1つのトランザクションなので、途中で落ちても、二重にも結果不明にもならない。
    pub fn act(&mut self, claim: &Claim, call: &Call, op: &Op) -> Result<bool> {
        let (now, caps) = (now_ms(), self.caps);
        let mut tx = self.tx()?;
        guard(&tx, claim)?;
        let planned: bool = tx.query_row("SELECT state='planned' FROM tool_calls WHERE seq=?", [call.seq], |r| r.get(0))?;
        if !planned {
            return Ok(true);
        }
        let held = match op {
            Op::Complete { request, .. } => overtaken(&tx, &claim.agent.id, request)?,
            _ => premise_changed(&tx, &claim.agent.id)?,
        };
        if held {
            hold_call(&tx, call)?;
            tx.commit()?;
            return Ok(false);
        }
        let key = format!("call:{}", call.seq);
        let (state, result) = match attempt(&mut tx, claim, op.request(), now, |db| perform(db, claim, &key, op, caps, now)) {
            Ok(text) => (CallState::Succeeded, text),
            // DB の問題は、操作の失敗として記録しない
            Err(e) if e.code == "unavailable" => return Err(e),
            Err(e) => (CallState::Failed, e.message),
        };
        tx.execute("UPDATE tool_calls SET state=?,result=?,started_at=?,ended_at=? WHERE seq=?", params![state, result, now, now, call.seq])?;
        tx.commit()?;
        Ok(true)
    }

    /// ツール呼び出しを通さずに操作する。外部の CLI で動く担当が使う。同じ key の操作は1回だけ行い、再送には前の結果を返す。
    /// 依頼を終わらせる操作は、その依頼についての、読んでいない訂正・返事・結果があれば拒む。
    pub fn act_with_key(&mut self, claim: &Claim, key: &str, op: &Op) -> Result<String> {
        let (now, caps) = (now_ms(), self.caps);
        let mut tx = self.tx()?;
        guard(&tx, claim)?;
        let done = once(&mut tx, claim, key, &json!(op), caps, now, |_| Ok(op.clone()));
        tx.commit()?;
        done.map(|(text, _)| text)
    }

    /// 本人(担当なら、任せた親)に質問する。止まるのは request の、この工程だけ。
    pub fn ask(&mut self, claim: &Claim, request: Option<&str>, step: &str, text: &str) -> Result<Event> {
        let (now, caps) = (now_ms(), self.caps);
        let mut tx = self.tx()?;
        guard(&tx, claim)?;
        let id = match attempt(&mut tx, claim, request, now, |db| ask(db, claim, None, request, step, text, None, caps, now)) {
            Ok(id) => id,
            Err(e) => {
                tx.commit()?;
                return Err(e);
            }
        };
        let event = event(&tx, &id)?;
        tx.commit()?;
        Ok(event)
    }

    /// 途中の様子を残す。担当のものは任せた親に届くが、それだけでは親を起こさない。
    pub fn progress(&mut self, claim: &Claim, text: &str) -> Result<Event> {
        let tx = self.tx()?;
        guard(&tx, claim)?;
        let id = note(&tx, claim, text, now_ms())?;
        let event = event(&tx, &id)?;
        tx.commit()?;
        Ok(event)
    }

    /// 依頼 request のために、どのエージェントへ何回送ったか。
    pub fn exchanges(&self, request: &str) -> Result<Vec<Exchange>> {
        exchanges(&self.db, request)
    }

    /// 言い終えたので、休止に移る。新着の確認と休止への遷移は、1つのトランザクションで行う。
    ///
    /// 開いている依頼が本人の1件だけで、待っているものも無ければ、text をその答えにする。ほかのときは、text を途中の様子として残す。
    /// その依頼についての、まだ読んでいない返事・訂正・結果があれば、text は途中の様子にして、続けて処理する。別の依頼についてのものなら、答えにする。
    /// 答えにしなかったときは、そのことを会話に残す。
    /// 答えていない依頼があれば差し戻し、それでも答えなければ、答えが無かったと送り主に知らせて終わらせる。
    pub fn finish(&mut self, claim: &Claim, text: &str) -> Result<Finish> {
        let now = now_ms();
        let tx = self.tx()?;
        guard(&tx, claim)?;
        let me = claim.agent.id.as_str();
        let more = new_input(&tx, me, "e.kind<>'progress'")?;
        let (mut result, mut noted) = (None, false);
        if !text.trim().is_empty() {
            let open = started(&tx, me)?;
            let single = match open.as_slice() {
                [one] if one.from_agent.is_none() || claim.agent.role == Role::Sub => {
                    (!blocked(&tx, &one.id)? && !overtaken(&tx, me, &one.id)?).then_some(one)
                }
                _ => None,
            };
            result = Some(match single {
                Some(one) => answer(&tx, Some(claim), one, RequestState::Done, text, None, now)?,
                None => {
                    noted = true;
                    note(&tx, claim, text, now)?
                }
            });
        }
        // モデルの側には、答えたつもりの文が残っている
        let tell_noted = |db: &Connection| -> Result<()> {
            let ids = started(db, me)?.into_iter().map(|w| w.id).collect::<Vec<_>>().join(", ");
            if !noted || ids.is_empty() {
                return Ok(());
            }
            let text = format!(
                "[meme-flow] Your last text was kept only as a progress note. It did not answer anything, and these requests are still open: {ids}. If it was an answer, give that answer again in full, taking any new input into account."
            );
            append(db, claim, "user", &[Block::Text { text }], &[], now).map(drop)
        };
        if more {
            tell_noted(&tx)?;
            tx.commit()?;
            return Ok(Finish::MoreInput);
        }
        loop {
            let mut left = vec![];
            for one in started(&tx, me)? {
                if !blocked(&tx, &one.id)? {
                    left.push(one);
                }
            }
            if left.is_empty() {
                break;
            }
            let again: Vec<&Work> = left.iter().filter(|w| w.returned < RETURNS).collect();
            if !again.is_empty() {
                let ids = again.iter().map(|w| w.id.as_str()).collect::<Vec<_>>().join(", ");
                for one in &again {
                    tx.execute("UPDATE requests SET returned=returned+1,state='working' WHERE id=?", [&one.id])?;
                }
                let text = format!(
                    "[meme-flow] These requests are still open: {ids}. For each, answer it with complete_request, ask what you need, or hold it. Plain text does not answer them."
                );
                append(&tx, claim, "user", &[Block::Text { text }], &[], now)?;
                tx.commit()?;
                return Ok(Finish::MoreInput);
            }
            for one in &left {
                answer(&tx, None, one, RequestState::Failed, "The agent stopped without answering this request.", None, now)?;
            }
        }
        // 残っているのは、返事を待っている依頼だけ
        tell_noted(&tx)?;
        tx.execute("UPDATE requests SET state='waiting_reply',updated_at=? WHERE agent_id=? AND state='working'", params![now, me])?;
        tx.execute(
            &format!(
                "UPDATE deliveries SET handled_at=?1,
                     outcome=coalesce((SELECT r.state FROM events e JOIN requests r ON e.request_id=r.id WHERE e.id=deliveries.event_id),'read')
                 WHERE agent_id=?2 AND moved_at IS NULL AND handled_at IS NULL AND presented_run IS NOT NULL
                 AND NOT EXISTS(SELECT 1 FROM events e JOIN requests r ON e.request_id=r.id WHERE e.id=deliveries.event_id AND r.state IN {OPEN})"
            ),
            params![now, me],
        )?;
        tx.execute("UPDATE runs SET state='finished',ended_at=?,result_event=?,partial='' WHERE id=?", params![now, result, claim.run])?;
        set_state(&tx, me, AgentState::Idle, "", now)?;
        tx.commit()?;
        Ok(Finish::Idle)
    }
}

// ---------- 操作の本体。どれも、呼ぶ側のトランザクションの中で動く ----------

/// key の操作を1回だけ行う。再送なら、前の結果と真を返す。content は、同じ内容かを比べるもの。
/// key の照合は、ほかのどの判定よりも先に行う。op を決めるのも、その後。
/// 依頼を終わらせる操作は、その依頼についての、読んでいない訂正・返事・結果があれば拒む。
/// 失敗でも、本人への知らせを残していることがあるので、呼ぶ側は確定する。
pub(super) fn once(tx: &mut Transaction, claim: &Claim, key: &str, content: &Value, caps: Caps, now: i64, op: impl FnOnce(&Connection) -> Result<Op>) -> Result<(String, bool)> {
    if key.trim().is_empty() {
        return Err(Error::invalid("Empty request ID"));
    }
    let (me, digest) = (&claim.agent.id, digest(content.to_string().as_bytes()));
    let done: Option<(String, String)> = tx
        .query_row("SELECT digest,result FROM operations WHERE agent_id=? AND request_key=?", params![me, key], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    match done {
        Some((before, result)) if before == digest => return Ok((result, true)),
        Some(_) => return Err(Error::conflict(REUSED)),
        None => {}
    }
    let op = op(tx)?;
    if let Op::Complete { request, .. } = &op
        && overtaken(tx, me, request)?
    {
        return Err(Error::conflict("Not answered: new input about this request arrived before this answer. Read it and decide again"));
    }
    let text = attempt(tx, claim, op.request(), now, |db| perform(db, claim, key, &op, caps, now))?;
    tx.execute("INSERT INTO operations(agent_id,request_key,digest,result,created_at) VALUES(?,?,?,?,?)", params![me, key, digest, text, now])?;
    Ok((text, false))
}

/// 1つの操作を行う。できなければ、その操作の書き込みだけを戻す。深さの上限を超えたときは、本人に1回だけ知らせる。
fn attempt(tx: &mut Transaction, claim: &Claim, request: Option<&str>, now: i64, work: impl FnOnce(&Connection) -> Result<String>) -> Result<String> {
    let step = tx.savepoint()?;
    let result = work(&step);
    match &result {
        Ok(_) => step.commit()?,
        Err(e) => {
            drop(step);
            if e.code == TOO_DEEP {
                let mine = own_request(tx, &claim.agent.id, request)?;
                tell_too_deep(tx, &claim.agent.id, &mine, e, now)?;
            }
        }
    }
    result
}

fn perform(db: &Connection, claim: &Claim, key: &str, op: &Op, caps: Caps, now: i64) -> Result<String> {
    const SAVED: &str = "It is saved, but that agent is stopped and will not read it until the user resumes it.";
    let from = Principal::Agent { id: claim.agent.id.clone() };
    match op {
        Op::Ask { to, request, step, text } => {
            let id = ask(db, claim, to.as_deref(), request.as_deref(), step, text, Some(key), caps, now)?;
            let when = match event(db, &id)?.delivery {
                Some(d) if applies(db, &d.agent_id, exists(db, &d.agent_id)?)? == Applies::WaitingResume => SAVED,
                _ => "The answer arrives later as an event.",
            };
            Ok(format!("Asked (event {id}). {when} Hold only the step that needs it."))
        }
        Op::Request { to, request, text, corrects, tasks } => {
            check_text(key, text)?;
            let to = resolve(db, to)?;
            reachable(db, &claim.agent, &to)?;
            let mine = match own_request(db, &claim.agent.id, request.as_deref()) {
                Ok(id) => Some(id),
                // 製品の画面で本人に頼まれた仕事には、記録の依頼が無い
                Err(e) if e.code == "not_found" && request.is_none() && claim.agent.role != Role::Sub && claim.agent.runner != NATIVE => None,
                Err(e) => return Err(e),
            };
            let draft = Draft { run: Some(&claim.run), key: Some(key), ..Draft::new(&from, Channel::Runtime, EventKind::Request, "", text) };
            let sent = deliver_request(db, draft, &to, corrects.as_deref(), tasks, mine.as_deref().map(|request| Mine { request, caps }), now)?;
            let when = if sent.applies == Some(Applies::WaitingResume) { SAVED } else { "The answer arrives later as an event." };
            Ok(format!("Sent (event {}, request {}). {when}", sent.event.id, sent.event.request_id.unwrap_or_default()))
        }
        Op::Complete { request, done, text } => {
            check_text(key, text)?;
            let one = work(db, request)?;
            if one.agent != claim.agent.id {
                return Err(Error::forbidden("This request belongs to another agent"));
            }
            if *done && waiting_for_others(db, &one.id)? {
                return Err(Error::conflict("This request still waits for a question, an approval or another request. Wait for it, or withdraw or cancel it first"));
            }
            let id = answer(db, Some(claim), &one, if *done { RequestState::Done } else { RequestState::Failed }, text, Some(key), now)?;
            Ok(format!("Answered (event {id})"))
        }
        Op::Hold { request, on } => {
            let one = own_request(db, &claim.agent.id, Some(request))?;
            let other = work(db, on)?;
            if one == other.id {
                return Err(Error::invalid("A request cannot wait for itself"));
            }
            db.execute("UPDATE requests SET waits_on=?,state='waiting_reply',updated_at=? WHERE id=?", params![other.id, now, one])?;
            Ok(format!("Request {one} waits until request {on} ends"))
        }
        Op::Withdraw { question } => {
            let request: Option<String> = db
                .query_row("SELECT request_id FROM questions WHERE event_id=? AND asker=? AND state='open'", params![question, claim.agent.id], |r| r.get(0))
                .optional()?;
            if request.is_none() {
                let approval: Option<Option<String>> = db
                    .query_row(
                        "UPDATE approvals SET state='revoked' WHERE event_id=? AND agent_id=? AND state='requested' RETURNING request_id",
                        params![question, claim.agent.id],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(request) = approval {
                    if let Some(request) = request {
                        release(db, &request, now)?;
                    }
                    return Ok("Withdrawn. The operation is not approved.".into());
                }
            }
            let request = request.ok_or_else(|| Error::not_found("No open question or approval of yours with this event ID"))?;
            let asked = event(db, question)?;
            db.execute("UPDATE questions SET state='cancelled' WHERE event_id=?", [question])?;
            // 答える側がエージェントなら、その依頼も取り消す
            if let (Some(_), Some(theirs)) = (&asked.to_agent, &asked.request_id)
                && let Ok(theirs) = work(db, theirs)
            {
                let draft = Draft { run: Some(&claim.run), ..Draft::new(&from, Channel::Runtime, EventKind::Cancel, "", "The question was withdrawn.") };
                cancel(db, draft, &theirs, false, now)?;
            }
            release(db, &request, now)?;
            Ok("Withdrawn".into())
        }
        Op::Cancel { request, text } => {
            check_text(key, text)?;
            let theirs = work(db, request)?;
            let asked_by_me = match &theirs.from_agent {
                Some(agent) => resolve(db, agent)? == claim.agent.id,
                None => false,
            };
            if !asked_by_me {
                return Err(Error::forbidden("Only the sender can cancel a request"));
            }
            let draft = Draft { run: Some(&claim.run), key: Some(key), ..Draft::new(&from, Channel::Runtime, EventKind::Cancel, "", text) };
            cancel(db, draft, &theirs, false, now)?;
            Ok("Cancelled. What was already done stays done.".into())
        }
        Op::Delegate { request, sub } => delegate(db, claim, key, request.as_deref(), sub, caps, now),
        Op::Agents => {
            let mut query = db.prepare(&format!("{AGENT} WHERE a.transferred_to IS NULL AND (a.role<>'sub' OR a.owner_id=?1) AND a.id<>?1 ORDER BY a.rowid"))?;
            let rows: Vec<Agent> = query.query_map([&claim.agent.id], agent_row)?.collect::<rusqlite::Result<_>>()?;
            let list: Vec<Value> =
                rows.iter().map(|a| json!({"id": a.id, "role": a.role, "project": a.project, "title": a.title, "state": a.state})).collect();
            Ok(Value::Array(list).to_string())
        }
        Op::Events { after, through, offset } => reread(db, &claim.agent.id, *after, *through, *offset),
    }
}

/// 依頼か訂正を届ける。mine は、頼んだ側の依頼。draft の to と about と kind は、ここで決める。
pub(super) fn deliver_request(db: &Connection, draft: Draft, to: &str, corrects: Option<&str>, tasks: &[i64], mine: Option<Mine>, now: i64) -> Result<Sent> {
    if tasks.iter().any(|t| *t < 1) {
        return Err(Error::invalid("Expected positive task numbers"));
    }
    exists(db, to)?;
    let agent = resolve(db, to)?;
    let previous = match corrects {
        None => None,
        Some(id) => {
            let original = event(db, id)?;
            // 終わった依頼の配送は、交代しても元の親に残る
            let holder = original.delivery.as_ref().map(|d| resolve(db, &d.agent_id)).transpose()?;
            if holder.as_deref() != Some(agent.as_str()) {
                return Err(Error::invalid("Correction must refer to an event sent to the same agent"));
            }
            let sender = match &original.from_agent {
                Some(sender) => Some(resolve(db, sender)?),
                None => None,
            };
            if draft.from.origin() != original.origin || sender.as_deref() != agent_id(draft.from) {
                return Err(Error::forbidden("Only the sender can correct an event"));
            }
            original.request_id
        }
    };
    // 訂正は、元の依頼に結ぶ。元の依頼が終わっていれば、それに続く新しい依頼にする
    let (request, fresh, previous) = continues(db, previous.as_deref(), &agent)?;
    let kind = if corrects.is_some() { EventKind::Correction } else { draft.kind };
    let draft = Draft { to: Some(to), about: &agent, kind, request: Some(&request), corrects, ..draft };
    let id = insert(db, &draft, now)?;
    if fresh {
        new_request(db, &request, &agent, &id, previous.as_deref(), mine, now)?;
    } else if corrects.is_some() {
        // 訂正前の依頼を前提とした承認は、まだ使っていないものも、答えを待っているものも取り消す。
        revoke_approvals(db, &request)?;
        release(db, &request, now)?;
    }
    for task in tasks {
        db.execute("INSERT OR IGNORE INTO event_tasks VALUES(?,?)", params![id, task])?;
    }
    db.execute("UPDATE agents SET title=? WHERE id=? AND title=''", params![headline(draft.body), agent])?;
    // 失敗した担当は、任せた親が続きを頼めば動く。前の依頼は失敗として返してあり、本人の再開を待つものは残っていない。
    // 手動で止めた担当は、保存だけする
    let owner: Option<String> = db.query_row("SELECT owner_id FROM agents WHERE id=? AND state='failed'", [&agent], |r| r.get(0)).optional()?.flatten();
    if owner.is_some() && owner.as_deref() == agent_id(draft.from) {
        db.execute("UPDATE agents SET retry_at=0 WHERE id=?", [&agent])?;
        set_state(db, &agent, AgentState::Idle, "", now)?;
    }
    let applies = deliver(db, &id, &agent, to, true, now)?;
    if kind == EventKind::Correction && !fresh {
        worker::forward_correction(db, &request, &id, &draft, now)?;
    }
    if let (Some(mine), Some(me)) = (&mine, agent_id(draft.from)) {
        watch_exchanges(db, me, mine, &agent, now)?;
    }
    Ok(Sent { event: event(db, &id)?, duplicate: false, applies: Some(applies) })
}

/// previous の続きを入れる依頼の (ID, 新しく作るか, 前の依頼)。previous が agent の開いている依頼なら、それ自身。
fn continues(db: &Connection, previous: Option<&str>, agent: &str) -> Result<(String, bool, Option<String>)> {
    let found: Option<(RequestState, String)> = match previous {
        Some(id) => db.query_row("SELECT state,agent_id FROM requests WHERE id=?", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?,
        None => None,
    };
    Ok(match (found, previous) {
        (Some((state, owner)), Some(id)) if !state.finished() && owner == agent => (id.to_string(), false, None),
        (found, previous) => (new_id(), true, found.and(previous).map(String::from)),
    })
}

pub(super) fn new_request(db: &Connection, id: &str, agent: &str, event: &str, parent: Option<&str>, mine: Option<Mine>, now: i64) -> Result<()> {
    if let Some(mine) = &mine {
        check_depth(db, mine, Some(event))?;
    }
    db.execute(
        "INSERT INTO requests(id,agent_id,event_id,parent_id,for_request,state,created_at,updated_at) VALUES(?,?,?,?,?,'accepted',?,?)",
        params![id, agent, event, parent, mine.map(|m| m.request), now, now],
    )?;
    Ok(())
}

/// mine のためにさらに頼んでよい深さか。event は、頼むイベント。まだ書いていなければ None。
/// 担当から任せた親への質問は、任された仕事の続きなので、深さに数えない。
fn check_depth(db: &Connection, mine: &Mine, event: Option<&str>) -> Result<()> {
    const FROM_SUB: &str = "(e.kind='question' AND (SELECT role FROM agents WHERE id=e.from_agent)='sub')";
    let (depth, counted): (i64, bool) = db.query_row(
        &format!(
            "WITH RECURSIVE up(id) AS (SELECT ?1 UNION SELECT r.for_request FROM requests r JOIN up ON r.id=up.id WHERE r.for_request IS NOT NULL)
             SELECT (SELECT count(*) FROM up JOIN requests r ON r.id=up.id JOIN events e ON r.event_id=e.id WHERE NOT {FROM_SUB}),
                 coalesce((SELECT NOT {FROM_SUB} FROM events e WHERE e.id=?2),1)"
        ),
        params![mine.request, event],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if counted && depth as usize > mine.caps.depth {
        let text = format!(
            "Not sent: requests made for other requests are already {} deep (limits.depth in config.json). Answer request {} with what you have, or say what is missing.",
            mine.caps.depth, mine.request
        );
        return Err(Error::new(TOO_DEEP, text));
    }
    Ok(())
}

/// mine のためにさらに頼むと深すぎるなら、本人に1回だけ知らせて、そのエラーを返す。ほかのものを書く前に呼ぶ。
pub(super) fn refuse_deep(db: &Connection, agent: &str, mine: &Mine, now: i64) -> Result<Option<Error>> {
    match check_depth(db, mine, None) {
        Ok(()) => Ok(None),
        Err(e) if e.code == TOO_DEEP => tell_too_deep(db, agent, mine.request, &e, now).map(|()| Some(e)),
        Err(e) => Err(e),
    }
}

fn tell_too_deep(db: &Connection, agent: &str, mine: &str, e: &Error, now: i64) -> Result<()> {
    let key = format!("too_deep:{mine}");
    if accepted(db, &Principal::Program, &key, "")?.is_none() {
        let draft = Draft::new(&Principal::Program, Channel::Manager, EventKind::Monitor, agent, &e.message);
        insert(db, &Draft { request: Some(mine), key: Some(&key), ..draft }, now)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn ask(db: &Connection, claim: &Claim, to: Option<&str>, request: Option<&str>, step: &str, text: &str, key: Option<&str>, caps: Caps, now: i64) -> Result<String> {
    if text.trim().is_empty() || step.trim().is_empty() {
        return Err(Error::invalid("Give both the question and the step that needs the answer"));
    }
    let me = &claim.agent;
    let mine = own_request(db, &me.id, request)?;
    let from = Principal::Agent { id: me.id.clone() };
    // 実行を始めた後に、任せた親が交代していることがある
    let to = match to.map(String::from).or(owner(db, &me.id)?) {
        Some(to) => Some(resolve(db, &to)?),
        None => None,
    };
    let theirs = new_id();
    let draft = Draft {
        run: Some(&claim.run),
        to: to.as_deref(),
        request: Some(if to.is_some() { &theirs } else { &mine }),
        key,
        ..Draft::new(&from, Channel::Runtime, EventKind::Question, to.as_deref().unwrap_or(&me.id), text)
    };
    if let Some(to) = &to {
        reachable(db, me, to)?;
    }
    let id = insert(db, &draft, now)?;
    if let Some(to) = &to {
        let mine = Mine { request: &mine, caps };
        new_request(db, &theirs, to, &id, None, Some(mine), now)?;
        deliver(db, &id, to, to, true, now)?;
        watch_exchanges(db, &me.id, &mine, to, now)?;
    }
    db.execute("INSERT INTO questions(event_id,request_id,asker,answerer,step,state) VALUES(?,?,?,?,?,'open')", params![id, mine, me.id, to, step])?;
    db.execute("UPDATE requests SET state='waiting_reply',updated_at=? WHERE id=?", params![now, mine])?;
    Ok(id)
}

fn delegate(db: &Connection, claim: &Claim, key: &str, request: Option<&str>, sub: &NewSub, caps: Caps, now: i64) -> Result<String> {
    let me = &claim.agent;
    if me.role != Role::Parent {
        return Err(Error::forbidden("Only a parent can delegate to a sub"));
    }
    check_text(key, &sub.text)?;
    if sub.runner.is_empty() || sub.runner == NATIVE {
        return Err(Error::invalid("A sub needs a runner other than native"));
    }
    if let Some(extra) = sub.permissions.iter().find(|p| !me.permissions.contains(p)) {
        return Err(Error::forbidden(format!("This agent does not have the {extra} permission, so it cannot give it")));
    }
    let mine = own_request(db, &me.id, request)?;
    let from = Principal::Agent { id: me.id.clone() };
    let id = new_id();
    db.execute(
        "INSERT INTO agents(id,project_id,role,owner_id,title,runner,model,cwd,permissions,state,state_since,created_at)
         VALUES(?,?,'sub',?,?,?,?,?,?,'idle',?,?)",
        params![id, me.project_id, me.id, sub.title, sub.runner, sub.model, sub.cwd, json!(sub.permissions).to_string(), now, now],
    )?;
    let draft = Draft { run: Some(&claim.run), key: Some(key), ..Draft::new(&from, Channel::Runtime, EventKind::Request, "", &sub.text) };
    let sent = deliver_request(db, draft, &id, None, &sub.tasks, Some(Mine { request: &mine, caps }), now)?;
    Ok(format!("Delegated to sub {} (request {}). The result arrives later as an event.", sent.event.to_agent.unwrap_or_default(), sent.event.request_id.unwrap_or_default()))
}

/// 依頼を終わらせ、頼んだ相手に結果を返す。claim が無いものは、エージェントではなく meme-flow が書く。
fn answer(db: &Connection, claim: Option<&Claim>, one: &Work, state: RequestState, text: &str, key: Option<&str>, now: i64) -> Result<String> {
    let sub = role(db, &one.agent)? == Role::Sub;
    let kind = match (state, sub) {
        (RequestState::Done, true) => EventKind::Completed,
        (RequestState::Done, false) => EventKind::Reply,
        _ => EventKind::Failed,
    };
    let to = match &one.from_agent {
        Some(agent) => Some(resolve(db, agent)?),
        None => None,
    };
    let from = if claim.is_some() { Principal::Agent { id: one.agent.clone() } } else { Principal::Program };
    let draft = Draft {
        run: claim.map(|c| c.run.as_str()),
        to: to.as_deref(),
        request: if to.is_some() { one.for_request.as_deref() } else { Some(&one.id) },
        reply_to: Some(&one.event),
        key,
        ..Draft::new(&from, if claim.is_some() { Channel::Runtime } else { Channel::Manager }, kind, to.as_deref().unwrap_or(&one.agent), text)
    };
    let id = insert(db, &draft, now)?;
    db.execute("UPDATE questions SET state='answered',answer_event=? WHERE event_id=? AND state='open'", params![id, one.event])?;
    close(db, one, state, Some(&id), now)?;
    if let Some(to) = &to {
        deliver(db, &id, to, to, true, now)?;
    }
    Ok(id)
}

/// 依頼を取り消し、引き受けたエージェントに知らせる。頼んだエージェントが別にいれば、tell のときはそちらにも知らせる。
pub(super) fn cancel(db: &Connection, draft: Draft, one: &Work, tell: bool, now: i64) -> Result<Sent> {
    let id = insert(db, &Draft { to: Some(&one.agent), about: &one.agent, request: Some(&one.id), ..draft }, now)?;
    db.execute("UPDATE questions SET state='cancelled' WHERE event_id=? AND state='open'", [&one.event])?;
    close(db, one, RequestState::Cancelled, Some(&id), now)?;
    worker::stop_cancelled(db, &one.id)?;
    let applies = deliver(db, &id, &one.agent, &one.agent, true, now)?;
    if let (true, Some(asker)) = (tell, &one.from_agent) {
        let asker = resolve(db, asker)?;
        let text = format!("The request you sent (event {}) was cancelled: {}", one.event, draft.body);
        let notice = Draft {
            to: Some(&asker),
            request: one.for_request.as_deref(),
            reply_to: Some(&one.event),
            ..Draft::new(&Principal::Program, Channel::Manager, EventKind::Failed, &asker, &text)
        };
        let notice = insert(db, &notice, now)?;
        deliver(db, &notice, &asker, &asker, true, now)?;
    }
    Ok(Sent { event: event(db, &id)?, duplicate: false, applies: Some(applies) })
}

/// 依頼を終わった状態にする。この依頼のための質問・承認・下請けも閉じ、これを待っていた依頼を動けるようにする。
pub(super) fn close(db: &Connection, one: &Work, state: RequestState, result: Option<&str>, now: i64) -> Result<()> {
    db.execute("UPDATE requests SET state=?,result_event=?,updated_at=? WHERE id=?", params![state, result, now, one.id])?;
    revoke_approvals(db, &one.id)?;
    let children = ids(db, &format!("SELECT id FROM requests WHERE for_request=? AND state IN {OPEN}"), &one.id)?;
    for child in children {
        let text = "The request this was for has ended.";
        let child = work(db, &child)?;
        // 外部の CLI の担当は、取り消されたとき以外は止めない。結果は、後から親に届く
        if state != RequestState::Cancelled && worker::external(db, &child.agent)? {
            continue;
        }
        cancel(db, Draft::new(&Principal::Program, Channel::Manager, EventKind::Cancel, "", text), &child, false, now)?;
    }
    db.execute("UPDATE questions SET state='cancelled' WHERE request_id=? AND state='open'", [&one.id])?;
    for waiter in ids(db, &format!("SELECT id FROM requests WHERE waits_on=? AND state IN {OPEN}"), &one.id)? {
        release(db, &waiter, now)?;
        let waiter = work(db, &waiter)?;
        // 同じエージェントでも、ほかから取り消されたことは知らない
        if waiter.agent != one.agent || state == RequestState::Cancelled {
            let text = format!("Request {}, which your request waited for, has ended ({state}).", one.id);
            let draft = Draft { to: Some(&waiter.agent), request: Some(&waiter.id), ..Draft::new(&Principal::Program, Channel::Manager, EventKind::Monitor, &waiter.agent, &text) };
            let id = insert(db, &draft, now)?;
            deliver(db, &id, &waiter.agent, &waiter.agent, true, now)?;
        }
    }
    if let Some(mine) = &one.for_request {
        release(db, mine, now)?;
    }
    Ok(())
}

/// 途中の様子。本人に見える。担当のものは、任せた親に届ける。
fn note(db: &Connection, claim: &Claim, text: &str, now: i64) -> Result<String> {
    let me = &claim.agent;
    let from = Principal::Agent { id: me.id.clone() };
    let owner = owner(db, &me.id)?;
    let draft = Draft { run: Some(&claim.run), to: owner.as_deref(), ..Draft::new(&from, Channel::Runtime, EventKind::Progress, &me.id, text) };
    let id = insert(db, &draft, now)?;
    if let Some(owner) = &owner {
        deliver(db, &id, owner, owner, false, now)?;
    }
    Ok(id)
}

// ---------- 依頼の照会 ----------

fn work_row(r: &Row) -> rusqlite::Result<Work> {
    Ok(Work { id: r.get(0)?, event: r.get(1)?, agent: r.get(2)?, state: r.get(3)?, returned: r.get(4)?, for_request: r.get(5)?, from_agent: r.get(6)? })
}

const WORK: &str = "SELECT r.id,r.event_id,r.agent_id,r.state,r.returned,r.for_request,e.from_agent FROM requests r JOIN events e ON r.event_id=e.id";

/// 開いている依頼。
pub(super) fn work(db: &Connection, id: &str) -> Result<Work> {
    let found = db.query_row(&format!("{WORK} WHERE r.id=?"), [id], work_row).optional()?.ok_or_else(|| Error::not_found("Unknown request"))?;
    if found.state.finished() {
        return Err(Error::conflict(format!("This request is already {}", found.state)));
    }
    Ok(found)
}

/// エージェントが読んだことのある、開いている依頼。
fn started(db: &Connection, agent: &str) -> Result<Vec<Work>> {
    let mut query = db.prepare(&format!("{WORK} WHERE r.agent_id=? AND r.state IN ('working','waiting_reply') ORDER BY e.seq"))?;
    Ok(query.query_map([agent], work_row)?.collect::<rusqlite::Result<_>>()?)
}

/// 操作が属する、自分の開いている依頼。2つ以上あるのに省かれていれば、どれかを決めない。
pub(super) fn own_request(db: &Connection, agent: &str, asked: Option<&str>) -> Result<String> {
    let open = started(db, agent)?;
    match (asked, open.as_slice()) {
        (Some(id), _) => open.iter().find(|w| w.id == id).map(|w| w.id.clone()).ok_or_else(|| Error::not_found("You have no open request with this ID")),
        (None, [one]) => Ok(one.id.clone()),
        (None, []) => Err(Error::not_found("You have no open request")),
        (None, _) => {
            let ids = open.iter().map(|w| w.id.as_str()).collect::<Vec<_>>().join(", ");
            Err(Error::invalid(format!("You have more than one open request. Give request_id: {ids}")))
        }
    }
}

/// この依頼の承認待ちと、まだ使っていない承認を取り消す。
fn revoke_approvals(db: &Connection, request: &str) -> Result<()> {
    db.execute("UPDATE approvals SET state='revoked' WHERE request_id=? AND state IN ('requested','active')", [request])?;
    Ok(())
}

/// ほかの人の返事か、下請けか、承認を待っているか。
fn waiting_for_others(db: &Connection, request: &str) -> Result<bool> {
    Ok(db.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM questions WHERE request_id=?1 AND state='open')
                 OR EXISTS(SELECT 1 FROM requests WHERE for_request=?1 AND state IN {OPEN})
                 OR EXISTS(SELECT 1 FROM approvals WHERE request_id=?1 AND state='requested')"
        ),
        [request],
        |r| r.get(0),
    )?)
}

/// 待っているものがあり、いまは進められないか。
pub(super) fn blocked(db: &Connection, request: &str) -> Result<bool> {
    let held: bool = db.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM requests r JOIN requests w ON r.waits_on=w.id WHERE r.id=? AND w.state IN {OPEN})"),
        [request],
        |r| r.get(0),
    )?;
    Ok(held || waiting_for_others(db, request)?)
}

/// 待つものが無くなっていれば、処理中に戻す。
pub(super) fn release(db: &Connection, request: &str, now: i64) -> Result<()> {
    if !blocked(db, request)? {
        db.execute("UPDATE requests SET state='working',returned=0,waits_on=NULL,updated_at=? WHERE id=? AND state='waiting_reply'", params![now, request])?;
    }
    Ok(())
}

/// 話してよい相手か。担当は、任せた親とだけ話す。
pub(super) fn reachable(db: &Connection, me: &Agent, to: &str) -> Result<()> {
    if to == me.id {
        return Err(Error::invalid("An agent cannot send to itself"));
    }
    let owned = role(db, to)? == Role::Sub && owner(db, to)?.as_deref() != Some(&me.id);
    if owned || (me.role == Role::Sub && owner(db, &me.id)?.as_deref() != Some(to)) {
        return Err(Error::forbidden("A sub only talks to the parent that owns it"));
    }
    Ok(())
}

/// 担当なら、いま任せている親。
fn owner(db: &Connection, agent: &str) -> Result<Option<String>> {
    Ok(db.query_row("SELECT owner_id FROM agents WHERE id=?", [agent], |r| r.get(0))?)
}

fn role(db: &Connection, agent: &str) -> Result<Role> {
    Ok(db.query_row("SELECT role FROM agents WHERE id=?", [agent], |r| r.get(0))?)
}

pub(super) fn ids(db: &Connection, sql: &str, param: &str) -> Result<Vec<String>> {
    let mut query = db.prepare(sql)?;
    Ok(query.query_map([param], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?)
}

// ---------- イベントと配送 ----------

/// 交代していれば、いまの担い手。
pub(super) fn resolve(db: &Connection, agent: &str) -> Result<String> {
    let mut id = agent.to_string();
    while let Some(next) = db
        .query_row("SELECT transferred_to FROM agents WHERE id=?", [&id], |r| r.get::<_, Option<String>>(0))
        .optional()?
        .ok_or_else(|| Error::not_found("Unknown agent"))?
    {
        id = next;
    }
    Ok(id)
}

/// まだ入力に入れていない、条件に合うものがあるか。
pub(super) fn new_input(db: &Connection, agent: &str, condition: &str) -> Result<bool> {
    Ok(db.query_row(
        &format!(
            "SELECT EXISTS(SELECT 1 FROM deliveries d JOIN events e ON d.event_id=e.id
             WHERE d.agent_id=? AND d.presented_run IS NULL AND d.moved_at IS NULL AND ({condition}))"
        ),
        [agent],
        |r| r.get(0),
    )?)
}

/// 依頼 request に答える前に読むべきものが、まだ読まれずに届いているか。
/// 頼んだ先の結果・質問への答え・承認・訂正は、待っている側の依頼に結んである。新しい依頼と質問は別の件なので、答えを変えない。
/// どの依頼のものか分からなければ、読むまで答えない。
fn overtaken(db: &Connection, agent: &str, request: &str) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM deliveries d JOIN events e ON d.event_id=e.id
         WHERE d.agent_id=? AND d.presented_run IS NULL AND d.moved_at IS NULL
         AND e.kind NOT IN ('progress','request','question') AND (e.request_id IS NULL OR e.request_id=?))",
        [agent, request],
        |r| r.get(0),
    )?)
}

/// 依頼 request のために送った依頼・質問・訂正を、相手ごとに数える。
fn exchanges(db: &Connection, request: &str) -> Result<Vec<Exchange>> {
    let mut query = db.prepare(
        "SELECT r.agent_id,count(*) FROM events e JOIN requests r ON e.request_id=r.id
         WHERE r.for_request=? AND e.origin='agent' AND e.kind IN ('request','question','correction') GROUP BY r.agent_id ORDER BY min(e.seq)",
    )?;
    let rows: Vec<(String, i64)> = query.query_map([request], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    let mut out: Vec<Exchange> = vec![];
    for (agent, count) in rows {
        let (agent_id, count) = (resolve(db, &agent)?, count as usize);
        match out.iter_mut().find(|x| x.agent_id == agent_id) {
            Some(same) => same.count += count,
            None => out.push(Exchange { agent_id, count }),
        }
    }
    Ok(out)
}

/// 1つの依頼のために同じ相手へ送りすぎていれば、本人に1回知らせる。止めはしない。
fn watch_exchanges(db: &Connection, me: &str, mine: &Mine, to: &str, now: i64) -> Result<()> {
    let count = exchanges(db, mine.request)?.into_iter().find(|x| x.agent_id == to).map_or(0, |x| x.count);
    if count <= mine.caps.exchanges {
        return Ok(());
    }
    // 相手が交代していても、知らせるのは1回
    let prefix = format!("exchanges:{}:", mine.request);
    let told: bool = db.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM events WHERE sender=?2 AND request_key IN (SELECT ?3||id FROM {LINE}))"),
        params![to, Principal::Program.key(), prefix],
        |r| r.get(0),
    )?;
    if told {
        return Ok(());
    }
    let key = format!("{prefix}{to}");
    let text = format!(
        "Agent {me} has sent {count} requests, questions or corrections to agent {to} for request {} (limits.exchanges in config.json is {}). Nothing was stopped. Cancel the request or correct it if they are going in circles.",
        mine.request, mine.caps.exchanges
    );
    let draft = Draft { request: Some(mine.request), key: Some(&key), ..Draft::new(&Principal::Program, Channel::Manager, EventKind::Monitor, me, &text) };
    insert(db, &draft, now).map(drop)
}

/// 実行していない操作の前提を変えうるものが届いているか。
pub(super) fn premise_changed(db: &Connection, agent: &str) -> Result<bool> {
    new_input(db, agent, "e.kind IN ('correction','reply','completed','failed','cancel','approval') OR (e.kind='request' AND e.origin='human')")
}

/// 同じ送り手・同じキーで受け付けたもの。内容が違えば競合。
pub(super) fn accepted(db: &Connection, by: &Principal, key: &str, digest: &str) -> Result<Option<Sent>> {
    let found: Option<(String, String)> = db
        .query_row("SELECT id,digest FROM events WHERE sender=? AND request_key=?", params![by.key(), key], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    match found {
        None => Ok(None),
        Some((id, before)) if before == digest => {
            let event = event(db, &id)?;
            // もう入力に入れたものは、これから届くとは言わない
            let applies = match event.delivery.as_ref().filter(|d| d.presented_run.is_none() && d.presented_at.is_none()) {
                Some(d) => Some(applies(db, &d.agent_id, exists(db, &d.agent_id)?)?),
                None => None,
            };
            Ok(Some(Sent { event, duplicate: true, applies }))
        }
        Some(_) => Err(Error::conflict(REUSED)),
    }
}

pub(super) fn insert(db: &Connection, d: &Draft, now: i64) -> Result<String> {
    let id = new_id();
    db.execute(
        "INSERT INTO events(id,sender,origin,channel,from_agent,from_run,to_agent,about_agent,kind,request_id,reply_to,corrects,body,request_key,digest,notice,created_at)
         VALUES(:id,:sender,:origin,:channel,:from,:run,:to,:about,:kind,:request,:reply,:corrects,:body,:key,:digest,:notice,:now)",
        named_params! {
            ":id": id, ":sender": d.from.key(), ":origin": d.from.origin(), ":channel": d.channel, ":from": agent_id(d.from), ":run": d.run,
            ":to": d.to, ":about": d.about, ":kind": d.kind, ":request": d.request, ":reply": d.reply_to, ":corrects": d.corrects,
            ":body": d.body, ":key": d.key, ":digest": d.digest, ":notice": d.notice, ":now": now,
        },
    )?;
    Ok(id)
}

pub(super) fn applies(db: &Connection, agent: &str, state: AgentState) -> Result<Applies> {
    Ok(match state {
        // 外部の CLI の担当には、動いている途中で渡す方法が無い
        AgentState::Running if worker::external(db, agent)? => Applies::NextInput,
        AgentState::Running => Applies::CurrentRun,
        AgentState::Idle | AgentState::Runnable => Applies::NextInput,
        AgentState::Stopped | AgentState::Failed | AgentState::Unknown => Applies::WaitingResume,
    })
}

/// 宛先に届け、wake なら、動けるエージェントの実行を予約する。止めてあるものは、保存だけする。
pub(super) fn deliver(db: &Connection, event: &str, agent: &str, original: &str, wake: bool, now: i64) -> Result<Applies> {
    let state = exists(db, agent)?;
    let applies = applies(db, agent, state)?;
    let scheduled = (wake && applies != Applies::WaitingResume).then_some(now);
    db.execute("INSERT INTO deliveries(event_id,agent_id,original_agent,stored_at,scheduled_at) VALUES(?,?,?,?,?)", params![event, agent, original, now, scheduled])?;
    if wake && state == AgentState::Idle {
        set_state(db, agent, AgentState::Runnable, "", now)?;
    }
    Ok(applies)
}

/// 依頼の最初の意味のある行。一覧の題にする。
fn headline(text: &str) -> String {
    let line = text.lines().map(|l| l.trim().trim_start_matches('#').trim()).find(|l| !l.is_empty()).unwrap_or_default();
    line.chars().take(80).collect()
}

/// 止まるか失敗するエージェントに頼んで待っているエージェントに、そのことを知らせる。依頼は開いたまま残す。
/// 止まる前に呼ぶ。もう止まっていれば、その停止は知らせてある。
pub(super) fn tell_halted(db: &Connection, agent: &str, why: &str, now: i64) -> Result<()> {
    if matches!(exists(db, agent)?, AgentState::Stopped | AgentState::Failed) {
        return Ok(());
    }
    let open = ids(db, &format!("SELECT id FROM requests WHERE agent_id=? AND state IN {OPEN} ORDER BY rowid"), agent)?;
    tell_askers(db, agent, &open, why, now)
}

/// 止まっているエージェントが受け持つ依頼 requests を、頼んで待っているエージェントに知らせる。
/// 外部の CLI の担当がいま進めている依頼は、その試行の終わりが親に伝わるので、ここでは知らせない。
pub(super) fn tell_askers(db: &Connection, agent: &str, requests: &[String], why: &str, now: i64) -> Result<()> {
    let kind = halted(agent);
    for id in requests {
        let (one, active) = (work(db, id)?, worker::in_progress(db, id)?);
        let Some(asker) = one.from_agent.as_ref().filter(|_| !active) else { continue };
        let asker = resolve(db, asker)?;
        if asker == agent {
            continue;
        }
        let text = format!(
            "Agent {agent} is not running, and request {} (event {}) that you sent to it stays open. {why}. It goes on when the user resumes that agent. Wait for it, or withdraw the question or cancel the request and go on without it.",
            one.id, one.event
        );
        let draft = Draft {
            to: Some(&asker),
            request: one.for_request.as_deref(),
            notice: &kind,
            ..Draft::new(&Principal::Program, Channel::Manager, EventKind::Monitor, &asker, &text)
        };
        let notice = insert(db, &draft, now)?;
        deliver(db, &notice, &asker, &asker, true, now)?;
    }
    Ok(())
}

fn halted(agent: &str) -> String {
    format!("halted:{agent}")
}

/// agent が止まっているという知らせのうち、まだ読まれていないものを取り下げる。
/// そのためだけに起こすことになっていたエージェントは、休止に戻す。
pub(super) fn untell_halted(db: &Connection, agent: &str, now: i64) -> Result<()> {
    const UNREAD: &str = "presented_run IS NULL AND moved_at IS NULL AND event_id IN (SELECT id FROM events WHERE notice=?)";
    let kind = halted(agent);
    let askers = ids(db, &format!("SELECT DISTINCT agent_id FROM deliveries WHERE {UNREAD}"), &kind)?;
    db.execute(&format!("UPDATE deliveries SET moved_at=?2 WHERE {}", UNREAD.replace("?", "?1")), params![kind, now])?;
    for asker in askers {
        // 途中で終わった実行の続きを待っているものは、そのまま動かす
        let rested: bool = db.query_row(
            "SELECT coalesce((SELECT state='finished' FROM runs WHERE agent_id=? ORDER BY generation DESC LIMIT 1),1)",
            [&asker],
            |r| r.get(0),
        )?;
        if rested && exists(db, &asker)? == AgentState::Runnable && !unfinished(db, &asker)? {
            set_state(db, &asker, AgentState::Idle, "", now)?;
        }
    }
    Ok(())
}

/// 担当が失敗した。引き受けていた依頼を、任せた親に失敗として返す。
pub(super) fn fail_sub(db: &Connection, claim: &Claim, message: &str, now: i64) -> Result<()> {
    for id in ids(db, &format!("SELECT id FROM requests WHERE agent_id=? AND state IN {OPEN}"), &claim.agent.id)? {
        // 前の依頼を閉じたときに、一緒に終わっていることがある
        if let Ok(one) = work(db, &id) {
            answer(db, Some(claim), &one, RequestState::Failed, message, None, now)?;
        }
    }
    Ok(())
}
