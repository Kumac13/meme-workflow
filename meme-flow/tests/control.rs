//! 取消・承認・待ちの表示と、管理プロセスの強制終了からの再開を、本物のコマンドで確かめる。
//! 製品の起動に至るもの(master open など)は動かさない。管理プロセスは一時の置き場で動かし、失敗しても残さない。

mod common;

use std::fs;
use std::thread;
use std::time::{Duration, Instant};

use common::Home;
use meme_flow::config::Project;
use meme_flow::store::Op;
use meme_flow::types::*;
use serde_json::{Value, json};

fn home() -> Home {
    let home = Home::new();
    let projects = json!([{"name": "demo", "root": home.path().join("demo")}, {"name": "other", "root": home.path().join("other")}]);
    fs::create_dir_all(home.paths().config).unwrap();
    fs::write(home.paths().config_file(), json!({"version": 1, "projects": projects}).to_string()).unwrap();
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

/// どの製品でもない親の記録を作る。
fn open(home: &Home) -> String {
    let root = home.path().join("demo");
    let project = Project { name: "demo".into(), root: root.clone(), subdirs: vec![], default_model: String::new(), description: String::new() };
    home.store().create_parent(&Principal::Human, &project, "blocked", &root, &["read", "write"]).unwrap().id
}

fn wait(what: &str, ready: impl Fn() -> bool) {
    let until = Instant::now() + Duration::from_secs(15);
    while !ready() {
        assert!(Instant::now() < until, "timed out: {what}");
        thread::sleep(Duration::from_millis(30));
    }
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

/// 落ちた後に起動し直せば続けて見張り、途中だった操作は、やり直さずに結果不明と残す。
#[test]
fn manager_continues_after_being_killed() {
    let home = home();
    let id = open(&home);
    data(&home, &["agent", "send", "--to", &id, "--request-id", "k", "--text", "頼む"]);
    let _cleanup = Cleanup(&home);
    let first = data(&home, &["manager", "start"]);
    assert_eq!(first["started"], true);
    assert_eq!(home.run(&["manager", "run"], "").exit, 1, "2つ目は動かない");

    // 操作を始めて、結果を残す前に落ちる
    let (mut store, manager) = (home.store(), rusqlite::Connection::open(home.paths().db()).unwrap());
    let manager: String = manager.query_row("SELECT id FROM managers ORDER BY rowid DESC LIMIT 1", [], |r| r.get(0)).unwrap();
    let run = store.claim(&manager).unwrap().unwrap();
    store.take_in(&run).unwrap();
    let block = Block::ToolCall { id: "1".into(), name: "write_file".into(), input: json!({}) };
    let call = store.save_response(&run, &[block], 1, 1).unwrap().remove(0);
    assert!(store.begin_call(&run, &call, "/x", "new").unwrap());

    let pid = kill(&home).unwrap();
    assert_eq!(json!(pid), first["pid"]);
    wait("the lock is free", || data(&home, &["manager", "status"])["state"] == "stopped");
    let second = data(&home, &["manager", "start"]);
    assert!(second["started"] == true && second["pid"] != first["pid"]);
    wait("the call is settled", || data(&home, &["agent", "show", &id])["calls"][0]["state"] == "unknown");
    let shown = data(&home, &["agent", "show", &id]);
    assert_eq!((shown["calls"].as_array().unwrap().len(), shown["runs"].as_array().unwrap().len(), &shown["runs"][0]["state"]), (1, 1, &json!("interrupted")));

    assert_eq!(data(&home, &["manager", "stop"])["stopped"], true);
    // SAFETY: 0 は、居るかどうかを調べるだけ
    wait("the process ends", || unsafe { libc::kill(second["pid"].as_i64().unwrap() as i32, 0) } != 0);
}
