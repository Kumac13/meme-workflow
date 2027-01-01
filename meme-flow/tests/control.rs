//! 取消・承認・待ちの表示と、管理プロセスの強制終了からの再開を、本物のコマンドで確かめる。
//! 製品の起動に至るもの(製品で開く master open など)は動かさない。モデルにもつながない。管理プロセスは一時の置き場で動かし、失敗しても残さない。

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

/// 管理プロセスが動かす親を、記録に作る。
fn open(home: &Home) -> String {
    let root = home.path().join("demo");
    let project = Project { name: "demo".into(), root: root.clone(), subdirs: vec![], default_model: String::new(), description: String::new(), skills: vec![] };
    home.store().create_parent(&Principal::Human, &project, "blocked", &root, &["read", "write"]).unwrap().id
}

fn wait(what: &str, ready: impl Fn() -> bool) {
    let until = Instant::now() + Duration::from_secs(15);
    while !ready() {
        assert!(Instant::now() < until, "timed out: {what}");
        thread::sleep(Duration::from_millis(30));
    }
}

/// native の親と Master は、開くだけではモデルを動かさない。2回目は同じものを開く。製品は、どちらでも起動しない。
#[test]
fn native_opens_without_running() {
    let home = home();
    let native = |what: &[&str]| data(&home, &[what, &["--provider", "native"]].concat());
    let done = home.run(&["master", "open", "--provider", "native", "--json"], "");
    assert!(done.exit == 1 && done.stdout.contains("model"), "{}", done.stdout);
    let mut config: Value = serde_json::from_str(&fs::read_to_string(home.paths().config_file()).unwrap()).unwrap();
    config["default_model"] = json!("m");
    config["models"] = json!({"m": {"kind": "none", "model": "x"}});
    fs::write(home.paths().config_file(), config.to_string()).unwrap();

    for (what, role) in [(&["master", "open"][..], "master"), (&["parent", "open", "--project", "demo"], "parent")] {
        let first = native(what);
        assert_eq!((&first["role"], &first["runner"], &first["state"], &first["created"]), (&json!(role), &json!("native"), &json!("idle"), &json!(true)), "{first}");
        let again = native(what);
        assert_eq!((&again["id"], &again["created"]), (&first["id"], &json!(false)));
        let shown = data(&home, &["agent", "show", text(&first["id"])]);
        assert_eq!((&shown["requests"], &shown["runs"]), (&json!([]), &json!([])));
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

fn state(home: &Home, id: &str) -> AgentState {
    home.store().agent(id).unwrap().state
}

/// 落ちた後に起動し直せば、途中だった実行を続きから進め、済んだ操作はやり直さない。
/// モデルの設定は無いので、続きの推論は、つなぐ前に失敗する。
#[test]
fn manager_continues_after_being_killed() {
    let home = home();
    let (answered, written, waiting) = (open(&home), open(&home), open(&home));
    let send = |id: &str| data(&home, &["agent", "send", "--to", id, "--request-id", id, "--text", "頼む"]);
    let _cleanup = Cleanup(&home);
    let first = data(&home, &["manager", "start"]);
    assert_eq!(first["started"], true);
    assert_eq!(home.run(&["manager", "run"], "").exit, 1, "2つ目は動かない");
    let pid = kill(&home).unwrap();
    assert_eq!(json!(pid), first["pid"]);
    wait("the lock is free", || data(&home, &["manager", "status"])["state"] == "stopped");

    // 落ちたのは、応答を保存した直後と、ファイルを書いて結果を残す前だったことにする
    send(&answered);
    send(&written);
    let (mut store, manager) = (home.store(), rusqlite::Connection::open(home.paths().db()).unwrap());
    let manager: String = manager.query_row("SELECT id FROM managers ORDER BY rowid DESC LIMIT 1", [], |r| r.get(0)).unwrap();
    let mut begin = |id: &str| {
        let run = store.claim(&manager).unwrap().unwrap();
        assert_eq!(run.agent.id, id);
        store.take_in(&run).unwrap();
        run
    };
    let (one, two) = (begin(&answered), begin(&written));
    store.save_response(&one, &[Block::Text { text: "もう出した答え".into() }], 1, 1).unwrap();
    let file = home.path().join("demo/out.txt");
    let block = Block::ToolCall { id: "1".into(), name: "write_file".into(), input: json!({"path": "out.txt", "content": "中身", "version": "new"}) };
    let call = store.save_response(&two, &[block], 1, 1).unwrap().remove(0);
    assert!(store.begin_call(&two, &call, file.to_str().unwrap(), "new").unwrap());
    fs::write(&file, "中身").unwrap();
    assert_eq!(send(&waiting)["waiting_for"], json!(["manager"]));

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
