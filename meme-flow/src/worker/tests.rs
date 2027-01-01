//! 担当の規則と、プロセスの見届け。動かすのは sh だけで、claude / codex は起動しない。

use std::time::{Duration, Instant};

use rusqlite::{Connection, params};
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
    context: String,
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
        db.execute("INSERT INTO contexts(id,project_id,title) VALUES('topic',?,'topic')", [&parent.project_id]).unwrap();
        let exe = std::env::current_exe().unwrap().into();
        let program = [exe].into_iter().chain(["worker::tests::supervisor", "--exact", "--nocapture"].map(OsString::from)).collect();
        let probe = |p: &Provider| Probe { path: Some("/bin/sh".into()), version: String::new(), modes: p.modes(), resume: true };
        Place { _temp: temp, root, workers: Workers { paths, probe, program }, store, db, parent: parent.id, context: "topic".into() }
    }

    fn caller(&self) -> Caller {
        Caller { principal: Principal::Agent { id: self.parent.clone() }, session: Some(self.parent.clone()), nested: false }
    }

    fn order(&self, key: &str, script: &str) -> Order {
        Order {
            context: self.context.clone(),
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
    assert_eq!((asked.body.as_str(), asked.request_id), ("work", told[0].request_id.clone()));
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
    let as_program = |session: Option<&str>| Caller { principal: Principal::Program, session: session.map(String::from), nested: false };
    for stranger in [as_program(None), as_program(Some("0123456789")), Caller { nested: true, ..p.caller() }] {
        assert_eq!(code(p.workers.stop(&mut p.store, &stranger, &id(&row))), "forbidden");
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
    let human = Caller { principal: Principal::Human, session: None, nested: false };
    p.workers.stop(&mut p.store, &human, &d.id).unwrap();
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
    let list = p.workers.list(&mut p.store, "topic").unwrap();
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
    let stranger = Caller { principal: Principal::Program, session: None, nested: false };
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
        (Order { context: "none".into(), ..base.clone() }, "not_found"),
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
            let workers = Workers { paths: paths.clone(), probe: p.workers.probe, program: vec![] };
            let (d, new) = workers.reserve(&mut Store::open(&paths).unwrap(), &caller, &order).unwrap();
            (d.id, new)
        };
        let threads: Vec<_> = (0..4).map(|_| s.spawn(start)).collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert!(ids.iter().all(|(id, _)| *id == ids[0].0));
    assert_eq!(ids.iter().filter(|(_, new)| *new).count(), 1);
}

#[test]
fn linked_edit_needs_a_fresh_readback_by_the_same_parent() {
    let mut p = Place::new();
    p.db.execute("UPDATE contexts SET task=7", []).unwrap();
    let record = |p: &Place, source: &str, change: Value| {
        let mut body = json!({"contextId": "topic", "id": 7, "phase": "start", "before": "open", "after": "next", "confirmed": true});
        change.as_object().unwrap().iter().for_each(|(k, v)| body[k] = v.clone());
        let id = new_id();
        let sql = "INSERT INTO entries(id,context_id,author,speaker,kind,body,source) VALUES(?,'topic','ai','parent','verification',?,?)";
        p.db.execute(sql, params![id, body.to_string(), source]).unwrap();
        id
    };
    let base = Order { mode: "edit".into(), ..p.order("t", "true") };
    let with = |number, entry: &str| Order { task_next: Some(number), task_report: Some(entry.into()), ..base.clone() };
    assert_eq!(code(p.reserve(&base)), "invalid");
    let stranger = record(&p, "another-parent", json!({}));
    assert_eq!(code(p.reserve(&with(7, &stranger))), "conflict"); // 別の親の記録
    let parent = p.parent.clone();
    for wrong in [json!({"id": 8}), json!({"confirmed": false}), json!({"contextId": "x"}), json!({"after": "open"})] {
        let entry = record(&p, &parent, wrong);
        assert_eq!(code(p.reserve(&with(7, &entry))), "invalid");
    }
    let old = record(&p, &parent, json!({}));
    let entry = record(&p, &parent, json!({}));
    assert_eq!(code(p.reserve(&with(8, &entry))), "conflict");
    assert_eq!(code(p.reserve(&with(7, &old))), "conflict"); // 最新ではない
    let (d, _) = p.reserve(&with(7, &entry)).unwrap();
    assert_eq!((d.task, p.reserve(&with(7, &entry)).unwrap().0.id), (Some(7), d.id.clone()));
    p.end(&d);
    let again = |entry: &str| Order { worker_id: Some(d.worker.id.clone()), request_id: "again".into(), ..with(7, entry) };
    assert!(p.reserve(&again(&entry)).unwrap_err().message.contains("again")); // 使い回し
    let fresh = record(&p, &parent, json!({}));
    let (next, _) = p.reserve(&again(&fresh)).unwrap();
    p.end(&next);
    record(&p, &parent, json!({"phase": "end", "after": "done"}));
    let after = record(&p, &parent, json!({}));
    assert!(p.reserve(&Order { request_id: "late".into(), ..again(&after) }).unwrap_err().message.contains("already ended"));
}

#[test]
fn caller_comes_from_the_environment() {
    let env = |pairs: &'static [(&str, &str)]| move |name: &str| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| v.to_string());
    let made = |explicit, pairs| Caller::new(Principal::Program, explicit, &env(pairs));
    let own = made(None, &[("CLAUDE_CODE_SESSION_ID", "abcdef12-0")]).unwrap();
    assert_eq!((own.session.as_deref(), own.nested), (Some("abcdef12-0"), false));
    assert!(made(None, &[(DISPATCH_ENV, "d")]).unwrap().nested);
    assert!(made(None, &[("CODEX_SESSION_ID", "abcdef12"), ("CODEX_THREAD_ID", "abcdef34")]).unwrap().nested);
    assert_eq!(code(made(Some("not an id"), &[])), "invalid");
    let agent = Principal::Agent { id: "me".into() };
    assert_eq!(code(Caller::new(agent.clone(), Some("abcdef12"), &env(&[]))), "forbidden");
    assert_eq!(Caller::new(agent, None, &env(&[("CLAUDE_CODE_SESSION_ID", "abcdef12")])).unwrap().session.as_deref(), Some("me"));
}
