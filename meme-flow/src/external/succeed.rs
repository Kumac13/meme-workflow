//! 製品で動く親の、分岐と交代。製品の会話は写せないので、新しい会話を始め、最初の発言で引き継ぎの依頼を読ませる。
//!
//! 起動は start に任せる。交代では、元が終わったことを確かめてから始め、途中で失敗しても、元と後継を両方は動かさない。

use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use super::process::Processes;
use super::product::Homes;
use super::{Observer, Provider, Status, locks};
use crate::cli::tool;
use crate::config::Project;
use crate::store::external::External;
use crate::store::{Agent, NewMaster, Send, Store, Successor};
use crate::types::*;

/// 元を閉じた後、製品が終わるのを待つ時間。
const WAIT: Duration = if cfg!(test) { Duration::from_millis(300) } else { Duration::from_secs(5) };

/// 後継を製品で開くもの。
pub type Start<'a> = dyn Fn(&mut Store, &Agent) -> Result<()> + 'a;

/// 元を残して、同じ製品の新しい親を始める。元の依頼・質問・担当は、元が受け持ったままにする。
pub fn fork(store: &mut Store, by: &Principal, from: &str, project: &Project, model: &str, start: &Start) -> Result<String> {
    let (old, external) = parent(store, from)?;
    if old.role == Role::Master {
        return Err(Error::conflict("There is only one Master, so it cannot be forked"));
    }
    let text = message(&old, &external, false);
    let new = create(store, by, &old, Some(from), project, model, &text)?;
    open(store, by, &new, start)
}

/// 元を閉じ、終わったのを確かめてから、受け持ちを新しい親に移して始める。
pub fn rotate(store: &mut Store, by: &Principal, from: &str, project: &Project, model: &str, start: &Start) -> Result<String> {
    let (old, external) = parent(store, from)?;
    let kept = |why: String| Error { code: "conflict", message: format!("{}. Not rotated", why.trim_end_matches('.')), retryable: true };
    let conversation = external.conversation.as_deref().filter(|_| external.provider == Provider::Codex);
    if let Some(conversation) = conversation
        && Observer::new().look(&external).status == Status::Busy
        && locks::shared(&Homes::from_env().codex, conversation)
    {
        return Err(kept("Codex keeps working on it after closing".into()));
    }
    let left = running(&external).ok_or_else(|| kept("The running processes could not be read".into()))?;
    super::stop(store, by, from).map_err(|e| kept(format!("Could not close it: {}", e.message)))?;
    let until = Instant::now() + WAIT;
    while !ended(&left) {
        if Instant::now() > until {
            return Err(kept("It is still closing. Press f on it once it has ended".into()));
        }
        thread::sleep(Duration::from_millis(200));
    }
    let text = message(&old, &external, true);
    if old.role == Role::Master {
        // Master は1つだけなので、作るのと受け持ちを移すのを、1度に行う
        let next = NewMaster { project: project.clone(), provider: Some(external.provider), model: model.into() };
        let new = store.replace_master(by, from, &next).map_err(|e| kept(e.message))?;
        store.send(by, Channel::Tui, &Send { to: new.id.clone(), key: new_id(), text, ..Send::default() })?;
        return open(store, by, &new, start);
    }
    let new = create(store, by, &old, None, project, model, &text).map_err(|e| kept(e.message))?;
    if let Err(e) = store.transfer(by, from, &new.id) {
        // 受け持ちは元に残っている。作ったものは動かさない
        store.stop(by, &new.id)?;
        return Err(kept(e.message));
    }
    open(store, by, &new, start)
}

fn parent(store: &Store, id: &str) -> Result<(Agent, External)> {
    let agent = store.agent(id)?;
    if let Some(next) = &agent.transferred_to {
        return Err(Error::conflict(format!("This agent was transferred to {next}")));
    }
    let external = store.external(id)?.ok_or_else(|| Error::conflict("This parent has not been opened yet, so there is nothing to continue from"))?;
    Ok((agent, external))
}

fn create(store: &mut Store, by: &Principal, old: &Agent, source: Option<&str>, project: &Project, model: &str, text: &str) -> Result<Agent> {
    let cwd = PathBuf::from(&old.cwd);
    // 題が空だと、引き継ぎの文が題になる
    let title = if old.title.is_empty() { old.id.chars().take(8).collect() } else { old.title.clone() };
    let next = Successor { title, project: project.clone(), model: model.into(), cwd: if cwd.is_dir() { cwd } else { project.root.clone() }, permissions: vec![] };
    let done = store.handoff_on(&old.runner, by, source, &next, &new_id(), &digest(text.as_bytes()), text)?;
    store.agent(&done.agent_id)
}

/// 開けなくても、依頼を渡した後継は残る。本人がやり直すまで動かない。
fn open(store: &mut Store, by: &Principal, new: &Agent, start: &Start) -> Result<String> {
    let Err(e) = start(store, new) else { return Ok(new.id.clone()) };
    if new.role == Role::Master {
        store.stop(by, &new.id)?; // 開いていないことを、循環待ちの知らせに出せるようにする
    }
    Err(Error { code: "launch_failed", message: format!("{}. The new session {} is kept. Press r on it to open it", e.message.trim_end_matches('.'), new.id.chars().take(8).collect::<String>()), retryable: true })
}

/// 後継に渡す文。中身は埋め込まず、どこにあるかだけを伝える。
fn message(old: &Agent, external: &External, rotate: bool) -> String {
    let id = &old.id;
    let head = if rotate {
        format!("前セッション {id} の続き(文脈を捨てて入れ替えた新しいセッション)。")
    } else {
        format!("前セッション {id} から分岐した新しいセッション(元のセッションは別に残っている)。")
    };
    let transcript = external.conversation.as_ref().and_then(|c| Homes::from_env().transcript(external.provider, c));
    let transcript = transcript.map(|p| format!("と、会話記録 {} の末尾", p.display())).unwrap_or_default();
    format!("{head}必要なときだけ、meme-flow events --agent {id} --after 0 --json の記録{transcript}を参照する(全文は読まない)。状況を簡潔に確認してから、指示を待ってください。(cwd: {})", old.cwd)
}

/// 元のペインの中で動いている製品。一覧を読めなければ None。
fn running(external: &External) -> Option<Vec<(u32, String)>> {
    let all = Processes::read()?;
    let Some(root) = external.pid.filter(|pid| all.get(*pid).is_some_and(|p| p.started == external.pid_started)) else { return Some(vec![]) };
    // 製品が起動した共有のサーバーは、画面を閉じても残る
    let mine = |command: &str| tool(command) == Some(external.provider.as_str()) && !command.split_whitespace().any(|w| w == "app-server");
    Some(all.within(root).into_iter().filter(|(pid, p)| *pid == root || mine(&p.command)).map(|(pid, p)| (pid, p.started.clone())).collect())
}

/// 全部終わったか。確かめられなければ、まだ動いているとみなす。
fn ended(left: &[(u32, String)]) -> bool {
    left.is_empty() || Processes::read().is_some_and(|all| !left.iter().any(|(pid, started)| all.get(*pid).is_some_and(|p| p.started == *started)))
}

/// 製品は起動しない。開くところは、呼ばれたことだけを控える関数に替える。
#[cfg(test)]
mod tests {
    use super::super::command::Start as Launching;
    use super::super::tmux::Place;
    use super::super::{Open, Which};
    use super::*;
    use crate::config::Paths;
    use crate::store::external::Reserve;
    use std::cell::RefCell;

    struct Desk {
        _temp: tempfile::TempDir,
        store: Store,
        paths: Paths,
        project: Project,
        socket: String,
    }

    impl Desk {
        fn new() -> Desk {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            let project = Project { name: "demo".into(), root: root.clone(), subdirs: vec![], default_model: String::new(), description: String::new(), skills: vec![] };
            let paths = Paths { state: root.join("state"), config: root.join("config") };
            Desk { _temp: temp, store: Store::open(&paths).unwrap(), paths, project, socket: root.join("no-tmux").to_string_lossy().into_owned() }
        }
        /// 開いたことにした親。ペインは、どこにも無い。
        fn parent(&mut self, id: &str, pid: Option<u32>) -> String {
            let start = Launching { run: format!("run-{id}"), cwd: self.project.root.clone(), prompt: None, provider: Provider::Codex, conversation: None, resume: false, model: String::new(), agent: id.into() };
            self.store.reserve_external(&Principal::Human, &Reserve { project: &self.project, start: &start, before: None, last: false }).unwrap();
            let started = pid.map(|p| Processes::read().unwrap().get(p).unwrap().started.clone()).unwrap_or_default();
            self.store.launched(id, &start.run, &Place { socket: self.socket.clone(), pane: "%1".into() }, pid, &started).unwrap();
            id.into()
        }
        /// もう一度開こうとする。断られれば、起動の手前で終わる。
        fn reopen(&mut self, id: &str) -> Result<()> {
            let ask = Open { project: &self.project, provider: Provider::Codex, which: Which::Agent(id), model: None, cwd: None };
            super::super::open(&self.paths, &mut self.store, &Principal::Human, &ask, &|_| Err(Error::new("reached", "launch"))).map(drop)
        }
    }

    #[test]
    fn a_fork_leaves_the_original_and_a_rotation_replaces_it() {
        let (mut desk, me) = (Desk::new(), Principal::Human);
        let old = desk.parent("00000000-old", None);
        let project = desk.project.clone();
        let opened = RefCell::new(vec![]);
        let start = |_: &mut Store, new: &Agent| {
            opened.borrow_mut().push((new.id.clone(), new.model.clone(), new.runner.clone()));
            Ok(())
        };
        let fork = fork(&mut desk.store, &me, &old, &project, "m", &start).unwrap();
        assert_eq!(opened.take(), [(fork.clone(), "m".to_string(), "codex".to_string())]);
        assert_eq!(desk.store.agent(&old).unwrap().transferred_to, None);
        assert!(desk.store.requests(&fork).unwrap()[0].body.contains(&format!("events --agent {old}")));

        let new = rotate(&mut desk.store, &me, &old, &project, "", &start).unwrap();
        assert_eq!(opened.take(), [(new.clone(), String::new(), "codex".to_string())]);
        let before = desk.store.agent(&old).unwrap();
        assert_eq!((before.state, before.transferred_to.as_deref()), (AgentState::Stopped, Some(new.as_str())));
        // 交代した後の元は、起動まで進めない
        assert_eq!(desk.reopen(&old).unwrap_err().code, "conflict");
        assert!(rotate(&mut desk.store, &me, &old, &project, "", &start).is_err() && opened.take().is_empty());
    }

    /// Master は分岐できず、交代しても1つのまま。後継を開けなければ、止まっているものとして残る。
    #[test]
    fn the_master_is_replaced_and_stays_alone() {
        let (mut desk, me) = (Desk::new(), Principal::Human);
        let project = desk.project.clone();
        let new = NewMaster { project: project.clone(), provider: Some(Provider::Codex), model: String::new() };
        let old = desk.store.open_master(&me, &new).unwrap().id;
        desk.parent(&old, None);
        assert_eq!(fork(&mut desk.store, &me, &old, &project, "", &|_, _| panic!("must not start")).unwrap_err().code, "conflict");
        let next = rotate(&mut desk.store, &me, &old, &project, "m", &|_, new| {
            assert_eq!((new.role, new.model.as_str(), new.runner.as_str()), (Role::Master, "m", "codex"));
            Ok(())
        })
        .unwrap();
        assert_eq!(desk.store.master().unwrap().unwrap().id, next);
        assert!(desk.store.handed_over(&next).unwrap(), "続きの文を、最初の発言で読ませる");
        assert_eq!(desk.reopen(&old).unwrap_err().code, "conflict");

        desk.parent(&next, None);
        assert_eq!(rotate(&mut desk.store, &me, &next, &project, "", &|_, _| Err(Error::unavailable("no tmux"))).unwrap_err().code, "launch_failed");
        let last = desk.store.master().unwrap().unwrap();
        assert_eq!((last.state, desk.store.agent(&next).unwrap().transferred_to), (AgentState::Stopped, Some(last.id.clone())));
        assert_eq!(desk.reopen(&last.id).unwrap_err().code, "reached");
    }

    #[test]
    fn a_failed_rotation_never_leaves_two_running() {
        let (mut desk, me) = (Desk::new(), Principal::Human);
        let project = desk.project.clone();
        // ペインは見えないのに、中のプロセスがまだ残っている。後継は作らない
        let mut left = std::process::Command::new("sleep").arg("60").spawn().unwrap();
        let old = desk.parent("00000000-left", Some(left.id()));
        let agents = desk.store.agents().unwrap().len();
        let done = rotate(&mut desk.store, &me, &old, &project, "", &|_, _| panic!("must not start"));
        left.kill().unwrap();
        left.wait().unwrap();
        let why = done.unwrap_err().message;
        assert!(why.contains("cannot be observed") && why.ends_with("Not rotated"), "{why}");
        assert_eq!((desk.store.agents().unwrap().len(), desk.store.agent(&old).unwrap().transferred_to), (agents, None));

        // 後継を開けなかった。受け持ちは後継に移っていて、元は開けない。後継は、後から開ける
        let old = desk.parent("00000000-fail", None);
        let why = rotate(&mut desk.store, &me, &old, &project, "", &|_, _| Err(Error::unavailable("no tmux"))).unwrap_err();
        let new = desk.store.agent(&old).unwrap().transferred_to.unwrap();
        assert!(why.code == "launch_failed" && why.message.contains(&new[..8]) && why.message.contains("Press r"), "{why}");
        assert_eq!(desk.reopen(&old).unwrap_err().code, "conflict");
        assert_eq!(desk.reopen(&new).unwrap_err().code, "reached");
    }
}
