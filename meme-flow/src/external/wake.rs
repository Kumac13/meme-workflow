//! 発言を待っている Claude Code の親に、新着があることを知らせて動かす。管理プロセスだけが行う。
//! 送るのはイベントの ID だけで、本文は、その発言のときの hook が渡す。新着が無ければ、何も見ず、何も送らない。

use std::collections::HashMap;
use std::thread;

use super::process::Processes;
use super::product::Homes;
use super::{External, Seen, Status, inbox};
use crate::config::Paths;
use crate::store::push::{ACCEPT_MS, Waiting};
use crate::store::{Limits, Store};
use crate::types::*;

/// 届かなかった知らせを、送り直すまでの間隔。使い切ったら、本人に知らせてやめる。
const RETRY_MS: [i64; 2] = [60_000, 300_000];
/// 知らせで始まった発言が、この時間より後に待機中と見えたら、終わったとみなす。
const TURN_MS: i64 = 15_000;

#[derive(Debug, PartialEq)]
enum Step {
    Send,
    Wait,
    GiveUp,
}

/// 1つの親に、いま知らせを送るか。見えた状態と、前に送った記録だけで決める。
fn decide(one: &Waiting, status: Option<Status>, now: i64) -> Step {
    // hook が動いていない起動では、送っても本文を渡せず、届いたかも分からない
    if status != Some(Status::Idle) || !one.hooked || one.arrived_at.is_some() || one.told {
        return Step::Wait;
    }
    let since = now - one.sent_at.unwrap_or(0);
    match one.attempts {
        0 => Step::Send,
        _ if since < ACCEPT_MS => Step::Wait,
        n => match RETRY_MS.get(n as usize - 1) {
            None => Step::GiveUp,
            Some(after) if since >= *after => Step::Send,
            Some(_) => Step::Wait,
        },
    }
}

/// もう1つ動かしてよいか。数えるのは、meme-flow が動かした発言だけ。
fn fits(moving: &HashMap<String, usize>, project: &str, limits: &Limits) -> bool {
    let own = limits.projects.get(project).copied().unwrap_or(limits.per_project);
    moving.values().sum::<usize>() < limits.running && moving.get(project).copied().unwrap_or(0) < own
}

fn message(agent: &str, wake: &str, events: &[String]) -> String {
    format!(
        "[meme-flow] 新着があります。本人の発言ではなく、meme-flow が自動で送った知らせです。本文は、この発言と一緒に hook が渡します。渡されていなければ `meme-flow events --agent {agent} --json` で読んでください。\nイベント: {}\n知らせ: {wake}",
        events.join(" ")
    )
}

/// 見えた状態から、知らせる親を選んで送る。
pub fn round(paths: &Paths, store: &mut Store, seen: &HashMap<String, (External, Seen)>) -> Result<()> {
    let now = now_ms();
    for (agent, _) in seen.iter().filter(|(_, (_, seen))| seen.status == Status::Idle) {
        store.turn_over(agent, now - TURN_MS)?;
    }
    let mut due = vec![];
    for one in store.waiting_to_wake()? {
        match decide(&one, seen.get(&one.agent).map(|(_, seen)| seen.status), now) {
            Step::Send => due.push(one),
            Step::GiveUp => store.wake_failed(&one.agent)?,
            Step::Wait => {}
        }
    }
    if due.is_empty() {
        return Ok(());
    }
    let (limits, homes) = (crate::manager::limits(paths), Homes::from_env());
    let Some(processes) = Processes::read() else { return Ok(()) };
    for one in due {
        if !fits(&store.moving()?, &one.project, &limits) {
            continue;
        }
        let Some((external, _)) = seen.get(&one.agent) else { continue };
        notify(store, external, &homes, &processes)?;
    }
    Ok(())
}

/// 記録した起動の会話だと確かめてから、つなぎ、残し、送る。つながらなければ、何も残さない。
fn notify(store: &mut Store, external: &External, homes: &Homes, processes: &Processes) -> Result<()> {
    let (Some(run), Some(conversation)) = (&external.run, &external.conversation) else { return Ok(()) };
    let Some(root) = external.pid.filter(|pid| processes.get(*pid).is_some_and(|p| !p.started.is_empty() && p.started == external.pid_started)) else { return Ok(()) };
    let Some(peer) = inbox::waiting(homes, processes, root, conversation).and_then(|path| inbox::connect(&path)) else { return Ok(()) };
    let claim = match store.external_claim(&external.agent, run) {
        Ok(claim) => claim,
        Err(e) if ["stale", "busy"].contains(&e.code) => return Ok(()),
        Err(e) => return Err(e),
    };
    if let Some((wake, events)) = store.wake(&claim)? {
        let text = message(&external.agent, &wake, &events);
        // 受け取る側が閉じるのを待つ間、ほかの親の観測を止めない
        thread::spawn(move || inbox::send(peer, &text));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::Provider;
    use super::super::command::Start;
    use super::super::tmux::Place;
    use super::*;
    use crate::config::Project;
    use crate::store::external::Reserve;
    use crate::store::push::{Hook, Moment};
    use crate::store::{NewMaster, Send};
    use serde_json::{Value, json};
    use std::io::Read;
    use std::os::unix::net::UnixListener;

    #[test]
    fn decides_from_the_record() {
        let one = Waiting { hooked: true, ..Waiting::default() };
        assert_eq!(decide(&one, Some(Status::Idle), 0), Step::Send);
        for status in [Status::Starting, Status::Busy, Status::Approval, Status::Unknown, Status::Ended, Status::Gone] {
            assert_eq!(decide(&one, Some(status), 0), Step::Wait);
        }
        assert_eq!(decide(&one, None, 0), Step::Wait);
        // hook が動いていない、まだ動いている、もう本人に知らせた
        for waits in [Waiting { hooked: false, ..one.clone() }, Waiting { arrived_at: Some(1), ..one.clone() }, Waiting { told: true, attempts: 3, ..one.clone() }] {
            assert_eq!(decide(&waits, Some(Status::Idle), i64::MAX), Step::Wait);
        }
        // 送っただけでは届いたことにせず、間を空けて、限られた回数だけ送り直す
        for (attempts, after, step) in [(1, 19, Step::Wait), (1, 59, Step::Wait), (1, 60, Step::Send), (2, 299, Step::Wait), (2, 300, Step::Send), (3, 19, Step::Wait), (3, 20, Step::GiveUp)] {
            let sent = Waiting { attempts, sent_at: Some(1_000_000), ..one.clone() };
            assert_eq!(decide(&sent, Some(Status::Idle), 1_000_000 + after * 1_000), step, "{attempts} {after}");
        }
    }

    #[test]
    fn counts_only_what_it_started() {
        let limits = Limits { running: 2, per_project: 1, projects: HashMap::from([("big".into(), 2)]), ..Limits::default() };
        let moving = |all: &[(&str, usize)]| all.iter().map(|(p, n)| (p.to_string(), *n)).collect::<HashMap<_, _>>();
        assert!(fits(&moving(&[]), "demo", &limits) && fits(&moving(&[("big", 1)]), "big", &limits) && fits(&moving(&[("big", 1)]), "demo", &limits));
        assert!(!fits(&moving(&[("demo", 1)]), "demo", &limits) && !fits(&moving(&[("big", 1), ("other", 1)]), "demo", &limits));
    }

    /// 記録・送る・届いたと分かる・終わる、までの記録の動き。受け口は、この試験が作ったもの。Master も、同じ道で動く。
    #[test]
    fn wakes_once_for_the_same_events() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let project = Project { name: "demo".into(), root: root.clone(), subdirs: vec![], default_model: String::new(), description: String::new() };
        let mut store = Store::open(&Paths { state: root.join("state"), config: root.join("config") }).unwrap();
        let id = store.open_master(&Principal::Human, &NewMaster { project: project.clone(), provider: Provider::Claude, model: String::new() }).unwrap().id;
        let start = Start { agent: id.clone(), run: new_id(), cwd: root.clone(), provider: Provider::Claude, conversation: Some("c".into()), resume: false, model: String::new(), prompt: None };
        store.reserve_external(&Principal::Human, &Reserve { project: &project, start: &start, before: None, last: false }).unwrap();
        let (processes, me) = (Processes::read().unwrap(), std::process::id());
        let place = Place { socket: "/nowhere".into(), pane: "%1".into() };
        store.launched(&id, &start.run, &place, Some(me), &processes.get(me).unwrap().started).unwrap();
        let claim = store.external_claim(&id, &start.run).unwrap();
        let external = store.external(&id).unwrap().unwrap();

        let homes = Homes { claude: root.clone(), codex: root.clone() };
        std::fs::create_dir(root.join("sessions")).unwrap();
        std::fs::write(root.join("sessions/1.json"), json!({"pid": me, "sessionId": "c", "status": "idle", "messagingSocketPath": root.join("s")}).to_string()).unwrap();
        let listener = UnixListener::bind(root.join("s")).unwrap();
        listener.set_nonblocking(true).unwrap();
        let hook = |store: &mut Store, moment, prompt: &str| store.hooked(&claim, &Hook { moment, read_before: true, prompt, room: 9_000, size: str::len }).unwrap().texts.len();
        let due = |store: &Store| store.waiting_to_wake().unwrap().into_iter().next().map(|w| (decide(&w, Some(Status::Idle), now_ms()), w.attempts));

        assert_eq!(hook(&mut store, Moment::Start, ""), 0);
        assert_eq!(due(&store), None);
        notify(&mut store, &external, &homes, &processes).unwrap();
        assert!(listener.accept().is_ok_and(|(mut s, _)| { let mut t = String::new(); s.set_nonblocking(false).unwrap(); s.read_to_string(&mut t).unwrap() == 0 }), "no events, nothing is written");

        let send = Send { to: id.clone(), key: "k".into(), text: "表を直す".into(), ..Send::default() };
        let event = store.send(&Principal::Human, Channel::Cli, &send).unwrap().event.id;
        assert_eq!(due(&store), Some((Step::Send, 0)));
        // 起動した時刻の違うプロセスには、つながない
        notify(&mut store, &External { pid_started: "then".into(), ..external.clone() }, &homes, &processes).unwrap();
        assert!(listener.accept().is_err());
        notify(&mut store, &external, &homes, &processes).unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        peer.set_nonblocking(false).unwrap();
        let mut got = String::new();
        peer.read_to_string(&mut got).unwrap();
        let prompt = serde_json::from_str::<Value>(&got).unwrap()["message"]["content"].as_str().unwrap().to_string();
        assert!(prompt.contains(&event) && !prompt.contains("表を直す"), "{prompt}");
        // 送っただけでは、届いていない。提示もしていない
        assert_eq!((due(&store), store.moving().unwrap()["demo"]), (Some((Step::Wait, 1)), 1));
        assert!(store.event(&event).unwrap().delivery.unwrap().presented_at.is_none());

        assert_eq!(hook(&mut store, Moment::Prompt, &prompt), 1);
        assert_eq!((due(&store), store.moving().unwrap()["demo"]), (None, 1));
        assert_eq!(hook(&mut store, Moment::Ending, ""), 0);
        assert!(store.moving().unwrap().is_empty());
        notify(&mut store, &external, &homes, &processes).unwrap();
        assert!(store.moving().unwrap().is_empty());
        // 本人が始めた発言は、数えない
        hook(&mut store, Moment::Prompt, "続けて");
        assert!(store.moving().unwrap().is_empty());
    }
}
