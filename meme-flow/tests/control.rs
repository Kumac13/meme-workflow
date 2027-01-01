//! Master・引き継ぎ・取消・承認・待ちの表示と、管理プロセスの強制終了からの再開を、本物のコマンドで確かめる。
//! モデルにはつながない。管理プロセスは一時の置き場で動かし、失敗しても残さない。

mod common;

use std::fs;
use std::thread;
use std::time::{Duration, Instant};

use common::Home;
use meme_flow::store::{Claim, Op, Store};
use meme_flow::types::*;
use serde_json::{Value, json};

/// 応答の代わりに、管理プロセスが居なくなるまで終わらない認証のコマンド。モデルへつなぐ前に止まる。
const BLOCKED: &str = "while kill -0 \"$PPID\" 2>/dev/null; do sleep 0.1; done";

fn configure(home: &Home, models: Value) {
    let projects = json!([{"name": "demo", "root": home.path().join("demo")}, {"name": "other", "root": home.path().join("other")}]);
    let config = json!({"version": 1, "default_model": "blocked", "models": models, "projects": projects});
    fs::create_dir_all(home.paths().config).unwrap();
    fs::write(home.paths().config_file(), config.to_string()).unwrap();
}

fn home() -> Home {
    let home = Home::new();
    configure(&home, json!({"blocked": {"kind": "anthropic", "model": "none", "auth": {"command": ["/bin/sh", "-c", BLOCKED]}}}));
    home
}

fn data(home: &Home, args: &[&str]) -> Value {
    let done = home.run(&[args, &["--json"]].concat(), "");
    assert_eq!(done.exit, 0, "{args:?}: {}{}", done.stdout, done.stderr);
    done.json()["data"].clone()
}

fn refused(home: &Home, args: &[&str]) -> String {
    let done = home.run(&[args, &["--json"]].concat(), "");
    assert_ne!(done.exit, 0, "{args:?}");
    done.json()["error"]["code"].as_str().unwrap().to_string()
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or_else(|| panic!("{value}"))
}

fn open(home: &Home) -> String {
    text(&data(home, &["parent", "open", "--project", "demo", "--provider", "native", "--new"])["id"]).to_string()
}

fn wait(what: &str, ready: impl Fn() -> bool) {
    let until = Instant::now() + Duration::from_secs(15);
    while !ready() {
        assert!(Instant::now() < until, "timed out: {what}");
        thread::sleep(Duration::from_millis(30));
    }
}

/// 開くだけではモデルを動かさない。2回目は同じ Master で、設定が無くても開ける。
#[test]
fn master_opens_without_running() {
    let home = home();
    let first = data(&home, &["master", "open"]);
    assert_eq!((&first["role"], &first["state"], &first["created"]), (&json!("master"), &json!("idle"), &json!(true)));
    fs::remove_file(home.paths().config_file()).unwrap();
    let again = data(&home, &["master", "open"]);
    assert_eq!((&again["id"], &again["created"]), (&first["id"], &json!(false)));
    let shown = data(&home, &["agent", "show", text(&first["id"])]);
    assert_eq!((&shown["requests"], &shown["runs"]), (&json!([]), &json!([])));
}

/// 引数と、重複の防止は現行と同じ。場所は、Project の中だけ。
#[test]
fn handoff_from_a_terminal() {
    let home = home();
    fs::create_dir(home.path().join("demo/part")).unwrap();
    let base = ["session", "handoff", "--provider", "native", "--title", "集計の直し", "--request-id", "r", "--prompt"];
    let first = data(&home, &[&base[..], &["直す"]].concat());
    assert_eq!((&first["project"], &first["title"], &first["state"]), (&json!("demo"), &json!("集計の直し"), &json!("runnable")));
    assert_eq!((&first["status"], &first["waiting_for"], &first["source_session"]), (&json!("stored"), &json!(["manager"]), &json!(null)));
    let again = data(&home, &[&base[..], &["直す"]].concat());
    assert_eq!((&again["session_id"], &again["duplicate"]), (&first["session_id"], &json!(true)));
    assert_eq!(refused(&home, &[&base[..], &["別"]].concat()), "conflict");
    assert_eq!(data(&home, &["agent", "list"])["agents"].as_array().unwrap().len(), 1);
    assert_eq!(data(&home, &["agent", "show", text(&first["session_id"])])["requests"][0]["body"], "直す");

    let more = ["session", "handoff", "--provider", "native", "--title", "t", "--prompt", "p", "--request-id", "r2", "--project"];
    let outside = home.path().join("other");
    assert_eq!(refused(&home, &[&more[..], &["demo", "--cwd", outside.to_str().unwrap()]].concat()), "invalid_input");
    assert_eq!(refused(&home, &[&more[..], &["demo", "--model", "absent"]].concat()), "unavailable");
    let inside = home.path().join("demo/part");
    assert_eq!(data(&home, &[&more[..], &["demo", "--cwd", inside.to_str().unwrap()]].concat())["cwd"], json!(inside));
    // いまの場所が別の Project なら、渡す先のメインのフォルダで始める
    let other = data(&home, &["session", "handoff", "--provider", "native", "--title", "t", "--prompt", "p", "--request-id", "r3", "--project", "other"]);
    assert_eq!(other["cwd"], json!(outside));
}

/// 依頼ごとに、誰の何を待っているかと、移管先が見える。本人と確かめられない接続からは、承認も本人の依頼の取消もできない。
#[test]
fn waits_and_transfers_are_shown() {
    let home = home();
    let (a, b, c) = (open(&home), open(&home), open(&home));
    let sent = data(&home, &["agent", "send", "--to", &a, "--request-id", "k", "--text", "まとめて"]);
    let mut store = home.store();
    store.start_manager("m", 1).unwrap();
    let run = store.claim("m").unwrap().unwrap();
    store.take_in(&run).unwrap();
    store.act_with_key(&run, "q", &Op::Ask { to: None, request: None, step: "色".into(), text: "色は?".into() }).unwrap();
    store.act_with_key(&run, "s", &Op::Request { to: b.clone(), request: None, text: "調べて".into(), corrects: None, tasks: vec![] }).unwrap();
    store.finish(&run, "").unwrap();

    let shown = data(&home, &["agent", "show", &a]);
    let request = &shown["requests"][0];
    assert_eq!((&request["state"], &request["waiting_for"]), (&json!("waiting_reply"), &json!(["reply", "agent"])));
    assert_eq!((&request["waiting_on"][0]["who"], &request["waiting_on"][1]["agent_id"]), (&json!("user"), &json!(b)));
    let events = data(&home, &["events", "--agent", &a, "--after", "0"]);
    assert_eq!((&events["events"][0]["request_state"], &events["requests"][0]["id"]), (&json!("waiting_reply"), &sent["request_id"]));

    store.transfer(&Principal::Human, &a, &c).unwrap();
    assert_eq!(data(&home, &["agent", "show", &a])["transferred_to"], json!(c));
    let events = data(&home, &["events", "--agent", &a, "--after", "0"]);
    assert_eq!((&events["transferred_to"], &events["events"][0]["transferred_to"], &events["requests"]), (&json!(c), &json!(c), &json!([])));
    assert_eq!(data(&home, &["agent", "show", &c])["requests"][0]["id"], sent["request_id"]);

    let question = text(&request["waiting_on"][0]["event_id"]);
    assert_eq!(refused(&home, &["agent", "approve", "--in-reply-to", question, "--request-id", "x"]), "not_found");
    let asked = request["waiting_on"][1]["request_id"].clone();
    let cancel = |request: &str, key: &str| ["agent", "cancel", "--request", request, "--request-id", key, "--text", "やめる"].map(String::from);
    let args = cancel(text(&asked), "c1");
    assert_eq!(refused(&home, &args.iter().map(String::as_str).collect::<Vec<_>>()), "forbidden");
    // このコマンドが送った依頼は、このコマンドから取り消せる。頼んだ先まで取り消される
    let args = cancel(text(&sent["request_id"]), "c2");
    let cancelled = data(&home, &args.iter().map(String::as_str).collect::<Vec<_>>());
    assert_eq!((&cancelled["kind"], &cancelled["to"]), (&json!("cancel"), &json!(c)));
    assert_eq!(data(&home, &["agent", "show", &b])["requests"][0]["state"], "cancelled");
}

/// 管理プロセスを残さない。止まらなければ、記録にある、このロックを持つプロセスだけを終わらせる。
struct Cleanup<'a>(&'a Home);

impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        kill(self.0);
    }
}

/// 強制終了する。動いていなければ何もしない。
fn kill(home: &Home) -> Option<i64> {
    let status = home.run(&["manager", "status", "--json"], "");
    let status: Value = serde_json::from_str(&status.stdout).ok()?;
    let pid = status["data"]["pid"].as_i64().filter(|_| status["data"]["state"] == "running")?;
    // SAFETY: ロックを持っていると確かめた、この試験の管理プロセスに送る
    unsafe { libc::kill(pid as i32, libc::SIGKILL) };
    Some(pid)
}

fn state(home: &Home, id: &str) -> AgentState {
    home.store().agent(id).unwrap().state
}

/// いま動いている実行の権利。落ちる直前に、そこまで進んでいたことにするために使う。
fn current(store: &Store, id: &str) -> Claim {
    let runs = store.runs(id, 1).unwrap();
    assert_eq!(runs[0]["state"], "running");
    Claim { run: text(&runs[0]["id"]).into(), agent: store.agent(id).unwrap() }
}

#[test]
fn manager_continues_after_being_killed() {
    let home = home();
    let (answered, written, waiting) = (open(&home), open(&home), open(&home));
    let send = |id: &str| data(&home, &["agent", "send", "--to", id, "--request-id", id, "--text", "頼む"]);
    send(&answered);
    send(&written);
    let _cleanup = Cleanup(&home);
    let first = data(&home, &["manager", "start"]);
    assert_eq!(first["started"], true);
    assert_eq!(home.run(&["manager", "run"], "").exit, 1, "2つ目は動かない");
    wait("both run", || [&answered, &written].iter().all(|id| state(&home, id) == AgentState::Running));

    // 応答を保存した直後と、ファイルを書いて結果を残す前
    let mut store = home.store();
    let run = current(&store, &answered);
    store.save_response(&run, &[Block::Text { text: "もう出した答え".into() }], 1, 1).unwrap();
    let run = current(&store, &written);
    let file = home.path().join("demo/out.txt");
    let block = Block::ToolCall { id: "1".into(), name: "write_file".into(), input: json!({"path": "out.txt", "content": "中身", "version": "new"}) };
    let call = store.save_response(&run, &[block], 1, 1).unwrap().remove(0);
    assert!(store.begin_call(&run, &call, file.to_str().unwrap(), "new").unwrap());
    fs::write(&file, "中身").unwrap();

    let pid = kill(&home).unwrap();
    assert_eq!(json!(pid), first["pid"]);
    wait("the lock is free", || data(&home, &["manager", "status"])["state"] == "stopped");
    assert_eq!(send(&waiting)["waiting_for"], json!(["manager"]));

    // モデルの設定を外しておき、続きの推論はつなぐ前に失敗させる
    configure(&home, json!({}));
    let second = data(&home, &["manager", "start"]);
    assert!(second["started"] == true && second["pid"] != first["pid"]);
    wait("all end", || state(&home, &answered) == AgentState::Idle && [&written, &waiting].iter().all(|id| state(&home, id) == AgentState::Failed));

    let shown = data(&home, &["agent", "show", &answered]);
    assert_eq!(shown["requests"][0]["state"], "done");
    let runs = |shown: &Value| shown["runs"].as_array().unwrap().iter().map(|r| text(&r["state"]).to_string()).collect::<Vec<_>>();
    assert_eq!(runs(&shown), ["interrupted", "finished"]);
    let events = store.events(&answered, 0).unwrap();
    assert_eq!(events.iter().map(|e| e.body.as_str()).collect::<Vec<_>>(), ["頼む", "もう出した答え"]);
    let shown = data(&home, &["agent", "show", &written]);
    assert_eq!((runs(&shown), &shown["calls"][0]["state"]), (vec!["interrupted".into(), "failed".into()], &json!("succeeded")));
    assert_eq!(shown["calls"].as_array().unwrap().len(), 1);
    assert_eq!(runs(&data(&home, &["agent", "show", &waiting])), ["failed"]);

    assert_eq!(data(&home, &["manager", "stop"])["stopped"], true);
    // SAFETY: 0 は、居るかどうかを調べるだけ
    wait("the process ends", || unsafe { libc::kill(second["pid"].as_i64().unwrap() as i32, 0) } != 0);
}
