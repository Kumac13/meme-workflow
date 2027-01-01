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

#[cfg(test)]
mod tests {
    use super::super::command::Start as Launching;
    use super::*;
    use crate::config::Paths;
    use crate::store::external::Reserve;

    #[test]
    fn a_master_cannot_fork_or_reopen_after_replacement() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let project = Project { name: "demo".into(), root: root.clone(), subdirs: vec![], default_model: String::new(), description: String::new(), skills: vec![] };
        let paths = Paths { state: root.join("state"), config: root.join("config") };
        let mut store = Store::open(&paths).unwrap();
        let me = Principal::Human;
        let master = NewMaster { project: project.clone(), provider: Some(Provider::Codex), model: String::new() };
        let old = store.open_master(&me, &master).unwrap().id;
        let start = Launching { run: "run".into(), cwd: root, prompt: None, provider: Provider::Codex, conversation: None, resume: false, model: String::new(), agent: old.clone() };
        store.reserve_external(&me, &Reserve { project: &project, start: &start, before: None, last: false }).unwrap();

        let refuse_start = |_: &mut Store, _: &Agent| panic!("must not start");
        assert_eq!(fork(&mut store, &me, &old, &project, "", &refuse_start).unwrap_err().code, "conflict");

        let next = store.replace_master(&me, &old, &master).unwrap();
        let why = open(&mut store, &me, &next, &|_, _| Err(Error::unavailable("could not open"))).unwrap_err();
        assert_eq!(why.code, "launch_failed");
        assert!(why.retryable && why.message.contains(&next.id[..8]));
        let current = store.master().unwrap().unwrap();
        assert_eq!((current.id.as_str(), current.state), (next.id.as_str(), AgentState::Stopped));

        let ask = super::super::Open { project: &project, provider: Provider::Codex, which: super::super::Which::Agent(&old), model: None, cwd: None };
        assert_eq!(super::super::open(&paths, &mut store, &me, &ask, &|_| panic!("must not reopen")).map(drop).unwrap_err().code, "conflict");
    }
}
