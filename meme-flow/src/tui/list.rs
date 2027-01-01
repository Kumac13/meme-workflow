//! 記録と tmux のペインから、一覧の行を組み立てる。DB にも tmux にも触らない。

use std::path::Path;

use serde_json::{Value, json};

use super::text::{clip, elapsed, line, width};
use super::tmux::Pane;
use crate::config::{Config, Project, normalize, short_path};
use crate::store::view::Seen;
use crate::types::{AgentState, RequestState, Role};

/// Master のまとまり。一覧の最初に出す。
pub const MASTER: &str = "(master)";
/// どの Project にも入らないもののまとまり。
pub const OTHER: &str = "(other)";
/// Project ごとに、既定で出す終了済みの数。
pub const RECENT_ENDED: usize = 3;

/// 一覧に出す記録。
#[derive(Debug, Clone, Default)]
pub struct Records {
    pub seen: Vec<Seen>,
    pub config: Config,
    /// 管理プロセスが動いているか
    pub manager: bool,
    pub at: i64,
}

impl Records {
    pub fn seen(&self, id: &str) -> Option<&Seen> {
        self.seen.iter().find(|s| s.agent.id == id)
    }
    pub fn title(&self, id: &str) -> String {
        self.seen(id).map_or_else(|| short_id(id), title)
    }
}

fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}

pub fn title(seen: &Seen) -> String {
    Some(line(&seen.agent.title)).filter(|t| !t.is_empty()).unwrap_or_else(|| short_id(&seen.agent.id))
}

/// 選んだ行を見分けるもの。並びや状態が変わっても、同じ相手を指す。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Key {
    Agent(String),
    Pane(String),
}

impl Key {
    pub fn json(&self) -> Value {
        match self {
            Self::Agent(id) => json!(["agent", id]),
            Self::Pane(id) => json!(["pane", id]),
        }
    }
    pub fn parse(value: &Value) -> Option<Key> {
        let id = value[1].as_str()?.to_string();
        match value[0].as_str()? {
            "agent" => Some(Self::Agent(id)),
            "pane" => Some(Self::Pane(id)),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Master か Parent
    Session,
    /// 担当。親が何を任せているかを見せるだけで、選べない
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
    pub folder: String,
}

impl Row {
    pub fn selectable(&self) -> bool {
        self.kind != Kind::Sub
    }
    pub fn agent(&self) -> Option<&str> {
        match &self.key {
            Key::Agent(id) => Some(id),
            Key::Pane(_) => None,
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

fn session(seen: &Seen, project: Option<&Project>, pane: Option<&Pane>, now: i64) -> Row {
    let a = &seen.agent;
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
    let with = |parts: &[&[Segment]]| parts.iter().flat_map(|p| p.iter().cloned()).chain([state.clone()]).collect::<Vec<_>>();
    let role = if a.role == Role::Master { "Master " } else { "Parent " };
    let title = title(seen);
    Row {
        key: Key::Agent(a.id.clone()),
        kind: Kind::Session,
        left: format!("{role}{}{title}", label(&a.cwd, project)),
        title,
        tree: "",
        right: vec![with(&[&tags, &counts]), with(&[&counts]), with(&[&short]), with(&[])],
        tone: tone_of(a.state),
        state: Some(a.state),
        ended,
        pane: pane.map(|p| p.id.clone()),
        folder: a.cwd.clone(),
    }
}

fn sub(seen: &Seen) -> Row {
    let a = &seen.agent;
    let busy = matches!(a.state, AgentState::Running | AgentState::Runnable);
    // 動いていなければ、依頼がどう終わったかのほうを出す
    let (shown, done) = match seen.request {
        Some(r) if a.state == AgentState::Idle => (r.as_str(), r.finished()),
        _ => (a.state.as_str(), !busy && !matches!(a.state, AgentState::Failed | AgentState::Unknown)),
    };
    let bad = matches!(a.state, AgentState::Failed | AgentState::Unknown) || (!busy && seen.request == Some(RequestState::Failed));
    let tone = if bad { Tone::Bad } else if busy { Tone::Busy } else if done { Tone::Dim } else { Tone::Waiting };
    Row {
        key: Key::Agent(a.id.clone()),
        kind: Kind::Sub,
        title: title(seen),
        left: title(seen),
        tree: "",
        right: vec![vec![(shown.to_string(), Tone::Plain)]],
        tone,
        state: Some(a.state),
        ended: done,
        pane: None,
        folder: a.cwd.clone(),
    }
}

fn group_of<'a>(seen: &Seen, config: &'a Config) -> Option<&'a Project> {
    // 名前を変えた直後は、記録の名前がまだ古い。フォルダのほうを先に見る
    let root = Path::new(&seen.root);
    config.projects.iter().find(|p| p.root == root).or_else(|| config.projects.iter().find(|p| p.name == seen.agent.project))
}

/// Project ごとの行。並びは作った順で、状態が変わっても入れ替えない(着信で、選んでいる行が動かないように)。
/// 止めたものは後ろに、新しい順で置く。keep は、件数から外れても出しておく行。
pub fn build(records: &Records, panes: &[Pane], all_ended: bool, plain: bool, keep: Option<&Key>) -> Vec<Group> {
    let (config, now) = (&records.config, records.at);
    let names = || std::iter::once(MASTER).chain(config.projects.iter().map(|p| p.name.as_str())).chain([OTHER]);
    let mut groups: Vec<Group> = names()
        .map(|name| Group { name: name.to_string(), project: config.projects.iter().find(|p| p.name == name).cloned(), rows: vec![], right: String::new(), tone: Tone::Plain })
        .collect();
    let pane_of = |id: &str| panes.iter().find(|p| p.agent == id);
    let (mut live, mut ended): (Vec<(usize, &Seen)>, Vec<(usize, &Seen)>) = (vec![], vec![]);
    let place = |name: &str| names().position(|n| n == name).unwrap_or(0);
    for seen in &records.seen {
        let at = match seen.agent.role {
            Role::Sub => continue,
            Role::Master => 0,
            Role::Parent => place(group_of(seen, config).map_or(OTHER, |p| &p.name)),
        };
        if seen.agent.state == AgentState::Stopped { ended.push((at, seen)) } else { live.push((at, seen)) }
    }
    ended.sort_by_key(|(_, s)| -s.agent.state_since);
    let mut orphans: Vec<&Seen> = records.seen.iter().filter(|s| s.agent.role == Role::Sub).collect();
    let mut take = |owner: &str| {
        let mut rows: Vec<Row> = vec![];
        orphans.retain(|s| {
            let mine = s.agent.owner_id.as_deref() == Some(owner);
            if mine {
                rows.push(sub(s));
            }
            !mine
        });
        rows.retain(|r| all_ended || !r.ended);
        let last = rows.len().saturating_sub(1);
        rows.iter_mut().enumerate().for_each(|(i, r)| r.tree = if i == last { "└ " } else { "├ " });
        rows
    };
    for (at, seen) in live {
        let row = session(seen, groups[at].project.as_ref(), pane_of(&seen.agent.id), now);
        groups[at].rows.push(row);
        groups[at].rows.extend(take(&seen.agent.id));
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
                folder: pane.path.clone(),
            });
        }
    }
    let mut shown = vec![0; groups.len()];
    for (at, seen) in ended {
        let kept = keep.is_some_and(|k| *k == Key::Agent(seen.agent.id.clone()));
        if all_ended || shown[at] < RECENT_ENDED || kept {
            shown[at] += 1;
            let row = session(seen, groups[at].project.as_ref(), pane_of(&seen.agent.id), now);
            groups[at].rows.push(row);
            groups[at].rows.extend(take(&seen.agent.id));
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
    let count = format!("sessions: {} active, {ended} ended shown", sessions.len() - ended);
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
