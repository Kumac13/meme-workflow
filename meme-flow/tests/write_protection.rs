mod world;

use std::fs;
use std::path::PathBuf;

use meme_flow::store::{Begin, Call, Claim, Store};
use meme_flow::tools::{self, Checked};
use meme_flow::types::{Channel, Principal, digest};
use serde_json::json;
use world::World;

fn plan(w: &mut World, run: &Claim, scope: &[PathBuf], path: &str, content: &str, version: &str) -> (Call, Checked) {
    let call = w.plan(run, "write_file", json!({"path": path, "content": content, "version": version}));
    let checked = tools::check(&run.agent, scope, &call.name, &call.input).unwrap();
    (call, checked)
}

fn begin(store: &mut Store, run: &Claim, call: &Call, checked: &Checked) -> bool {
    store.begin_call(run, call, checked.target.to_str().unwrap(), &checked.version).unwrap()
}

#[test]
fn recovered_write_is_blocked_after_the_original_version_returns() {
    let mut w = World::new();
    let scope = [w.demo()];
    let target = scope[0].join("file.txt");
    fs::write(&target, "original").unwrap();
    let version = digest(b"original");
    let agent = w.parent();
    w.say(&agent, "書く");
    let run = w.begin(&agent);
    let (old, checked) = plan(&mut w, &run, &scope, "file.txt", "changed", &version);
    assert!(begin(&mut w.store, &run, &old, &checked));
    tools::run(&checked).unwrap();
    fs::write(&target, "original").unwrap();

    let mut resumed = Store::open(&w.paths).unwrap();
    let (cut, path, _) = resumed.start_manager("m1", 2).unwrap().pop().unwrap();
    assert_eq!(cut.seq, old.seq);
    assert!(tools::settle(&cut.name, &cut.input, &path).is_none());
    resumed.lose_call(&cut).unwrap();
    let run = resumed.claim("m1").unwrap().unwrap();
    resumed.take_in(&run).unwrap();
    let (retry, checked) = plan(&mut w, &run, &scope, "file.txt", "changed", &version);
    assert!(!begin(&mut resumed, &run, &retry, &checked));
    let calls = resumed.calls(&agent, 2).unwrap();
    assert_eq!(calls[0]["state"], "unknown");
    assert_eq!(calls[1]["state"], "held");
    assert!(calls[1]["result"].as_str().unwrap().contains("reconciled"));
    assert_eq!(fs::read_to_string(&target).unwrap(), "original");

    let read = w.plan(&run, "read_file", json!({"path": "file.txt"}));
    let checked = tools::check(&run.agent, &scope, &read.name, &read.input).unwrap();
    assert!(begin(&mut resumed, &run, &read, &checked));
    let result = tools::run(&checked).unwrap();
    assert!(result.ends_with("\noriginal"));
    resumed.end_call(&read, Ok(&result)).unwrap();

    let (other, checked) = plan(&mut w, &run, &scope, "other.txt", "separate write", "new");
    assert!(begin(&mut resumed, &run, &other, &checked));
    let result = tools::run(&checked).unwrap();
    resumed.end_call(&other, Ok(&result)).unwrap();

    fs::write(&target, "changed").unwrap();
    let (cut, path, _) = resumed.start_manager("m2", 3).unwrap().pop().unwrap();
    assert_eq!(cut.seq, old.seq);
    let settled = tools::settle(&cut.name, &cut.input, &path).unwrap().unwrap();
    resumed.end_call(&cut, Ok(&settled)).unwrap();
    assert_eq!(resumed.calls(&agent, 4).unwrap()[0]["state"], "succeeded");
    let run = resumed.claim("m2").unwrap().unwrap();
    resumed.take_in(&run).unwrap();
    let (new, checked) = plan(&mut w, &run, &scope, "file.txt", "next", &digest(b"changed"));
    assert!(begin(&mut resumed, &run, &new, &checked));
    let result = tools::run(&checked).unwrap();
    resumed.end_call(&new, Ok(&result)).unwrap();
    assert_eq!(fs::read_to_string(target).unwrap(), "next");
}

#[test]
fn same_target_is_reserved_until_the_first_write_finishes() {
    let mut w = World::new();
    let scope = [w.demo()];
    let target = scope[0].join("file.txt");
    fs::write(&target, "original").unwrap();
    let version = digest(b"original");
    let a = w.parent();
    let b = w.parent_in("demo", &["read", "write:approval"]);
    w.say(&a, "書く");
    let a = w.begin(&a);
    w.say(&b, "書く");
    let b = w.begin(&b);
    let (first, checked_a) = plan(&mut w, &a, &scope, "file.txt", "A", &version);
    let (ask, checked_b) = plan(&mut w, &b, &scope, "file.txt", "B", &version);
    let mut peer = Store::open(&w.paths).unwrap();
    let (content, shown) = checked_b.approval.as_ref().unwrap();
    let path = checked_b.target.to_str().unwrap();
    let approved = |store: &mut Store, call| store.begin_approved(&b, call, path, &version, content, shown).unwrap();
    assert_eq!(approved(&mut peer, &ask), Begin::NotApproved);
    let event = peer.open_approvals(&b.agent.id).unwrap().pop().unwrap().event_id;
    peer.approve(&Principal::Human, Channel::Tui, &event, "approved", true).unwrap();
    peer.take_in(&b).unwrap();

    assert!(begin(&mut w.store, &a, &first, &checked_a));
    assert_eq!(fs::read_to_string(&target).unwrap(), "original");
    let (second, _) = plan(&mut w, &b, &scope, "file.txt", "B", &version);
    assert_eq!(approved(&mut peer, &second), Begin::Held);
    let calls = peer.calls(&b.agent.id, 1).unwrap();
    assert!(calls[0]["result"].as_str().unwrap().contains("another write"));

    let result = tools::run(&checked_a).unwrap();
    w.store.end_call(&first, Ok(&result)).unwrap();
    let (stale, checked) = plan(&mut w, &b, &scope, "file.txt", "B", &version);
    assert_eq!(approved(&mut peer, &stale), Begin::Started);
    let result = tools::run(&checked).unwrap_err();
    assert!(result.contains("The file changed"));
    peer.end_call(&stale, Err(&result)).unwrap();
    assert_eq!(fs::read_to_string(target).unwrap(), "A");
}
