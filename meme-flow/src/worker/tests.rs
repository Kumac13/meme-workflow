//! 担当の規則と、プロセスの見届け。動かすのは sh だけで、claude / codex は起動しない。

use std::time::{Duration, Instant};

use rusqlite::Connection;
use tempfile::TempDir;

use super::*;
use crate::store::Event;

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
        fs::write(paths.config_file(), json!({"worker": {"max_parallel": 2}, "projects": [{"name": "demo", "root": root}]}).to_string()).unwrap();
        let mut store = Store::open(&paths).unwrap();
        let project = Config::load(&paths).projects.remove(0);
        let parent = store.create_parent(&Principal::Human, &project, "m", &root, &["read"]).unwrap();
        let db = Connection::open(paths.db()).unwrap();
        db.busy_timeout(Duration::from_secs(10)).unwrap();
        let exe = std::env::current_exe().unwrap().into();
        let program = [exe].into_iter().chain(["worker::tests::supervisor", "--exact", "--nocapture"].map(OsString::from)).collect();
        let probe = |p: &Provider| Probe { path: Some("/bin/sh".into()), version: String::new(), modes: p.modes(), resume: true };
        Place { _temp: temp, root, workers: Workers { paths, probe, program, patience: PATIENCE }, store, db, parent: parent.id }
    }

    fn caller(&self) -> Caller {
        agent(&self.parent)
    }

    /// 同じ Project の、もう1人の親。
    fn another_parent(&mut self) -> Caller {
        let project = Config::load(&self.workers.paths).projects.remove(0);
        agent(&self.store.create_parent(&Principal::Human, &project, "m", &self.root, &["read"]).unwrap().id)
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

    fn file(&self, name: &str) -> String {
        until(|| fs::read_to_string(self.root.join(name)).ok().filter(|t| t.ends_with('\n')))
    }
}

fn agent(id: &str) -> Caller {
    Caller { principal: Principal::Agent { id: id.into() }, owner: Some(Owner::Agent(id.into())), nested: false }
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
    let limit = Instant::now() + Duration::from_secs(20);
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
    assert_eq!(p.store.agent(row["worker_id"].as_str().unwrap()).unwrap().state, AgentState::Stopped);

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
    let script = "cat >seen; echo \"$MEME_FLOW_DISPATCH $MEME_FLOW_TOKEN\" >pass; while [ ! -e go ]; do sleep 0.05; done; echo '{\"id\":\"c1\",\"end\":true}'";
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

    // 親の返事は、いまの推論には入らない。次の worker send で入力になる
    let parent = Principal::Agent { id: p.parent.clone() };
    p.store.reply(&parent, Channel::Runtime, &told[1].id, "answer", "the left one").unwrap();
    fs::write(p.root.join("go"), "").unwrap();
    let done = p.wait(&row);
    assert_eq!((done["state"].as_str(), done["applies"].as_str()), (Some("waiting_input"), Some("next_input")));
    assert_eq!(p.result(&row)["question"], "which?");
    assert_eq!(code(say(&mut p.store, dispatch, token, false, "late")), "forbidden");
    let next = Order { worker_id: row["worker_id"].as_str().map(String::from), request_id: "next".into(), prompt: "go on".into(), ..Order::default() };
    let next = p.start(&next).unwrap();
    assert_eq!((next["worker_id"].clone(), id(&next) != id(&row)), (row["worker_id"].clone(), true));
    p.wait(&next);
    let seen = fs::read_to_string(p.root.join("seen")).unwrap();
    assert!(seen.contains("worktree でサーバーを起動しない") && seen.contains("the left one") && seen.ends_with("# 依頼\n\ngo on"), "{seen}");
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
            let workers = Workers { paths: paths.clone(), probe: p.workers.probe, program: vec![], patience: PATIENCE };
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
    p.workers.patience.starting = 0;
    p.workers.reconcile(&mut p.store).unwrap();
    assert_eq!(p.state(&d), (DispatchState::Interrupted, Some("runner_lost".into())));
    // 見届けるプロセスが遅れて動き出しても、起動しない
    run::supervise(&p.workers.paths, &d.id, &false.into()).unwrap();
    assert!(!p.root.join("ran").exists());
    assert_eq!(p.told().iter().map(|e| e.kind).collect::<Vec<_>>(), [EventKind::Failed]);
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
