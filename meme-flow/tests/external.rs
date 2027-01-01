//! 製品の CLI で開く親の、起動・対応・終わり方。専用の tmux で sleep とシェルだけを動かす。製品もその代わりも動かさない。

mod common;

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use common::Home;
use meme_flow::config::Project;
use meme_flow::external::command::{Start, which};
use meme_flow::external::tmux::Place;
use meme_flow::external::{self, Open, Opened, Provider, Seen, Status, Which};
use meme_flow::store::external::Reserve;
use meme_flow::store::{Send, Store};
use meme_flow::types::*;
use serde_json::{Value, json};

fn project(home: &Home) -> Project {
    Project { name: "demo".into(), root: home.path().join("demo"), subdirs: vec![], default_model: String::new(), description: String::new(), skills: vec![] }
}

/// 起動の記録だけを作る。何も動かさない。
fn record(store: &mut Store, project: &Project, conversation: Option<&str>) -> String {
    let start = Start { agent: new_id(), provider: Provider::Codex, conversation: conversation.map(String::from), resume: false, model: String::new() };
    let token = store.reserve_external(&Principal::Human, &Reserve { project, start: &start, before: None, last: false }).unwrap();
    let place = Place { socket: "/nowhere".into(), pane: "%1".into() };
    store.launched(&start.agent, &token, &place, Some(1), "then").unwrap();
    start.agent
}

#[test]
fn a_conversation_belongs_to_one_parent() {
    let home = Home::new();
    let (mut store, project) = (home.store(), project(&home));
    let (first, second) = (record(&mut store, &project, None), record(&mut store, &project, None));
    for id in [&first, &second] {
        let before = store.external(id).unwrap().unwrap();
        store.observed(id, &before, &Seen { status: Status::Idle, conversation: Some("same".into()), exit: None, place: None }).unwrap();
    }
    assert_eq!(store.external(&first).unwrap().unwrap().conversation.as_deref(), Some("same"));
    assert_eq!(store.external(&second).unwrap().unwrap().conversation, None);

    // 同じ記録を見て開こうとした2つのうち、引き受けるのは1つだけ
    let before = store.external(&first).unwrap();
    let start = Start { agent: first.clone(), provider: Provider::Codex, conversation: Some("same".into()), resume: true, model: String::new() };
    let reserve = Reserve { project: &project, start: &start, before: before.as_ref(), last: true };
    store.reserve_external(&Principal::Human, &reserve).unwrap();
    assert_eq!(store.reserve_external(&Principal::Human, &reserve).unwrap_err().code, "busy");
    assert_eq!(store.reserve_external(&Principal::Agent { id: second }, &reserve).unwrap_err().code, "forbidden");
}

/// 管理プロセスは、製品で動く親の入力を作らない。native の親には作る。
#[test]
fn the_manager_leaves_them_alone() {
    let home = Home::new();
    let (mut store, project) = (home.store(), project(&home));
    let external = record(&mut store, &project, None);
    let native = store.create_parent(&Principal::Human, &project, "m", &project.root, &[]).unwrap().id;
    store.start_manager("m", std::process::id()).unwrap();
    for to in [&external, &native] {
        let send = Send { to: to.clone(), key: to.clone(), text: "t".into(), corrects: None, tasks: vec![] };
        store.send(&Principal::Program, Channel::Cli, &send).unwrap();
    }
    assert!(store.claim("m").unwrap().is_some());
    assert!(store.claim("m").unwrap().is_none());
    assert_eq!(store.runs(&external, 9).unwrap(), json!([]));
    assert_eq!(store.last_parent_on(&project.root, "native").unwrap().unwrap().id, native);
    assert_eq!(store.last_parent_on(&project.root, "codex").unwrap().unwrap().id, external);
}

/// 専用の tmux サーバー。失敗しても残さない。
struct Server(PathBuf);

impl Server {
    fn run(&self, args: &[&str]) -> bool {
        Command::new("tmux").arg("-S").arg(&self.0).args(args).output().unwrap().status.success()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.run(&["kill-server"]);
    }
}

fn wait_for(path: &Path) {
    let until = Instant::now() + Duration::from_secs(20);
    while !path.exists() {
        assert!(Instant::now() < until, "{} was not written", path.display());
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn shell(script: &str) -> Vec<String> {
    ["/bin/sh", "-c", script].map(String::from).to_vec()
}

#[test]
fn opens_stops_and_resumes() {
    let home = Home::new();
    let tmux = which("tmux").expect("tmux is needed for this test");
    let path = std::env::var("PATH").unwrap();
    // SAFETY: 環境変数を変えるのも、ほかのスレッドと同時に読むのも、この試験だけ(README は --test-threads=1)
    unsafe {
        // 利用者の tmux の設定と、製品の記録を読まない
        for name in ["TMUX", "XDG_CONFIG_HOME", "CLAUDE_CONFIG_DIR", "CODEX_HOME"] {
            std::env::remove_var(name);
        }
        std::env::set_var("HOME", home.path());
        std::env::set_var("TMUX_TMPDIR", home.path());
        std::env::set_var(external::tmux::SOCKET_ENV, "t");
    }
    let uid = fs::metadata(home.path()).map(|m| std::os::unix::fs::MetadataExt::uid(&m)).unwrap();
    let server = Server(home.path().join(format!("tmux-{uid}/t")));
    // コマンドの側からは、tmux だけが見つかる
    fs::create_dir(home.path().join("bin")).unwrap();
    std::os::unix::fs::symlink(tmux, home.path().join("bin/tmux")).unwrap();
    let demo = home.path().join("demo");
    assert_eq!(home.run(&["project", "add", demo.to_str().unwrap()], "").exit, 0);
    let (mut store, project) = (home.store(), project(&home));
    let data = |args: &[&str]| -> Value {
        let done = home.run(&[args, &["--json"]].concat(), "");
        assert_eq!(done.exit, 0, "{args:?}: {}{}", done.stdout, done.stderr);
        done.json()["data"].clone()
    };
    let refused = |args: &[&str]| home.run(&[args, &["--json"]].concat(), "").json()["error"]["code"].as_str().unwrap_or_default().to_string();
    // 開いた結果と、頼まれた起動
    let open = |store: &mut Store, provider, which, argv: Vec<String>| -> (Result<Opened>, Option<Start>) {
        let asked = RefCell::new(None);
        let opened = external::open(store, &Principal::Human, &Open { project: &project, provider, which, model: None }, &|start| {
            *asked.borrow_mut() = Some(start.clone());
            Ok(argv.clone())
        });
        (opened, asked.into_inner())
    };

    // 製品が無ければ、親も作らない
    let missing = home.run(&["parent", "open", "--project", "demo", "--provider", "claude", "--json"], "");
    assert_eq!((missing.exit, missing.json()["error"]["message"].clone()), (1, json!("Claude Code executable not found")));
    assert!(store.agents().unwrap().is_empty());

    let inside = format!("while [ ! -e '{0}' ]; do sleep 0.05; done; . '{0}'; exec sleep 600", home.path().join("run.sh").display());
    let (opened, first) = open(&mut store, Provider::Claude, Which::Last, shell(&inside));
    let (opened, first) = (opened.unwrap(), first.unwrap());
    let id = opened.agent.id.clone();
    assert!(opened.created && opened.launched && !first.resume);
    assert_eq!((opened.seen.status, opened.external.conversation.clone()), (Status::Starting, first.conversation.clone()));
    assert_ne!(first.conversation.as_deref(), Some(id.as_str()));

    // 開いているものは、選ぶだけで、もう1つは起動しない
    let (again, start) = open(&mut store, Provider::Claude, Which::Last, shell("exit 9"));
    let again = again.unwrap();
    assert!(start.is_none());
    assert_eq!((again.agent.id.as_str(), again.created, again.launched), (id.as_str(), false, false));
    assert_eq!(refused(&["agent", "resume", &id]), "conflict");

    // 製品が書く記録の形から、状態を読む
    let sessions = home.path().join(".claude/sessions");
    fs::create_dir_all(&sessions).unwrap();
    let say = |status: &str| {
        let record = json!({"pid": opened.external.pid, "sessionId": first.conversation, "status": status, "updatedAt": 1});
        fs::write(sessions.join("1.json"), record.to_string()).unwrap();
    };
    say("busy");
    assert_eq!(data(&["agent", "show", &id])["state"], "running");
    say("idle");
    let shown = data(&["agent", "show", &id]);
    assert_eq!((&shown["state"], &shown["session"]["status"], &shown["waiting_for"]), (&json!("idle"), &json!("idle"), &json!([])));
    assert_eq!(json!(external::place(&store, &id).unwrap()), shown["session"]["place"]);

    let sent = data(&["agent", "send", "--to", &id, "--request-id", "a", "--text", "依頼"]);
    assert_eq!((&sent["status"], &sent["applies"], &sent["waiting_for"]), (&json!("stored"), &json!("next_input"), &json!(["next_input"])));
    assert!(!sent["note"].as_str().unwrap().contains("manager"), "{sent}");

    // 名乗るだけでは、その親にならない
    let mut claimed = home.command(&["doctor", "--json"]);
    let out: Value = serde_json::from_slice(&claimed.env("MEME_FLOW_AGENT", &id).output().unwrap().stdout).unwrap();
    assert_eq!(out["data"]["caller"]["origin"], "program");

    // 中から動かしたコマンドは、その親のもの
    let flow = format!(
        "MEME_FLOW_AGENT={id} MEME_FLOW_STATE_DIR='{}' MEME_FLOW_CONFIG_DIR='{}' '{}'",
        home.paths().state.display(), home.paths().config.display(), env!("CARGO_BIN_EXE_meme-flow")
    );
    let (event, seq, out) = (sent["event_id"].as_str().unwrap(), &sent["seq"], home.path().display());
    let script = format!(
        "{flow} project current --json > '{out}/current'\n{flow} events ack --agent {id} --through {seq} --json > '{out}/ack'\n\
         {flow} events --agent {id} --after 0 --json > '{out}/read'\n{flow} agent reply --in-reply-to {event} --request-id r --text 済み --json > '{out}/reply'\n\
         {flow} agent stop {id} --json > '{out}/stop'\n: > '{out}/done'\n"
    );
    fs::write(home.path().join("run.tmp"), script).unwrap();
    fs::rename(home.path().join("run.tmp"), home.path().join("run.sh")).unwrap();
    wait_for(&home.path().join("done"));
    let said = |name: &str| -> Value { serde_json::from_str(&fs::read_to_string(home.path().join(name)).unwrap()).unwrap() };
    assert_eq!((&said("current")["data"]["reason"], &said("current")["data"]["parent_id"]), (&json!("parent"), &json!(id)));
    assert_eq!(said("read")["data"]["events"][0]["status"], "received");
    assert_eq!((&said("reply")["data"]["origin"], &said("reply")["data"]["from"]), (&json!("agent"), &json!(id)));
    assert_eq!(said("stop")["error"]["code"], "forbidden");
    let shown = data(&["agent", "show", &id]);
    assert_eq!((&shown["requests"][0]["state"], &shown["state"]), (&json!("done"), &json!("idle")));
    assert_eq!(data(&["events", "--agent", &id])["events"][0]["status"], "handled");

    // 止めると、届いたものは再開を待つ
    let stopped = data(&["agent", "stop", &id]);
    assert_eq!((&stopped["state"], &stopped["session"]["status"], &stopped["waiting_for"]), (&json!("stopped"), &json!("ended"), &json!(["resume"])));
    let sent = data(&["agent", "send", "--to", &id, "--request-id", "b", "--text", "次"]);
    assert_eq!((&sent["applies"], &sent["waiting_for"]), (&json!("waiting_resume"), &json!(["resume"])));

    // 続きは、同じ親の同じ会話。すぐ終わっても、終了値と出力のペインが分かる
    let conversation = first.conversation.clone().unwrap();
    fs::create_dir_all(home.path().join(".claude/projects/x")).unwrap();
    fs::write(home.path().join(format!(".claude/projects/x/{conversation}.jsonl")), "").unwrap();
    let (failed, second) = open(&mut store, Provider::Claude, Which::Agent(&id), shell("echo no; exit 3"));
    let (failed, second) = (failed.unwrap(), second.unwrap());
    assert!(second.resume && failed.launched && !failed.created);
    assert_eq!((failed.agent.id.as_str(), second.conversation), (id.as_str(), Some(conversation)));
    assert_eq!((failed.seen.status, failed.seen.exit, failed.seen.place.is_some()), (Status::Ended, Some(3), true));

    // 終わりを見届ける前に消えたものと、見られないものを分ける
    let other = open(&mut store, Provider::Codex, Which::New, ["sleep", "600"].map(String::from).to_vec()).0.unwrap();
    assert_eq!(other.external.conversation, None);
    let status = |store: &Store| external::observe(store).unwrap()[&other.agent.id].1.status;
    // SAFETY: 上と同じ
    unsafe { std::env::set_var("PATH", "/nonexistent") };
    assert_eq!(status(&store), Status::Unknown);
    let refused = open(&mut store, Provider::Codex, Which::Last, shell("exit 9")).0.err().unwrap();
    // SAFETY: 上と同じ
    unsafe { std::env::set_var("PATH", path) };
    assert!(refused.retryable && refused.code == "unavailable", "{refused}");
    assert_eq!(status(&store), Status::Starting);
    assert!(server.run(&["kill-pane", "-t", &other.seen.place.unwrap().pane]));
    assert_eq!(status(&store), Status::Gone);
    external::sync(&mut store).unwrap();
    assert_eq!(store.agent(&other.agent.id).unwrap().state, AgentState::Stopped);
}
