//! エージェントをまたぐこと。待ちの照会、循環待ち、Master、交代と分岐。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;

use rusqlite::{Connection, params};

use super::flow::ids;
use super::*;
use crate::external::Provider;

/// 終わっていない依頼が、何を待っているか。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitState {
    /// 互いに待っていて、誰も進めない
    Cycle,
    /// 待っている先に、動いているか分からないものがある
    Unobservable,
    /// 待っている先が、止まっているか失敗している
    Stopped,
    /// 本人の返事か承認を待っている
    User,
    /// 待っている先に、製品の画面で発言を待っている親がある。誰かが入力して動かすまで、読まれない
    NextInput,
    /// ほかのエージェントが処理している
    Agent,
}

#[derive(Debug, Clone, Serialize)]
pub struct Wait {
    pub request_id: String,
    pub agent_id: String,
    /// 待っている先の依頼。本人を待っているだけなら空
    pub on: Vec<String>,
    pub state: WaitState,
    pub since: i64,
}

/// 互いに待っている依頼のまとまり。(依頼, 引き受けたエージェント) の並び。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Cycle {
    pub requests: Vec<(String, String)>,
}

/// まだ Master が無いときに、作るための材料。provider が無ければ、管理プロセスが動かす(native)。製品で model が空なら、製品の設定のまま。
#[derive(Debug, Clone)]
pub struct NewMaster {
    pub project: Project,
    pub provider: Option<Provider>,
    pub model: String,
}

impl NewMaster {
    fn runner(&self) -> &'static str {
        self.provider.map_or(NATIVE, Provider::as_str)
    }
    /// 開くまでの状態。native は、届けば管理プロセスが動かすので、止まっていることにしない。
    fn unopened(&self) -> AgentState {
        if self.provider.is_none() { AgentState::Idle } else { AgentState::Stopped }
    }
}

/// 引き継ぎで作る親。
#[derive(Debug, Clone)]
pub struct Successor {
    pub title: String,
    pub project: Project,
    pub model: String,
    pub cwd: PathBuf,
    pub permissions: Vec<String>,
}

/// 引き継ぎの記録。
#[derive(Debug, Clone, Serialize)]
pub struct Handoff {
    pub agent_id: String,
    /// 渡した依頼
    pub event_id: String,
    pub source_agent: Option<String>,
    /// そのとき引き継ぎ元に残っていた依頼・質問・担当・読んでいないもの
    pub unfinished: Value,
    /// 前に受け付けた同じ内容だった
    pub duplicate: bool,
}

struct Node {
    agent: String,
    state: AgentState,
    waiting: bool,
    since: i64,
    /// 本人の返事か承認を待っている
    user: bool,
    /// 製品の CLI で動く親
    product: bool,
    /// まだ読んでいない入力があるので、これから変わりうる
    pending: bool,
    on: Vec<String>,
}

impl Store {
    /// 返事を待っている依頼と、その理由。循環待ち、単なる待ち、観測できないものを分ける。
    /// 管理プロセスが居ない間は、実行中と記録されたものも、観測できないものに入れる。
    pub fn waits(&self) -> Result<Vec<Wait>> {
        let nodes = graph(&self.db)?;
        let watched = self.watched()?;
        let stuck: HashSet<String> = cycles(&nodes).into_iter().flat_map(|c| c.requests).map(|(r, _)| r).collect();
        let mut out: Vec<Wait> = nodes
            .iter()
            .filter(|(_, n)| n.waiting)
            .map(|(id, n)| {
                let ahead = reach(&nodes, id);
                let any = |check: &dyn Fn(&Node) -> bool| ahead.iter().filter_map(|a| nodes.get(a)).any(check);
                let state = if stuck.contains(id) {
                    WaitState::Cycle
                } else if any(&|n| n.state == AgentState::Unknown || (n.state == AgentState::Running && !watched)) {
                    WaitState::Unobservable
                } else if any(&|n| matches!(n.state, AgentState::Stopped | AgentState::Failed)) {
                    WaitState::Stopped
                } else if n.user || any(&|n| n.user) {
                    WaitState::User
                } else if any(&|n| n.product && matches!(n.state, AgentState::Idle | AgentState::Runnable)) {
                    WaitState::NextInput
                } else {
                    WaitState::Agent
                };
                Wait { request_id: id.clone(), agent_id: n.agent.clone(), on: n.on.clone(), state, since: n.since }
            })
            .collect();
        out.sort_by(|a, b| (a.since, &a.request_id).cmp(&(b.since, &b.request_id)));
        Ok(out)
    }

    /// 互いに待っていて、誰も進めない依頼。モデルは使わず、記録だけで決める。
    pub fn cycles(&self) -> Result<Vec<Cycle>> {
        Ok(cycles(&graph(&self.db)?))
    }

    /// 作ってある Master。
    pub fn master(&self) -> Result<Option<Agent>> {
        master(&self.db)?.map(|id| self.agent(&id)).transpose()
    }

    /// 前に受け付けた引き継ぎ。同じ key で digest が違えば競合。
    pub fn handoff_of(&self, key: &str, digest: &str) -> Result<Option<Handoff>> {
        handed(&self.db, key, digest)
    }

    /// runner で動く新しい親を作り、text を依頼として渡す。同じ key では1つしか作らない。起動は呼ぶ側が行う。
    /// source は引き継ぎ元。残っているものを後継の入力と記録に書くが、受け持ちは移さない(移すのは transfer)。
    #[allow(clippy::too_many_arguments)]
    pub fn handoff_on(&mut self, runner: &str, by: &Principal, source: Option<&str>, next: &Successor, key: &str, digest: &str, text: &str) -> Result<Handoff> {
        not_agent(by)?;
        check_text(key, text)?;
        let project = self.project_id(&next.project)?;
        let now = now_ms();
        let tx = self.tx()?;
        if let Some(found) = handed(&tx, key, digest)? {
            return Ok(found);
        }
        let source = source.map(|id| agent(&tx, id)).transpose()?;
        if source.as_ref().is_some_and(|a| a.role == Role::Sub) {
            return Err(Error::forbidden("Subs cannot hand work off to a new parent"));
        }
        let id = new_id();
        tx.execute(
            "INSERT INTO agents(id,project_id,role,title,runner,model,cwd,permissions,state,state_since,selected_at,created_at)
             VALUES(?1,?2,'parent',?3,?4,?5,?6,?7,'idle',?8,?8,?8)",
            params![id, project, next.title, runner, next.model, next.cwd.to_string_lossy(), json!(next.permissions).to_string(), now],
        )?;
        let unfinished = match &source {
            None => json!({}),
            Some(source) => {
                let unfinished = left(&tx, &source.id)?;
                let text = format!(
                    "This work was handed off to you by agent {} ({}). You own the request that follows, and report to the user, not to that agent.\n\
                     What was unfinished there is listed below for reference. It still belongs to that agent; do not work on it unless the request says so.\n\n{unfinished:#}",
                    source.id, source.title
                );
                let draft = Draft { to: Some(&id), ..Draft::new(&Principal::Program, Channel::Manager, EventKind::Monitor, &id, &text) };
                let event = insert(&tx, &draft, now)?;
                deliver(&tx, &event, &id, &id, true, now)?;
                unfinished
            }
        };
        let draft = Draft::new(by, Channel::Cli, EventKind::Request, "", text);
        let event_id = flow::deliver_request(&tx, draft, &id, None, &[], None, now)?.event.id;
        tx.execute(
            "INSERT INTO handoffs(agent_id,request_key,digest,event_id,source_agent,unfinished,created_at) VALUES(?,?,?,?,?,?,?)",
            params![id, key, digest, event_id, source.as_ref().map(|a| &a.id), unfinished.to_string(), now],
        )?;
        tx.commit()?;
        Ok(Handoff { agent_id: id, event_id, source_agent: source.map(|a| a.id), unfinished, duplicate: false })
    }

    /// Master の記録。無ければ作る。製品で動くものの起動は、呼ぶ側が行う。
    /// 一度も開いていないもの(循環待ちを知らせるために作ったもの)と、止まっているか失敗した native は、new のものに替える。それ以外は替えない。
    pub fn open_master(&mut self, by: &Principal, new: &NewMaster) -> Result<Agent> {
        not_agent(by)?;
        let project = self.project_id(&new.project)?;
        let (runner, now) = (new.runner(), now_ms());
        let found = self.master()?;
        let opened = match &found {
            Some(master) => self.external(&master.id)?,
            None => None,
        };
        let tx = self.tx()?;
        let id = match found {
            None => {
                let id = new_id();
                create_master(&tx, &id, &project, new, new.unopened(), now)?;
                id
            }
            Some(master) if master.runner == runner => master.id,
            Some(master) => {
                // 製品のものは開いたか、native は動けるかで見る。読んだ後に動き始めていることがあるので、状態はここで読み直す
                let now_is = agent(&tx, &master.id)?;
                let used = match &opened {
                    Some(opened) => opened.launching || opened.run.is_some(),
                    None => now_is.runner == NATIVE && now_is.generation > 0 && !matches!(now_is.state, AgentState::Stopped | AgentState::Failed),
                };
                if used || now_is.runner != master.runner {
                    return Err(Error::conflict(format!("The Master is a {} session. Open it without --provider", now_is.runner)));
                }
                if opened.is_some() {
                    tx.execute("DELETE FROM external_sessions WHERE agent_id=? AND run_id IS NULL AND launch IS NULL", [&master.id])?;
                }
                // native の会話は製品から見えないので、終わっていない依頼を読み直させる
                tx.execute(
                    &format!(
                        "UPDATE deliveries SET presented_run=NULL,presented_at=NULL,received_at=NULL WHERE agent_id=? AND handled_at IS NULL AND moved_at IS NULL
                         AND (received_at IS NULL OR event_id IN (SELECT e.id FROM events e JOIN requests r ON e.request_id=r.id WHERE r.state IN {OPEN}))"
                    ),
                    [&master.id],
                )?;
                tx.execute("UPDATE requests SET state='accepted' WHERE agent_id=? AND state='working'", [&master.id])?;
                tx.execute("UPDATE agents SET runner=?,model=?,permissions='[]',retry_at=0 WHERE id=?", params![runner, new.model, master.id])?;
                let state = if new.provider.is_none() && unfinished(&tx, &master.id)? { AgentState::Runnable } else { new.unopened() };
                set_state(&tx, &master.id, state, "", now)?;
                master.id
            }
        };
        tx.commit()?;
        self.agent(&id)
    }

    /// いまの Master(from)を、新しく作る Master に交代する。引き継ぐものは transfer と同じ。
    /// 交代と作成は1つのトランザクションなので、Master が2つになることも、居なくなることも無い。
    /// from がもう Master でなければ競合にするので、送り直しても、もう一度は交代しない。
    pub fn replace_master(&mut self, by: &Principal, from: &str, new: &NewMaster) -> Result<Agent> {
        not_agent(by)?;
        let project = self.project_id(&new.project)?;
        let (id, now) = (new_id(), now_ms());
        let tx = self.tx()?;
        if master(&tx)?.as_deref() != Some(from) {
            return Err(Error::conflict("This agent is not the current Master"));
        }
        // 先に前の Master を外してから、移る先を作る
        tx.pragma_update(None, "defer_foreign_keys", true)?;
        tx.execute("UPDATE agents SET transferred_to=? WHERE id=?", params![id, from])?;
        // 続けて開くので、開くまでの間も、止まっているとは知らせない
        create_master(&tx, &id, &project, new, AgentState::Idle, now)?;
        hand_over(&tx, from, &id, now)?;
        tx.commit()?;
        self.agent(&id)
    }

    /// 知らせた循環待ちを見直す。解けていれば閉じ、再発したときに改めて知らせられるようにする。
    /// Master が開いていないか、受け持ちを終えたのに残っていれば、本人に1回だけ知らせる。開いていないと知らせた後でも、解かずに終えれば、もう1回知らせる。
    ///
    /// Master の指示で誰かが動いている間も、待ちの輪が切れるまでは閉じない。
    pub fn settle_cycles(&mut self) -> Result<()> {
        let now = now_ms();
        let tx = self.tx()?;
        let open = open_incidents(&tx)?;
        if open.is_empty() {
            return Ok(());
        }
        let nodes = graph(&tx)?;
        let (tied, stuck) = (loops(&nodes), cycles(&nodes));
        for incident in open {
            if !tied.iter().any(|group| incident.within(group)) {
                tx.execute("UPDATE incidents SET closed_at=? WHERE rowid=?", params![now, incident.row])?;
                continue;
            }
            let Some(master) = incident.given_up.filter(|_| !incident.told) else { continue };
            let Some(cycle) = stuck.iter().find(|c| incident.requests.iter().all(|r| c.requests.iter().any(|(id, _)| id == r))) else { continue };
            let why = if incident.unread {
                "The Master is not open, so it has not read this. These requests wait for each other and none of them can go on. Open the Master with `meme-flow master open`, answer one of these agents, or cancel one of the requests:"
            } else {
                "The Master stopped working on this, but these requests still wait for each other and none of them can go on. Answer one of these agents, or cancel one of the requests:"
            };
            let text = format!("{why}\n{}", describe(&tx, cycle)?);
            insert(&tx, &Draft::new(&Principal::Program, Channel::Manager, EventKind::Monitor, &master, &text), now)?;
            tx.execute("UPDATE incidents SET told_at=? WHERE rowid=?", params![now, incident.row])?;
        }
        Ok(tx.commit()?)
    }

    /// 循環待ちを Master に知らせる。native なら動けるようにし、製品のものは開かない。知らせた循環が解けるまでは1回だけで、2回目からは false を返す。
    /// Master も、作る材料も無ければ、本人にだけ知らせる。
    pub fn raise_cycle(&mut self, cycle: &Cycle, new: Option<&NewMaster>) -> Result<bool> {
        let requests: BTreeSet<String> = cycle.requests.iter().map(|(r, _)| r.clone()).collect();
        let key = format!("cycle:{}", requests.iter().map(String::as_str).collect::<Vec<_>>().join(","));
        let project = match new {
            Some(new) => Some(self.project_id(&new.project)?),
            None => None,
        };
        let now = now_ms();
        let tx = self.tx()?;
        // 質問が増えて輪が大きくなっても、同じ異常の続き
        if open_incidents(&tx)?.iter().any(|i| i.within(&requests)) {
            return Ok(false);
        }
        // 見つけてから知らせるまでに、解けているかもしれない
        if !cycles(&graph(&tx)?).contains(cycle) {
            return Ok(false);
        }
        let mut text = format!("These requests wait for each other and none of them can go on:\n{}", describe(&tx, cycle)?);
        let master = match (master(&tx)?, new, &project) {
            (Some(id), ..) => Some(id),
            (None, Some(new), Some(project)) => {
                let id = new_id();
                create_master(&tx, &id, project, new, new.unopened(), now)?;
                Some(id)
            }
            _ => None,
        };
        let from = Principal::Program;
        let event = match &master {
            Some(master) => {
                let how = if agent(&tx, master)?.runner == NATIVE { "send_request" } else { "`meme-flow agent send`" };
                text += &format!("\n\nDecide which one can go on without the other, and tell the agent that holds it with {how}.");
                let request = new_id();
                let draft = Draft { to: Some(master), request: Some(&request), ..Draft::new(&from, Channel::Manager, EventKind::Monitor, master, &text) };
                let event = insert(&tx, &draft, now)?;
                tx.execute(
                    "INSERT INTO requests(id,agent_id,event_id,state,created_at,updated_at) VALUES(?,?,?,'accepted',?,?)",
                    params![request, master, event, now, now],
                )?;
                deliver(&tx, &event, master, master, true, now)?;
                event
            }
            None => insert(&tx, &Draft::new(&from, Channel::Manager, EventKind::Monitor, &cycle.requests[0].1, &text), now)?,
        };
        tx.execute("INSERT INTO incidents(key,kind,event_id,created_at) VALUES(?,'cycle',?,?)", params![key, event, now])?;
        tx.commit()?;
        Ok(true)
    }

    /// 親を交代する。終わっていない依頼・質問・担当と、返事の届け先を to に移す。元の宛先は配送に残る。
    /// 前の親に出ていた承認は、移さずに無効にする。
    /// 済んだ操作・結果の分からない操作・待っているものは、記録から ID 付きで新しい親の入力に入れる。
    pub fn transfer(&mut self, by: &Principal, from: &str, to: &str) -> Result<Agent> {
        not_agent(by)?;
        let now = now_ms();
        let tx = self.tx()?;
        let (old, new) = (agent(&tx, from)?, agent(&tx, to)?);
        if old.id == new.id || old.role == Role::Sub || new.role != old.role || new.project_id != old.project_id {
            return Err(Error::invalid("An agent can only be transferred to another agent of the same role and project"));
        }
        if old.transferred_to.is_some() || new.transferred_to.is_some() {
            return Err(Error::conflict("One of these agents was already transferred"));
        }
        hand_over(&tx, from, to, now)?;
        tx.commit()?;
        self.agent(to)
    }

    /// native の親(from)を、同じ場所・権限・題で model を使う新しい親に交代する。引き継ぐものは transfer と同じ。
    /// 作成と交代は1つのトランザクションなので、できなければ何も残らない。
    pub fn replace_parent(&mut self, by: &Principal, from: &str, model: &str) -> Result<Agent> {
        not_agent(by)?;
        let now = now_ms();
        let tx = self.tx()?;
        let old = agent(&tx, from)?;
        if old.role != Role::Parent || old.runner != NATIVE {
            return Err(Error::invalid("This agent is not a native parent"));
        }
        if old.transferred_to.is_some() {
            return Err(Error::conflict("This agent was already transferred"));
        }
        let id = copy_parent(&tx, from, model, now)?;
        hand_over(&tx, from, &id, now)?;
        tx.commit()?;
        self.agent(&id)
    }

    /// 会話の写しから、model を使う新しい native の親を分岐する。終わっていない依頼・質問・担当は元に残し、写した側には引き取らせない。
    pub fn fork(&mut self, by: &Principal, from: &str, model: &str) -> Result<Agent> {
        not_agent(by)?;
        let now = now_ms();
        let tx = self.tx()?;
        let old = agent(&tx, from)?;
        if old.role != Role::Parent || old.runner != NATIVE {
            return Err(Error::invalid("Only a native parent can be forked here"));
        }
        let id = copy_parent(&tx, from, model, now)?;
        tx.execute("UPDATE agents SET forked_from=? WHERE id=?", params![from, id])?;
        // 結果の揃っていないツール呼び出しで終わる応答は、写さない
        tx.execute(
            "INSERT INTO messages(agent_id,run_id,role,blocks,events,created_at)
             SELECT ?1,run_id,role,blocks,events,created_at FROM messages m WHERE agent_id=?2
             AND NOT (role='assistant' AND seq=(SELECT max(seq) FROM messages WHERE agent_id=?2) AND EXISTS(SELECT 1 FROM tool_calls WHERE message_seq=m.seq))
             ORDER BY seq",
            params![id, from],
        )?;
        prefix::copy_prefix(&tx, from, &id)?;
        let run: Option<String> = tx.query_row("SELECT run_id FROM messages WHERE agent_id=? ORDER BY seq DESC LIMIT 1", [&id], |r| r.get(0)).optional()?;
        if let Some(run) = run {
            let text = format!("[meme-flow] You are agent {id}, forked from agent {from}. Everything above is history. Open requests, questions and subs above still belong to {from}; do not work on them.");
            tx.execute(
                "INSERT INTO messages(agent_id,run_id,role,blocks,created_at) VALUES(?,?,'user',?,?)",
                params![id, run, serde_json::to_string(&[Block::Text { text }])?, now],
            )?;
        }
        tx.commit()?;
        self.agent(&id)
    }
}

/// 引き継ぎの記録の、知らせの種類。
const TAKEN_OVER: &str = "taken_over";
/// 引き継ぎの記録に入れる、済んだ操作の数の上限。
const DONE: usize = 50;

/// from と同じ Project・場所・権限・題で model を使う、休止している親を作る。
fn copy_parent(db: &Connection, from: &str, model: &str, now: i64) -> Result<String> {
    let id = new_id();
    db.execute(
        "INSERT INTO agents(id,project_id,role,title,runner,model,cwd,permissions,state,state_since,selected_at,created_at)
         SELECT ?1,project_id,role,title,runner,?2,cwd,permissions,'idle',?3,?3,?3 FROM agents WHERE id=?4",
        params![id, model, now, from],
    )?;
    Ok(id)
}

/// from の受け持ちを、すべて to に移す。
fn hand_over(db: &Connection, from: &str, to: &str, now: i64) -> Result<()> {
    let busy: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM tool_calls WHERE agent_id=? AND state='started')", [from], |r| r.get(0))?;
    if busy {
        return Err(Error { code: "busy", message: "A call of this agent is still running".into(), retryable: true });
    }
    db.execute("UPDATE runs SET state='cancelled',ended_at=?,partial='' WHERE agent_id=? AND state='running'", params![now, from])?;
    set_state(db, from, AgentState::Stopped, "", now)?;
    db.execute("UPDATE agents SET transferred_to=? WHERE id=?", params![to, from])?;
    // from はもう受け持たないので、止まっているという知らせは古い。前の引き継ぎの記録は、下で作り直すものに入る
    flow::untell_halted(db, from, now)?;
    db.execute("UPDATE deliveries SET moved_at=? WHERE agent_id=? AND moved_at IS NULL AND event_id IN (SELECT id FROM events WHERE notice=?)", params![now, from, TAKEN_OVER])?;
    // 終わっていない依頼に結んだものと、まだ読んでいないものを、新しい親の入力に入れ直す
    let moving = strings(
        db,
        &format!(
            "SELECT d.event_id FROM deliveries d JOIN events e ON d.event_id=e.id LEFT JOIN requests r ON e.request_id=r.id
             WHERE d.agent_id=? AND d.moved_at IS NULL AND d.handled_at IS NULL AND (r.state IN {OPEN} OR d.received_at IS NULL) ORDER BY e.seq"
        ),
        [from],
    )?;
    for event in &moving {
        let original: String =
            db.query_row("SELECT original_agent FROM deliveries WHERE event_id=? AND agent_id=? AND moved_at IS NULL", params![event, from], |r| r.get(0))?;
        db.execute("UPDATE deliveries SET moved_at=? WHERE event_id=? AND agent_id=?", params![now, event, from])?;
        deliver(db, event, to, &original, true, now)?;
    }
    let moved = ids(db, &format!("SELECT id FROM requests WHERE agent_id=? AND state IN {OPEN} ORDER BY rowid"), from)?;
    db.execute(
        &format!("UPDATE requests SET agent_id=?,returned=0,state=CASE state WHEN 'working' THEN 'accepted' ELSE state END WHERE agent_id=? AND state IN {OPEN}"),
        params![to, from],
    )?;
    db.execute("UPDATE questions SET asker=? WHERE asker=? AND state='open'", params![to, from])?;
    db.execute("UPDATE questions SET answerer=? WHERE answerer=? AND state='open'", params![to, from])?;
    db.execute("UPDATE agents SET owner_id=? WHERE owner_id=?", params![to, from])?;
    let waiting = ids(db, "SELECT request_id FROM approvals WHERE agent_id=? AND state='requested' AND request_id IS NOT NULL", from)?;
    db.execute("UPDATE approvals SET state='revoked' WHERE agent_id=? AND state IN ('requested','active')", [from])?;
    for request in waiting {
        flow::release(db, &request, now)?;
    }
    let record = taken_over(db, from, to, &moved)?;
    let holds = |key: &str| record[key].as_array().is_some_and(|list| !list.is_empty());
    if !moved.is_empty() || holds("subs") || holds("worktrees") {
        // 製品の中でした作業は、CLI で meme-flow に送ったもののほかは記録に無い
        let outside: bool = db.query_row(&format!("SELECT EXISTS(SELECT 1 FROM agents WHERE id IN {LINE} AND runner<>?2)"), [from, NATIVE], |r| r.get(0))?;
        let missing = if outside { " What was done inside Claude Code or Codex, such as editing files, is not in this record, so check the files." } else { "" };
        let requests = if moved.is_empty() { "none".into() } else { moved.join(", ") };
        let again = if agent(db, to)?.runner == NATIVE { "worktree_add" } else { "`meme-flow worker start --mode edit --worktree NAME --for REQUEST_ID`" };
        let text = format!(
            "You took over these open requests from agent {from}: {requests}. The record below says what that agent had already done and what is still waiting. \
             Do not repeat what is done, and check the target of every call whose result is unknown. Approvals it had asked for no longer apply.{missing} \
             The subs listed are yours now: their results and questions come to you, so do not start the same work again. \
             {again} for the same request uses the worktree listed for it.\n\n{record:#}"
        );
        let draft = Draft { to: Some(to), notice: TAKEN_OVER, ..Draft::new(&Principal::Program, Channel::Manager, EventKind::Monitor, to, &text) };
        let event = insert(db, &draft, now)?;
        // 終わっていない依頼が無ければ、次に動くときに読めばよい
        deliver(db, &event, to, to, !moved.is_empty(), now)?;
    }
    if matches!(exists(db, to)?, AgentState::Stopped | AgentState::Failed) {
        flow::tell_askers(db, to, &moved, &format!("It took the request over from agent {from}"), now)?;
    }
    let text = format!("Transferred to agent {to}");
    insert(db, &Draft::new(&Principal::Program, Channel::Manager, EventKind::Monitor, from, &text), now)?;
    Ok(())
}

/// 交代した親に渡す記録。requests は移した依頼。前の親が書いた文ではなく、記録にある操作と待ちだけを入れる。
/// 操作は、移した依頼のうち最も古いものを受けてからの、前の担い手すべてのもの。どの依頼のための操作かは、記録に無い。
/// 結果の分からない操作と待ちは、全件入れる。済んだ操作は、対象ごとに最後の1件だけを、新しいものから DONE 件まで入れる。
fn taken_over(db: &Connection, from: &str, to: &str, requests: &[String]) -> Result<Value> {
    let list = |sql: &str, params: &[&dyn rusqlite::ToSql], row: fn(&Row) -> rusqlite::Result<Value>| -> Result<Vec<Value>> {
        Ok(db.prepare(sql)?.query_map(params, row)?.collect::<rusqlite::Result<_>>()?)
    };
    let requests = json!(requests).to_string();
    let since = format!(
        "agent_id IN {LINE} AND state=?2 AND name NOT IN ('read_file','list_files','list_agents')
         AND started_at>=(SELECT min(created_at) FROM requests WHERE id IN (SELECT value FROM json_each(?3)))"
    );
    let calls = |state: &str, only: &str| {
        list(
            &format!("SELECT seq,agent_id,name,target,target_version,substr(result,1,300),input FROM tool_calls WHERE {since} {only} ORDER BY seq"),
            &[&from, &state, &requests],
            |r| {
                let input: Value = serde_json::from_str(&r.get::<_, String>(6)?).unwrap_or_default();
                let mut call = json!({"call": r.get::<_, i64>(0)?, "agent_id": r.get::<_, String>(1)?, "name": r.get::<_, String>(2)?, "result": r.get::<_, String>(5)?});
                for (key, value) in [("target", r.get::<_, String>(3)?), ("version", r.get(4)?)] {
                    if !value.is_empty() {
                        call[key] = json!(value);
                    }
                }
                if let Some(request) = input["request_id"].as_str() {
                    call["request_id"] = json!(request);
                }
                Ok(call)
            },
        )
    };
    // 質問や依頼のように対象の無い操作は、1件ずつ別のもの
    let last = format!("AND seq IN (SELECT max(seq) FROM tool_calls WHERE {since} GROUP BY CASE target WHEN '' THEN seq ELSE target END ORDER BY 1 DESC LIMIT {DONE})");
    let done = calls("succeeded", &last)?;
    let all: i64 = db.query_row(&format!("SELECT count(*) FROM tool_calls WHERE {since}"), params![from, "succeeded", requests], |r| r.get(0))?;
    // 製品の中の親が、CLI で行ったもの。送る・答える・取り消すなので、対象ごとにはまとめない
    let acted = format!("FROM operations WHERE agent_id IN {LINE} AND created_at>=(SELECT min(created_at) FROM requests WHERE id IN (SELECT value FROM json_each(?2)))");
    let operated: i64 = db.query_row(&format!("SELECT count(*) {acted}"), params![from, requests], |r| r.get(0))?;
    let mut operations = list(
        &format!("SELECT agent_id,request_key,substr(result,1,300) {acted} ORDER BY rowid DESC LIMIT {DONE}"),
        &[&from, &requests],
        |r| Ok(json!({"agent_id": r.get::<_, String>(0)?, "request_key": r.get::<_, String>(1)?, "result": r.get::<_, String>(2)?})),
    )?;
    operations.reverse();
    Ok(json!({
        "done": done,
        "done_omitted": {
            "count": all as usize - done.len(),
            "note": format!(
                "Only the last call for each target is listed, up to {DONE} calls. Read a target to see its current state. \
                 The user can see recent calls with `meme-flow agent show AGENT_ID`, and every call is in the tool_calls table of flow.db."
            ),
        },
        "result_unknown": calls("unknown", "")?,
        "operations": operations,
        "operations_omitted": {
            "count": operated as usize - operations.len(),
            "note": format!("Only the last {DONE} operations are listed. Every operation is in the operations table of flow.db."),
        },
        "open_questions": list(
            "SELECT q.event_id,q.request_id,q.answerer,q.step,e.body FROM questions q JOIN events e ON q.event_id=e.id WHERE q.asker=? AND q.state='open' ORDER BY e.seq",
            &[&to],
            |r| {
                let asked = r.get::<_, Option<String>>(2)?.map_or("the user".into(), |a| format!("agent {a}"));
                Ok(json!({"event_id": r.get::<_, String>(0)?, "for_request": r.get::<_, String>(1)?, "asked": asked, "step": r.get::<_, String>(3)?, "question": r.get::<_, String>(4)?}))
            },
        )?,
        "sent_requests": list(
            &format!(
                "SELECT r.id,r.event_id,r.for_request,r.agent_id,r.state,e.body FROM requests r JOIN events e ON r.event_id=e.id
                 WHERE r.for_request IN (SELECT value FROM json_each(?)) AND e.kind<>'question' AND r.state IN {OPEN} ORDER BY e.seq"
            ),
            &[&requests],
            |r| {
                Ok(json!({"request_id": r.get::<_, String>(0)?, "event_id": r.get::<_, String>(1)?, "for_request": r.get::<_, String>(2)?,
                    "agent_id": r.get::<_, String>(3)?, "state": r.get::<_, String>(4)?, "text": r.get::<_, String>(5)?}))
            },
        )?,
        "subs": list(
            "SELECT a.id,a.title,a.state,a.cwd,d.id,d.state FROM agents a
             LEFT JOIN dispatches d ON d.rowid=(SELECT max(rowid) FROM dispatches WHERE worker_id=a.id) WHERE a.owner_id=? ORDER BY a.rowid",
            &[&to],
            |r| {
                let mut sub = json!({"agent_id": r.get::<_, String>(0)?, "title": r.get::<_, String>(1)?, "state": r.get::<_, String>(2)?, "cwd": r.get::<_, String>(3)?});
                if let Some(dispatch) = r.get::<_, Option<String>>(4)? {
                    sub["dispatch_id"] = json!(dispatch);
                    sub["dispatch_state"] = json!(r.get::<_, String>(5)?);
                }
                Ok(sub)
            },
        )?,
        "worktrees": list(&format!("SELECT path,branch,main,request_id FROM worktrees WHERE agent_id IN {LINE} ORDER BY rowid"), &[&to], |r| {
            let branch: String = r.get(1)?;
            Ok(json!({"path": r.get::<_, String>(0)?, "branch": branch.trim_start_matches("refs/heads/"), "main": r.get::<_, String>(2)?, "for_request": r.get::<_, Option<String>>(3)?}))
        })?,
    }))
}

fn handed(db: &Connection, key: &str, digest: &str) -> Result<Option<Handoff>> {
    let found = db
        .query_row("SELECT digest,agent_id,event_id,source_agent,unfinished FROM handoffs WHERE request_key=?", [key], |r| {
            let unfinished: String = r.get(4)?;
            let unfinished = serde_json::from_str(&unfinished).unwrap_or_default();
            Ok((r.get::<_, String>(0)?, Handoff { agent_id: r.get(1)?, event_id: r.get(2)?, source_agent: r.get(3)?, unfinished, duplicate: true }))
        })
        .optional()?;
    match found {
        Some((before, _)) if before != digest => Err(Error::conflict("Request ID already used with different input")),
        found => Ok(found.map(|(_, handoff)| handoff)),
    }
}

/// agent に残っている、終わっていないもの。
fn left(db: &Connection, agent: &str) -> Result<Value> {
    let mut query = db.prepare(&format!("{REQUEST} WHERE r.agent_id=? AND r.state IN {OPEN} ORDER BY e.seq"))?;
    let requests: Vec<Value> = query
        .query_map([agent], request_row)?
        .map(|r| r.map(|r| json!({"id": r.id, "event_id": r.event_id, "state": r.state, "body": r.body})))
        .collect::<rusqlite::Result<_>>()?;
    Ok(json!({
        "requests": requests,
        "questions": ids(db, "SELECT event_id FROM questions WHERE asker=? AND state='open' ORDER BY rowid", agent)?,
        "approvals": ids(db, "SELECT event_id FROM approvals WHERE agent_id=? AND state='requested' ORDER BY rowid", agent)?,
        "subs": ids(db, &format!("SELECT id FROM agents a WHERE owner_id=? AND EXISTS(SELECT 1 FROM requests WHERE agent_id=a.id AND state IN {OPEN}) ORDER BY rowid"), agent)?,
        "unread": ids(db, "SELECT event_id FROM deliveries WHERE agent_id=? AND presented_run IS NULL AND moved_at IS NULL ORDER BY rowid", agent)?,
    }))
}

fn master(db: &Connection) -> Result<Option<String>> {
    Ok(db.query_row("SELECT id FROM agents WHERE role='master' AND transferred_to IS NULL", [], |r| r.get(0)).optional()?)
}

fn create_master(db: &Connection, id: &str, project: &str, new: &NewMaster, state: AgentState, now: i64) -> Result<()> {
    db.execute(
        "INSERT INTO agents(id,project_id,role,title,runner,model,cwd,permissions,state,state_since,selected_at,created_at)
         VALUES(?,?,'master','Master',?,?,?,'[]',?,?,?,?)",
        params![id, project, new.runner(), new.model, new.project.root.to_string_lossy(), state, now, now, now],
    )?;
    Ok(())
}

/// 知らせてあり、まだ解けていない循環待ち。
struct Incident {
    row: i64,
    requests: Vec<String>,
    /// Master が依頼を終えたか、止まっているときの、その Master
    given_up: Option<String>,
    /// Master がまだ読んでいない
    unread: bool,
    told: bool,
}

impl Incident {
    fn within(&self, group: &BTreeSet<String>) -> bool {
        self.requests.iter().all(|r| group.contains(r))
    }
}

fn open_incidents(db: &Connection) -> Result<Vec<Incident>> {
    // 知らせた後に Master が終えたなら、まだ知らせていない
    let mut query = db.prepare_cached(&format!(
        "SELECT i.rowid,substr(i.key,length('cycle:')+1),i.told_at IS NOT NULL AND (r.id IS NULL OR r.state IN {OPEN} OR r.updated_at<=i.told_at),
            CASE WHEN r.state NOT IN {OPEN} OR a.state IN ('stopped','failed') THEN r.agent_id END,coalesce(r.state='accepted',0)
         FROM incidents i LEFT JOIN requests r ON r.event_id=i.event_id LEFT JOIN agents a ON r.agent_id=a.id
         WHERE i.kind='cycle' AND i.closed_at IS NULL ORDER BY i.rowid"
    ))?;
    let row = |r: &Row| {
        let requests = r.get::<_, String>(1)?.split(',').map(String::from).collect();
        Ok(Incident { row: r.get(0)?, requests, told: r.get(2)?, given_up: r.get(3)?, unread: r.get(4)? })
    };
    Ok(query.query_map([], row)?.collect::<rusqlite::Result<_>>()?)
}

/// 循環している依頼と、その担い手と、本文の初め。
fn describe(db: &Connection, cycle: &Cycle) -> Result<String> {
    let mut text = String::new();
    for (request, agent) in &cycle.requests {
        let body: String = db.query_row("SELECT e.body FROM requests r JOIN events e ON r.event_id=e.id WHERE r.id=?", [request], |r| r.get(0))?;
        text += &format!("\n- request {request}, held by agent {agent}: {}", body.chars().take(300).collect::<String>());
    }
    Ok(text)
}

/// 終わっていない依頼と、それが待っている依頼。
fn graph(db: &Connection) -> Result<HashMap<String, Node>> {
    let mut nodes = HashMap::new();
    let mut query = db.prepare_cached(&format!(
        "SELECT r.id,r.agent_id,a.state,r.state='waiting_reply',r.updated_at,
            EXISTS(SELECT 1 FROM questions q WHERE q.request_id=r.id AND q.answerer IS NULL AND q.state='open')
                OR EXISTS(SELECT 1 FROM approvals p WHERE p.request_id=r.id AND p.state='requested'),
            EXISTS(SELECT 1 FROM deliveries d JOIN events e ON d.event_id=e.id
                WHERE d.agent_id=r.agent_id AND d.presented_run IS NULL AND d.presented_at IS NULL AND d.handled_at IS NULL AND d.moved_at IS NULL AND e.kind<>'progress'),
            a.role<>'sub' AND a.runner<>'{NATIVE}'
         FROM requests r JOIN agents a ON r.agent_id=a.id WHERE r.state IN {OPEN}"
    ))?;
    for row in query.query_map([], |r| {
        let node = Node { agent: r.get(1)?, state: r.get(2)?, waiting: r.get(3)?, since: r.get(4)?, user: r.get(5)?, pending: r.get(6)?, product: r.get(7)?, on: vec![] };
        Ok((r.get::<_, String>(0)?, node))
    })? {
        let (id, node) = row?;
        nodes.insert(id, node);
    }
    // 頼んだ依頼と質問は for_request に、自分で止めたものは waits_on にある
    let mut query = db.prepare_cached(&format!(
        "SELECT for_request,id FROM requests WHERE for_request IS NOT NULL AND state IN {OPEN}
         UNION SELECT id,waits_on FROM requests WHERE waits_on IS NOT NULL AND state IN {OPEN} ORDER BY 1,2"
    ))?;
    for row in query.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (from, to) = row?;
        if nodes.contains_key(&to)
            && let Some(node) = nodes.get_mut(&from)
        {
            node.on.push(to);
        }
    }
    Ok(nodes)
}

/// id から、待っている先をたどって着く依頼。id 自身は、回って戻ったときだけ含む。
fn reach(nodes: &HashMap<String, Node>, id: &str) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    let mut next = nodes.get(id).map(|n| n.on.clone()).unwrap_or_default();
    while let Some(one) = next.pop() {
        if let Some(node) = nodes.get(&one)
            && found.insert(one)
        {
            next.extend(node.on.iter().cloned());
        }
    }
    found
}

/// 互いにたどり着く依頼のまとまり。動いているかどうかは見ない。
fn loops(nodes: &HashMap<String, Node>) -> BTreeSet<BTreeSet<String>> {
    let ahead: HashMap<&String, BTreeSet<String>> = nodes.keys().map(|id| (id, reach(nodes, id))).collect();
    let tied = ahead.iter().filter(|(id, mine)| mine.contains(**id));
    tied.map(|(id, mine)| mine.iter().filter(|other| ahead[other].contains(*id)).cloned().collect()).collect()
}

/// 互いにたどり着く依頼のうち、どれも待ち状態で、本人の返事も、読んでいない入力も、動いている実行も無いもの。
/// まとまりの外で待っている先が進めるなら、その答えで動くので含めない。その先が止まれば、次の判定で含む。
fn cycles(nodes: &HashMap<String, Node>) -> Vec<Cycle> {
    let moving = |n: &Node| !n.waiting || n.user || n.pending || n.state != AgentState::Idle;
    let mut out = vec![];
    for group in loops(nodes) {
        let ahead = group.first().map(|id| reach(nodes, id)).unwrap_or_default();
        let outside = ahead.iter().filter(|r| !group.contains(*r)).map(|r| &nodes[r]);
        let way_out = outside.into_iter().any(|n| moving(n) && !matches!(n.state, AgentState::Stopped | AgentState::Failed));
        if !way_out && !group.iter().any(|r| moving(&nodes[r])) {
            out.push(Cycle { requests: group.into_iter().map(|r| (r.clone(), nodes[&r].agent.clone())).collect() });
        }
    }
    out
}
