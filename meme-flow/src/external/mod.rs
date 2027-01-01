//! 製品の CLI(Claude Code、Codex)で動く親。起動して見届けるだけで、モデルの入力は作らず、画面にも何も打ち込まない。

pub mod command;
pub mod hook;
mod inbox;
pub mod locks;
pub mod process;
pub mod product;
pub mod succeed;
pub mod tmux;
mod wake;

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

/// 管理プロセスが動いている間、別のスレッドで、製品の親の状態を記録に写し続ける。tmux の返事が遅くても、ほかの処理は待たない。
/// 開いている親が無ければ、tmux もプロセスも見ない。新着のある、待機中の Claude Code の親には、そのことを知らせる。
pub fn keep(paths: Paths, stopping: Arc<AtomicBool>) {
    thread::spawn(move || {
        let mut store = None;
        let mut said = String::new();
        while !stopping.load(Ordering::Relaxed) {
            let done = keep_once(&paths, &mut store);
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

fn keep_once(paths: &Paths, kept: &mut Option<Store>) -> Result<()> {
    let store = match kept {
        Some(store) => store,
        None => kept.insert(Store::open(paths)?),
    };
    if watched(&store.externals()?) {
        let seen = sync(store)?;
        wake::round(paths, store, &seen)?;
    }
    Ok(())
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
    let mut seen = observe(store)?;
    for (agent, (external, seen)) in &mut seen {
        store.observed(agent, external, seen)?;
        *external = store.external(agent)?.unwrap_or_else(|| external.clone());
    }
    Ok(seen)
}

/// doctor に出す。開いている親ごとに、hook が動いたことがあるかと、待機中に知らせを送れるか。つながずに、受け口があるかだけを見る。
pub fn delivery(store: &Store, sessions: &HashMap<String, (External, Seen)>) -> Result<Vec<serde_json::Value>> {
    let open: Vec<&(External, Seen)> = sessions.values().filter(|(_, seen)| seen.status.open()).collect();
    if open.is_empty() {
        return Ok(vec![]);
    }
    let (homes, processes, unreached) = (Homes::from_env(), Processes::read(), store.unreached()?);
    let mut out = vec![];
    for (e, _) in open {
        let found = processes.as_ref().zip(e.pid).zip(e.conversation.as_deref()).is_some_and(|((all, root), c)| inbox::find(&homes, all, root, c).is_some_and(|i| i.path.is_some()));
        let inbox = if e.provider == Provider::Codex { "next_input" } else if found { "available" } else { "missing" };
        out.push(serde_json::json!({"id": e.agent, "provider": e.provider, "hooked": store.has_hooked(&e.agent)?, "inbox": inbox, "unreached": unreached.contains(&e.agent)}));
    }
    out.sort_by_key(|v| v["id"].to_string());
    Ok(out)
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
pub fn open(store: &mut Store, by: &Principal, ask: &Open, launch: &Launch) -> Result<Opened> {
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
        // 前の起動の終わり方を、開き直す前に残す
        store.observed(&agent.id, external, seen)?;
    }
    let moved = match &before {
        Some(agent) => store.known_project(&ask.project.root)?.as_ref() != Some(&agent.project_id),
        None => false,
    };
    let handed = match &before {
        Some(agent) => store.handed_over(&agent.id)?,
        None => false,
    };
    let start = plan(ask, &observer.homes, before.as_ref(), known.as_ref().and_then(|(e, _)| e.conversation.clone()), handed);
    if moved || !start.cwd.is_dir() {
        return Err(Error::unavailable("Project root changed or missing. Check settings or use --new"));
    }
    // 終わった会話の続きは、meme-workflow の一覧や手でも開ける。2か所で同じ会話を動かさない
    let claude = start.conversation.as_ref().filter(|_| start.provider == Provider::Claude);
    if let Some(pid) = claude.zip(observer.processes.as_ref()).and_then(|(c, all)| observer.homes.claude_open(all, c)) {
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
    store.launched(&id, &start.run,&pane.place, pane.pid, &started)?;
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

/// 何を起動するか。製品の記録にある会話なら続ける。handed は、引き継ぎで渡した依頼が終わっていないか。
fn plan(ask: &Open, homes: &Homes, before: Option<&Agent>, conversation: Option<String>, handed: bool) -> Start {
    let id = before.map_or_else(new_id, |a| a.id.clone());
    let resume = conversation.as_ref().is_some_and(|c| homes.has(ask.provider, c));
    Start {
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
    }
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
    let mut seen = Observer::new().look(&external);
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

/// このプロセスが、製品で動く親の中から動かされたものか。渡した ID と、プロセスのつながりの両方で確かめる。
pub fn calling(store: &Store, id: &str, processes: &Processes) -> bool {
    let Ok(Some(e)) = store.external(id) else { return false };
    let Some(root) = e.pid.filter(|_| !e.pid_started.is_empty()) else { return false };
    processes.get(root).is_some_and(|p| p.started == e.pid_started) && processes.inside(std::process::id(), root)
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
        let new = plan(&ask(Provider::Claude, None), &homes, None, None, false);
        assert!(new.conversation.is_some_and(|c| c != new.agent));
        assert_eq!((new.cwd, new.resume, new.model.as_str(), new.prompt), (root.clone(), false, "", None));
        assert_eq!(plan(&ask(Provider::Codex, None), &homes, None, None, false).conversation, None);
        // 場所を選べるのは、新しい親だけ
        let inside = root.join("sub");
        let chosen = Open { cwd: Some(&inside), ..ask(Provider::Claude, None) };
        assert_eq!((plan(&chosen, &homes, None, None, false).cwd, plan(&chosen, &homes, Some(&before), None, false).cwd), (inside.clone(), root.join("in")));

        // 製品の記録に無い会話は、続けられない。Claude Code では、同じ ID で始め直す
        let said = Some("c".to_string());
        for (provider, conversation) in [(Provider::Claude, said.clone()), (Provider::Codex, None)] {
            fs::create_dir_all(root.join("claude/projects/x")).unwrap();
            let again = plan(&ask(provider, None), &homes, Some(&before), said.clone(), true);
            assert_eq!((&again.agent, again.cwd, again.resume, again.conversation), (&before.id, root.join("in"), false, conversation));
            assert!(again.prompt.unwrap().contains(&before.id));
        }

        // 記録にあれば続ける。引き継ぎの最初の発言は、もう渡してある
        fs::write(root.join("claude/projects/x/c.jsonl"), "").unwrap();
        for (asked, model) in [(None, "m"), (Some("n"), "n")] {
            let resumed = plan(&ask(Provider::Claude, asked), &homes, Some(&before), said.clone(), true);
            assert_eq!((resumed.resume, &resumed.conversation, resumed.model.as_str(), resumed.prompt), (true, &said, model, None));
        }
    }

    #[test]
    fn tells_the_state_from_what_is_seen() {
        let temp = tempfile::tempdir().unwrap();
        let me = std::process::id();
        let external = |provider, launched_at| External {
            agent: "a".into(), provider, conversation: None, socket: "s".into(), pane: Some("%1".into()), pid: Some(me), pid_started: String::new(),
            launching: false, run: None, launched_at, status: Status::Idle, exit: None,
        };
        let pane = |title: &str, exit: Option<i64>| Pane {
            place: Place { socket: "s".into(), pane: "%1".into() }, agent: "a".into(), dead: exit.is_some(), exit, pid: Some(me), title: title.into(),
        };
        let look = |e: &External, panes: Result<Option<Pane>>| {
            let panes = panes.map(|p| p.into_iter().map(|p| (p.agent.clone(), p)).collect());
            let mut observer = Observer { homes: homes(temp.path()), processes: Processes::read(), panes: HashMap::from([("s".to_string(), panes)]) };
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

        // 起動を引き受けたまま落ちたものは、いつまでも起動の途中にしない
        let launching = |e: &External| External { launching: true, pane: None, ..e.clone() };
        assert_eq!((status(&launching(&new), Ok(None)), status(&launching(&old), Ok(None))), (Status::Starting, Status::Gone));

        // 開いている親が無ければ、管理プロセスは見に行かない
        let over = [Status::Ended, Status::Gone].map(|status| External { status, ..old.clone() });
        assert!(!watched(&[]) && !watched(&over));
        assert!(watched(&[over[0].clone(), External { status: Status::Unknown, ..old.clone() }]));
    }
}
