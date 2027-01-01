//! native を開くときの結果と、待ち・移管を示す CLI の出力。

mod common;

use std::fs;

use common::Home;
use meme_flow::config::Project;
use meme_flow::store::{Op, Send};
use meme_flow::types::{Channel, Principal};
use serde_json::json;

/// 管理プロセスが動かす親を、記録に作る。
fn open(home: &Home) -> String {
    let root = home.path().join("demo");
    let project = Project { name: "demo".into(), root: root.clone(), subdirs: vec![], default_model: String::new(), description: String::new(), skills: vec![] };
    home.store().create_parent(&Principal::Human, &project, "blocked", &root, &["read", "write"]).unwrap().id
}

/// native の親と Master は、開くだけではモデルを動かさない。2回目は同じものを開く。製品は、どちらでも起動しない。
#[test]
fn external_tests_native_opens_without_running() {
    let home = Home::new();
    let native = |what: &[&str]| home.data(&[what, &["--provider", "native"]].concat(), "");
    let done = home.run(&["master", "open", "--provider", "native", "--json"], "");
    assert!(done.exit == 1 && done.stdout.contains("model"), "{}", done.stdout);
    let config = json!({
        "version": 1, "projects": [{"name": "demo", "root": home.path().join("demo")}],
        "default_model": "m", "models": {"m": {"kind": "none", "model": "x"}},
    });
    fs::create_dir_all(home.paths().config).unwrap();
    fs::write(home.paths().config_file(), config.to_string()).unwrap();

    for (what, role) in [(&["master", "open"][..], "master"), (&["parent", "open", "--project", "demo"], "parent")] {
        let first = native(what);
        assert_eq!((&first["role"], &first["runner"], &first["state"], &first["created"]), (&json!(role), &json!("native"), &json!("idle"), &json!(true)), "{first}");
        let again = native(what);
        assert_eq!((&again["id"], &again["created"]), (&first["id"], &json!(false)));
        let store = home.store();
        let id = first["id"].as_str().unwrap();
        assert!(store.requests(id).unwrap().is_empty());
        assert_eq!(store.runs(id, 1).unwrap(), json!([]));
    }
}

/// 依頼ごとに、誰の何を待っているかと、移管先が JSON で見える。
#[test]
fn external_tests_waits_and_transfers_are_shown() {
    let home = Home::new();
    let (a, b, c) = (open(&home), open(&home), open(&home));
    let mut store = home.store();
    let send = Send { to: a.clone(), key: "k".into(), text: "まとめて".into(), ..Send::default() };
    let request_id = store.send(&Principal::Program, Channel::Cli, &send).unwrap().event.request_id.unwrap();
    store.start_manager("m", 1).unwrap();
    let run = store.claim("m").unwrap().unwrap();
    store.take_in(&run).unwrap();
    store.act_with_key(&run, "q", &Op::Ask { to: None, request: None, step: "色".into(), text: "色は?".into() }).unwrap();
    store.act_with_key(&run, "s", &Op::Request { to: b.clone(), request: None, text: "調べて".into(), corrects: None, tasks: vec![] }).unwrap();
    store.finish(&run, "").unwrap();

    let shown = home.data(&["agent", "show", &a], "");
    let request = &shown["requests"][0];
    assert_eq!((&request["state"], &request["waiting_for"]), (&json!("waiting_reply"), &json!(["reply", "agent"])));
    assert_eq!((&request["waiting_on"][0]["who"], &request["waiting_on"][1]["agent_id"]), (&json!("user"), &json!(b)));
    let events = home.data(&["events", "--agent", &a, "--after", "0"], "");
    assert_eq!((&events["events"][0]["request_state"], &events["requests"][0]["id"]), (&json!("waiting_reply"), &json!(request_id)));

    store.transfer(&Principal::Human, &a, &c).unwrap();
    assert_eq!(home.data(&["agent", "show", &a], "")["transferred_to"], json!(c));
    let events = home.data(&["events", "--agent", &a, "--after", "0"], "");
    assert_eq!((&events["transferred_to"], &events["events"][0]["transferred_to"], &events["requests"]), (&json!(c), &json!(c), &json!([])));
    assert_eq!(home.data(&["agent", "show", &c], "")["requests"][0]["id"], json!(request_id));
}
