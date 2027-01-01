//! 製品の CLI(Claude Code、Codex)で動く親。起動して見届けるだけで、モデルの入力は作らず、画面にも何も打ち込まない。

pub mod command;
pub mod locks;
pub mod process;
pub mod product;
pub mod succeed;
pub mod tmux;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Serialize, Serializer};

use crate::config::{Paths, Project};
use crate::store::external::{External, Reserve};
use crate::store::{Agent, Store};
use crate::types::*;
use crate::worker::Workers;
use command::Start;
use process::Processes;
use product::Homes;
use tmux::{Pane, Place, Tmux};

/// 起動してから、製品が自分の記録を書くまで待つ時間。過ぎても分からなければ「分からない」にする。
const GRACE_MS: i64 = 30_000;
/// 開いた後に、起動を見届ける時間。過ぎたら starting のまま返す。
const SETTLE: Duration = Duration::from_secs(3);
/// 管理プロセス(居なければ画面)が、製品の親の状態を記録に写す間隔。
pub const KEEP: Duration = Duration::from_secs(3);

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

/// Project に登録したモデル。現行と同じく、Claude Code のものなので、Codex では空にする。
pub fn registered(project: &Project, provider: Provider) -> String {
    if provider == Provider::Claude { project.default_model.clone() } else { String::new() }
}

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
    /// 開いていて、中の親が events を読める状態か。
    pub fn open(self) -> bool {
        matches!(self, Self::Starting | Self::Idle | Self::Busy | Self::Approval)
    }

    /// エージェントとしての状態。
    pub fn agent(self) -> AgentState {
        match self {
            // 画面で人を待っている実行は、まだ終わっていない
            Self::Busy | Self::Approval => AgentState::Running,
            Self::Starting | Self::Idle => AgentState::Idle,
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

impl Seen {
    pub(crate) fn different_conversation(&self, external: &External) -> bool {
        self.conversation.is_some() && self.conversation != external.conversation
    }
}

pub(crate) const DIFFERENT_CONVERSATION: &str = "This pane has a different conversation open. Switch back to the parent's conversation";

fn check_pane_conversation(store: &Store, external: &External, seen: &Seen) -> Result<()> {
    if !matches!(seen.status, Status::Ended | Status::Gone)
        && let Some(conversation) = seen.conversation.as_deref()
        && store.another_parent_has(external, conversation)?
    {
        return Err(Error { retryable: true, ..Error::conflict(DIFFERENT_CONVERSATION) });
    }
    Ok(())
}

/// 1回の観測で使うもの。tmux とプロセスの一覧を、親ごとに読み直さない。
type PaneLists = HashMap<String, Result<HashMap<String, Pane>>>;

struct Observer {
    homes: Homes,
    processes: Option<Processes>,
    /// tmux サーバーのソケットごとの、印の付いたペイン。空は、新しく開くときのサーバー
    panes: PaneLists,
    read_panes: fn(&str) -> Result<HashMap<String, Pane>>,
}

impl Observer {
    fn new() -> Observer {
        #[cfg(test)]
        if let Some(root) = TEST_OBSERVATIONS.with(|root| root.borrow().clone()) {
            let homes = Homes { claude: root.join("claude"), codex: root.join("codex") };
            return Self::recorded(homes, Some(Processes::listed("")), HashMap::new());
        }
        Self::live(Processes::read())
    }

    fn live(processes: Option<Processes>) -> Self {
        let read_panes = |socket: &str| if socket.is_empty() { Tmux::here() } else { Tmux::at(socket) }.panes();
        Self { homes: Homes::from_env(), processes, panes: HashMap::new(), read_panes }
    }

    #[cfg(test)]
    fn recorded(homes: Homes, processes: Option<Processes>, panes: PaneLists) -> Self {
        Self { homes, processes, panes, read_panes: |_| Ok(HashMap::new()) }
    }

    /// この親の印が付いたペイン。見られなければ Err。
    /// 起動を引き受けたまま落ちたものは、ペインの記録が無いか古いので、新しく開くときのサーバーでも探す。
    fn pane(&mut self, e: &External) -> Result<Option<Pane>> {
        let (mut found, mut failed): (Option<Pane>, _) = (None, None);
        let recorded = Some(e.socket.as_str()).filter(|s| !s.is_empty());
        for socket in recorded.into_iter().chain(e.launching.then_some("")) {
            let panes = self.panes.entry(socket.into()).or_insert_with(|| (self.read_panes)(socket));
            match panes {
                Ok(panes) => match panes.get(&e.agent) {
                    Some(pane) if found.as_ref().is_none_or(|f| f.dead) => found = Some(pane.clone()),
                    _ => {}
                },
                Err(why) => failed = Some(why.clone()),
            }
        }
        match (found, failed) {
            (Some(pane), None) => Ok(Some(pane)),
            (Some(pane), Some(_)) if !pane.dead => Ok(Some(pane)),
            (_, Some(why)) => Err(why),
            (None, None) => Ok(None),
        }
    }

    /// 記録したプロセスが、まだ動いているか。調べられなければ、動いているとみなす。
    fn alive(&self, e: &External) -> bool {
        match (e.pid, &self.processes) {
            (None, _) => false,
            (Some(_), None) => true,
            (Some(pid), Some(all)) => all.get(pid).is_some_and(|p| e.pid_started.is_empty() || p.started == e.pid_started),
        }
    }

    fn look(&mut self, e: &External) -> Seen {
        let none = |status| Seen { status, conversation: None, exit: e.exit, place: None };
        let starting = now_ms() - e.launched_at < GRACE_MS;
        if e.launching && starting {
            return none(Status::Starting);
        }
        let Ok(pane) = self.pane(e) else { return none(Status::Unknown) };
        let Some(pane) = pane else {
            return none(match e.status {
                Status::Ended => Status::Ended,
                // ソケットのファイルが消えると、tmux からは見えないまま、製品は動き続ける
                _ if !e.launching && self.alive(e) => Status::Unknown,
                _ => Status::Gone,
            });
        };
        let seen = |status, conversation| Seen { status, conversation, exit: pane.exit, place: Some(pane.place.clone()) };
        if pane.dead {
            // 開いている間に記録できなかった会話の ID が、題に残っていることがある
            let last = if e.provider == Provider::Codex { self.homes.codex_in(&pane.title).and_then(|(id, _)| id) } else { None };
            return seen(Status::Ended, last);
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

    /// 呼び出した起動のペインがまだ生きていて、そこで開かれている会話が分かるときだけ返す。
    fn calling_conversation(&mut self, session: &External) -> Option<String> {
        let seen = self.look(session);
        let place = seen.place?;
        if matches!(seen.status, Status::Ended | Status::Gone) || place.socket != session.socket || Some(&place.pane) != session.pane.as_ref() {
            return None;
        }
        seen.conversation
    }
}

/// 製品で動く親すべての、いまの状態。読むだけで、記録は変えない。
pub fn observe(store: &Store) -> Result<HashMap<String, (External, Seen)>> {
    let all = store.externals()?;
    if all.is_empty() {
        return Ok(HashMap::new());
    }
    Ok(look_at(&mut Observer::new(), all))
}

/// 画面を操作する直前に、対象の親だけを読み直す。
pub(crate) fn observe_one(store: &Store, agent: &str) -> Result<Option<(External, Seen)>> {
    Ok(store.external(agent)?.map(|record| {
        let seen = Observer::new().look(&record);
        (record, seen)
    }))
}

fn look_at(observer: &mut Observer, all: Vec<External>) -> HashMap<String, (External, Seen)> {
    let look = |e: External| {
        let seen = observer.look(&e);
        (e.agent.clone(), (e, seen))
    };
    all.into_iter().map(look).collect()
}

/// 記録に足りないものを、見えたペインから埋める。起動を引き受けたまま落ちたものは、動いていれば引き取り、もう1つ起動しない。
/// 起動したときにプロセスを読めなかったものは、始まった時刻を入れる。無いと、中からの操作を、その親のものと確かめられない。
fn catch_up(store: &mut Store, observer: &mut Observer, e: External) -> Result<External> {
    let lost = e.launching && now_ms() - e.launched_at >= GRACE_MS;
    let undated = !e.launching && e.pid.is_some() && e.pid_started.is_empty();
    if !(lost || undated) {
        return Ok(e);
    }
    let Ok(Some(pane)) = observer.pane(&e) else { return Ok(e) };
    let started = pane.pid.and_then(|pid| observer.processes.as_ref()?.get(pid)).map(|p| p.started.clone()).unwrap_or_default();
    match pane.pid {
        _ if pane.dead => return Ok(e),
        pid if lost => store.recover_launch(&e, &pane.place, pid, &started)?,
        Some(pid) if pane.pid == e.pid && !started.is_empty() => store.external_started(&e.agent, pid, &started)?,
        _ => return Ok(e),
    }
    Ok(store.external(&e.agent)?.unwrap_or(e))
}

/// 管理プロセスが動いている間、別のスレッドで、製品の親の状態を記録に写し続ける。tmux の返事が遅くても、ほかの処理は待たない。
/// 開いている親が無ければ、tmux もプロセスも見ない。
pub fn keep(paths: Paths, stopping: Arc<AtomicBool>) {
    thread::spawn(move || {
        let mut store = None;
        let mut said = String::new();
        while !stopping.load(Ordering::Relaxed) {
            let done = match &mut store {
                Some(store) => keep_up(store),
                empty => Store::open(&paths).and_then(|opened| keep_up(empty.insert(opened))),
            };
            let problem = done.err().map(|e| e.to_string()).unwrap_or_default();
            if !problem.is_empty() && problem != said {
                eprintln!("meme-flow: Could not record the product sessions: {problem}");
            }
            said = problem;
            let next = Instant::now() + KEEP;
            while Instant::now() < next && !stopping.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(100));
            }
        }
    });
}

/// 開いている製品の親の、いまの状態を記録に写す。
pub fn keep_up(store: &mut Store) -> Result<()> {
    if watched(&store.externals()?) {
        sync(store)?;
    }
    Ok(())
}

/// 終わりをまだ見届けていない親があるか。
fn watched(all: &[External]) -> bool {
    all.iter().any(|e| !matches!(e.status, Status::Ended | Status::Gone))
}

/// いまの状態を記録に写す。Codex の会話の ID は、開いている間にしか分からない。
pub fn sync(store: &mut Store) -> Result<HashMap<String, (External, Seen)>> {
    let all = store.externals()?;
    if all.is_empty() {
        return Ok(HashMap::new());
    }
    let mut observer = Observer::new();
    let all = all.into_iter().map(|e| catch_up(store, &mut observer, e)).collect::<Result<Vec<_>>>()?;
    let mut seen = look_at(&mut observer, all);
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
    /// 新しい親を始める場所。None なら Project のメインフォルダ
    pub cwd: Option<&'a Path>,
}

pub struct Opened {
    pub agent: Agent,
    pub external: External,
    pub seen: Seen,
    pub created: bool,
    /// 製品を起動した。false なら、もう開いていた
    pub launched: bool,
}

/// 起動するコマンドを組み立てるもの。
pub type Launch<'a> = dyn Fn(&Start) -> Result<Vec<String>> + 'a;

/// 親を開く。開いていればそのまま選び、終わっていれば同じ会話を続ける。同じ親を二重に起動しない。
pub fn open(paths: &Paths, store: &mut Store, by: &Principal, ask: &Open, launch: &Launch) -> Result<Opened> {
    // もう開いている親を選ぶだけでも、本人が最後に選んだ親が変わる
    if matches!(by, Principal::Agent { .. }) {
        return Err(Error::forbidden("Agents cannot open, stop or resume agents"));
    }
    if ask.model.is_some_and(|m| m.trim().is_empty() || m.starts_with('-')) {
        return Err(Error::invalid("Invalid model"));
    }
    let before = match ask.which {
        Which::New => None,
        Which::Last => store.last_parent_on(&ask.project.root, ask.provider.as_str())?,
        Which::Agent(id) => Some(store.agent(id)?),
    };
    if let Some(next) = before.as_ref().and_then(|a| a.transferred_to.as_ref()) {
        return Err(Error::conflict(format!("This agent was transferred to {next}")));
    }
    let mut observer = Observer::new();
    let recorded = match &before {
        Some(agent) => store.external(&agent.id)?,
        None => None,
    };
    let mut known = match recorded {
        Some(external) => {
            let external = catch_up(store, &mut observer, external)?;
            let seen = observer.look(&external);
            Some((external, seen))
        }
        None => None,
    };
    if let (Some(agent), Some((external, seen))) = (&before, &mut known) {
        check_pane_conversation(store, external, seen)?;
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
        // 前の起動の終わり方を、開き直す前に残す。ここで会話の ID が分かることもある
        store.observed(&agent.id, external, seen)?;
        if let Some(now) = store.external(&agent.id)? {
            *external = now;
        }
    }
    let moved = match &before {
        Some(agent) => store.known_project(&ask.project.root)?.as_ref() != Some(&agent.project_id),
        None => false,
    };
    let handed = match &before {
        Some(agent) => store.handed_over(&agent.id)?,
        None => false,
    };
    let start = plan(ask, &observer.homes, before.as_ref(), known.as_ref().and_then(|(e, _)| e.conversation.clone()), handed)?;
    // 片付けた worktree なら、元の場所に戻す。開いたことが記録に残るまで、片付けを始めさせない
    let _tree = if moved { None } else { Workers::new(paths)?.hold_tree(store, &start.cwd.to_string_lossy())? };
    if moved || !start.cwd.is_dir() {
        return Err(Error::unavailable("Project root changed or missing. Check settings or use --new"));
    }
    // 終わった会話の続きは、meme-workflow の一覧や手でも開ける。2か所で同じ会話を動かさない
    let continued = start.conversation.as_ref().filter(|_| known.is_some());
    if let Some(conversation) = continued
        && let Some(pid) = observer.homes.opened_by(start.provider, observer.processes.as_ref(), conversation)?
    {
        return Err(Error::conflict(format!("This conversation is open outside meme-flow (process {pid}). Close it there first, or use --new")));
    }
    let id = start.agent.clone();
    let argv = launch(&start)?;
    let reserve = Reserve { project: ask.project, start: &start, before: known.as_ref().map(|(e, _)| e), last: matches!(ask.which, Which::Last) };
    store.reserve_external(by, &reserve)?;
    if let Some((External { socket, pane: Some(pane), .. }, Seen { place: Some(_), .. })) = &known {
        // 前に失敗したときの出力が残っているペイン
        let _ = Tmux::at(socket).close(pane, &id);
    }
    let pane = match Tmux::here().open(&ask.project.name, &start.cwd, &argv, &id) {
        Ok(pane) => pane,
        Err(e) => {
            store.release_external(&id, &start.run, before.is_none())?;
            return Err(e);
        }
    };
    let started = pane.pid.and_then(|pid| Processes::read()?.get(pid).map(|p| p.started.clone())).unwrap_or_default();
    if let Err(e) = store.launched(&id, &start.run, &pane.place, pane.pid, &started) {
        // 記録に無い製品を、動いたままにしない
        let _ = Tmux::at(&pane.place.socket).close(&pane.place.pane, &id);
        return Err(e);
    }
    let until = Instant::now() + SETTLE;
    let seen = loop {
        let external = store.external(&id)?.ok_or_else(|| Error::not_found("Unknown agent"))?;
        let mut observer = Observer::new();
        let external = catch_up(store, &mut observer, external)?;
        let seen = observer.look(&external);
        if seen.status != Status::Starting || Instant::now() > until {
            store.observed(&id, &external, &seen)?;
            break seen;
        }
        thread::sleep(Duration::from_millis(100));
    };
    opened(store, &id, seen, before.is_none(), true)
}

/// 何を起動するか。製品の記録にある会話なら続ける。記録を読めなければ、何も起動しない。handed は、引き継ぎで渡した依頼が終わっていないか。
fn plan(ask: &Open, homes: &Homes, before: Option<&Agent>, conversation: Option<String>, handed: bool) -> Result<Start> {
    let id = before.map_or_else(new_id, |a| a.id.clone());
    let resume = match &conversation {
        Some(conversation) => homes.has(ask.provider, conversation)?,
        None => false,
    };
    Ok(Start {
        run: new_id(),
        // 引き継ぎで作った親は、メインのフォルダ以外で始めることがある
        cwd: before.map_or_else(|| ask.cwd.unwrap_or(&ask.project.root).to_path_buf(), |a| PathBuf::from(&a.cwd)),
        prompt: (!resume && handed).then(|| command::first_message(&id)),
        provider: ask.provider,
        conversation: match ask.provider {
            // 一度も発言していない会話の ID は、そのまま使える
            Provider::Claude => Some(conversation.unwrap_or_else(new_id)),
            Provider::Codex => conversation.filter(|_| resume),
        },
        resume,
        model: ask.model.map(String::from).or_else(|| before.map(|a| a.model.clone())).unwrap_or_default(),
        agent: id,
    })
}

fn opened(store: &Store, id: &str, seen: Seen, created: bool, launched: bool) -> Result<Opened> {
    let external = store.external(id)?.ok_or_else(|| Error::not_found("Unknown agent"))?;
    Ok(Opened { agent: store.agent(id)?, external, seen, created, launched })
}

/// 親を閉じる。会話は製品の記録に残り、後から続けられる。印の合うペインだけを閉じる。
pub fn stop(store: &mut Store, by: &Principal, id: &str) -> Result<()> {
    let Some(external) = store.external(id)? else { return Err(Error::not_found("Unknown agent")) };
    if matches!(by, Principal::Agent { .. }) {
        return Err(Error::forbidden("Agents cannot open, stop or resume agents"));
    }
    let mut observer = Observer::new();
    let external = catch_up(store, &mut observer, external)?;
    let mut seen = observer.look(&external);
    check_pane_conversation(store, &external, &seen)?;
    if seen.status == Status::Unknown && seen.place.is_none() {
        return Err(Error { retryable: true, ..Error::unavailable("The running state cannot be observed, so nothing was stopped") });
    }
    if external.launching && seen.status == Status::Starting {
        return Err(Error { code: "busy", message: "This parent is being opened. Try again".into(), retryable: true });
    }
    if let Some(place) = seen.place.take() {
        Tmux::at(&place.socket).close(&place.pane, id)?;
    }
    // 先に止める。本人が止めた実行は、製品が終わったものと区別して残る
    store.stop(by, id)?;
    store.observed(id, &external, &Seen { status: Status::Ended, ..seen })
}

/// pid のプロセスが、製品で動く親の中から動かされたものか。渡した ID と、プロセスのつながりの両方で確かめる。
pub fn calling(store: &Store, id: &str, processes: &Processes, pid: u32) -> bool {
    let Ok(Some(e)) = store.external(id) else { return false };
    let Some(root) = e.pid.filter(|_| !e.pid_started.is_empty()) else { return false };
    processes.get(root).is_some_and(|p| p.started == e.pid_started) && processes.inside(pid, root)
}

pub(crate) fn calling_conversation(session: &External, processes: Processes) -> Option<String> {
    Observer::live(Some(processes)).calling_conversation(session)
}

#[cfg(test)]
thread_local! {
    static TEST_OBSERVATIONS: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// このスレッドの CLI や TUI では、プロセスとペインが見つからなかった観測を使う。
#[cfg(test)]
pub(crate) fn with_no_processes_or_panes<T>(root: &Path, act: impl FnOnce() -> T) -> T {
    struct Restore(Option<PathBuf>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TEST_OBSERVATIONS.set(self.0.take());
        }
    }
    let _restore = Restore(TEST_OBSERVATIONS.replace(Some(root.to_path_buf())));
    act()
}

/// 起動はせず、決めた値と、見えたものからの判定だけを確かめる。tmux も、利用者の製品の記録も見ない。
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    fn homes(root: &Path) -> Homes {
        Homes { claude: root.join("claude"), codex: root.join("codex") }
    }

    #[test]
    fn plans_what_to_start() {
        let temp = tempfile::tempdir().unwrap();
        let (root, homes) = (temp.path().canonicalize().unwrap(), homes(temp.path()));
        let project = Project { name: "demo".into(), root: root.clone(), subdirs: vec![], default_model: String::new(), description: String::new(), skills: vec![] };
        let mut store = Store::open(&Paths { state: root.join("state"), config: root.join("config") }).unwrap();
        let before = store.create_parent(&Principal::Human, &project, "m", &root.join("in"), &[]).unwrap();
        let ask = |provider, model| Open { project: &project, provider, which: Which::Last, model, cwd: None };

        // 新しい親。Claude Code の会話の ID はこちらが決め、Codex のものは始まってから分かる
        let plan = |ask: &Open, before, conversation, handed| super::plan(ask, &homes, before, conversation, handed);
        let new = plan(&ask(Provider::Claude, None), None, None, false).unwrap();
        assert!(new.conversation.is_some_and(|c| c != new.agent));
        assert_eq!((new.cwd, new.resume, new.model.as_str(), new.prompt), (root.clone(), false, "", None));
        assert_eq!(plan(&ask(Provider::Codex, None), None, None, false).unwrap().conversation, None);
        // 場所を選べるのは、新しい親だけ
        let inside = root.join("sub");
        let chosen = Open { cwd: Some(&inside), ..ask(Provider::Claude, None) };
        assert_eq!((plan(&chosen, None, None, false).unwrap().cwd, plan(&chosen, Some(&before), None, false).unwrap().cwd), (inside.clone(), root.join("in")));

        // 製品の記録を読めなければ、新しい会話にせず、何も起動しない
        let said = Some("c".to_string());
        assert_eq!(plan(&ask(Provider::Codex, None), Some(&before), said.clone(), false).unwrap_err().code, "unavailable");

        // 製品の記録に無い会話は、続けられない。Claude Code では、同じ ID で始め直す
        fs::create_dir_all(root.join("claude/projects/x")).unwrap();
        fs::create_dir_all(&homes.codex).unwrap();
        rusqlite::Connection::open(homes.codex.join("state_5.sqlite")).unwrap().execute_batch("CREATE TABLE threads(id TEXT)").unwrap();
        for (provider, conversation) in [(Provider::Claude, said.clone()), (Provider::Codex, None)] {
            let again = plan(&ask(provider, None), Some(&before), said.clone(), true).unwrap();
            assert_eq!((&again.agent, again.cwd, again.resume, again.conversation), (&before.id, root.join("in"), false, conversation));
            assert!(again.prompt.unwrap().contains(&before.id));
        }

        // 記録にあれば続ける。引き継ぎの最初の発言は、もう渡してある
        fs::write(root.join("claude/projects/x/c.jsonl"), "").unwrap();
        for (asked, model) in [(None, "m"), (Some("n"), "n")] {
            let resumed = plan(&ask(Provider::Claude, asked), Some(&before), said.clone(), true).unwrap();
            assert_eq!((resumed.resume, &resumed.conversation, resumed.model.as_str(), resumed.prompt), (true, &said, model, None));
        }
    }

    #[test]
    fn tells_the_state_from_what_is_seen() {
        let temp = tempfile::tempdir().unwrap();
        let me = 12;
        let processes = "12 1 Thu Dec 31 10:18:54 2026 test-process";
        let external = |provider, launched_at| External {
            agent: "a".into(), provider, conversation: None, socket: "s".into(), pane: Some("%1".into()), pid: Some(u32::MAX), pid_started: String::new(),
            launching: false, run: None, launched_at, status: Status::Idle, exit: None,
        };
        let pane = |title: &str, exit: Option<i64>| Pane {
            place: Place { socket: "s".into(), pane: "%1".into() }, agent: "a".into(), dead: exit.is_some(), exit, pid: Some(me), title: title.into(),
        };
        let look = |e: &External, panes: Result<Option<Pane>>| {
            let panes: Result<HashMap<_, _>> = panes.map(|p| p.into_iter().map(|p| (p.agent.clone(), p)).collect());
            let panes = ["s", ""].map(|socket| (socket.to_string(), panes.clone()));
            let mut observer = Observer::recorded(homes(temp.path()), Some(Processes::listed(processes)), HashMap::from(panes));
            observer.look(e)
        };
        let (old, new) = (external(Provider::Claude, 0), external(Provider::Claude, now_ms()));
        let status = |e: &External, panes| look(e, panes).status;

        // 製品の記録がまだ無い間だけ、起動の途中とみなす
        assert_eq!(status(&new, Ok(Some(pane("", None)))), Status::Starting);
        assert_eq!(status(&old, Ok(Some(pane("", None)))), Status::Unknown);
        fs::create_dir_all(temp.path().join("claude/sessions")).unwrap();
        for (said, expected) in [("busy", Status::Busy), ("idle", Status::Idle)] {
            fs::write(temp.path().join("claude/sessions/1.json"), json!({"pid": me, "sessionId": "c", "status": said}).to_string()).unwrap();
            let seen = look(&old, Ok(Some(pane("", None))));
            assert_eq!((seen.status, seen.conversation.as_deref(), seen.place.is_some()), (expected, Some("c"), true));
        }
        let title = "0199aaaa-bbbb-7ccc-8ddd-eeeeffff0001 | [ ! ] Action Required";
        assert_eq!(status(&external(Provider::Codex, 0), Ok(Some(pane(title, None)))), Status::Approval);

        // 終わったもの、見届ける前に消えたもの、見られないものを分ける。終わったペインの出力は、まだ見られる
        let ended = look(&old, Ok(Some(pane("", Some(3)))));
        assert_eq!((ended.status, ended.exit, ended.place.is_some()), (Status::Ended, Some(3), true));
        assert_eq!(status(&old, Ok(None)), Status::Gone);
        assert_eq!(status(&External { status: Status::Ended, ..old.clone() }, Ok(None)), Status::Ended);
        assert_eq!(status(&old, Err(Error::unavailable("x"))), Status::Unknown);

        // ペインが見えなくても、記録したプロセスが動いていれば、消えたとは決めない。番号が使い回されたものと、もう終わりを見届けたものは別
        let started = "Thu Dec 31 10:18:54 2026";
        let hidden = |pid_started: &str| External { pid: Some(me), pid_started: pid_started.into(), ..old.clone() };
        assert_eq!([started, "", "then"].map(|s| status(&hidden(s), Ok(None))), [Status::Unknown, Status::Unknown, Status::Gone]);
        assert_eq!(status(&External { status: Status::Ended, ..hidden(started) }, Ok(None)), Status::Ended);

        // 終わった Codex のペインの題に、会話の ID が残っている
        let ended = look(&external(Provider::Codex, 0), Ok(Some(pane(title, Some(0)))));
        assert_eq!((ended.status, ended.conversation.as_deref()), (Status::Ended, Some(&title[..36])));

        // 起動を引き受けたまま落ちたものは、いつまでも起動の途中にしない。印の付いたペインが見つかれば、消えたことにしない
        let launching = |e: &External| External { launching: true, pane: None, socket: String::new(), ..e.clone() };
        assert_eq!((status(&launching(&new), Ok(None)), status(&launching(&old), Ok(None))), (Status::Starting, Status::Gone));
        assert_eq!(status(&launching(&old), Ok(Some(pane("", None)))), Status::Idle);
        assert_eq!(status(&launching(&old), Err(Error::unavailable("x"))), Status::Unknown);

        // 開いている親が無ければ、管理プロセスは見に行かない
        let over = [Status::Ended, Status::Gone].map(|status| External { status, ..old.clone() });
        assert!(!watched(&[]) && !watched(&over));
        assert!(watched(&[over[0].clone(), External { status: Status::Unknown, ..old.clone() }]));
    }

    /// 起動を引き受けた記録だけを作る。何も動かさない。
    fn reserved(root: &Path) -> (Store, Start) {
        let project = Project { name: "demo".into(), root: root.into(), subdirs: vec![], default_model: String::new(), description: String::new(), skills: vec![] };
        let mut store = Store::open(&Paths { state: root.join("state"), config: root.join("config") }).unwrap();
        let start = plan(&Open { project: &project, provider: Provider::Codex, which: Which::New, model: None, cwd: None }, &homes(root), None, None, false).unwrap();
        store.reserve_external(&Principal::Human, &Reserve { project: &project, start: &start, before: None, last: false }).unwrap();
        (store, start)
    }

    /// 作った ps の文から読む、プロセスの一覧。20 の中に 21 と 22 がある。
    fn listed(day: &str) -> Processes {
        Processes::listed(&["20 1", "21 20", "22 21", "30 1"].map(|p| format!("{p} {day} 10:00:00 2026 x")).join("\n"))
    }

    #[test]
    fn product_conversation_mismatch_uses_the_live_provider_identity() {
        let temp = tempfile::tempdir().unwrap();
        let (mut store, mut start) = reserved(&temp.path().canonicalize().unwrap());
        let ids = ["0199aaaa-bbbb-7ccc-8ddd-eeeeffff0001", "0199aaaa-bbbb-7ccc-8ddd-eeeeffff0002"];
        let root = &start.cwd;
        let project = Project { name: "demo".into(), root: root.clone(), subdirs: vec![], default_model: String::new(), description: String::new(), skills: vec![] };
        fs::create_dir_all(homes(root).claude.join("sessions")).unwrap();
        let place = Place { socket: "s".into(), pane: "%1".into() };
        for provider in [Provider::Claude, Provider::Codex] {
            start.provider = provider;
            for (id, conversation) in [ids[0], ids[1]].into_iter().enumerate() {
                start.agent = format!("{}-{id}", provider.as_str());
                start.run = format!("run-{}-{id}", provider.as_str());
                start.conversation = Some(conversation.into());
                store.reserve_external(&Principal::Human, &Reserve { project: &project, start: &start, before: None, last: false }).unwrap();
                store.launched(&start.agent, &start.run, &place, Some(20), "Thu Dec 31 10:00:00 2026").unwrap();
            }
            let session = store.external(&format!("{}-0", provider.as_str())).unwrap().unwrap();
            let by = Principal::Agent { id: session.agent.clone() };
            assert_eq!(super::stop(&mut store, &by, &session.agent).unwrap_err().code, "forbidden");
            for (id, active) in ids.into_iter().enumerate() {
                fs::write(homes(root).claude.join("sessions/21.json"), json!({"pid": 21, "sessionId": active, "kind": "interactive", "status": "idle"}).to_string()).unwrap();
                let pane = Pane { place: place.clone(), agent: session.agent.clone(), dead: false, exit: None, pid: Some(20), title: format!("{active} | Ready") };
                let panes = HashMap::from([(session.agent.clone(), pane)]);
                let mut observer = Observer::recorded(homes(root), Some(listed("Thu Dec 31")), HashMap::from([(place.socket.clone(), Ok(panes))]));
                assert_eq!(observer.calling_conversation(&session).as_deref(), Some(active));
                let seen = observer.look(&session);
                assert_eq!(check_pane_conversation(&store, &session, &seen).is_err(), id != 0);
            }
        }
    }

    /// ペインを開いてから記録するまでの間に落ちた起動を、印の付いたペインから引き取る。始まった時刻を取れなかったものは、後から埋める。
    #[test]
    fn lost_launches_are_found_again() {
        let temp = tempfile::tempdir().unwrap();
        let (mut store, start) = reserved(&temp.path().canonicalize().unwrap());
        let id = &start.agent;
        let observer = |processes, dead| {
            let pane = Pane { place: Place { socket: "s".into(), pane: "%1".into() }, agent: id.clone(), dead, exit: None, pid: Some(20), title: String::new() };
            let panes = HashMap::from([(id.clone(), pane)]);
            Observer::recorded(homes(temp.path()), processes, HashMap::from(["s", ""].map(|s| (s.to_string(), Ok(panes.clone())))))
        };
        let recorded = |store: &Store| store.external(id).unwrap().unwrap();
        // 引き受けたばかりなら、開いている途中。終わったペインだけなら、引き取らない
        let fresh = recorded(&store);
        let late = External { launched_at: 0, ..fresh.clone() };
        assert!(catch_up(&mut store, &mut observer(None, false), fresh.clone()).unwrap().launching);
        assert!(catch_up(&mut store, &mut observer(None, true), late).unwrap().launching);

        store.recover_launch(&fresh, &Place { socket: "s".into(), pane: "%1".into() }, Some(20), "").unwrap();
        let found = recorded(&store);
        assert_eq!((found.launching, found.pane.as_deref(), found.run.as_ref(), found.pid_started.as_str()), (false, Some("%1"), Some(&start.run), ""));
        // 遅れて戻った最初のコマンドは、同じ起動の記録なので、失敗にしない
        store.launched(id, &start.run, &Place { socket: "s".into(), pane: "%1".into() }, Some(20), "").unwrap();
        assert!(!calling(&store, id, &listed("Thu Dec 31"), 22));
        let filled = catch_up(&mut store, &mut observer(Some(listed("Thu Dec 31")), false), found).unwrap();
        assert_eq!(filled.pid_started, "Thu Dec 31 10:00:00 2026");
        assert!(calling(&store, id, &listed("Thu Dec 31"), 22));
    }

    /// 渡された ID だけでは、中とは決めない。記録したプロセスの子孫で、番号が使い回されていないときだけ。プロセスの一覧は、作った文から読む。
    #[test]
    fn only_descendants_of_the_recorded_process_are_inside() {
        let temp = tempfile::tempdir().unwrap();
        let (mut store, start) = reserved(&temp.path().canonicalize().unwrap());
        store.launched(&start.agent, &start.run, &Place { socket: "s".into(), pane: "%1".into() }, Some(20), "Thu Dec 31 10:00:00 2026").unwrap();
        let inside = |all: &Processes, pid| calling(&store, &start.agent, all, pid);
        let now = listed("Thu Dec 31");
        assert_eq!([20, 22, 30, 99].map(|pid| inside(&now, pid)), [true, true, false, false]);
        assert!(!inside(&listed("Fri Jan 1"), 22), "the number was used again");
        assert!(!calling(&store, "other", &now, 22));
    }
}
