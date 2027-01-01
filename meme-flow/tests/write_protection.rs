mod world;

use std::fs;
use std::path::PathBuf;

use meme_flow::store::{Begin, Call, Claim, Store, WriteConfirmation};
use meme_flow::tools::{self, Checked};
use meme_flow::types::{Channel, Principal, WriteOutcome, digest};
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
fn recovered_write_requires_the_users_evidence_for_the_exact_run_target_and_current_version() {
    let mut w = World::new();
    let scope = [w.demo()];
    let target = scope[0].join("file.txt");
    let other_target = scope[0].join("other.txt");
    let original = digest(b"original");
    let third_version = digest(b"another version");
    fs::write(&target, "original").unwrap();
    fs::write(&other_target, "original").unwrap();
    let agent = w.parent();
    w.say(&agent, "書く");
    let run = w.begin(&agent);
    let (old, checked) = plan(&mut w, &run, &scope, "file.txt", "changed", &original);
    assert!(begin(&mut w.store, &run, &old, &checked));
    tools::run(&checked).unwrap();
    let (other, checked) = plan(&mut w, &run, &scope, "other.txt", "changed", &original);
    assert!(begin(&mut w.store, &run, &other, &checked));
    tools::run(&checked).unwrap();
    fs::write(&target, "another version").unwrap();
    fs::write(&other_target, "another version").unwrap();

    let mut resumed = Store::open(&w.paths).unwrap();
    let interrupted = resumed.start_manager("m1", 2).unwrap();
    assert_eq!(interrupted.iter().map(|(call, _, _)| call.seq).collect::<Vec<_>>(), vec![old.seq, other.seq]);
    for (call, path, _) in interrupted {
        assert!(tools::settle(&call.name, &call.input, &path).is_none());
        resumed.lose_call(&call).unwrap();
    }
    let human = Principal::Human;
    let evidence = "A retained snapshot showed the write before the file was changed again";
    let fact = |run_id, target, current_version, evidence| WriteConfirmation { run_id, target, current_version, outcome: WriteOutcome::Applied, evidence };
    let path = target.to_str().unwrap();
    let other_path = other_target.to_str().unwrap();
    let shown = resumed.show_unknown_write(&human, old.seq).unwrap();
    assert_eq!(shown["write"], json!({
        "seq": old.seq, "run_id": run.run, "agent_id": agent, "call_id": old.id, "target": path,
        "target_version": original, "intended_version": digest(b"changed"),
    }));
    assert_eq!(shown["current_version"], third_version);
    let shown_other = resumed.show_unknown_write(&human, other.seq).unwrap();
    assert_eq!(shown_other["write"]["run_id"], run.run);
    assert_eq!(shown_other["write"]["target"], other_path);
    assert_eq!(shown_other["current_version"], third_version);
    let err = resumed.record_write_confirmation(&human, old.seq, fact(&run.run, other_path, &third_version, evidence)).unwrap_err();
    assert_eq!(err.code, "conflict");
    assert!(err.message.contains("that target"));
    for by in [Principal::Program, Principal::Agent { id: agent.clone() }] {
        let err = resumed.record_write_confirmation(&by, old.seq, fact(&run.run, path, &third_version, evidence)).unwrap_err();
        assert_eq!(err.code, "forbidden");
    }
    for (seq, run_id, note, code) in [
        (other.seq + 1, run.run.as_str(), evidence, "not_found"),
        (old.seq, "different run", evidence, "conflict"),
        (old.seq, run.run.as_str(), " ", "invalid_input"),
    ] {
        let err = resumed.record_write_confirmation(&human, seq, fact(run_id, path, &third_version, note)).unwrap_err();
        assert_eq!(err.code, code);
    }
    let err = resumed.record_write_confirmation(&human, old.seq, fact(&run.run, path, &original, evidence)).unwrap_err();
    assert_eq!(err.code, "conflict");
    let calls = resumed.calls(&agent, 2).unwrap();
    assert_eq!(calls[0]["state"], "unknown");
    assert_eq!(calls[1]["state"], "unknown");
    let retry_run = resumed.claim("m1").unwrap().unwrap();
    resumed.take_in(&retry_run).unwrap();
    let (retry, checked) = plan(&mut w, &retry_run, &scope, "file.txt", "changed", &third_version);
    assert!(!begin(&mut resumed, &retry_run, &retry, &checked));
    assert!(resumed.open_approvals(&agent).unwrap().is_empty());

    let result = resumed.record_write_confirmation(&human, old.seq, fact(&run.run, path, &third_version, evidence)).unwrap();
    assert_eq!(result["state"], "reconciled");
    let confirmation = &result["confirmation"];
    assert_eq!(confirmation["origin"], "human");
    assert_eq!(confirmation["outcome"], "applied");
    assert_eq!(confirmation["current_version"], third_version);
    assert_eq!(confirmation["evidence"], evidence);
    assert!(!begin(&mut resumed, &retry_run, &retry, &checked));
    let unresolved = resumed.start_manager("m2", 3).unwrap();
    assert_eq!(unresolved.len(), 1);
    assert_eq!(unresolved[0].0.seq, other.seq);
    let calls = resumed.calls(&agent, 3).unwrap();
    assert_eq!(calls[0]["state"], "reconciled");
    assert_eq!(calls[0]["result"], confirmation.to_string());
    assert_eq!(calls[1]["state"], "unknown");
    assert_eq!(calls[2]["state"], "held");
    assert_eq!(fs::read_to_string(&target).unwrap(), "another version");
    let fresh_run = resumed.claim("m2").unwrap().unwrap();
    resumed.take_in(&fresh_run).unwrap();
    let (fresh, checked) = plan(&mut w, &fresh_run, &scope, "file.txt", "next", &third_version);
    assert!(begin(&mut resumed, &fresh_run, &fresh, &checked));
    let result = tools::run(&checked).unwrap();
    resumed.end_call(&fresh, Ok(&result)).unwrap();
    assert_eq!(resumed.calls(&agent, 1).unwrap()[0]["state"], "succeeded");
    assert_eq!(fs::read_to_string(target).unwrap(), "next");
    assert_eq!(fs::read_to_string(other_target).unwrap(), "another version");
}

#[test]
fn recovered_write_cli_requires_target_outcome_and_evidence() {
    let command = meme_flow::cli::command();
    assert!(command.clone().try_get_matches_from(["meme-flow", "write-recovery", "show", "1"]).is_ok());
    let record = ["meme-flow", "write-recovery", "record", "1", "--run-id", "run-id", "--version", "new"];
    let options = [["--target", "/demo/file.txt"], ["--outcome", "not-applied"], ["--evidence", "The audit log confirmed this"]];
    for missing in options {
        assert!(command.clone().try_get_matches_from(record.into_iter().chain(options.into_iter().filter(|option| *option != missing).flatten())).is_err());
    }
    let args = command.try_get_matches_from(record.into_iter().chain(options.into_iter().flatten())).unwrap();
    let args = args.subcommand_matches("write-recovery").unwrap().subcommand_matches("record").unwrap();
    assert_eq!(args.get_one::<String>("target").map(String::as_str), Some("/demo/file.txt"));
    assert_eq!(args.get_one::<WriteOutcome>("outcome"), Some(&WriteOutcome::NotApplied));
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
