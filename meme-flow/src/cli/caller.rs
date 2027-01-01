//! 誰がこのコマンドを動かしたか。接続元だけから決め、引数と本文の名乗りは使わない。

use std::io::{IsTerminal, stderr};

use crate::config::Paths;
use crate::external::command::{AGENT_ENV, RUN_ENV};
use crate::external::process::Processes;
use crate::external;
use crate::store::external::External;
use crate::store::{Claim, Store};
use crate::types::{Error, Principal, Result};
use crate::worker::DISPATCH_ENV;

/// AI の道具が、自分の動かすコマンドに渡す環境変数。
pub const MARKS: [&str; 7] = ["CLAUDECODE", "CLAUDE_CODE_SESSION_ID", "CODEX_SESSION_ID", "CODEX_THREAD_ID", "CODEX_SANDBOX", "GEMINI_CLI", "AI_AGENT"];
/// AI の道具のコマンド名。
const TOOLS: [&str; 7] = ["claude", "codex", "gemini", "opencode", "aider", "cursor-agent", "copilot"];

pub struct Caller {
    pub principal: Principal,
    /// そう決めた理由
    pub reason: String,
    /// 製品の中の親なら、いまの起動として書く権利
    pub claim: Option<Claim>,
    pub conversation: Option<String>,
    refused: Option<Refusal>,
}

enum Refusal {
    /// 古い起動など。通常の履歴は読める。
    Write(Error),
    /// 製品のペインの中にいるが、会話が対応していると確かめられない。依頼も見せない。
    Conversation(Error),
}

impl Caller {
    fn new(principal: Principal, reason: impl Into<String>) -> Caller {
        Caller { principal, reason: reason.into(), claim: None, conversation: None, refused: None }
    }

    pub fn check_conversation(&self) -> Result<()> {
        match &self.refused {
            Some(Refusal::Conversation(error)) => Err(error.clone()),
            _ => Ok(()),
        }
    }

    fn check_write(self) -> Result<Self> {
        match self.refused {
            Some(Refusal::Write(error) | Refusal::Conversation(error)) => Err(error),
            None => Ok(self),
        }
    }
}

fn set(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// 担当の中か。担当が親の環境変数を引き継いでいても、親としては扱わない。
pub fn delegated() -> bool {
    set(DISPATCH_ENV).is_some()
}

/// 記録を変えるコマンドを動かした人。古い起動と、交代した後の親なら、何も変えずに失敗にする。
pub fn writer(paths: &Paths) -> Result<Caller> {
    identify(paths).check_write()
}

pub fn identify(paths: &Paths) -> Caller {
    #[cfg(test)]
    if let Some(caller) = tests::NEXT_CALLER.take() {
        return caller;
    }
    if delegated() {
        return Caller::new(Principal::Program, "called from delegated work");
    }
    if let Some(id) = set(AGENT_ENV) {
        return agent(paths, id);
    }
    let mark = MARKS.iter().find(|name| set(name).is_some());
    // 出力を読み取る道具は、標準エラーを端末につながない。標準入力は本文に使うので見ない
    decide(stderr().is_terminal(), mark.copied(), || {
        let all = Processes::read()?;
        let found = all.ancestors(std::process::id());
        (!found.is_empty()).then(|| found.into_iter().map(|(_, p)| p.command.clone()).collect())
    })
}

/// 製品で動く親の中か。親とみなすのは、いまの起動のプロセスの中にいるときだけ。
/// 渡された起動の ID が古ければ、プロセスを確かめられなくても、古いと分かる。プログラムとして書かせることもしない。
fn agent(paths: &Paths, id: String) -> Caller {
    let Ok(store) = Store::open_to_read(paths) else { return unknown_agent() };
    let Ok(Some(session)) = store.external(&id) else { return unknown_agent() };
    let inside = Processes::read().filter(|all| external::calling(&store, &id, all, std::process::id()));
    in_session(&store, &session, set(RUN_ENV), inside.is_some(), || inside.and_then(|all| external::calling_conversation(&session, all)))
}

fn refused(error: Error, refusal: impl FnOnce(Error) -> Refusal) -> Caller {
    Caller { refused: Some(refusal(error.clone())), ..Caller::new(Principal::Program, error.message) }
}

fn unknown_agent() -> Caller {
    // プログラムとして書かせると、読んだことにならず、同じキーの送り直しが2件になる
    let reason = format!("{AGENT_ENV} is set, but it could not be confirmed that this runs inside that agent");
    let error = Error { retryable: true, ..Error::unavailable(format!("{reason}. Nothing was changed. Try again, without running it in the background")) };
    Caller { refused: Some(Refusal::Write(error)), ..Caller::new(Principal::Program, reason) }
}

fn in_session(store: &Store, session: &External, given: Option<String>, inside: bool, observe: impl FnOnce() -> Option<String>) -> Caller {
    let conversation = inside.then(observe).flatten();
    if inside {
        let checked = match conversation.as_ref() {
            Some(active) if session.conversation.as_ref() == Some(active) => Ok(()),
            Some(active) if session.conversation.is_none() => store.another_parent_has(session, active).and_then(|other| {
                if other { Err(Error::conflict(external::DIFFERENT_CONVERSATION)) } else { Ok(()) }
            }),
            Some(_) => Err(Error::conflict(external::DIFFERENT_CONVERSATION)),
            None => Err(Error::unavailable("The conversation open in this pane could not be confirmed. Try again")),
        };
        if let Err(error) = checked {
            return refused(Error { retryable: true, ..error }, Refusal::Conversation);
        }
    }
    let id = &session.agent;
    let Some(run) = given.as_ref().or(session.run.as_ref().filter(|_| inside)) else { return unknown_agent() };
    match store.external_claim(id, run) {
        Err(e) => refused(e, Refusal::Write),
        Ok(claim) if inside => Caller { claim: Some(claim), conversation, ..Caller::new(Principal::Agent { id: id.clone() }, format!("started inside agent {id}")) },
        Ok(_) => unknown_agent(),
    }
}

/// 本人とみなすのは、端末があり、AI の道具から呼ばれていないと確かめられたときだけ。分からなければ、プログラムとして扱う。
fn decide(terminal: bool, mark: Option<&str>, ancestors: impl FnOnce() -> Option<Vec<String>>) -> Caller {
    let program = |reason: String| Caller::new(Principal::Program, reason);
    if !terminal {
        return program("standard error is not a terminal".into());
    }
    if let Some(mark) = mark {
        return program(format!("{mark} is set"));
    }
    match ancestors() {
        None => program("the calling processes could not be read".into()),
        Some(commands) => match commands.iter().find_map(|c| tool(c)) {
            Some(tool) => program(format!("called from {tool}")),
            None if straight_from_tmux(&commands) => program("tmux started this command directly. Type it in a shell instead".into()),
            None => Caller::new(Principal::Human, "terminal"),
        },
    }
}

/// tmux の窓のコマンドとして動いているか(tmux new-window 'meme-flow …')。製品の中の AI も、この形なら本人の端末に見える。
/// 本人が窓のシェルで打ったものなら、間に -c の無いシェルが居る。シェルに打ち込む形(send-keys)は、本人と見分けられない。
fn straight_from_tmux(commands: &[String]) -> bool {
    let words = |c: &str| c.split_whitespace().map(String::from).collect::<Vec<_>>();
    let base = |word: &str| word.rsplit('/').next().unwrap_or_default().trim_start_matches('-').to_string();
    let Some(at) = commands.iter().position(|c| words(c).first().is_some_and(|w| base(w).trim_end_matches(':') == "tmux")) else { return false };
    let runs_one = |command: &String| {
        let words = words(command);
        let shell = words.first().is_some_and(|w| ["sh", "bash", "zsh", "fish", "dash"].contains(&base(w).as_str()));
        shell && words.iter().skip(1).any(|w| w.starts_with('-') && !w.starts_with("--") && w.contains('c'))
    };
    commands[..at].iter().all(runs_one)
}

/// コマンド行が AI の道具なら、その名前。スクリプトとして動くものは、2つ目の語で見分ける。
pub fn tool(command: &str) -> Option<&'static str> {
    let name = |word: &str| word.rsplit('/').next().unwrap_or_default().trim_start_matches('-').to_string();
    let mut words = command.split_whitespace();
    let first = words.next()?;
    if first.contains("/claude/versions/") {
        return Some("claude");
    }
    let mut names = vec![name(first)];
    if ["node", "bun", "deno"].contains(&names[0].as_str()) || names[0].to_lowercase().starts_with("python") {
        names.extend(words.find(|w| !w.starts_with('-')).map(name));
    }
    TOOLS.into_iter().find(|t| names.iter().any(|n| n == t || n.strip_suffix(".js") == Some(t)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    use clap::Parser;
    use serde_json::{Value, json};

    use crate::config::{Project, add_project};
    use crate::external::{Provider, Seen, Status, command::Start, tmux::Place};
    use crate::store::external::{Act, Reserve};
    use crate::store::Send;
    use crate::types::Channel;

    thread_local! {
        // CLI の実行中に製品や tmux を起動せず、接続元は試験のスレッドだけで差し替える。
        pub(super) static NEXT_CALLER: Cell<Option<Caller>> = const { Cell::new(None) };
    }

    fn command(paths: &Paths, args: &[&str], caller: Caller) -> (i32, String, Value) {
        let command = super::super::Cli::try_parse_from(std::iter::once("meme-flow").chain(args.iter().copied())).unwrap().command;
        NEXT_CALLER.set(Some(caller));
        let result = external::with_no_processes_or_panes(&paths.state, || super::super::run(paths, command));
        NEXT_CALLER.take();
        let (mut out, mut err) = (vec![], vec![]);
        let exit = super::super::write_result(result, true, &mut out, &mut err);
        assert!(err.is_empty(), "{args:?}: {}", String::from_utf8_lossy(&err));
        let out = String::from_utf8(out).unwrap();
        let value = serde_json::from_str(&out).unwrap();
        (exit, out, value)
    }

    #[test]
    fn cli_details_require_the_calling_panes_conversation() {
        const BODY: &str = "request for A\nrequest body for A";
        const DETAIL: &str = "request body for A";
        const OTHER_BODY: &str = "request for B\nrequest body for B";
        for provider in [Provider::Claude, Provider::Codex] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            let paths = Paths { state: root.join("state"), config: root.join("config") };
            let project = add_project(&paths, root.to_str().unwrap(), Some("demo")).unwrap();
            let mut store = Store::open(&paths).unwrap();
            for (id, conversation) in [("a", "a-thread"), ("b", "b-thread")] {
                let start = Start { agent: id.into(), run: format!("run-{id}"), cwd: root.clone(), provider, conversation: Some(conversation.into()), resume: false, model: String::new(), prompt: None };
                store.reserve_external(&Principal::Human, &Reserve { project: &project, start: &start, before: None, last: false }).unwrap();
                // 実際のペインにはつながない。呼び出し元は A の起動のまま、観測した会話だけを変える。
                let place = Place { socket: String::new(), pane: "%1".into() };
                store.launched(id, &start.run, &place, None, "").unwrap();
            }
            let a = store.external("a").unwrap().unwrap();
            let [request, other] = [("a", BODY), ("b", OTHER_BODY)].map(|(id, body)| {
                let send = Send { to: id.into(), key: format!("ask-{id}"), text: body.into(), ..Send::default() };
                store.send(&Principal::Human, Channel::Cli, &send).unwrap().event
            });
            let through = request.seq.to_string();
            let delivery = || [&request.id, &other.id].map(|id| serde_json::to_value(store.event(id).unwrap().delivery.unwrap()).unwrap());
            let original_delivery = delivery();
            for record in &original_delivery {
                assert!(record["presented_at"].is_null() && record["received_at"].is_null() && record["handled_at"].is_null());
            }

            for (mode, active, reason) in [
                ("switched", Some("b-thread"), Some("conflict")),
                ("unobservable", None, Some("unavailable")),
                ("matched", Some("a-thread"), None),
                ("human", Some("b-thread"), None),
                ("program", Some("b-thread"), None),
            ] {
                let pane = || in_session(&store, &a, a.run.clone(), true, || active.map(String::from));
                let caller = || match mode {
                    "human" => decide(true, None, || Some(vec!["/bin/zsh".into()])),
                    "program" => decide(false, None, || None),
                    _ => pane(),
                };
                if let Some(reason) = reason {
                    for args in [&["events", "--agent", "a"][..], &["events", "ack", "--agent", "a", "--through", &through]] {
                        let (exit, out, value) = command(&paths, args, caller());
                        assert_eq!((exit, &value["error"]["code"], out.contains(DETAIL)), (1, &json!(reason), false), "{provider:?} {mode} {args:?}: {out}");
                    }
                }
                for (group, unknown) in [("agent", "Unknown agent"), ("session", "Unknown session")] {
                    let (exit, out, value) = command(&paths, &[group, "show", "a"], caller());
                    let correct = match reason {
                        Some(reason) => exit == 1 && value["error"]["code"] == reason && value["error"]["retryable"] == true && value["data"].is_null() && !out.contains(DETAIL),
                        None => exit == 0 && value["data"]["requests"][0]["body"] == BODY,
                    };
                    assert!(correct, "{provider:?} {mode} {group} show a: exit={exit}, {out}");
                    if mode == "matched" {
                        let matched = caller();
                        assert_eq!(matched.principal, Principal::Agent { id: "a".into() });
                        assert!(matched.claim.is_some());
                        let (exit, out, value) = command(&paths, &[group, "show", "b"], matched);
                        assert_eq!((exit, &value["data"]["id"], &value["data"]["requests"][0]["body"]), (0, &json!("b"), &json!(OTHER_BODY)), "{provider:?} {group} show b: {out}");

                        let (exit, out, value) = command(&paths, &[group, "show", "missing"], caller());
                        let error = json!({"code": "not_found", "message": unknown, "retryable": false});
                        assert_eq!((exit, &value["error"]), (1, &error), "{provider:?} {group} show missing: {out}");
                    }
                }
                for (args, list) in [(&["agent", "list"][..], "agents"), (&["session", "list", "--project", "demo"], "sessions")] {
                    let (exit, out, value) = command(&paths, args, caller());
                    assert_eq!(exit, 0, "{out}");
                    let agents = value["data"][list].as_array().unwrap();
                    assert!(agents.iter().any(|agent| agent["id"] == "a" && agent["title"] == "request for A"));
                    assert!(agents.iter().any(|agent| agent["id"] == "b"));
                    assert!(!out.contains(DETAIL));
                }
                assert_eq!(delivery(), original_delivery, "{provider:?} {mode}");
                for reader in [Principal::Agent { id: "a".into() }, Principal::Human, Principal::Program] {
                    for id in ["a", "b"] {
                        assert_eq!(store.cursor(&reader, id).unwrap(), 0, "{provider:?} {mode} {reader:?} {id}");
                    }
                }
            }
        }
    }

    #[test]
    fn product_conversation_mismatch_refuses_delivery_and_writes() {
        for provider in [Provider::Claude, Provider::Codex] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path();
            let project = Project { name: "demo".into(), root: root.into(), subdirs: vec![], default_model: String::new(), description: String::new(), skills: vec![] };
            let mut store = Store::open(&Paths { state: root.join("state"), config: root.join("config") }).unwrap();
            for (id, conversation) in [("a", Some("a-thread")), ("b", Some("b-thread")), ("new", None)] {
                let start = Start { agent: id.into(), run: format!("run-{id}"), cwd: root.into(), provider, conversation: conversation.map(String::from), resume: false, model: String::new(), prompt: None };
                let place = Place { socket: "unused".into(), pane: "%1".into() };
                store.reserve_external(&Principal::Human, &Reserve { project: &project, start: &start, before: None, last: false }).unwrap();
                store.launched(id, &start.run, &place, Some(20), "then").unwrap();
            }

            let a = store.external("a").unwrap().unwrap();
            let send = Send { to: "a".into(), key: "ask-a".into(), text: "for a".into(), ..Send::default() };
            let request = store.send(&Principal::Human, Channel::Cli, &send).unwrap().event;
            let switched = Seen { status: Status::Approval, conversation: Some("b-thread".into()), exit: None, place: None };
            store.observed("a", &a, &switched).unwrap();
            assert_eq!(store.external("a").unwrap().unwrap().status, a.status);
            assert_eq!(store.external("a").unwrap().unwrap().conversation, a.conversation);
            assert_eq!(store.external("b").unwrap().unwrap().conversation.as_deref(), Some("b-thread"));

            let new = store.external("new").unwrap().unwrap();
            for session in [&a, &new] {
                let mismatch = in_session(&store, session, session.run.clone(), true, || switched.conversation.clone());
                assert!(mismatch.claim.is_none());
                assert_eq!(mismatch.check_conversation().unwrap_err().code, "conflict");
                assert_eq!(mismatch.check_write().err().unwrap().code, "conflict");
            }
            let unknown = in_session(&store, &a, a.run.clone(), true, || None);
            assert!(unknown.claim.is_none());
            assert_eq!(unknown.check_conversation().unwrap_err().code, "unavailable");
            let delivery = store.event(&request.id).unwrap().delivery.unwrap();
            assert!(delivery.presented_at.is_none() && delivery.received_at.is_none() && delivery.handled_at.is_none());

            let matched = in_session(&store, &a, a.run.clone(), true, || a.conversation.clone());
            matched.check_conversation().unwrap();
            let claim = matched.check_write().ok().unwrap().claim.unwrap();
            assert!(store.external_show(&claim, 0).unwrap().iter().any(|event| event.id == request.id));
            store.external_read(&claim, request.seq).unwrap();
            store.act_external(&claim, "reply-a", &Act::Reply { to_event: &request.id, done: true, text: "done" }).unwrap();
            let delivery = store.event(&request.id).unwrap().delivery.unwrap();
            assert!(delivery.presented_at.is_some() && delivery.received_at.is_some() && delivery.handled_at.is_some());

            assert!(in_session(&store, &new, new.run.clone(), true, || Some("unused-thread".into())).claim.is_some());
        }
    }

    fn origin(terminal: bool, mark: Option<&str>, ancestors: Option<&[&str]>) -> Principal {
        decide(terminal, mark, || ancestors.map(|a| a.iter().map(|s| s.to_string()).collect())).principal
    }

    #[test]
    fn only_a_terminal_without_ai_tools_is_the_user() {
        assert_eq!(origin(true, None, Some(&["-zsh", "tmux new -s work", "vim claude"])), Principal::Human);
        // tmux の窓のシェルで打ったもの。エディタの中からや、スクリプトを通したものも同じ
        for commands in [&["-zsh", "tmux"][..], &["fish", "/opt/homebrew/bin/tmux -u"], &["/bin/sh -c x", "vim", "tmux"], &["sh run.sh", "-fish", "tmux"], &["zsh", "zsh -c zsh", "tmux"]] {
            assert_eq!(origin(true, None, Some(commands)), Principal::Human, "{commands:?}");
        }
        // 窓のコマンドとして、じかに動かしたもの
        for commands in [&["tmux new -s work"][..], &["zsh -c x", "tmux"], &["/opt/homebrew/bin/fish -lc x", "tmux: server"]] {
            assert_eq!(origin(true, None, Some(commands)), Principal::Program, "{commands:?}");
        }
        assert_eq!(origin(false, None, Some(&["-zsh"])), Principal::Program);
        assert_eq!(origin(true, Some("CLAUDECODE"), Some(&["-zsh"])), Principal::Program);
        assert_eq!(origin(true, None, None), Principal::Program);
        for command in ["claude", "/opt/bin/codex exec x", "node /opt/bin/gemini", "/Users/x/.local/share/claude/versions/2.1.0 -p", "python3.12 -u /bin/aider"] {
            assert_eq!(origin(true, None, Some(&["/bin/zsh -c x", command])), Principal::Program, "{command}");
        }
    }
}
