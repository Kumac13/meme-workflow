//! 担当の規則と、プロセスの見届け。動かすのは sh だけで、claude / codex は起動しない。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rusqlite::Connection;
use tempfile::TempDir;

use super::*;
use crate::manager;
use crate::model::{Connect, Failure, Input, Model, OnSignal, Output, Stop};
use crate::store::{Claim, Event, Op};

mod worktree;

/// Workers::launch が切り離して起動する、見届けるプロセスの入口。普通の試験としては何もしない。
#[test]
fn supervisor() {
    let args: Vec<String> = std::env::args().collect();
    if let [.., verb, id] = &args[..]
        && verb == "supervise"
    {
        run::main(&Paths::from_env().unwrap(), id).unwrap();
    }
}

struct Place {
    _temp: TempDir,
    root: PathBuf,
    workers: Workers,
    store: Store,
    db: Connection,
    parent: String,
}

const DONE: &str = r#"echo '{"id":"c1","say":"done","end":true}'"#;

impl Place {
    fn new() -> Place {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let (root, paths) = (home.join("project"), Paths { state: home.join("state"), config: home.join("config") });
        fs::create_dir_all(root.join("nested")).unwrap();
        fs::create_dir_all(&paths.config).unwrap();
        // モデルは、プロセスの中の決まった応答だけを使う
        let models = json!({"m": {"kind": "scripted", "model": "m", "auth": {"env": "MEME_FLOW_TEST_UNUSED"}}});
        let config = json!({"models": models, "worker": {"max_parallel": 2}, "projects": [{"name": "demo", "root": root}]});
        fs::write(paths.config_file(), config.to_string()).unwrap();
        let mut store = Store::open(&paths).unwrap();
        store.start_manager("m0", 1).unwrap();
        let project = Config::load(&paths).projects.remove(0);
        let parent = store.create_parent(&Principal::Human, &project, "m", &root, &["read", "write"]).unwrap();
        let db = Connection::open(paths.db()).unwrap();
        db.busy_timeout(Duration::from_secs(10)).unwrap();
        let exe = std::env::current_exe().unwrap().into();
        let program = [exe].into_iter().chain(["worker::tests::supervisor", "--exact", "--nocapture"].map(OsString::from)).collect();
        let probe = |p: &Provider| Probe { path: Some("/bin/sh".into()), version: String::new(), modes: p.modes(), resume: true };
        Place { _temp: temp, root, workers: Workers { paths, probe, program, patience: PATIENCE, opened: |_| Ok(vec![]) }, store, db, parent: parent.id }
    }

    fn caller(&self) -> Caller {
        agent(&self.parent)
    }

    /// 同じ Project の、もう1人の親。
    fn another_parent(&mut self) -> Caller {
        let project = Config::load(&self.workers.paths).projects.remove(0);
        agent(&self.store.create_parent(&Principal::Human, &project, "m", &self.root, &["read", "write"]).unwrap().id)
    }

    fn configure(&self, worker: Value) {
        let config = json!({"worker": worker, "projects": [{"name": "demo", "root": self.root}]});
        fs::write(self.workers.paths.config_file(), config.to_string()).unwrap();
    }

    fn state(&self, d: &Dispatch) -> (DispatchState, Option<String>) {
        let now = self.store.dispatch(&d.id).unwrap();
        (now.state, now.error)
    }

    fn order(&self, key: &str, script: &str) -> Order {
        Order {
            cwd: self.root.to_string_lossy().into(),
            provider: Some("shell".into()),
            model: Some(script.into()),
            mode: "read-only".into(),
            request_id: key.into(),
            prompt: "work".into(),
            ..Order::default()
        }
    }

    fn start(&mut self, order: &Order) -> Result<Value> {
        let caller = self.caller();
        self.workers.start(&mut self.store, &caller, order)
    }

    /// 起動せずに、予約だけする。
    fn reserve(&mut self, order: &Order) -> Result<(Dispatch, bool)> {
        let caller = self.caller();
        self.workers.reserve(&mut self.store, &caller, order)
    }

    fn wait(&mut self, row: &Value) -> Value {
        let caller = self.caller();
        self.workers.wait(&mut self.store, &caller, &[id(row)], 20.0, false).unwrap()
    }

    fn result(&mut self, row: &Value) -> Value {
        let caller = self.caller();
        self.workers.result(&mut self.store, &caller, &id(row)).unwrap()
    }

    /// 親に届いた知らせ。
    fn told(&self) -> Vec<Event> {
        let events = self.store.events(&self.parent, 0).unwrap();
        events.into_iter().filter(|e| e.to_agent.as_ref() == Some(&self.parent)).collect()
    }

    fn end(&mut self, d: &Dispatch) {
        let response = providers::Response { conversation: Some("c1".into()), text: Some("ok".into()), error: None, complete: true };
        assert!(self.store.end_dispatch(&d.id, d.pid, &ending(d, &response, Some(0))).unwrap());
    }

    /// 本人からの依頼。返すのは (イベント, 親の依頼)。
    fn ask(&mut self, parent: &str, text: &str) -> (String, String) {
        let send = crate::store::Send { to: parent.into(), key: new_id(), text: text.into(), ..Default::default() };
        let event = self.store.send(&Principal::Human, Channel::Cli, &send).unwrap().event;
        (event.id, event.request_id.unwrap())
    }

    /// 親の実行を始めて、届いているものを取り込む。
    fn begin(&mut self, parent: &str) -> Claim {
        let claim = self.store.claim("m0").unwrap().expect("nothing to run");
        assert_eq!(claim.agent.id, parent);
        self.store.take_in(&claim).unwrap();
        claim
    }

    fn plan(&mut self, claim: &Claim, name: &str, input: Value) -> Call {
        self.store.save_response(claim, &[Block::ToolCall { id: new_id(), name: name.into(), input }], 1, 1).unwrap().remove(0)
    }

    /// 親が、記録の上の操作を1つ行う。
    fn act(&mut self, claim: &Claim, op: Op) {
        let call = self.plan(claim, "op", json!({}));
        assert!(self.store.act(claim, &call, &op).unwrap(), "held");
        self.store.save_results(claim).unwrap();
        let last = self.store.calls(&claim.agent.id, 1).unwrap()[0].clone();
        assert_eq!(last["state"], "succeeded", "{last}");
    }

    /// 親のツールを1つ、最後まで行う。
    fn tool(&mut self, claim: &Claim, name: &str, input: Value) -> Result<Value> {
        let call = self.plan(claim, name, input);
        assert!(self.store.begin_call(claim, &call, "", "").unwrap(), "held");
        let result = self.workers.call(&mut self.store, &claim.agent.id, &call);
        self.store.end_call(&call, Ok("")).unwrap();
        self.store.save_results(claim).unwrap();
        result
    }

    fn request_state(&self, agent: &str, request: &str) -> RequestState {
        self.store.requests(agent).unwrap().into_iter().find(|r| r.id == request).unwrap().state
    }

    fn agent_state(&self, row: &Value) -> AgentState {
        self.store.agent(row["worker_id"].as_str().unwrap()).unwrap().state
    }

    /// 終わるまで待つ。
    fn ended(&mut self, row: &Value) -> Dispatch {
        let (id, workers) = (id(row), &self.workers);
        until(|| {
            workers.reconcile(&mut self.store).unwrap();
            Some(self.store.dispatch(&id).unwrap()).filter(|d| !d.state.active())
        })
    }

    fn file(&self, name: &str) -> String {
        until(|| fs::read_to_string(self.root.join(name)).ok().filter(|t| t.ends_with('\n')))
    }
}

fn agent(id: &str) -> Caller {
    Caller::agent(id)
}

/// 親のツールで、sh の担当を始める入力。
fn shell(script: &str) -> Value {
    json!({"prompt": "work", "provider": "shell", "model": script})
}

/// meme-flow の外の会話。None なら、どの会話か分からない。
fn program(session: Option<&str>) -> Caller {
    Caller { principal: Principal::Program, owner: session.map(|id| Owner::Session(id.into())), nested: false }
}

fn human() -> Caller {
    Caller { principal: Principal::Human, owner: None, nested: false }
}

fn id(row: &Value) -> String {
    row["dispatch_id"].as_str().unwrap().into()
}

fn until<T>(mut ready: impl FnMut() -> Option<T>) -> T {
    let limit = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(value) = ready() {
            return value;
        }
        assert!(Instant::now() < limit, "timed out");
        thread::sleep(Duration::from_millis(20));
    }
}

fn code<T>(result: Result<T>) -> &'static str {
    result.err().map_or("ok", |e| e.code)
}

/// 管理プロセスは一度も動かさない。結果は残り、親への知らせになり、同じキーでは二度と起動しない。
#[test]
fn result_is_kept_without_a_manager_and_started_once() {
    let mut p = Place::new();
    let order = p.order("one", &format!("echo run >>ran; cat >seen; {DONE}"));
    let row = p.start(&order).unwrap();
    assert_eq!((row["state"].as_str(), row["applies"].as_str()), (Some("starting"), Some("next_input")));
    let done = p.wait(&row);
    assert_eq!((done["state"].as_str(), done["timed_out"].as_bool()), (Some("succeeded"), Some(false)));
    let again = p.start(&order).unwrap();
    assert_eq!(id(&again), id(&row));
    let other = Order { prompt: "other".into(), ..order.clone() };
    assert_eq!(code(p.start(&other)), "conflict");
    // 見届けるプロセスをもう一度動かしても、終わった試行は起動しない
    run::supervise(&p.workers.paths, &id(&row), &false.into()).unwrap();
    assert_eq!(p.file("ran"), "run\n");
    let seen = fs::read_to_string(p.root.join("seen")).unwrap();
    assert!(seen.ends_with("# 依頼\n\nwork") && !seen.contains("worktree でサーバーを起動しない"), "{seen}");

    // 受領と、知らせの処理は別
    let result = p.result(&row);
    assert_eq!((result["result"].as_str(), result["exit_code"].as_i64()), (Some("done"), Some(0)));
    assert!(result["received_at"].is_string() && result["handled_at"].is_null());
    let told = p.told();
    assert_eq!((told.len(), told[0].kind, told[0].from_agent.as_deref()), (1, EventKind::Completed, row["worker_id"].as_str()));
    let asked = p.store.event(told[0].reply_to.as_ref().unwrap()).unwrap();
    assert_eq!((asked.body.as_str(), told[0].request_id.as_ref()), ("work", None)); // 親のどの依頼のためかは、渡さなければ空
    assert_eq!(p.store.agent(&p.parent).unwrap().state, AgentState::Runnable);
    p.db.execute("UPDATE deliveries SET handled_at=5 WHERE event_id=?", [&told[0].id]).unwrap();
    assert_eq!(p.result(&row)["handled_at"], 5);
    // 依頼や出力は消し、結果だけを残す
    let folder = p.workers.folder(&id(&row));
    until(|| (!folder.join("prompt.txt").exists() && !folder.join("output.jsonl").exists()).then_some(()));
    assert!(folder.join("result.json").exists());
}

/// 見届けるプロセスだけが消えても、担当は終わりまで動き、結果を後から拾う。
#[test]
fn worker_outlives_its_supervisor() {
    let mut p = Place::new();
    for (key, script, state) in [
        ("whole", format!("echo \"$MEME_FLOW_TOKEN\" >up; while [ ! -e go ]; do sleep 0.05; done; {DONE}"), "succeeded"),
        ("cut", "echo up >up; while [ ! -e go ]; do sleep 0.05; done".to_string(), "interrupted"),
    ] {
        let mut order = p.order(key, &script);
        order.mode = "edit".into();
        let row = p.start(&order).unwrap();
        let token = p.file("up");
        let pid = until(|| p.store.dispatch(&id(&row)).unwrap().pid) as i32;
        // SAFETY: この試験が起動した、見届けるプロセス
        assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
        let lock = p.workers.folder(&id(&row)).join("lock");
        until(|| (process::holder(&lock) == Seen::Gone).then_some(()));
        assert_eq!(p.result(&row)["state"], "unknown");
        // 失敗とは扱わず、場所の予約も残す
        let another = Order { mode: "edit".into(), ..p.order("another", "true") };
        assert_eq!(code(p.start(&another)), "conflict");
        let caller = p.caller();
        assert_eq!(code(p.workers.stop(&mut p.store, &caller, &id(&row))), "unknown");
        if state == "succeeded" {
            say(&mut p.store, &id(&row), token.trim(), false, "said while unwatched").unwrap();
        }
        fs::write(p.root.join("go"), "").unwrap();
        let done = p.wait(&row);
        assert_eq!(done["state"], state, "{done}");
        assert_eq!(done["error"].as_str(), (state == "interrupted").then_some("runner_lost"));
        ["up", "go"].iter().for_each(|f| fs::remove_file(p.root.join(f)).unwrap());
    }
    assert_eq!(p.told().iter().map(|e| e.kind).collect::<Vec<_>>(), [EventKind::Progress, EventKind::Completed, EventKind::Failed]);
}

#[test]
fn only_the_owner_stops_and_the_end_is_recorded_apart() {
    let mut p = Place::new();
    let order = p.order("long", "echo $$ >up; sleep 60");
    let row = p.start(&order).unwrap();
    let child: i32 = p.file("up").trim().parse().unwrap();
    // 管理プロセスの起動が担当の状態を書き換えても、動いているとおりに戻す
    let worker = row["worker_id"].as_str().unwrap();
    p.store.start_manager("m", 1).unwrap();
    p.result(&row);
    assert_eq!(p.store.agent(worker).unwrap().state, AgentState::Running);
    // 同じ ID を名乗る外の会話も、別の親も、この親ではない
    let claimed = program(Some(&p.parent));
    for stranger in [program(None), claimed, p.another_parent(), Caller { nested: true, ..p.caller() }, Caller { nested: true, ..human() }] {
        assert_eq!(code(p.workers.stop(&mut p.store, &stranger, &id(&row))), "forbidden", "{stranger:?}");
    }
    let caller = p.caller();
    let asked = p.workers.stop(&mut p.store, &caller, &id(&row)).unwrap();
    assert_eq!(asked["state"], "stopping");
    assert!(asked["stop_requested_at"].is_string() && asked["ended_at"].is_null());
    let done = p.wait(&row);
    assert!(done["state"] == "cancelled" && done["ended_at"].is_string());
    // SAFETY: 有無だけを確かめる
    until(|| (unsafe { libc::kill(child, 0) } != 0).then_some(()));
    assert_eq!(p.agent_state(&row), AgentState::Idle); // 親が止めただけなら、続きを頼める

    // 始まる前に止めたものは、起動しない
    let (d, _) = p.reserve(&p.order("early", "echo run >ran")).unwrap();
    p.workers.stop(&mut p.store, &human(), &d.id).unwrap();
    run::supervise(&p.workers.paths, &d.id, &false.into()).unwrap();
    assert_eq!(p.store.dispatch(&d.id).unwrap().state, DispatchState::Cancelled);
    assert!(!p.root.join("ran").exists());
}

#[test]
fn reports_and_questions_reach_the_parent_with_their_origin() {
    let mut p = Place::new();
    let script = "cat >seen; echo \"$MEME_FLOW_DISPATCH $MEME_FLOW_TOKEN\" >pass; while [ ! -e go ]; do sleep 0.05; done; echo '{\"id\":\"c1\",\"say\":\"ok\",\"end\":true}'";
    let mut order = p.order("ask", script);
    order.mode = "inspect".into();
    let row = p.start(&order).unwrap();
    let pass = p.file("pass");
    let (dispatch, token) = pass.trim().split_once(' ').unwrap();
    assert_eq!(dispatch, id(&row));
    let other = p.reserve(&p.order("other", "true")).unwrap().0.id;
    for (d, t) in [(dispatch, "wrong"), (dispatch, ""), (other.as_str(), token), ("none", token)] {
        assert_eq!(code(say(&mut p.store, d, t, false, "x")), "forbidden");
    }
    for _ in 0..2 {
        say(&mut p.store, dispatch, token, false, "half").unwrap();
    }
    assert_eq!(say(&mut p.store, dispatch, token, true, "which?").unwrap(), json!({"dispatch_id": dispatch, "recorded": true}));
    let told = p.told();
    assert_eq!(told.iter().map(|e| e.kind).collect::<Vec<_>>(), [EventKind::Progress, EventKind::Question]);
    assert!(told[1].body.ends_with("which?") && told[1].reply_to.is_some());

    // 親の返事は、いまの推論には入らない。終わった後、同じ担当の続きの入力になる
    let (parent, theirs) = (p.parent.clone(), told[1].request_id.clone().unwrap());
    let claim = p.begin(&parent);
    p.act(&claim, Op::Complete { request: theirs.clone(), done: true, text: "the left one".into() });
    assert_eq!((p.request_state(&parent, &theirs), p.agent_state(&row)), (RequestState::Done, AgentState::Running));
    fs::write(p.root.join("go"), "").unwrap();
    let done = p.wait(&row);
    assert_eq!((done["state"].as_str(), done["applies"].as_str()), (Some("waiting_input"), Some("next_input")));
    assert_eq!(p.result(&row)["question"], "which?");
    assert_eq!(code(say(&mut p.store, dispatch, token, false, "late")), "forbidden");
    for _ in 0..2 {
        p.workers.resume_pending(&mut p.store).unwrap();
    }
    let caller = p.caller();
    let list = p.workers.list(&mut p.store, &caller, None, None).unwrap();
    let next = list["workers"].as_array().unwrap().iter().find(|w| w["id"] == row["worker_id"]).unwrap().clone();
    assert!(id(&next) != id(&row));
    assert_eq!(p.wait(&next)["state"], "succeeded");
    let seen = fs::read_to_string(p.root.join("seen")).unwrap();
    assert!(seen.contains("worktree でサーバーを起動しない") && seen.contains("the left one") && seen.ends_with(text::GO_ON), "{seen}");
    assert_eq!(p.told().last().unwrap().kind, EventKind::Completed);
    // 前の試行も、そのまま読める
    assert_eq!(p.result(&row)["question"], "which?");
    let caller = p.caller();
    let list = p.workers.list(&mut p.store, &caller, None, None).unwrap();
    let worker = list["workers"].as_array().unwrap().iter().find(|w| w["id"] == row["worker_id"]).unwrap();
    assert_eq!((worker["dispatch_id"].clone(), worker["attempts"].as_array().unwrap().len()), (next["dispatch_id"].clone(), 2));
}

#[test]
fn wait_returns_the_first_end_or_news_for_the_parent() {
    let mut p = Place::new();
    let (a, _) = p.reserve(&p.order("a", "true")).unwrap();
    let (b, _) = p.reserve(&p.order("b", "true")).unwrap();
    let (caller, ids) = (p.caller(), [a.id.clone(), b.id.clone(), a.id.clone()]);
    let wait = |p: &mut Place, events| p.workers.wait(&mut p.store, &caller, &ids, 0.0, events).unwrap();
    let out = wait(&mut p, true);
    assert_eq!((out["timed_out"].as_bool(), &out["waiting"]), (Some(true), &json!([a.id, b.id])));
    let send = crate::store::Send { to: p.parent.clone(), key: "k".into(), text: "news".into(), ..Default::default() };
    p.store.send(&Principal::Human, Channel::Cli, &send).unwrap();
    assert_eq!(wait(&mut p, false)["timed_out"], true); // 付けなければ、新着では返らない
    let out = wait(&mut p, true);
    assert_eq!((out["timed_out"].as_bool(), out["events"][0]["body"].as_str(), out["state"].as_str()), (Some(false), Some("news"), Some("starting")));
    assert_eq!(wait(&mut p, true)["timed_out"], true); // 同じ知らせでは、もう返らない
    p.end(&b);
    let out = wait(&mut p, true);
    assert_eq!((out["dispatch_id"].as_str(), &out["waiting"]), (Some(b.id.as_str()), &json!([a.id])));
    assert!(out["received_at"].is_string());
    let stranger = program(Some(&p.parent));
    assert_eq!(code(p.workers.wait(&mut p.store, &stranger, &ids, 0.0, true)), "invalid");
    for bad in [-1.0, f64::NAN, f64::INFINITY] {
        assert_eq!(code(p.workers.wait(&mut p.store, &stranger, &ids, bad, false)), "invalid");
    }
}

#[test]
fn start_is_refused_when_the_rules_say_so() {
    let mut p = Place::new();
    let base = p.order("r", "true");
    let model = |m: &str| Order { model: Some(m.into()), ..base.clone() };
    for (order, expected) in [
        (model("claude-fable-5"), "invalid"),
        (model("gpt-Astra"), "invalid"),
        (model("-x"), "invalid"),
        (Order { cwd: "/".into(), ..base.clone() }, "invalid"),
        (Order { tasks: vec![0], ..base.clone() }, "invalid"),
        (Order { worker_id: Some("none".into()), ..base.clone() }, "not_found"),
        (Order { request_id: " ".into(), ..base.clone() }, "invalid"),
        (Order { provider: Some("codex".into()), model: None, mode: "inspect".into(), ..base.clone() }, "unsupported"),
    ] {
        assert_eq!(code(p.reserve(&order)), expected, "{order:?}");
    }
    let nested = Caller { nested: true, ..p.caller() };
    assert_eq!(code(p.workers.reserve(&mut p.store, &nested, &base)), "forbidden");

    // git の本体では edit を断る。リンク worktree では動かす(.git の形だけを置く)
    let edit = |key: &str, cwd: &Path| Order { mode: "edit".into(), request_id: key.into(), cwd: cwd.to_string_lossy().into(), ..base.clone() };
    let tree = p.root.join("tree");
    fs::create_dir_all(p.root.join(".git/worktrees/tree")).unwrap();
    fs::create_dir_all(tree.join("inner")).unwrap();
    fs::write(p.root.join(".git/worktrees/tree/commondir"), "../..\n").unwrap();
    fs::write(tree.join(".git"), format!("gitdir: {}\n", p.root.join(".git/worktrees/tree").display())).unwrap();
    assert!(p.reserve(&edit("main", &p.root.join("nested"))).unwrap_err().message.contains("worktree add -b NAME"));
    let (first, _) = p.reserve(&edit("tree", &tree)).unwrap();
    assert_eq!(p.reserve(&edit("inner", &tree.join("inner"))).unwrap_err().message, "Checkout already has an editor");
    let follow = Order { worker_id: Some(first.worker.id.clone()), request_id: "follow".into(), ..base.clone() };
    assert_eq!(p.reserve(&follow).unwrap_err().message, "Worker is running");
    p.reserve(&base).unwrap();
    assert_eq!(p.reserve(&Order { request_id: "third".into(), ..base.clone() }).unwrap_err().message, "Parent session parallel limit reached");
    p.end(&first);
    assert!(p.reserve(&follow).unwrap().1);
}

/// 同時に同じキーで頼んでも、試行は1つ。
#[test]
fn simultaneous_requests_make_one_attempt() {
    let p = Place::new();
    let (order, caller, paths) = (p.order("same", "true"), p.caller(), p.workers.paths.clone());
    let ids: Vec<(String, bool)> = thread::scope(|s| {
        let start = || {
            let workers = Workers { paths: paths.clone(), program: vec![], ..p.workers.clone() };
            let (d, new) = workers.reserve(&mut Store::open(&paths).unwrap(), &caller, &order).unwrap();
            (d.id, new)
        };
        let threads: Vec<_> = (0..4).map(|_| s.spawn(start)).collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert!(ids.iter().all(|(id, _)| *id == ids[0].0));
    assert_eq!(ids.iter().filter(|(_, new)| *new).count(), 1);
}

/// Task を読み直した結果。offset は、いまからずらす時間。
fn reading(p: &Place, offset: &str, change: Value) -> String {
    let now: String = p.db.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now',?)", [offset], |r| r.get(0)).unwrap();
    let mut body = json!({"id": 7, "phase": "start", "before": "open", "after": "next", "confirmed": true, "read_at": now});
    change.as_object().unwrap().iter().for_each(|(k, v)| body[k] = v.clone());
    body.to_string()
}

#[test]
fn linked_edit_needs_a_fresh_readback() {
    let mut p = Place::new();
    let base = Order { mode: "edit".into(), ..p.order("t", "true") };
    let with = |number, report: &str| Order { task_next: vec![number], task_report: vec![report.into()], ..base.clone() };
    assert_eq!(code(p.reserve(&Order { tasks: vec![7], ..base.clone() })), "invalid"); // 照合が無い
    for wrong in [json!({"confirmed": false}), json!({"after": "open"}), json!({"phase": "end"}), json!({"before": "done"}), json!({"read_at": "now"})] {
        let report = reading(&p, "+0 seconds", wrong.clone());
        assert_eq!(code(p.reserve(&with(7, &report))), "invalid", "{wrong}");
    }
    let ahead = reading(&p, "+1 hour", json!({}));
    assert_eq!(code(p.reserve(&with(7, &ahead))), "invalid");
    let report = reading(&p, "+0 seconds", json!({"issuer": "human", "version": 3}));
    assert_eq!(code(p.reserve(&with(8, &report))), "conflict"); // 番号が違う
    assert_eq!(code(p.reserve(&Order { mode: "read-only".into(), ..with(7, &report) })), "conflict");
    assert_eq!(code(p.reserve(&Order { task_next: vec![], ..with(7, &report) })), "conflict");
    assert_eq!(code(p.reserve(&Order { tasks: vec![9], ..with(7, &report) })), "invalid"); // 9 の照合が無い
    assert_eq!(code(p.workers.reserve(&mut p.store, &program(None), &with(7, &report))), "forbidden"); // 誰が読んだか分からない
    let left: i64 = p.db.query_row("SELECT (SELECT count(*) FROM dispatches)+(SELECT count(*) FROM dispatch_tasks)", [], |r| r.get(0)).unwrap();
    assert_eq!(left, 0); // 断ったものは、何も残さない

    let (d, _) = p.reserve(&with(7, &report)).unwrap();
    assert_eq!((d.tasks.clone(), p.reserve(&with(7, &report)).unwrap().0.id), (vec![7], d.id.clone()));
    // 誰が照合したかは、本文の名乗りではなく接続元
    let kept: (String, String, String) =
        p.db.query_row("SELECT issuer,state_before,version FROM dispatch_tasks WHERE used_at IS NOT NULL", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
    assert_eq!(kept, (format!("agent:{}", p.parent), "open".into(), "3".into()));
    p.end(&d);

    // 使った照合は、続きにも、別の親の依頼にも使えない
    let again = |key: &str, report: &str| Order { worker_id: Some(d.worker.id.clone()), request_id: key.into(), ..with(7, report) };
    assert!(p.reserve(&again("again", &report)).unwrap_err().message.contains("again"));
    let other = p.another_parent();
    assert_eq!(code(p.workers.reserve(&mut p.store, &other, &with(7, &report))), "conflict");
    // 続きは Task を引き継ぐので、付けなくても照合が要る
    assert_eq!(code(p.reserve(&Order { task_next: vec![], task_report: vec![], ..again("bare", "") })), "invalid");
    thread::sleep(Duration::from_millis(5));
    let fresh = reading(&p, "+0 seconds", json!({}));
    assert_eq!(p.reserve(&again("again", &fresh)).unwrap().0.tasks, [7]);
}

#[test]
fn caller_is_only_who_the_connection_shows() {
    let p = Place::new();
    let env = |pairs: &[(&str, &str)]| {
        let pairs: Vec<(String, String)> = pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
        move |name: &str| pairs.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
    };
    let made = |by: Principal, explicit: Option<&str>, pairs: &[(&str, &str)]| Caller::new(&p.store, by, explicit, &env(pairs));
    let (own, me) = ("abcdef12-0", p.parent.as_str());
    let claude = [("CLAUDE_CODE_SESSION_ID", own)];
    let session = |id: &str| Some(Owner::Session(id.into()));

    // 外の会話。名乗れるのは、製品が渡した自分の ID だけ
    for explicit in [None, Some(own)] {
        let caller = made(Principal::Program, explicit, &claude).unwrap();
        assert_eq!((caller.sender(), caller.owner, caller.nested), (format!("program:{own}"), session(own), false));
    }
    assert_eq!(code(made(Principal::Program, Some(me), &claude)), "forbidden");
    assert_eq!(code(made(Principal::Program, Some(me), &[])), "forbidden");
    assert_eq!(code(made(Principal::Program, Some("not an id"), &claude)), "invalid");
    assert_eq!(made(Principal::Program, None, &[]).unwrap().owner, None);
    // 環境変数を親の ID に変えても、meme-flow の親にはならない
    assert_eq!(made(Principal::Program, None, &[("CLAUDE_CODE_SESSION_ID", me)]).unwrap().owner, session(me));
    assert!(made(Principal::Program, None, &[(DISPATCH_ENV, "d")]).unwrap().nested);
    assert!(made(Principal::Program, None, &[("CODEX_SESSION_ID", "abcdef12"), ("CODEX_THREAD_ID", "abcdef34")]).unwrap().nested);

    // 確かめた親は、いつも自分。本人は、どの親のために頼むかを選べる
    let parent = Principal::Agent { id: me.into() };
    assert_eq!(made(parent.clone(), None, &claude).unwrap().owner, Some(Owner::Agent(me.into())));
    assert_eq!(code(made(parent, Some(own), &claude)), "forbidden");
    assert_eq!(made(Principal::Human, None, &claude).unwrap().owner, None);
    assert_eq!(made(Principal::Human, Some(me), &[]).unwrap().owner, Some(Owner::Agent(me.into())));
    assert_eq!(made(Principal::Human, Some(own), &[]).unwrap().owner, session(own));
}

#[test]
fn workers_belong_to_the_parent_that_started_them() {
    let mut p = Place::new();
    let order = p.order("same", "true");
    let (own, other, unknown) = (program(Some("abcdef12")), program(Some("abcdef34")), program(None));
    // 同じ依頼キーでも、送り手が違えば別の依頼
    let mut made = vec![];
    for caller in [p.caller(), own.clone(), other.clone(), unknown.clone(), human()] {
        let (d, new) = p.workers.reserve(&mut p.store, &caller, &order).unwrap();
        assert!(new && d.worker.owner == caller.owner);
        made.push(d);
    }
    let (mine, outside, nobody) = (&made[0], &made[1], &made[3]);
    for d in [outside, nobody] {
        p.end(d);
    }
    // 読むのは誰でもよい。受領になるのは、所有する親だけ。分からないものどうしは、同じ親ではない
    for (d, caller, received) in [(outside, &other, false), (outside, &p.caller(), false), (outside, &own, true), (nobody, &unknown, false)] {
        let row = p.workers.result(&mut p.store, caller, &d.id).unwrap();
        assert_eq!((row["result"].as_str(), row["received_at"].is_string()), (Some("ok"), received), "{caller:?}");
    }
    let follow = |d: &Dispatch| Order { worker_id: Some(d.worker.id.clone()), request_id: "follow".into(), ..order.clone() };
    for (d, caller, expected) in [(outside, &other, "forbidden"), (nobody, &unknown, "forbidden"), (outside, &own, "ok"), (nobody, &human(), "ok")] {
        assert_eq!(code(p.workers.reserve(&mut p.store, caller, &follow(d))), expected, "{caller:?}");
    }
    assert_eq!(code(p.workers.stop(&mut p.store, &unknown, &nobody.id)), "forbidden");
    assert_eq!(code(p.workers.stop(&mut p.store, &other, &outside.id)), "forbidden");

    // 一覧は Project か親で絞る
    let count = |p: &mut Place, caller: &Caller, project, parent| p.workers.list(&mut p.store, caller, project, parent).map(|l| l["workers"].as_array().unwrap().len());
    let parent = p.parent.clone();
    assert_eq!(count(&mut p, &own, None, None).unwrap(), 1);
    assert_eq!(count(&mut p, &human(), None, Some(&parent)).unwrap(), 1);
    assert_eq!(count(&mut p, &human(), Some("demo"), None).unwrap(), 5);
    assert_eq!(count(&mut p, &human(), Some("demo"), Some("abcdef34")).unwrap(), 1);
    assert_eq!(code(count(&mut p, &human(), None, None)), "invalid");
    assert_eq!(code(count(&mut p, &human(), Some("none"), None)), "not_found");
    assert_eq!(public(mine)["parent_agent"], json!(parent));
}

#[test]
fn work_is_tied_to_the_request_it_is_for() {
    let mut p = Place::new();
    let send = crate::store::Send { to: p.parent.clone(), key: "k".into(), text: "please".into(), ..Default::default() };
    let asked = p.store.send(&Principal::Human, Channel::Cli, &send).unwrap().event;
    let request: String = p.db.query_row("SELECT id FROM requests WHERE event_id=?", [&asked.id], |r| r.get(0)).unwrap();
    for (key, from) in [("event", &asked.id), ("request", &request)] {
        let (d, _) = p.reserve(&Order { for_id: Some(from.clone()), tasks: vec![2, 1, 2], ..p.order(key, "true") }).unwrap();
        assert_eq!((d.for_event.as_ref(), d.for_request.as_ref(), &d.tasks[..]), (Some(&asked.id), Some(&request), &[1, 2][..]));
        p.end(&d);
    }
    assert!(p.told().iter().filter(|e| e.kind == EventKind::Completed).all(|e| e.request_id.as_ref() == Some(&request)));
    // 別の親のものや、知らないものには結ばない
    let order = Order { for_id: Some(asked.id), ..p.order("other", "true") };
    let other = p.another_parent();
    assert_eq!(code(p.workers.reserve(&mut p.store, &other, &order)), "not_found");
    assert_eq!(code(p.reserve(&Order { for_id: Some("none".into()), ..order.clone() })), "not_found");
    assert_eq!(code(p.workers.reserve(&mut p.store, &program(Some("abcdef12")), &order)), "invalid");
}

/// 見届けるプロセスか担当を起動できなければ、失敗として残り、親に伝わる。
#[test]
fn failed_launch_is_told() {
    let mut p = Place::new();
    let program = std::mem::replace(&mut p.workers.program, vec!["/none/meme-flow".into()]);
    let row = p.start(&p.order("supervisor", "echo run >ran")).unwrap();
    assert_eq!((row["state"].as_str(), row["error"].as_str()), (Some("failed"), Some("launch_failed")));
    assert!(row["hint"].is_string() && row["received_at"].is_string() && row["ended_at"].is_string());
    p.workers.program = program;

    script(&p.root.join("broken"), "#!/none/interpreter\n");
    p.configure(json!({"command_prefix": {"shell": [p.root.join("broken")]}}));
    let row = p.start(&p.order("product", "echo run >ran")).unwrap();
    let done = p.wait(&row);
    assert_eq!((done["state"].as_str(), done["error"].as_str()), (Some("failed"), Some("launch_failed")));
    assert_eq!(p.told().iter().map(|e| e.kind).collect::<Vec<_>>(), [EventKind::Failed, EventKind::Failed]);
    assert!(!p.root.join("ran").exists());
}

fn script(path: &Path, text: &str) {
    use std::os::unix::fs::PermissionsExt;
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn command_prefix_wraps_the_product() {
    let mut p = Place::new();
    let wrapper = p.root.join("wrapper");
    script(&wrapper, "#!/bin/sh\necho \"$1 $2 $3\" >wrapped\nshift\nexec \"$@\"\n");
    p.configure(json!({"command_prefix": {"shell": [wrapper, "--"]}}));
    let row = p.start(&p.order("wrapped", DONE)).unwrap();
    assert_eq!(p.wait(&row)["state"], "succeeded");
    assert_eq!(p.file("wrapped"), "-- sh -c\n");
    for (prefix, expected) in [(json!({"shell": ["/none/wrapper"]}), "unavailable"), (json!({"shell": "x"}), "invalid"), (json!({"shell": [""]}), "invalid"), (json!(["x"]), "invalid"), (json!({"claude": ["/none"]}), "ok")] {
        p.configure(json!({"command_prefix": prefix}));
        assert_eq!(code(p.reserve(&p.order("refused", "true"))), expected, "{prefix}");
    }
}

/// 頼んだ後に作業フォルダが無くなるか、別の場所を指すようになったら、何も起動しない。
#[test]
fn moved_directory_is_not_used() {
    let mut p = Place::new();
    let (nested, moved) = (p.root.join("nested"), p.root.join("moved"));
    for (key, link) in [("missing", false), ("replaced", true)] {
        let (d, _) = p.reserve(&Order { cwd: nested.to_string_lossy().into(), ..p.order(key, "echo run >ran") }).unwrap();
        fs::rename(&nested, &moved).unwrap();
        if link {
            std::os::unix::fs::symlink(&moved, &nested).unwrap();
        }
        run::supervise(&p.workers.paths, &d.id, &false.into()).unwrap();
        assert_eq!(p.state(&d), (DispatchState::Failed, Some("directory_changed".into())), "{key}");
        assert!(!moved.join("ran").exists());
        if !link {
            fs::rename(&moved, &nested).unwrap();
        }
    }
}

/// 見届けるプロセスを終わらせると、担当も終わらせて、途中で終わったことを残す。
#[test]
fn terminated_supervisor_ends_its_worker() {
    let mut p = Place::new();
    let row = p.start(&p.order("term", "echo $$ >up; sleep 60")).unwrap();
    let child: i32 = p.file("up").trim().parse().unwrap();
    let pid = until(|| p.store.dispatch(&id(&row)).unwrap().pid) as i32;
    // SAFETY: この試験が起動した、見届けるプロセス
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    let done = p.wait(&row);
    assert_eq!((done["state"].as_str(), done["error"].as_str()), (Some("interrupted"), Some("interrupted")));
    assert!(done["stop_requested_at"].is_null());
    // SAFETY: 担当のプロセスグループの有無だけを確かめる
    until(|| (unsafe { libc::kill(-child, 0) } != 0).then_some(()));
    assert_eq!(p.told().iter().map(|e| e.kind).collect::<Vec<_>>(), [EventKind::Failed]);
}

#[test]
fn attempt_that_never_starts_is_given_up() {
    let mut p = Place::new();
    let (d, _) = p.reserve(&p.order("lost", "echo run >ran")).unwrap();
    p.workers.reconcile(&mut p.store).unwrap();
    assert_eq!(p.state(&d), (DispatchState::Starting, None)); // まだ待つ
    // 先に見る1件を書き込めなくても、管理プロセスの見回りは、後の担当の終わりを拾う
    let (later, _) = p.reserve(&p.order("later", "true")).unwrap();
    p.workers.patience.starting = 0;
    p.db.execute_batch(&format!("CREATE TRIGGER broken BEFORE UPDATE ON dispatches WHEN OLD.id='{}' BEGIN SELECT RAISE(ABORT,'broken'); END", d.id)).unwrap();
    let given_up = (DispatchState::Interrupted, Some("runner_lost".to_string()));
    manage(&mut p, |_, _, _| vec![says("待つ")], |p| p.state(&later) == given_up);
    assert_eq!(p.state(&d), (DispatchState::Starting, None));
    assert!(p.workers.reconcile(&mut p.store).unwrap_err().message.contains("broken"));
    p.db.execute_batch("DROP TRIGGER broken").unwrap();
    p.workers.reconcile(&mut p.store).unwrap();
    assert_eq!(p.state(&d), given_up);
    // 見届けるプロセスが遅れて動き出しても、起動しない
    run::supervise(&p.workers.paths, &d.id, &false.into()).unwrap();
    assert!(!p.root.join("ran").exists());
    assert_eq!(p.told().iter().map(|e| e.kind).collect::<Vec<_>>(), [EventKind::Failed, EventKind::Failed]);
}

#[test]
fn lasting_unknown_is_told_once() {
    let mut p = Place::new();
    let row = p.start(&p.order("unknown", &format!("echo up >up; while [ ! -e go ]; do sleep 0.05; done; {DONE}"))).unwrap();
    p.file("up");
    let pid = until(|| p.store.dispatch(&id(&row)).unwrap().pid) as i32;
    // SAFETY: この試験が起動した、見届けるプロセス
    assert_eq!(unsafe { libc::kill(pid, libc::SIGKILL) }, 0);
    let lock = p.workers.folder(&id(&row)).join("lock");
    until(|| (process::holder(&lock) == Seen::Gone).then_some(()));
    assert_eq!((p.result(&row)["state"].as_str(), p.told().len()), (Some("unknown"), 0)); // 一時的かもしれない間は伝えない
    p.workers.patience.unknown = 0;
    for _ in 0..2 {
        p.workers.reconcile(&mut p.store).unwrap();
    }
    let told = p.told();
    assert_eq!((told.len(), told[0].kind), (1, EventKind::Monitor));
    assert!(told[0].body.contains("Do not start the same work again"));
    fs::write(p.root.join("go"), "").unwrap();
    let done = p.wait(&row);
    assert_eq!((done["state"].as_str(), p.result(&row)["result"].as_str()), (Some("succeeded"), Some("done")));
    assert_eq!(p.told().iter().map(|e| e.kind).collect::<Vec<_>>(), [EventKind::Monitor, EventKind::Completed]);
}

// ---------- meme-flow の親と合わせる ----------

/// 決まった応答を返すモデル。reply には (エージェント, 何回目か, 届いている入力の全文) を渡す。
struct Scripted<F> {
    turns: Arc<Mutex<HashMap<String, usize>>>,
    reply: Arc<F>,
}

impl<F: Fn(&str, usize, &str) -> Vec<Block>> Model for Scripted<F> {
    fn infer(&mut self, input: &Input, _: &mut OnSignal) -> std::result::Result<Output, Failure> {
        let me = input.system.split_once("\nagent: ").unwrap().1.lines().next().unwrap().to_string();
        let texts = input.messages.iter().filter(|m| !m.assistant).flat_map(|m| &m.blocks).map(|b| match b {
            Block::Text { text } | Block::ToolResult { text, .. } => text.as_str(),
            _ => "",
        });
        let text = texts.collect::<Vec<_>>().join("\n");
        let turn = {
            let mut turns = self.turns.lock().unwrap();
            let turn = turns.entry(me.clone()).or_default();
            *turn += 1;
            *turn - 1
        };
        let blocks = (self.reply)(&me, turn, &text);
        let stop = if blocks.iter().any(|b| matches!(b, Block::ToolCall { .. })) { Stop::Tools } else { Stop::End };
        Ok(Output { blocks, stop, input_tokens: 1, output_tokens: 1 })
    }
}

fn says(text: &str) -> Block {
    Block::Text { text: text.into() }
}

fn calls(name: &str, input: Value) -> Block {
    Block::ToolCall { id: new_id(), name: name.into(), input }
}

/// 入力の中の、本文が body で終わるイベントの、依頼の ID。
fn request_in(text: &str, body: &str) -> Option<String> {
    let event = text[..text.find(&format!("{body}\n\n[end event"))?].rsplit_once("\n[event ").map_or(text, |(_, e)| e);
    event.lines().next()?.split_once("; request ").map(|(_, rest)| rest.split(';').next().unwrap().trim().to_string())
}

/// 管理プロセスの本体をこの中で動かし、ready になったら止める。
fn manage(p: &mut Place, reply: impl Fn(&str, usize, &str) -> Vec<Block> + Send + Sync + 'static, mut ready: impl FnMut(&mut Place) -> bool) {
    let (turns, reply) = (Arc::default(), Arc::new(reply));
    let connect: Arc<Connect> = Arc::new(move |_: &_| Ok(Box::new(Scripted { turns: Arc::clone(&turns), reply: reply.clone() }) as Box<dyn Model>));
    let (paths, workers, quit) = (p.workers.paths.clone(), Arc::new(p.workers.clone()), AtomicBool::new(false));
    thread::scope(|scope| {
        let manager = scope.spawn(|| manager::run_with(&paths, connect, workers, &quit));
        let limit = Instant::now() + Duration::from_secs(15);
        let mut done = false;
        while !done && Instant::now() < limit && !manager.is_finished() {
            thread::sleep(Duration::from_millis(20));
            done = ready(p);
        }
        quit.store(true, Ordering::Relaxed);
        manager.join().unwrap().unwrap();
        assert!(done, "timed out");
    });
}

/// 2つの親が、担当を動かしたまま、互いの質問と本人の訂正を処理する。その後に担当の結果が届き、元の依頼に答える。
#[test]
fn parents_talk_while_their_workers_run() {
    let mut p = Place::new();
    let (a, b) = (p.parent.clone(), p.another_parent().sender()["agent:".len()..].to_string());
    let ((first, ra), (_, rb)) = (p.ask(&a, "A の仕事"), p.ask(&b, "B の仕事"));
    let names = [(a.clone(), ("A", b.clone(), "幅は?", "色は?")), (b.clone(), ("B", a.clone(), "色は?", "幅は?"))];
    // 相手の質問がいつ届いても、保留された呼び出しがあっても同じになるように、済んだことを入力から見分ける
    let reply = move |me: &str, _: usize, text: &str| {
        let (name, other, mine, theirs) = &names.iter().find(|(id, _)| id == me).unwrap().1;
        let request = request_in(text, &format!("{name} の仕事"));
        let mut next = vec![];
        if !text.contains("\"dispatch_id\"") {
            let mut input = shell(&format!(r#"while [ ! -e go ]; do sleep 0.05; done; echo '{{"id":"c","say":"{name}-done","end":true}}'"#));
            input["request_id"] = json!(request);
            next.push(calls("worker_start", input));
        }
        if !text.contains("Asked (event ") {
            next.push(calls("ask_agent", json!({"to": other, "question": mine, "step": "x", "request_id": request})));
        }
        if let Some(question) = request_in(text, theirs).filter(|_| !text.contains("Answered (event ")) {
            next.push(calls("complete_request", json!({"request_id": question, "outcome": "done", "text": format!("{name} の答え")})));
        }
        if !next.is_empty() {
            return next;
        }
        let note = if text.contains("やはり青で") { "(青)" } else { "" };
        vec![says(&if text.contains(&format!("succeeded\n\n{name}-done")) { format!("{name} 終わり{note}") } else { format!("{name} は待つ{note}") })]
    };
    let (a2, b2) = (a.clone(), b.clone());
    let mut step = 0;
    manage(&mut p, reply, |p| {
        let heard = |p: &Place, agent: &str, text: &str| p.store.events(agent, 0).unwrap().iter().any(|e| e.to_agent.is_none() && e.body == text);
        let closed = |p: &Place, agent: &str| p.store.requests(agent).unwrap().iter().filter(|r| r.state == RequestState::Done).count() == 1;
        let idle = |p: &Place| [&a2, &b2].iter().all(|id| p.store.agent(id).unwrap().state == AgentState::Idle);
        match step {
            // 互いの質問に答え終わって、親の枠は空き、担当はまだ動いている
            0 if closed(p, &a2) && closed(p, &b2) && idle(p) => {
                let send = crate::store::Send { to: a2.clone(), key: "fix".into(), text: "やはり青で".into(), corrects: Some(first.clone()), ..Default::default() };
                p.store.send(&Principal::Human, Channel::Cli, &send).unwrap();
                step = 1;
            }
            1 if heard(p, &a2, "A は待つ(青)") && idle(p) => {
                assert_eq!(p.store.active_dispatches().unwrap().len(), 2);
                fs::write(p.root.join("go"), "").unwrap();
                step = 2;
            }
            _ => {}
        }
        p.request_state(&a2, &ra) == RequestState::Done && p.request_state(&b2, &rb) == RequestState::Done
    });
    assert_eq!(step, 2);
    for (agent, text) in [(&a, "A 終わり(青)"), (&b, "B 終わり")] {
        let last = p.store.events(agent, 0).unwrap().into_iter().rfind(|e| e.to_agent.is_none()).unwrap();
        assert_eq!((last.kind, last.body.as_str()), (EventKind::Reply, text));
    }
}

/// 担当の質問に親が答えると、同じ担当の続きの入力になり、その結果で元の依頼に答える。
#[test]
fn answer_goes_on_with_the_same_worker() {
    let mut p = Place::new();
    let (_, mine) = p.ask(&p.parent.clone(), "仕事");
    let script = r#"if [ -e asked ]; then cat >seen; echo '{"id":"c","say":"worker-done","end":true}'; else echo >asked; echo '{"id":"c","say":"{\"question\":\"which?\"}","end":true}'; fi"#;
    let reply = |_: &str, turn: usize, text: &str| match request_in(text, "which?") {
        _ if turn == 0 => vec![calls("worker_start", shell(script))],
        _ if text.contains("succeeded\n\nworker-done") => vec![says("終わり")],
        Some(request) if !text.contains("Answered") => vec![calls("complete_request", json!({"request_id": request, "outcome": "done", "text": "左"}))],
        _ => vec![says("待つ")],
    };
    manage(&mut p, reply, |p| p.request_state(&p.parent.clone(), &mine) == RequestState::Done);
    assert!(fs::read_to_string(p.root.join("seen")).unwrap().contains("左"));
    let all = p.store.dispatches(None, Some(&p.parent)).unwrap();
    assert!(all.len() == 2 && all[0].worker.id == all[1].worker.id);
    assert_eq!(all[1].for_request.as_ref(), Some(&mine));
}

/// 担当を予約する前か、起動した直後に管理プロセスが落ちても、担当は1つより多くならない。
#[test]
fn crash_around_the_start_makes_one_worker() {
    let mut p = Place::new();
    let (before, after) = (p.parent.clone(), p.another_parent().sender()["agent:".len()..].to_string());
    let mut asked = vec![];
    for (parent, name) in [(&before, "before"), (&after, "after")] {
        asked.push((parent.clone(), p.ask(parent, "仕事").1));
        let claim = p.begin(parent);
        let call = p.plan(&claim, "worker_start", shell(&format!("echo run >>{name}; {DONE}")));
        assert!(p.store.begin_call(&claim, &call, "", "").unwrap());
        if name == "after" {
            p.workers.call(&mut p.store, parent, &call).unwrap();
        }
    }
    let after2 = after.clone();
    let reply = move |me: &str, _: usize, text: &str| {
        assert_eq!(text.contains("Not started"), me != after2);
        vec![says(if me != after2 || text.contains("succeeded\n\ndone") { "終わり" } else { "待つ" })]
    };
    manage(&mut p, reply, |p| asked.iter().all(|(parent, request)| p.request_state(parent, request) == RequestState::Done));
    assert_eq!(p.file("after"), "run\n");
    assert!(!p.root.join("before").exists());
    assert_eq!(p.store.dispatches(Some(&p.store.agent(&after).unwrap().project_id), None).unwrap().len(), 1);
}

/// 親の依頼の取消だけが、そのための担当を止める。ほかの終わり方なら動き続け、結果が届く。
#[test]
fn only_a_cancelled_request_stops_its_worker() {
    let mut p = Place::new();
    let me = p.parent.clone();
    let (_, request) = p.ask(&me, "一つ目");
    let claim = p.begin(&me);
    let row = p.tool(&claim, "worker_start", shell("echo >up; sleep 60")).unwrap();
    p.file("up");
    p.store.finish(&claim, "").unwrap();
    assert_eq!((p.request_state(&me, &request), p.store.agent(&me).unwrap().state), (RequestState::WaitingReply, AgentState::Idle));
    p.store.cancel(&Principal::Human, Channel::Cli, &request, "cancel", "やめる").unwrap();
    let d = p.store.dispatch(&id(&row)).unwrap();
    assert!(d.state == DispatchState::Stopping && d.stop_requested_at.is_some() && d.ended_at.is_none());
    let d = p.ended(&row);
    assert!(d.state == DispatchState::Cancelled && d.ended_at.is_some());
    assert_eq!(p.agent_state(&row), AgentState::Idle);

    let (_, request) = p.ask(&me, "二つ目");
    let claim = p.begin(&me);
    let row = p.tool(&claim, "worker_start", shell(&format!("while [ ! -e go ]; do sleep 0.05; done; {DONE}"))).unwrap();
    p.act(&claim, Op::Complete { request: request.clone(), done: false, text: "できない".into() });
    p.store.finish(&claim, "").unwrap();
    assert_eq!(p.request_state(&me, &request), RequestState::Failed);
    fs::write(p.root.join("go"), "").unwrap();
    assert_eq!(p.ended(&row).state, DispatchState::Succeeded);
    assert_eq!((p.told().last().unwrap().kind, p.store.agent(&me).unwrap().state), (EventKind::Completed, AgentState::Runnable));
}

/// 交代した後の結果と質問は新しい親に届き、新しい親は、引き継いだイベントのために担当を頼める。
#[test]
fn successor_gets_the_results_and_questions() {
    let mut p = Place::new();
    let old = p.parent.clone();
    let (event, request) = p.ask(&old, "仕事");
    let claim = p.begin(&old);
    let wait = "while [ ! -e go ]; do sleep 0.05; done";
    let rows = [DONE, r#"echo '{"id":"c","say":"{\"question\":\"which?\"}","end":true}'"#]
        .map(|end| p.tool(&claim, "worker_start", shell(&format!("{wait}; {end}"))).unwrap());
    p.store.finish(&claim, "").unwrap();
    let next = p.another_parent();
    let new = next.owner.as_ref().unwrap().id().to_string();
    p.store.transfer(&Principal::Human, &old, &new).unwrap();
    fs::write(p.root.join("go"), "").unwrap();
    rows.iter().for_each(|row| drop(p.ended(row)));
    let got: Vec<Event> = p.store.events(&new, 0).unwrap().into_iter().filter(|e| e.from_agent.is_some() && e.to_agent.as_ref() == Some(&new)).collect();
    assert!(got.iter().any(|e| e.kind == EventKind::Completed && e.request_id.as_ref() == Some(&request)));
    let question = got.iter().find(|e| e.kind == EventKind::Question).unwrap().request_id.clone().unwrap();
    assert_eq!(p.request_state(&new, &question), RequestState::Accepted);
    let order = Order { for_id: Some(event), ..p.order("for", "true") };
    assert_eq!(code(p.workers.reserve(&mut p.store, &agent(&old), &order)), "ok"); // 元の宛先でもある
    let (d, _) = p.workers.reserve(&mut p.store, &next, &order).unwrap();
    assert_eq!(d.for_request.as_ref(), Some(&request));
    assert_eq!(code(p.workers.stop(&mut p.store, &agent(&old), &id(&rows[0]))), "forbidden");
}

/// 担当の質問も、待ちの一部になる。答えを、担当の終わりまで止めれば循環する。
#[test]
fn cycle_through_a_worker_is_found() {
    let mut p = Place::new();
    let me = p.parent.clone();
    let (_, request) = p.ask(&me, "仕事");
    let claim = p.begin(&me);
    let row = p.tool(&claim, "worker_start", shell(r#"echo '{"id":"c","say":"{\"question\":\"which?\"}","end":true}'"#)).unwrap();
    p.store.finish(&claim, "").unwrap();
    p.ended(&row);
    assert!(p.store.cycles().unwrap().is_empty());
    let question = p.told().last().unwrap().request_id.clone().unwrap();
    let claim = p.begin(&me);
    p.act(&claim, Op::Hold { request: question, on: request });
    p.store.finish(&claim, "").unwrap();
    let cycles = p.store.cycles().unwrap();
    assert!(cycles.len() == 1 && cycles[0].requests.len() == 3, "{cycles:?}");
}

/// 失敗した担当は、親が続きを頼めば動く。本人が止めた担当には保存だけして、本人が再開した後に動かす。
#[test]
fn failed_worker_goes_on_but_a_stopped_one_waits_for_the_user() {
    let mut p = Place::new();
    let me = p.parent.clone();
    p.ask(&me, "仕事");
    let claim = p.begin(&me);
    // 1回目は失敗する。その後は、go があるまで終わらない
    let script = format!("if [ -e failed ]; then cat >>seen; echo >>up; while [ ! -e go ]; do sleep 0.05; done; {DONE}; else echo >failed; echo '{{\"id\":\"c1\"}}'; exit 3; fi");
    let row = p.tool(&claim, "worker_start", shell(&script)).unwrap();
    assert_eq!((p.ended(&row).state, p.agent_state(&row)), (DispatchState::Failed, AgentState::Failed));
    let worker = row["worker_id"].as_str().unwrap().to_string();
    let claim = {
        p.store.finish(&claim, "").unwrap();
        p.store.take_in(&claim).unwrap();
        claim
    };
    p.act(&claim, Op::Request { to: worker.clone(), request: None, text: "もう一度".into(), corrects: None, tasks: vec![] });
    p.workers.resume_pending(&mut p.store).unwrap();
    let second = p.store.dispatches(None, Some(&me)).unwrap().pop().unwrap();
    assert!(second.id != id(&row) && second.for_request.is_some());
    p.file("up");
    assert!(fs::read_to_string(p.root.join("seen")).unwrap().contains("もう一度"));

    // 動いている途中に頼んだものは、次の入力になる
    let send = crate::store::Send { to: worker.clone(), key: "busy".into(), text: "ついでに".into(), ..Default::default() };
    assert_eq!(p.store.send(&Principal::Human, Channel::Cli, &send).unwrap().applies, Some(Applies::NextInput));
    p.workers.stop(&mut p.store, &human(), &second.id).unwrap();
    assert_eq!((p.ended(&public(&second).into()).state, p.agent_state(&row)), (DispatchState::Cancelled, AgentState::Stopped));
    let input = json!({"worker_id": worker, "prompt": "続き"});
    p.store.take_in(&claim).unwrap();
    let saved = p.tool(&claim, "worker_send", input).unwrap();
    assert_eq!((saved["dispatch_id"].clone(), saved["state"].as_str(), saved["applies"].as_str()), (Value::Null, Some("saved"), Some("waiting_resume")));
    p.workers.resume_pending(&mut p.store).unwrap();
    assert!(p.store.active_dispatches().unwrap().is_empty());
    fs::write(p.root.join("go"), "").unwrap();
    p.store.resume(&Principal::Human, &worker).unwrap();
    for text in ["ついでに", "続き"] {
        p.workers.resume_pending(&mut p.store).unwrap();
        let d = p.store.dispatches(None, Some(&me)).unwrap().pop().unwrap();
        assert_eq!(p.ended(&public(&d).into()).state, DispatchState::Succeeded);
        assert!(fs::read_to_string(p.root.join("seen")).unwrap().contains(text), "{text}");
    }
    assert_eq!(p.agent_state(&row), AgentState::Idle);
}

/// 親のツールからでも、Task の照合と worktree の決まりは同じ。Task のある edit は、質問への返事だけでは続かない。
#[test]
fn tools_keep_the_rules_of_edit() {
    let mut p = Place::new();
    let me = p.parent.clone();
    p.ask(&me, "仕事");
    let claim = p.begin(&me);
    let asks = r#"echo '{"id":"c","say":"{\"question\":\"which?\"}","end":true}'"#;
    let edit = |p: &Place, more: Value| {
        let report: Value = serde_json::from_str(&reading(p, "+0 seconds", json!({}))).unwrap();
        let mut input = shell(asks);
        input["mode"] = json!("edit");
        input["task_next"] = json!([7]);
        input["task_report"] = json!([report]);
        more.as_object().unwrap().iter().for_each(|(k, v)| input[k] = v.clone());
        input
    };
    let wrong = edit(&p, json!({"task_report": []}));
    assert_eq!(code(p.tool(&claim, "worker_start", wrong)), "conflict");
    fs::create_dir(p.root.join("nested/.git")).unwrap();
    let wrong = edit(&p, json!({"cwd": "nested"}));
    assert!(p.tool(&claim, "worker_start", wrong).unwrap_err().message.contains("worktree add"));
    let right = edit(&p, json!({}));
    let row = p.tool(&claim, "worker_start", right).unwrap();
    p.ended(&row);
    p.store.take_in(&claim).unwrap();
    let asked = p.told().pop().unwrap();
    assert!(asked.body.contains("Read the Task again"));
    p.act(&claim, Op::Complete { request: asked.request_id.unwrap(), done: true, text: "左".into() });
    p.workers.resume_pending(&mut p.store).unwrap();
    let told = p.told().pop().unwrap();
    assert!(told.kind == EventKind::Failed && told.body.contains("Read Task 7"), "{}", told.body);
    p.store.take_in(&claim).unwrap();
    thread::sleep(Duration::from_millis(5));
    let mut input = edit(&p, json!({}));
    input["worker_id"] = row["worker_id"].clone();
    let next = p.tool(&claim, "worker_send", input).unwrap();
    assert_eq!(p.ended(&next).tasks, [7]);

    // 書く操作に承認が要る親は、read-only の担当だけを使える
    let mut limited = p.store.agent(&me).unwrap();
    limited.permissions = vec!["read".into(), "write:approval".into()];
    let allowed = |mode: &str| crate::tools::worker(&limited, "worker_start", &json!({"mode": mode})).unwrap().is_ok();
    assert!(allowed("read-only") && !allowed("edit") && !allowed("inspect") && !allowed("task"));
    assert!(crate::tools::worker(&limited, "worktree_add", &json!({"name": "x"})).unwrap().is_err());
}
