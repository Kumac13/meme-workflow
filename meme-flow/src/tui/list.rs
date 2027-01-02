//! 記録と tmux のペインから、一覧の行を組み立てる。DB にも tmux にも触らない。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use serde_json::{Value, json};

use super::subs::Sub;
use super::text::{clip, elapsed, line, width};
use super::tmux::Pane;
use super::transcript::{Info, format_tokens};
use crate::cli::{Look, product};
use crate::config::{Config, Project, normalize, short_path};
use crate::external::tmux::Place;
use crate::external::{Provider, Status};
use crate::store::view::{Called, Seen};
use crate::store::{Agent, Wait, WaitState};
use crate::types::{AgentState, RequestState, Role};

/// Master のまとまり。一覧の最初に出す。
pub const MASTER: &str = "(master)";
/// どの Project にも入らないもののまとまり。
pub const OTHER: &str = "(other)";
/// 終わった親を Project ごとに、終わった呼び出し先を Master の下に、既定で出す数。
pub const RECENT_ENDED: usize = 3;
/// 稼働に関係なく、肥大化として知らせるコンテキスト量。
const WARN_TOKENS: u64 = 200_000;
/// 入力を待ったままこの時間が過ぎると、プロンプトキャッシュが切れている。次の発言で、この量から大きな書き込みになる。
const WARN_IDLE_MS: i64 = 3_600_000;
const WARN_IDLE_TOKENS: u64 = 100_000;

/// 一覧に出す記録。
#[derive(Debug, Clone, Default)]
pub struct Records {
    pub seen: Vec<Seen>,
    pub config: Config,
    /// 管理プロセスが動いているか
    pub manager: bool,
    /// 返事を待っている依頼
    pub waits: Vec<Wait>,
    /// 終わっていない依頼の ID → 引き受けたエージェントと、依頼の文
    pub holders: HashMap<String, (String, String)>,
    /// Master が出した依頼。終わっていないものが先
    pub calls: Vec<Called>,
    /// 製品の CLI で動く親の、いま見えた様子
    pub products: HashMap<String, Product>,
    /// 親のエージェントの ID → meme-workflow と内蔵の subs。並びは出す順
    pub subs: HashMap<String, Vec<Sub>>,
    /// 一覧での所属を変えたエージェントの ID → Project の名前
    pub moved: BTreeMap<String, String>,
    /// 画面を開いたフォルダ
    pub from: Option<String>,
    pub at: i64,
}

/// 製品の CLI(Claude Code、Codex)で動く親。
#[derive(Debug, Clone)]
pub struct Product {
    pub provider: Provider,
    /// 画面が開いていない。まだ一度も開いていないものも入る
    pub closed: bool,
    /// 製品の画面で、本人の承認か返事を待っている
    pub approval: bool,
    pub place: Option<Place>,
    pub conversation: Option<String>,
    pub mismatch: bool,
    /// 届いたものが、いつ読まれるか。言葉は CLI と同じ
    pub waiting: Vec<&'static str>,
    pub note: String,
    /// 会話の記録から読んだ名前・モデル・コンテキスト量。読めなければ空
    pub info: Info,
}

impl Product {
    pub fn of(agent: &Agent, look: &Look) -> Option<Product> {
        let provider = product(agent)?;
        let (external, seen) = look.sessions.get(&agent.id).map(|(e, s)| (e, s)).unzip();
        let mismatch = external.zip(seen).is_some_and(|(e, s)| s.different_conversation(e));
        let mut waiting = look.waiting_for(agent);
        let closed = waiting.contains(&"resume");
        if waiting.is_empty() && agent.transferred_to.is_none() {
            waiting.push("next_input"); // 中の親が events を読むまで、読まれない
        }
        Some(Product {
            provider,
            closed,
            approval: !mismatch && seen.is_some_and(|s| s.status == Status::Approval),
            place: seen.filter(|_| !mismatch).and_then(|s| s.place.clone()),
            conversation: external.and_then(|e| e.conversation.clone()),
            mismatch,
            note: look.note(agent, &waiting),
            waiting,
            info: Info::default(),
        })
    }
}

/// 製品の名前。
pub fn label_of(provider: Provider) -> &'static str {
    match provider {
        Provider::Claude => "Claude Code",
        Provider::Codex => "Codex",
    }
}

impl Records {
    pub fn seen(&self, id: &str) -> Option<&Seen> {
        self.seen.iter().find(|s| s.agent.id == id)
    }
    /// 前のエージェント。交代していなければ None。
    pub fn before(&self, id: &str) -> Option<&Seen> {
        self.seen.iter().find(|s| s.agent.transferred_to.as_deref() == Some(id))
    }
    /// 付けた題。無ければ会話の名前、それも無ければ ID の先頭。
    pub fn title(&self, id: &str) -> String {
        let given = self.seen(id).map(|s| line(&s.agent.title)).filter(|t| !t.is_empty());
        let named = || self.products.get(id).map(|p| line(&p.info.name)).filter(|t| !t.is_empty());
        given.or_else(named).unwrap_or_else(|| id.chars().take(8).collect())
    }
    /// いちばん先に伝える待ち。並びは、異常から順。
    fn wait(&self, agent: &str) -> Option<&Wait> {
        let order = [WaitState::Cycle, WaitState::Unobservable, WaitState::Stopped, WaitState::User, WaitState::NextInput, WaitState::Agent];
        self.waits.iter().filter(|w| w.agent_id == agent).min_by_key(|w| order.iter().position(|o| *o == w.state))
    }
}

/// 待ちの種類の名前。記録と同じ語で出す。
pub fn wait_name(state: WaitState) -> &'static str {
    match state {
        WaitState::Cycle => "cycle",
        WaitState::Unobservable => "unobservable",
        WaitState::Stopped => "stopped",
        WaitState::User => "user",
        WaitState::NextInput => "next input",
        WaitState::Agent => "agent",
    }
}

fn stuck(wait: &Wait) -> bool {
    matches!(wait.state, WaitState::Cycle | WaitState::Unobservable | WaitState::Stopped)
}

/// 選んだ行を見分けるもの。並びや状態が変わっても、同じ相手を指す。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Key {
    Agent(String),
    Pane(String),
    /// まだ作っていない Master。開くときに作る
    Master,
}

impl Key {
    pub fn json(&self) -> Value {
        match self {
            Self::Agent(id) => json!(["agent", id]),
            Self::Pane(id) => json!(["pane", id]),
            Self::Master => json!(["master", ""]),
        }
    }
    pub fn parse(value: &Value) -> Option<Key> {
        let id = value[1].as_str()?.to_string();
        match value[0].as_str()? {
            "agent" => Some(Self::Agent(id)),
            "pane" => Some(Self::Pane(id)),
            "master" => Some(Self::Master),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Master か Parent
    Session,
    /// 担当と、Master の呼び出し先。何を任せているかを見せるだけで、選べない
    Sub,
    /// エージェントの居ない tmux のペイン
    Pane,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tone {
    #[default]
    Plain,
    Busy,
    Idle,
    Waiting,
    Bad,
    Dim,
}

/// 右端に寄せる文。tone が Plain なら、行の色で出す。
pub type Segment = (String, Tone);

#[derive(Debug, Clone)]
pub struct Row {
    pub key: Key,
    pub kind: Kind,
    /// 案内の文に出す題
    pub title: String,
    pub left: String,
    pub tree: &'static str,
    /// 右端に寄せる文の候補。長いものから並べ、収まる最初のものを使う
    pub right: Vec<Vec<Segment>>,
    pub tone: Tone,
    pub state: Option<AgentState>,
    pub ended: bool,
    /// 右に借りてくる tmux のペイン。無ければ、右の会話の画面に出す
    pub pane: Option<String>,
    /// 製品の CLI で動く親なら、いま見えた様子
    pub product: Option<Product>,
    pub folder: String,
}

impl Row {
    pub fn selectable(&self) -> bool {
        self.kind != Kind::Sub
    }
    pub fn agent(&self) -> Option<&str> {
        match &self.key {
            Key::Agent(id) => Some(id),
            Key::Pane(_) | Key::Master => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Group {
    pub name: String,
    pub project: Option<Project>,
    pub rows: Vec<Row>,
    pub right: String,
    pub tone: Tone,
}

impl Group {
    /// Project を選んだときに最初に指す行。会話があればそれ、無ければ最初の行。
    pub fn first(&self) -> Option<&Row> {
        self.rows.iter().find(|r| r.kind == Kind::Session).or_else(|| self.rows.iter().find(|r| r.selectable()))
    }
    pub fn find(&self, key: &Key) -> Option<&Row> {
        self.rows.iter().find(|r| r.selectable() && r.key == *key)
    }
}

/// 稼働と経過。経過は右に揃える。
pub fn state_text(state: &str, since: &str) -> String {
    format!("{state:<5} {since:>3}")
}

pub fn join(segments: &[Segment]) -> String {
    segments.iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>().join("  ")
}

/// Project のメインフォルダから見た、作業する場所。メインフォルダそのものなら空。
fn label(cwd: &str, project: Option<&Project>) -> String {
    let inside = project.and_then(|p| Path::new(cwd).strip_prefix(&p.root).ok()).map(|p| p.display().to_string());
    inside.filter(|p| !p.is_empty()).map(|p| format!("[{p}] ")).unwrap_or_default()
}

fn tone_of(state: AgentState) -> Tone {
    match state {
        AgentState::Running | AgentState::Runnable => Tone::Busy,
        AgentState::Idle => Tone::Idle,
        AgentState::Failed | AgentState::Unknown => Tone::Bad,
        AgentState::Stopped => Tone::Dim,
    }
}

pub fn plural(n: i64, one: &str) -> String {
    format!("{n} {one}{}", if n == 1 { "" } else { "s" })
}

/// コンテキスト量を警告の色で出すか。
fn heavy(agent: &Agent, tokens: u64, now: i64) -> bool {
    let cold = agent.state == AgentState::Idle && agent.state_since != 0 && now - agent.state_since >= WARN_IDLE_MS;
    tokens >= WARN_TOKENS || (cold && tokens >= WARN_IDLE_TOKENS)
}

fn session(seen: &Seen, records: &Records, project: Option<&Project>, pane: Option<&Pane>) -> Row {
    let (a, now) = (&seen.agent, records.at);
    let ended = a.state == AgentState::Stopped;
    let state = (state_text(a.state.as_str(), &if ended { String::new() } else { elapsed(a.state_since, now) }), if tone_of(a.state) == Tone::Bad { Tone::Bad } else { Tone::Plain });
    let tags: Vec<Segment> = seen.tasks.first().map(|t| (clip(&format!("#{t}"), 7), Tone::Plain)).into_iter().collect();
    let (mut counts, mut short) = (vec![], vec![]);
    if a.unread > 0 {
        counts.push((format!("{} unread", a.unread), Tone::Plain));
        short.push((format!("{}u", a.unread), Tone::Plain));
    }
    if a.open_questions > 0 {
        counts.push((plural(a.open_questions, "question"), Tone::Waiting));
        short.push((format!("{}q", a.open_questions), Tone::Waiting));
    }
    if seen.approvals > 0 {
        counts.push((plural(seen.approvals, "approval"), Tone::Waiting));
        short.push((format!("{}a", seen.approvals), Tone::Waiting));
    }
    let product = records.products.get(&a.id);
    if product.is_some_and(|p| p.approval) {
        [&mut counts, &mut short].into_iter().for_each(|tags| tags.push(("approval".into(), Tone::Waiting)));
    }
    // 誰の返事を待っているか。本人を待つものは、質問と承認の数で分かる
    let wait = records.wait(&a.id).filter(|w| w.state != WaitState::User || (a.open_questions == 0 && seen.approvals == 0));
    let on = |w: &Wait| match w.on.first().and_then(|r| records.holders.get(r)) {
        Some((agent, _)) if w.state == WaitState::Agent => clip(&records.title(agent), 16),
        _ => wait_name(w.state).to_string(),
    };
    let waits: Vec<Segment> = wait.iter().map(|w| (format!("waits: {}", on(w)), if stuck(w) { Tone::Bad } else { Tone::Plain })).collect();
    let bad: Vec<Segment> = wait.iter().filter(|w| stuck(w)).map(|w| (wait_name(w.state).to_string(), Tone::Bad)).collect();
    // モデルの頭文字とコンテキスト量(F:214k)。狭ければ量だけにする
    let info = product.filter(|_| !ended).map(|p| &p.info).filter(|i| i.tokens > 0);
    let context = |compact: bool| -> Vec<Segment> {
        let tag = |i: &Info| match i.model.chars().next().filter(|_| !compact) {
            Some(c) => format!("{}:{}", c.to_ascii_uppercase(), format_tokens(i.tokens)),
            None => format_tokens(i.tokens),
        };
        info.iter().map(|i| (tag(i), if heavy(a, i.tokens, now) { Tone::Bad } else { Tone::Plain })).collect()
    };
    let (model, amount) = (context(false), context(true));
    let with = |parts: &[&[Segment]]| parts.iter().flat_map(|p| p.iter().cloned()).chain([state.clone()]).collect::<Vec<_>>();
    let role = if a.role == Role::Master { "Master " } else { "Parent " };
    let title = records.title(&a.id);
    // Master の題は、役割の名前と同じ
    let name = if a.role == Role::Master && title == "Master" { "" } else { &title };
    // 題は切れることがあるので、印は前に置く
    let fork = if a.forked_from.is_some() { "[fork] " } else { "" };
    Row {
        key: Key::Agent(a.id.clone()),
        kind: Kind::Session,
        left: format!("{role}{fork}{}{name}", if name.is_empty() { String::new() } else { label(&a.cwd, project) }).trim_end().to_string(),
        title,
        tree: "",
        right: vec![
            with(&[&tags, &counts, &waits, &model]),
            with(&[&tags, &counts, &waits, &amount]),
            with(&[&counts, &waits, &amount]),
            with(&[&short, &bad, &amount]),
            with(&[&short, &bad]),
            with(&[&short]),
            with(&[]),
        ],
        tone: tone_of(a.state),
        state: Some(a.state),
        ended,
        pane: pane.filter(|_| !product.is_some_and(|p| p.mismatch)).map(|p| p.id.clone()),
        product: product.cloned(),
        folder: a.cwd.clone(),
    }
}

/// 右端の状態だけを持つ、選べない行。
fn beneath(agent: &str, left: String, shown: &str, tone: Tone, done: bool) -> Row {
    Row {
        key: Key::Agent(agent.into()),
        kind: Kind::Sub,
        title: left.clone(),
        left,
        tree: "",
        right: vec![vec![(shown.to_string(), Tone::Plain)]],
        tone,
        state: None,
        ended: done,
        pane: None,
        product: None,
        folder: String::new(),
    }
}

fn sub(seen: &Seen, records: &Records) -> Row {
    let a = &seen.agent;
    let busy = matches!(a.state, AgentState::Running | AgentState::Runnable);
    // 動いていなければ、依頼がどう終わったかのほうを出す
    let (shown, done) = match seen.request {
        Some(r) if a.state == AgentState::Idle => (r.as_str(), r.finished()),
        _ => (a.state.as_str(), !busy && a.state != AgentState::Unknown),
    };
    let bad = matches!(a.state, AgentState::Failed | AgentState::Unknown) || (!busy && seen.request == Some(RequestState::Failed));
    let title = records.title(&a.id);
    if let Some(wait) = records.wait(&a.id).filter(|w| stuck(w)) {
        return beneath(&a.id, title, &format!("waits: {}", wait_name(wait.state)), Tone::Bad, false);
    }
    let tone = if bad { Tone::Bad } else if busy { Tone::Busy } else if done { Tone::Dim } else { Tone::Waiting };
    beneath(&a.id, title, shown, tone, done)
}

/// Master の呼び出し先。相手ごとに、終わっていない依頼か、最後の依頼の状態を出す。
fn calls(records: &Records, all: bool) -> Vec<Row> {
    let (mut rows, mut ended): (Vec<Row>, usize) = (vec![], 0);
    for call in &records.calls {
        if rows.iter().any(|r| r.agent() == Some(&call.agent)) {
            continue;
        }
        let done = call.state.finished();
        ended += done as usize;
        if done && !all && ended > RECENT_ENDED {
            continue;
        }
        let project = records.seen(&call.agent).map(|s| s.agent.project.clone()).unwrap_or_default();
        let tone = match call.state {
            RequestState::Failed => Tone::Bad,
            RequestState::Working => Tone::Busy,
            _ if done => Tone::Dim,
            _ => Tone::Waiting,
        };
        rows.push(beneath(&call.agent, format!("{project} / {}", records.title(&call.agent)), call.state.as_str(), tone, done));
    }
    branches(&mut rows);
    rows
}

fn branches(rows: &mut [Row]) {
    let last = rows.len().saturating_sub(1);
    rows.iter_mut().enumerate().for_each(|(i, r)| r.tree = if i == last { "└ " } else { "├ " });
}

fn group_of<'a>(seen: &Seen, records: &'a Records) -> Option<&'a Project> {
    let projects = &records.config.projects;
    // m か project assign で変えた所属。無くなった Project なら、元の所属に出す
    let moved = records.moved.get(&seen.agent.id).and_then(|name| projects.iter().find(|p| p.name == *name));
    // 名前を変えた直後は、記録の名前がまだ古い。フォルダのほうを先に見る
    let root = Path::new(&seen.root);
    moved.or_else(|| projects.iter().find(|p| p.root == root)).or_else(|| projects.iter().find(|p| p.name == seen.agent.project))
}

/// 並びは現行と同じ。入力を待っているものを待ちの長い順に、次に動いているもの、最後に止めたものを新しい順に置く。
fn order<'a>(seen: &'a Seen, records: &Records) -> (u8, i64, &'a str) {
    let a = &seen.agent;
    match a.state {
        // 製品の画面で本人を待っている
        AgentState::Running if records.products.get(&a.id).is_some_and(|p| p.approval) => (0, a.state_since, &a.id),
        AgentState::Idle | AgentState::Failed | AgentState::Unknown => (0, a.state_since, &a.id),
        AgentState::Running | AgentState::Runnable => (1, a.state_since, &a.id),
        AgentState::Stopped => (2, -a.state_since, &a.id),
    }
}

/// 前に出していた並びのままにする。担当は、親の行に付いて動く。新しいものは後ろに置く。
pub fn hold(groups: &mut [Group], before: &[Group]) {
    for group in groups {
        let Some(old) = before.iter().find(|g| g.name == group.name) else { continue };
        let mut blocks: Vec<Vec<Row>> = vec![];
        for row in std::mem::take(&mut group.rows) {
            match blocks.last_mut() {
                Some(block) if !row.selectable() => block.push(row),
                _ => blocks.push(vec![row]),
            }
        }
        blocks.sort_by_key(|b| old.rows.iter().position(|r| r.selectable() && r.key == b[0].key).unwrap_or(usize::MAX));
        group.rows = blocks.into_iter().flatten().collect();
    }
}

/// Project ごとの行。open は、終わった subs(Master なら呼び出し先)も全部出す親の ID。keep は、件数から外れても出しておく行。
pub fn build(records: &Records, panes: &[Pane], all_ended: bool, open: &BTreeSet<String>, plain: bool, keep: Option<&Key>) -> Vec<Group> {
    let config = &records.config;
    let names = || std::iter::once(MASTER).chain(config.projects.iter().map(|p| p.name.as_str())).chain([OTHER]);
    let mut groups: Vec<Group> = names()
        .map(|name| Group { name: name.to_string(), project: config.projects.iter().find(|p| p.name == name).cloned(), rows: vec![], right: String::new(), tone: Tone::Plain })
        .collect();
    // 終わった後の出力が残っているペインより、動いているものを先に見る
    let pane_of = |id: &str| panes.iter().filter(|p| p.agent == id).min_by_key(|p| p.dead);
    let (mut live, mut ended): (Vec<(usize, &Seen)>, Vec<(usize, &Seen)>) = (vec![], vec![]);
    let place = |name: &str| names().position(|n| n == name).unwrap_or(0);
    for seen in &records.seen {
        let at = match seen.agent.role {
            Role::Sub => continue,
            Role::Master => 0,
            Role::Parent => place(group_of(seen, records).map_or(OTHER, |p| &p.name)),
        };
        if seen.agent.state == AgentState::Stopped { ended.push((at, seen)) } else { live.push((at, seen)) }
    }
    for rows in [&mut live, &mut ended] {
        rows.sort_by(|a, b| order(a.1, records).cmp(&order(b.1, records)));
    }
    let mut orphans: Vec<&Seen> = records.seen.iter().filter(|s| s.agent.role == Role::Sub).collect();
    // 親の subs。終わったものは、open に入れた親の下にだけ出す。Master で出し入れするのは呼び出し先だけ
    let mut take = |parent: &Agent| {
        let owner = parent.id.as_str();
        let closed = parent.state == AgentState::Stopped || records.products.get(owner).is_some_and(|p| p.closed);
        let mut rows: Vec<Row> = vec![];
        orphans.retain(|s| {
            let mine = s.agent.owner_id.as_deref() == Some(owner);
            if mine {
                rows.push(sub(s, records));
            }
            !mine
        });
        for s in records.subs.get(owner).into_iter().flatten() {
            // 閉じた親への質問は、meme-workflow の一覧と同じく、終わったものとして扱う
            let (state, finished) = if closed && s.state == "waiting_input" { ("succeeded", true) } else { (s.state.as_str(), s.finished) };
            let tone = if state == "running" { Tone::Busy } else { Tone::Dim };
            rows.push(beneath(owner, s.title.clone(), state, tone, finished));
        }
        let all = parent.role != Role::Master && open.contains(owner);
        rows.retain(|r| all || !r.ended);
        branches(&mut rows);
        rows
    };
    if !records.seen.iter().any(|s| s.agent.role == Role::Master && s.agent.transferred_to.is_none()) {
        groups[0].rows.push(Row {
            key: Key::Master,
            kind: Kind::Session,
            title: "Master".into(),
            left: "Master".into(),
            tree: "",
            right: vec![vec![("not started".into(), Tone::Dim)]],
            tone: Tone::Dim,
            state: None,
            ended: false,
            pane: None,
            product: None,
            folder: String::new(),
        });
    }
    for (at, seen) in live {
        let row = session(seen, records, groups[at].project.as_ref(), pane_of(&seen.agent.id));
        groups[at].rows.push(row);
        if seen.agent.role == Role::Master {
            groups[at].rows.extend(calls(records, open.contains(&seen.agent.id)));
        }
        groups[at].rows.extend(take(&seen.agent));
    }
    for pane in panes.iter().filter(|p| p.free()) {
        let key = Key::Pane(pane.id.clone());
        if pane.agent.is_empty() && (plain || keep == Some(&key)) {
            let project = config.project_at(&normalize(&pane.path));
            let at = place(project.map_or(OTHER, |p| &p.name));
            let left = format!("{}{}  {}", label(&pane.path, project), line(&pane.command), short_path(Path::new(&pane.path)));
            groups[at].rows.push(Row {
                key,
                kind: Kind::Pane,
                title: left.clone(),
                left,
                tree: "",
                right: vec![],
                tone: Tone::Dim,
                state: None,
                ended: false,
                pane: Some(pane.id.clone()),
                product: None,
                folder: pane.path.clone(),
            });
        }
    }
    let mut shown = vec![0; groups.len()];
    for (at, seen) in ended {
        let kept = keep.is_some_and(|k| *k == Key::Agent(seen.agent.id.clone()));
        if all_ended || shown[at] < RECENT_ENDED || kept {
            shown[at] += 1;
            let row = session(seen, records, groups[at].project.as_ref(), pane_of(&seen.agent.id));
            groups[at].rows.push(row);
            // 交代した前の Master の下に、いまの Master の呼び出し先を出さない
            if seen.agent.role == Role::Master && seen.agent.transferred_to.is_none() {
                groups[at].rows.extend(calls(records, open.contains(&seen.agent.id)));
            }
            groups[at].rows.extend(take(&seen.agent));
        }
    }
    let projects = !config.projects.is_empty();
    groups.retain(|g| g.project.is_some() || !g.rows.is_empty() || (g.name == OTHER && !projects));
    for group in &mut groups {
        (group.right, group.tone) = summary(group, records);
    }
    groups
}

/// Project の行の右端に出す要約。異常、入力を待つ時間が一番長いもの、動いているものの順に1つ選び、残りの数を付ける。
fn summary(group: &Group, records: &Records) -> (String, Tone) {
    let live: Vec<&Seen> = group.rows.iter().filter(|r| r.kind == Kind::Session && !r.ended).filter_map(|r| records.seen(r.agent()?)).collect();
    let order = |s: &&&Seen| {
        let first = match s.agent.state {
            AgentState::Failed | AgentState::Unknown => 0,
            AgentState::Idle => 1,
            _ => 2,
        };
        (first, s.agent.state_since)
    };
    let Some(chosen) = live.iter().min_by_key(order) else { return (String::new(), Tone::Plain) };
    let mut out = state_text(chosen.agent.state.as_str(), &elapsed(chosen.agent.state_since, records.at));
    if live.len() > 1 {
        out = format!("+{}  {out}", live.len() - 1);
    }
    let unread: i64 = live.iter().map(|s| s.agent.unread).sum();
    if unread > 0 {
        out = format!("{unread} unread {out}");
    }
    (out, tone_of(chosen.agent.state))
}

/// Project の設定。一覧が Project の行にあるとき、下段に出す。
pub fn project_lines(group: &Group, room: usize) -> Vec<String> {
    let sessions: Vec<&Row> = group.rows.iter().filter(|r| r.kind == Kind::Session).collect();
    let ended = sessions.iter().filter(|r| r.ended).count();
    let active = sessions.iter().filter(|r| !r.ended && r.key != Key::Master).count();
    let count = format!("sessions: {active} active, {ended} ended shown");
    let Some(project) = &group.project else {
        let about = if group.name == MASTER { "Takes requests and passes them to parents." } else { "Sessions that belong to no project." };
        return vec![format!("# {}", group.name), about.into(), String::new(), count, String::new(), "N: new project".into()];
    };
    // 長いパスは後ろだけを出し、送った先で全文も読めるようにする
    let mut full = vec![];
    let mut folder = |label: String, path: String, prefix: String| {
        if width(&prefix) + width(&path) > room {
            let short = super::text::tail(&path, room.saturating_sub(width(&prefix)).max(1));
            full.extend([format!("# {label}"), path]);
            return prefix + &short;
        }
        prefix + &path
    };
    let missing = if project.root.is_dir() { "" } else { " (missing)" };
    let mut out = vec![format!("# {}", project.name), "# Primary folder (one required)".into()];
    out.push(folder("Primary folder".into(), short_path(&project.root) + missing, "  ".into()));
    out.push("# Additional folders (optional)".into());
    if project.subdirs.is_empty() {
        out.push("  None".into());
    }
    for (i, sub) in project.subdirs.iter().enumerate() {
        out.push(folder(format!("Additional folder {}", i + 1), sub.clone(), format!(" {:>2}  ", i + 1)));
    }
    let or = |text: &str, none: &str| if text.is_empty() { none.to_string() } else { text.to_string() };
    out.extend([
        String::new(),
        format!("Description  {}", or(&project.description, "None")),
        format!("Model        {}", or(&project.default_model, "Default")),
        count,
        String::new(),
        "e: edit settings   N: new project".into(),
    ]);
    out.extend(full);
    out
}
