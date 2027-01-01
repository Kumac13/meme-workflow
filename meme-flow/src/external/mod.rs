//! 製品の CLI(Claude Code、Codex)で動く親。起動して見届けるだけで、モデルの入力は作らず、画面にも何も打ち込まない。

pub mod command;
pub mod process;
pub mod product;
pub mod tmux;

use std::collections::HashMap;
use std::thread;
use std::time::{Duration, Instant};

use serde::{Serialize, Serializer};

use crate::config::Project;
use crate::store::external::{External, Reserve};
use crate::store::{Agent, Store};
use crate::types::*;
use command::Start;
use process::Processes;
use product::Homes;
use tmux::{Pane, Place, Tmux};

/// 起動してから、製品が自分の記録を書くまで待つ時間。過ぎても分からなければ「分からない」にする。
const GRACE_MS: i64 = 30_000;
/// 開いた後に、起動を見届ける時間。過ぎたら starting のまま返す。
const SETTLE: Duration = Duration::from_secs(3);

/// 名前と文の対応を1か所に書く列挙。
macro_rules! named {
    ($(#[$doc:meta])* $name:ident { $($(#[$vdoc:meta])* $variant:ident = $text:literal),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum $name { $($(#[$vdoc])* $variant),+ }
        impl $name {
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $text),+ }
            }
            pub fn parse(text: &str) -> Option<Self> {
                match text { $($text => Some(Self::$variant),)+ _ => None }
            }
        }
        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> { s.serialize_str(self.as_str()) }
        }
    };
}

named!(Provider { Claude = "claude", Codex = "codex" });

named!(
    /// 製品の会話の、いまの状態。
    Status {
        /// 起動の途中
        Starting = "starting",
        /// 発言を待っている
        Idle = "idle",
        Busy = "busy",
        /// 画面で、人の承認か返事を待っている
        Approval = "approval",
        /// 製品が終わった
        Ended = "ended",
        /// 終わりを見届ける前に、ペインが消えた
        Gone = "gone",
        /// 観測できない。終わったとは限らない
        Unknown = "unknown",
    }
);

impl Status {
    /// 次の入力時に読める状態か。
    pub fn open(self) -> bool {
        matches!(self, Self::Starting | Self::Idle | Self::Busy | Self::Approval)
    }

    /// エージェントとしての状態。
    pub fn agent(self) -> AgentState {
        match self {
            Self::Busy => AgentState::Running,
            Self::Starting | Self::Idle | Self::Approval => AgentState::Idle,
            Self::Ended | Self::Gone => AgentState::Stopped,
            Self::Unknown => AgentState::Unknown,
        }
    }
}

/// いま見えたもの。
#[derive(Debug, Clone, PartialEq)]
pub struct Seen {
    pub status: Status,
    /// いま開いている会話。製品の中で切り替えれば変わる
    pub conversation: Option<String>,
    pub exit: Option<i64>,
    /// 画面に出せるペイン。終わった後に出力が残っているものも入る
    pub place: Option<Place>,
}

/// 1回の観測で使うもの。tmux とプロセスの一覧を、親ごとに読み直さない。
struct Observer {
    homes: Homes,
    processes: Option<Processes>,
    panes: HashMap<String, Result<HashMap<String, Pane>>>,
}

impl Observer {
    fn new() -> Observer {
        Observer { homes: Homes::from_env(), processes: Processes::read(), panes: HashMap::new() }
    }

    fn look(&mut self, e: &External) -> Seen {
        let none = |status| Seen { status, conversation: None, exit: e.exit, place: None };
        let starting = now_ms() - e.launched_at < GRACE_MS;
        let gone = if e.status == Status::Ended { Status::Ended } else { Status::Gone };
        if e.launching && starting {
            return none(Status::Starting);
        }
        if e.pane.is_none() {
            return none(gone);
        }
        let panes = self.panes.entry(e.socket.clone()).or_insert_with(|| Tmux::at(&e.socket).panes());
        let Ok(panes) = panes else { return none(Status::Unknown) };
        let Some(pane) = panes.get(&e.agent) else { return none(gone) };
        let seen = |status, conversation| Seen { status, conversation, exit: pane.exit, place: Some(pane.place.clone()) };
        if pane.dead {
            return seen(Status::Ended, None);
        }
        let found = match e.provider {
            Provider::Claude => {
                let inside = self.processes.as_ref().zip(pane.pid).and_then(|(all, root)| self.homes.claude_in(all, root));
                inside.map(|(id, status)| (Some(id), status))
            }
            Provider::Codex => self.homes.codex_in(&pane.title),
        };
        match found {
            Some((id, Status::Unknown)) => seen(if starting { Status::Starting } else { Status::Unknown }, id),
            Some((id, status)) => seen(status, id),
            None => seen(if starting { Status::Starting } else { Status::Unknown }, None),
        }
    }
}

/// 製品で動く親すべての、いまの状態。読むだけで、記録は変えない。
pub fn observe(store: &Store) -> Result<HashMap<String, (External, Seen)>> {
    let all = store.externals()?;
    if all.is_empty() {
        return Ok(HashMap::new());
    }
    let mut observer = Observer::new();
    Ok(all.into_iter().map(|e| (e.agent.clone(), (e.clone(), observer.look(&e)))).collect())
}

/// いまの状態を記録に写す。Codex の会話の ID は、開いている間にしか分からない。画面か管理側から、ときどき呼ぶ。
pub fn sync(store: &mut Store) -> Result<HashMap<String, (External, Seen)>> {
    let mut seen = observe(store)?;
    for (agent, (external, seen)) in &mut seen {
        store.observed(agent, external, seen)?;
        *external = store.external(agent)?.unwrap_or_else(|| external.clone());
    }
    Ok(seen)
}

/// 画面の右に出すペイン。製品で動く親でないか、ペインが無ければ None。
pub fn place(store: &Store, agent: &str) -> Result<Option<Place>> {
    Ok(store.external(agent)?.and_then(|e| Observer::new().look(&e).place))
}

/// どの親を開くか。
pub enum Which<'a> {
    /// 新しい親
    New,
    /// Project で最後に選んだ、その製品の親。無ければ作る
    Last,
    /// 決まった親
    Agent(&'a str),
}

pub struct Open<'a> {
    pub project: &'a Project,
    pub provider: Provider,
    pub which: Which<'a>,
    /// None なら、前と同じか、製品の設定のまま
    pub model: Option<&'a str>,
}

pub struct Opened {
    pub agent: Agent,
    pub external: External,
    pub seen: Seen,
    pub created: bool,
    /// 製品を起動した。false なら、もう開いていた
    pub launched: bool,
}

/// 起動するコマンドを組み立てるもの。試験では、無害なコマンドに替える。
pub type Launch<'a> = dyn Fn(&Start) -> Result<Vec<String>> + 'a;

/// 親を開く。開いていればそのまま選び、終わっていれば同じ会話を続ける。同じ親を二重に起動しない。
pub fn open(store: &mut Store, by: &Principal, ask: &Open, launch: &Launch) -> Result<Opened> {
    if ask.model.is_some_and(|m| m.trim().is_empty() || m.starts_with('-')) {
        return Err(Error::invalid("Invalid model"));
    }
    let before = match ask.which {
        Which::New => None,
        Which::Last => store.last_parent_on(&ask.project.root, ask.provider.as_str())?,
        Which::Agent(id) => Some(store.agent(id)?),
    };
    let mut observer = Observer::new();
    let known = match &before {
        Some(agent) => store.external(&agent.id)?.map(|e| (e.clone(), observer.look(&e))),
        None => None,
    };
    if let (Some(agent), Some((external, seen))) = (&before, &known) {
        let unreadable = seen.status == Status::Unknown && seen.place.is_none();
        if unreadable {
            return Err(Error { retryable: true, ..Error::unavailable("The running state cannot be observed, so nothing was started. Check tmux, or use --new") });
        }
        if seen.status.open() || seen.status == Status::Unknown {
            if let Some(asked) = ask.model.filter(|m| *m != agent.model) {
                return Err(Error::conflict(format!("This parent is open with the model \"{}\", not \"{asked}\". Stop it first, or use --new", agent.model)));
            }
            store.observed(&agent.id, external, seen)?;
            store.select(&agent.id)?;
            return opened(store, &agent.id, seen.clone(), false, false);
        }
    }
    if !ask.project.root.is_dir() || before.as_ref().is_some_and(|a| ask.project.root != std::path::Path::new(&a.cwd)) {
        return Err(Error::unavailable("Project root changed or missing. Check settings or use --new"));
    }
    let id = before.as_ref().map_or_else(new_id, |a| a.id.clone());
    let conversation = known.as_ref().and_then(|(e, _)| e.conversation.clone());
    let resume = conversation.as_ref().is_some_and(|c| observer.homes.has(ask.provider, c));
    let start = Start {
        agent: id.clone(),
        provider: ask.provider,
        conversation: match ask.provider {
            // 一度も発言していない会話の ID は、そのまま使える
            Provider::Claude => Some(conversation.unwrap_or_else(new_id)),
            Provider::Codex => conversation.filter(|_| resume),
        },
        resume,
        model: ask.model.map(String::from).or_else(|| before.as_ref().map(|a| a.model.clone())).unwrap_or_default(),
    };
    let argv = launch(&start)?;
    let reserve = Reserve { project: ask.project, start: &start, before: known.as_ref().map(|(e, _)| e), last: matches!(ask.which, Which::Last) };
    let token = store.reserve_external(by, &reserve)?;
    if let Some((External { socket, pane: Some(pane), .. }, Seen { place: Some(_), .. })) = &known {
        // 前に失敗したときの出力が残っているペイン
        let _ = Tmux::at(socket).close(pane, &id);
    }
    let pane = match Tmux::here().open(&ask.project.name, &ask.project.root, &argv, &id) {
        Ok(pane) => pane,
        Err(e) => {
            store.release_external(&id, &token, before.is_none())?;
            return Err(e);
        }
    };
    let started = pane.pid.and_then(|pid| Processes::read()?.get(pid).map(|p| p.started.clone())).unwrap_or_default();
    store.launched(&id, &token, &pane.place, pane.pid, &started)?;
    let until = Instant::now() + SETTLE;
    let seen = loop {
        let external = store.external(&id)?.ok_or_else(|| Error::not_found("Unknown agent"))?;
        let seen = Observer::new().look(&external);
        if seen.status != Status::Starting || Instant::now() > until {
            store.observed(&id, &external, &seen)?;
            break seen;
        }
        thread::sleep(Duration::from_millis(100));
    };
    opened(store, &id, seen, before.is_none(), true)
}

fn opened(store: &Store, id: &str, seen: Seen, created: bool, launched: bool) -> Result<Opened> {
    let external = store.external(id)?.ok_or_else(|| Error::not_found("Unknown agent"))?;
    Ok(Opened { agent: store.agent(id)?, external, seen, created, launched })
}

/// 親を閉じる。会話は製品の記録に残り、後から続けられる。印の合うペインだけを閉じる。
pub fn stop(store: &mut Store, by: &Principal, id: &str) -> Result<()> {
    let Some(external) = store.external(id)? else { return Err(Error::not_found("Unknown agent")) };
    let mut seen = Observer::new().look(&external);
    if seen.status == Status::Unknown && seen.place.is_none() {
        return Err(Error { retryable: true, ..Error::unavailable("The running state cannot be observed, so nothing was stopped") });
    }
    if matches!(by, Principal::Agent { .. }) {
        return Err(Error::forbidden("Agents cannot open, stop or resume agents"));
    }
    if external.launching && seen.status == Status::Starting {
        return Err(Error { code: "busy", message: "This parent is being opened. Try again".into(), retryable: true });
    }
    if let Some(place) = seen.place.take() {
        Tmux::at(&place.socket).close(&place.pane, id)?;
    }
    store.observed(id, &external, &Seen { status: Status::Ended, ..seen })?;
    store.stop(by, id).map(drop)
}

/// このプロセスが、製品で動く親の中から動かされたものか。渡した ID と、プロセスのつながりの両方で確かめる。
pub fn calling(store: &Store, id: &str, processes: &Processes) -> bool {
    let Ok(Some(e)) = store.external(id) else { return false };
    let Some(root) = e.pid.filter(|_| !e.pid_started.is_empty()) else { return false };
    processes.get(root).is_some_and(|p| p.started == e.pid_started) && processes.inside(std::process::id(), root)
}
