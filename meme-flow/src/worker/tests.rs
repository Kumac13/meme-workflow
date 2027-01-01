//! 担当の規則と記録。製品の CLI も、見届けるプロセスも起動しない。
//!
//! 製品を動かして確かめる所(usable)と実際の起動(run::supervise)は通さない。起動の失敗は、存在しない実行ファイルを指定して確かめる。
//! 手前までの関数(plan、book、prepare など)を直接呼び、
//! 動いている担当は、試行の記録と、試験が持つロックで表す。終わりは、製品が返したはずの応答を渡して記録する。

use rusqlite::Connection;
use tempfile::TempDir;

use super::providers::Response;
use super::*;
use crate::store::{Call, Claim, Event, Op};

mod after_exit;
mod worktree;

const TOKEN: &str = "secret";

struct Place {
    _temp: TempDir,
    root: PathBuf,
    workers: Workers,
    store: Store,
    db: Connection,
    parent: String,
}

/// 動いているものとして記録した試行。lock を持っている間、見届けるプロセスがいるように見える。
struct Running {
    d: Dispatch,
    /// 担当に渡るはずの全文
    prompt: String,
    lock: File,
}

/// 製品を確かめる所を除いて、reserve と同じ。
fn reserve(workers: &Workers, store: &mut Store, caller: &Caller, order: &Order) -> Result<(Dispatch, bool)> {
    match workers.plan(store, caller, order)? {
        Planned::Before(d) => Ok((*d, false)),
        Planned::New(plan) => {
            workers.book(store, caller, order, &plan, false)?;
            workers.book(store, caller, order, &plan, true)
        }
    }
}

impl Place {
    fn new() -> Place {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let (root, paths) = (home.join("project"), Paths { state: home.join("state"), config: home.join("config") });
        fs::create_dir_all(root.join("nested")).unwrap();
        fs::create_dir_all(&paths.config).unwrap();
        // モデルは、プロセスの中の決まった応答だけを使う
        let models = json!({"m": {"kind": "scripted", "model": "m"}});
        let config = json!({"models": models, "worker": {"max_parallel": 2}, "projects": [{"name": "demo", "root": root}]});
        fs::write(paths.config_file(), config.to_string()).unwrap();
        let mut store = Store::open(&paths).unwrap();
        store.start_manager("m0", 1).unwrap();
        let project = Config::load(&paths).projects.remove(0);
        let parent = store.create_parent(&Principal::Human, &project, "m", &root, &["read", "write"]).unwrap();
        let db = Connection::open(paths.db()).unwrap();
        db.busy_timeout(Duration::from_secs(10)).unwrap();
        let workers = Workers { paths, program: "/none/meme-flow".into(), patience: PATIENCE, opened: |_| Ok(vec![]) };
        Place { _temp: temp, root, workers, store, db, parent: parent.id }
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

    fn order(&self, key: &str) -> Order {
        Order {
            cwd: self.root.to_string_lossy().into(),
            provider: Some("claude".into()),
            model: Some("opus".into()),
            mode: "read-only".into(),
            request_id: key.into(),
            prompt: "work".into(),
            ..Order::default()
        }
    }

    fn reserve(&mut self, order: &Order) -> Result<(Dispatch, bool)> {
        self.reserve_as(&self.caller(), order)
    }

    fn reserve_as(&mut self, caller: &Caller, order: &Order) -> Result<(Dispatch, bool)> {
        reserve(&self.workers, &mut self.store, caller, order)
    }

    /// 起動するはずだったコマンドと、渡すはずだった入力。
    fn prepare(&self, d: &Dispatch) -> Option<(Command, Vec<String>)> {
        let folder = self.workers.folder(&d.id);
        fs::create_dir_all(&folder).unwrap();
        run::prepare(&self.workers.paths, &self.store, d, providers::find(&d.worker.provider).unwrap(), &folder, TOKEN).unwrap()
    }

    /// 見届けるプロセスが引き受けて、製品を起動したことにする。
    fn run(&mut self, d: &Dispatch) -> Running {
        let folder = self.workers.folder(&d.id);
        fs::create_dir_all(&folder).unwrap();
        let lock = process::hold(&folder.join("lock"), Duration::ZERO).unwrap().unwrap();
        let d = run::take(&mut self.store, &d.id, TOKEN).unwrap().unwrap();
        let inputs = self.prepare(&d).unwrap().1;
        run::begin(&mut self.store, &d, &inputs, || Ok(())).unwrap();
        Running { d, prompt: fs::read_to_string(folder.join("prompt.txt")).unwrap(), lock }
    }

    /// 製品が response を返して終わったことにする。
    fn finish(&mut self, running: Running, response: Response) -> Dispatch {
        let (d, folder) = (&running.d, self.workers.folder(&running.d.id));
        let code = if response.error.is_some() { 3 } else { 0 };
        run::conclude(&mut self.store, d, &folder, &response, Some(code)).unwrap();
        self.store.dispatch(&d.id).unwrap() // ロックは、ここで外れる
    }

    /// 引き受ける前の試行も含めて、終わったことだけを記録する。
    fn end(&mut self, d: &Dispatch) {
        assert!(self.store.end_dispatch(&d.id, d.pid, &ending(d, &answer("ok"), Some(0))).unwrap());
    }

    fn wait(&mut self, d: &Dispatch) -> Value {
        let caller = self.caller();
        self.workers.wait(&mut self.store, &caller, std::slice::from_ref(&d.id), 0.0, false).unwrap()
    }

    fn result(&mut self, d: &Dispatch) -> Value {
        let caller = self.caller();
        self.workers.result(&mut self.store, &caller, &d.id).unwrap()
    }

    /// 親に届いた知らせ。
    fn told(&self) -> Vec<Event> {
        let events = self.store.events(&self.parent, 0).unwrap();
        events.into_iter().filter(|e| e.to_agent.as_ref() == Some(&self.parent)).collect()
    }

    fn told_kinds(&self) -> Vec<EventKind> {
        self.told().iter().map(|e| e.kind).collect()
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

    /// 親が worker start か worker send(worker_id があるとき)で頼む。予約までで、起動はしない。
    fn employ(&mut self, claim: &Claim, input: Value) -> Result<Dispatch> {
        let order = self.order_of(&claim.agent.id, &input);
        self.reserve_as(&agent(&claim.agent.id), &order).map(|(d, _)| d)
    }

    /// 親が CLI に渡す引数。for を省けば、開いている依頼のためのものにする。
    fn order_of(&self, parent: &str, input: &Value) -> Order {
        let text = |key: &str| input[key].as_str().map(String::from);
        let numbers = |key: &str| input[key].as_array().into_iter().flatten().filter_map(Value::as_i64).collect::<Vec<_>>();
        // 取り込んだ依頼のうち、古いもの。終わったものには結ばない
        let open = || self.store.requests(parent).unwrap().into_iter().find(|r| matches!(r.state, RequestState::Working | RequestState::WaitingReply)).map(|r| r.id);
        Order {
            cwd: self.root.join(text("cwd").unwrap_or_default()).to_string_lossy().trim_end_matches('/').into(),
            provider: text("provider"),
            model: text("model"),
            mode: text("mode").unwrap_or("read-only".into()),
            request_id: new_id(),
            prompt: text("prompt").unwrap(),
            for_id: text("for").or_else(open),
            tasks: numbers("tasks"),
            task_next: numbers("task_next"),
            task_report: input["task_report"].as_array().into_iter().flatten().map(Value::to_string).collect(),
            worker_id: text("worker_id"),
            worktree: text("worktree"),
            ..Order::default()
        }
    }

    /// 届いたものがある担当の、続きを予約する。起動を除いて、resume_pending と同じ。
    fn go_on(&mut self) -> Vec<Dispatch> {
        let mut begun = vec![];
        for pending in self.store.pending_workers().unwrap() {
            let (caller, order) = continuation(&self.store, &pending).unwrap();
            match self.reserve_as(&caller, &order) {
                Ok((d, true)) => begun.push(d),
                Ok((_, false)) => {}
                Err(e) => not_continued(&mut self.store, &pending, &e).unwrap(),
            }
        }
        begun
    }

    fn request_state(&self, agent: &str, request: &str) -> RequestState {
        self.store.requests(agent).unwrap().into_iter().find(|r| r.id == request).unwrap().state
    }

    fn agent_state(&self, d: &Dispatch) -> AgentState {
        self.store.agent(&d.worker.id).unwrap().state
    }
}

fn answer(text: &str) -> Response {
    Response { conversation: Some("c1".into()), text: Some(text.into()), error: None, complete: true }
}

fn broken(error: &str) -> Response {
    Response { error: Some(error.into()), text: None, ..answer("") }
}

const WHICH: &str = r#"{"question":"which?"}"#;

fn agent(id: &str) -> Caller {
    Caller { principal: Principal::Agent { id: id.into() }, owner: Some(Owner::Agent(id.into())), nested: false }
}

/// 親が担当を始める入力。
fn work() -> Value {
    json!({"prompt": "work", "provider": "claude", "model": "opus"})
}

/// meme-flow の外の会話。None なら、どの会話か分からない。
fn program(session: Option<&str>) -> Caller {
    Caller { principal: Principal::Program, owner: session.map(|id| Owner::Session(id.into())), nested: false }
}

fn human() -> Caller {
    Caller { principal: Principal::Human, owner: None, nested: false }
}

fn code<T>(result: Result<T>) -> &'static str {
    result.err().map_or("ok", |e| e.code)
}

/// 結果は残り、親への知らせになり、同じキーでは二度と始まらない。
#[test]
fn result_is_kept_and_started_once() {
    let mut p = Place::new();
    let order = p.order("one");
    let (d, new) = p.reserve(&order).unwrap();
    let row = started(&d);
    assert_eq!((new, row["state"].as_str(), row["applies"].as_str()), (true, Some("starting"), Some("next_input")));
    assert_eq!(p.wait(&d)["timed_out"], true);
    let running = p.run(&d);
    // 基盤が付けるのは担当としての約束だけ。仕事の進め方は、親が依頼に書く
    assert!(running.prompt.ends_with("# 依頼\n\nwork") && ["別の担当は作らない", "question", "result", "ファイルは変更しない"].iter().all(|w| running.prompt.contains(w)), "{}", running.prompt);
    assert!(["テスト", "commit", "マージ", "サーバー", "simctl"].iter().all(|w| !running.prompt.contains(w)), "{}", running.prompt);
    assert!(run::take(&mut p.store, &d.id, TOKEN).unwrap().is_none()); // 引き受けるのは1回だけ
    p.finish(running, answer("done"));
    let done = p.wait(&d);
    assert_eq!((done["state"].as_str(), done["timed_out"].as_bool()), (Some("succeeded"), Some(false)));
    let (again, new) = p.reserve(&order).unwrap();
    assert!(again.id == d.id && !new);
    assert_eq!(code(p.reserve(&Order { prompt: "other".into(), ..order })), "conflict");
    assert!(run::take(&mut p.store, &d.id, TOKEN).unwrap().is_none()); // 終わった試行も引き受けない

    // 受領と、知らせの処理は別
    let result = p.result(&d);
    assert_eq!((result["result"].as_str(), result["exit_code"].as_i64()), (Some("done"), Some(0)));
    assert!(result["received_at"].is_string() && result["handled_at"].is_null());
    let told = p.told();
    assert_eq!((told.len(), told[0].kind, told[0].from_agent.as_ref()), (1, EventKind::Completed, Some(&d.worker.id)));
    let asked = p.store.event(told[0].reply_to.as_ref().unwrap()).unwrap();
    assert_eq!((asked.body.as_str(), told[0].request_id.as_ref()), ("work", None)); // 親のどの依頼のためかは、渡さなければ空
    assert_eq!(p.store.agent(&p.parent).unwrap().state, AgentState::Runnable);
    p.db.execute("UPDATE deliveries SET handled_at=5 WHERE event_id=?", [&told[0].id]).unwrap();
    assert_eq!(p.result(&d)["handled_at"], 5);
    // 依頼や出力は消し、結果だけを残す
    let folder = p.workers.folder(&d.id);
    assert!(!folder.join("prompt.txt").exists() && !folder.join("output.jsonl").exists() && folder.join("result.json").exists());
}

/// 起動するはずのコマンドの中身。値を見るだけで、起動しない。
#[cfg(target_os = "macos")]
#[test]
fn inspect_launch_wraps_the_command_prefix_at_the_checkout() {
    let mut p = Place::new();
    fs::create_dir(p.root.join(".git")).unwrap();
    let nested = p.root.join("nested");
    p.configure(json!({"command_prefix": {"claude": ["/usr/bin/env", "--"]}}));
    let (d, _) = p.reserve(&Order { mode: "inspect".into(), cwd: nested.to_string_lossy().into(), ..p.order("inspect") }).unwrap();
    let (command, _) = p.prepare(&d).unwrap();
    let args: Vec<_> = command.get_args().collect();
    assert_eq!(command.get_program(), "/usr/bin/sandbox-exec");
    assert_eq!(command.get_current_dir(), Some(nested.as_path()));
    assert!(args.iter().any(|arg| arg.to_str().is_some_and(|arg| arg.ends_with(p.root.to_str().unwrap()))));
    assert!(args.windows(3).any(|args| args == ["/usr/bin/env", "--", "claude"]));
    assert!(args.windows(2).any(|args| args == ["--permission-mode", "auto"]));
}

/// 起動するはずのコマンドの中身。値を見るだけで、起動しない。
#[test]
fn commands_carry_only_what_the_worker_needs() {
    let mut p = Place::new();
    let nested = p.root.join("nested");
    let (d, _) = p.reserve(&Order { cwd: nested.to_string_lossy().into(), ..p.order("one") }).unwrap();
    let env = |command: &Command, name: &str| command.get_envs().find(|(k, _)| *k == name).map(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()));
    let args = |command: &Command| command.get_args().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>();

    let (command, inputs) = p.prepare(&d).unwrap();
    assert_eq!((command.get_program().to_str(), command.get_current_dir(), inputs.len()), (Some("claude"), Some(nested.as_path()), 0));
    assert!(!args(&command).iter().any(|a| a.contains("work") || a.contains(TOKEN))); // 依頼と資格は引数に出さない
    assert_eq!((env(&command, DISPATCH_ENV), env(&command, TOKEN_ENV)), (Some(Some(d.id.clone())), Some(Some(TOKEN.into()))));
    // 挙げたものだけを渡す。cargo がこの試験に渡した変数は、担当には渡らない
    assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some() && env(&command, "CARGO_MANIFEST_DIR").is_none() && env(&command, "PATH").is_some());
    assert!(format!("{command:?}").contains("env -i"), "{command:?}");

    let watcher = p.workers.supervisor(&d).unwrap();
    assert_eq!((watcher.get_program().to_str(), args(&watcher)), (Some("/none/meme-flow"), vec!["worker".into(), "supervise".into(), d.id.clone()]));
    assert_eq!(env(&watcher, "MEME_FLOW_STATE_DIR").flatten(), Some(p.workers.paths.state.to_string_lossy().into()));

    // 前に付けるコマンドは、実行できるファイルかだけを確かめる
    p.configure(json!({"command_prefix": {"claude": ["/usr/bin/env", "--"]}}));
    let (command, _) = p.prepare(&d).unwrap();
    assert_eq!((command.get_program().to_str(), &args(&command)[..2]), (Some("/usr/bin/env"), &["--".to_string(), "claude".into()][..]));
    for (prefix, expected) in [
        (json!({"claude": ["/none/wrapper"]}), "unavailable"),
        (json!({"claude": "x"}), "invalid"),
        (json!({"claude": [""]}), "invalid"),
        (json!(["x"]), "invalid"),
        (json!({"codex": ["/none"]}), "ok"),
    ] {
        p.configure(json!({"command_prefix": prefix}));
        assert_eq!(code(p.reserve(&p.order("refused"))), expected, "{prefix}");
    }
}

/// 頼んだ後に作業フォルダが無くなるか、別の場所を指すようになったら、起動するコマンドを作らない。
#[test]
fn moved_directory_is_not_used() {
    let mut p = Place::new();
    let (nested, moved) = (p.root.join("nested"), p.root.join("moved"));
    let (d, _) = p.reserve(&Order { cwd: nested.to_string_lossy().into(), ..p.order("one") }).unwrap();
    assert!(p.prepare(&d).is_some());
    fs::rename(&nested, &moved).unwrap();
    assert!(p.prepare(&d).is_none());
    std::os::unix::fs::symlink(&moved, &nested).unwrap();
    assert!(p.prepare(&d).is_none());
}

/// 見届けるプロセスが消えた後の試行。子がまだ動いていれば決めつけず、消えれば、残された出力から終わりを拾う。
/// 子として置くのは、製品と関係の無い sleep。
#[test]
fn end_is_read_from_what_a_lost_supervisor_left() {
    let mut p = Place::new();
    let line = r#"{"type":"result","subtype":"success","session_id":"c1","result":"done"}"#;
    for (key, output, state) in [("whole", line, "succeeded"), ("cut", "", "interrupted")] {
        let (d, _) = p.reserve(&Order { mode: "edit".into(), ..p.order(key) }).unwrap();
        let (running, folder) = (p.run(&d), p.workers.folder(&d.id));
        drop(running.lock);
        let mut child = process::spawn(Command::new("sleep").arg("60"), &folder.join("child")).unwrap();
        assert_eq!(p.result(&d)["state"], "unknown");
        // 失敗とは扱わず、場所の予約も残す
        let another = Order { mode: "edit".into(), ..p.order("another") };
        assert_eq!(code(p.reserve(&another)), "conflict");
        let caller = p.caller();
        assert_eq!(code(p.workers.stop(&mut p.store, &caller, &d.id)), "unknown");
        if state == "succeeded" {
            say(&mut p.store, &d.id, TOKEN, false, "said while unwatched").unwrap();
        }
        fs::write(folder.join("output.jsonl"), output).unwrap(); // 最後の行は、改行で終わらないことがある
        child.kill().unwrap();
        child.wait().unwrap();
        let done = p.result(&d);
        assert_eq!((done["state"].as_str(), done["error"].as_str()), (Some(state), (state == "interrupted").then_some("runner_lost")), "{done}");
        assert!(!folder.join("output.jsonl").exists());
    }
    assert_eq!(p.told_kinds(), [EventKind::Progress, EventKind::Completed, EventKind::Failed]);
}

#[test]
fn only_the_owner_stops_and_the_end_is_recorded_apart() {
    let mut p = Place::new();
    let (d, _) = p.reserve(&p.order("long")).unwrap();
    let running = p.run(&d);
    // 管理プロセスの起動が担当の状態を書き換えても、動いているとおりに戻す
    p.store.start_manager("m", 1).unwrap();
    p.result(&d);
    assert_eq!(p.agent_state(&d), AgentState::Running);
    // 同じ ID を名乗る外の会話も、別の親も、この親ではない
    let claimed = program(Some(&p.parent));
    for stranger in [program(None), claimed, p.another_parent(), Caller { nested: true, ..p.caller() }, Caller { nested: true, ..human() }] {
        assert_eq!(code(p.workers.stop(&mut p.store, &stranger, &d.id)), "forbidden", "{stranger:?}");
    }
    let caller = p.caller();
    let asked = p.workers.stop(&mut p.store, &caller, &d.id).unwrap();
    assert_eq!(asked["state"], "stopping");
    assert!(asked["stop_requested_at"].is_string() && asked["ended_at"].is_null());
    let done = p.finish(running, Response::default());
    assert!(done.state == DispatchState::Cancelled && done.ended_at.is_some());
    assert_eq!(p.agent_state(&d), AgentState::Idle); // 親が止めただけなら、続きを頼める

    // 始まる前に止めたものは、引き受けない
    let (d, _) = p.reserve(&p.order("early")).unwrap();
    p.workers.stop(&mut p.store, &human(), &d.id).unwrap();
    assert!(run::take(&mut p.store, &d.id, TOKEN).unwrap().is_none());
    assert_eq!(p.state(&d).0, DispatchState::Cancelled);
}

#[test]
fn reports_and_questions_reach_the_parent_with_their_origin() {
    let mut p = Place::new();
    let parent = p.parent.clone();
    let (_, mine) = p.ask(&parent, "仕事");
    let (d, _) = p.reserve(&Order { mode: "inspect".into(), for_id: Some(mine.clone()), ..p.order("ask") }).unwrap();
    let running = p.run(&d);
    let other = p.reserve(&p.order("other")).unwrap().0.id;
    for (to, token) in [(d.id.as_str(), "wrong"), (&d.id, ""), (&other, TOKEN), ("none", TOKEN)] {
        assert_eq!(code(say(&mut p.store, to, token, false, "x")), "forbidden");
    }
    for _ in 0..2 {
        say(&mut p.store, &d.id, TOKEN, false, "half").unwrap();
    }
    assert_eq!(say(&mut p.store, &d.id, TOKEN, true, "which?").unwrap(), json!({"dispatch_id": d.id, "recorded": true}));
    let told = p.told();
    assert_eq!(p.told_kinds(), [EventKind::Request, EventKind::Progress, EventKind::Question]);
    assert!(told[2].body.ends_with("which?") && told[2].reply_to.is_some());

    // 親の返事は、いまの推論には入らない。終わった後、同じ担当の続きの入力になる
    let theirs = told[2].request_id.clone().unwrap();
    let claim = p.begin(&parent);
    p.act(&claim, Op::Complete { request: theirs.clone(), done: true, text: "the left one".into() });
    assert_eq!((p.request_state(&parent, &theirs), p.agent_state(&d)), (RequestState::Done, AgentState::Running));
    p.finish(running, answer("ok"));
    let done = p.wait(&d);
    assert_eq!((done["state"].as_str(), done["applies"].as_str()), (Some("waiting_input"), Some("next_input")));
    assert_eq!(p.result(&d)["question"], "which?");
    assert_eq!(code(say(&mut p.store, &d.id, TOKEN, false, "late")), "forbidden");
    let next = p.go_on().remove(0);
    assert!(p.go_on().is_empty() && next.id != d.id && next.worker.id == d.worker.id);
    assert_eq!(next.for_request.as_ref(), Some(&mine));
    let running = p.run(&next);
    assert!(running.prompt.contains("the left one") && running.prompt.ends_with(text::GO_ON), "{}", running.prompt);
    assert_eq!(p.finish(running, answer("done")).state, DispatchState::Succeeded);
    assert_eq!(p.told().last().unwrap().kind, EventKind::Completed);
    // 前の試行も、そのまま読める
    assert_eq!(p.result(&d)["question"], "which?");
    let caller = p.caller();
    let list = p.workers.list(&mut p.store, &caller, None, None).unwrap();
    let worker = list["workers"].as_array().unwrap().iter().find(|w| w["id"] == json!(d.worker.id)).unwrap();
    assert_eq!((&worker["dispatch_id"], worker["attempts"].as_array().unwrap().len()), (&json!(next.id), 2));
}

#[test]
fn wait_returns_the_first_end_or_news_for_the_parent() {
    let mut p = Place::new();
    let (a, _) = p.reserve(&p.order("a")).unwrap();
    let (b, _) = p.reserve(&p.order("b")).unwrap();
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
    let base = p.order("r");
    let model = |m: &str| Order { model: Some(m.into()), ..base.clone() };
    for (order, expected) in [
        (model("claude-fable-5"), "invalid"),
        (model("gpt-Astra"), "invalid"),
        (model("-x"), "invalid"),
        (Order { cwd: "/".into(), ..base.clone() }, "invalid"),
        (Order { tasks: vec![0], ..base.clone() }, "invalid"),
        (Order { worker_id: Some("none".into()), ..base.clone() }, "not_found"),
        (Order { request_id: " ".into(), ..base.clone() }, "invalid"),
        (Order { provider: Some("other".into()), ..base.clone() }, "invalid"),
        (Order { provider: Some("codex".into()), model: None, mode: "inspect".into(), ..base.clone() }, "unsupported"),
    ] {
        assert_eq!(code(p.reserve(&order)), expected, "{order:?}");
    }
    let nested = Caller { nested: true, ..p.caller() };
    assert_eq!(code(p.reserve_as(&nested, &base)), "forbidden");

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
    let (order, caller, workers) = (p.order("same"), p.caller(), &p.workers);
    let ids: Vec<(String, bool)> = thread::scope(|s| {
        let start = || {
            let (d, new) = reserve(workers, &mut Store::open(&workers.paths).unwrap(), &caller, &order).unwrap();
            (d.id, new)
        };
        let threads: Vec<_> = (0..4).map(|_| s.spawn(start)).collect();
        threads.into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert!(ids.iter().all(|(id, _)| *id == ids[0].0));
    assert_eq!(ids.iter().filter(|(_, new)| *new).count(), 1);
}

/// Task を確かめた結果。offset は、いまからずらす時間。
fn reading(p: &Place, offset: &str, change: Value) -> String {
    let now: String = p.db.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now',?)", [offset], |r| r.get(0)).unwrap();
    let mut body = json!({"id": 7, "phase": "start", "before": "open", "after": "next", "confirmed": true, "read_at": now});
    change.as_object().unwrap().iter().for_each(|(k, v)| body[k] = v.clone());
    body.to_string()
}

fn start_ticket(p: &mut Place, caller: &Caller, offset: &str) -> Value {
    let result = task_start(&mut p.store, caller, 7, None, None).unwrap();
    // 過去の照合を作る試験では、発行時刻も同じだけ戻す。
    if offset != "+0 seconds" {
        p.db.execute(
            "UPDATE task_start_tickets SET issued_at=issued_at+1000*CAST(? AS INTEGER) WHERE ticket=?",
            [offset, result["ticket"].as_str().unwrap()],
        ).unwrap();
    }
    result["ticket"].clone()
}

/// 同じ親・同じ Task の間は、1回の照合を使い回せる。別の Task、別の親、完了後の照合は使えない。
#[test]
fn linked_edit_needs_one_check_by_its_parent() {
    let mut p = Place::new();
    let (event, _) = p.ask(&p.parent.clone(), "仕事");
    let base = Order { mode: "edit".into(), for_id: Some(event), ..p.order("t") };
    let with = |number, report: &str| Order { task_next: vec![number], task_report: vec![report.into()], ..base.clone() };
    let parent = p.caller();
    let ticket = start_ticket(&mut p, &parent, "+0 seconds");
    assert_eq!(code(p.reserve(&Order { tasks: vec![7], ..base.clone() })), "invalid"); // 照合が無い
    assert_eq!(code(p.reserve(&with(7, &reading(&p, "+0 seconds", json!({}))))), "invalid");
    for mut wrong in [json!({"confirmed": false}), json!({"after": "done"}), json!({"phase": "end"}), json!({"before": "done"}), json!({"read_at": "now"})] {
        wrong["ticket"] = ticket.clone();
        let report = reading(&p, "+0 seconds", wrong.clone());
        assert_eq!(code(p.reserve(&with(7, &report))), "invalid", "{wrong}");
    }
    let ahead = reading(&p, "+30 seconds", json!({"ticket": ticket}));
    assert!(p.reserve(&with(7, &ahead)).unwrap_err().message.contains("in the future"));
    let early = reading(&p, "-1 hours", json!({"ticket": ticket}));
    assert!(p.reserve(&with(7, &early)).unwrap_err().message.contains("not from this session")); // この親が始まる前
    thread::sleep(Duration::from_millis(5));
    let report = reading(&p, "+0 seconds", json!({"issuer": "human", "version": 3, "ticket": ticket}));
    assert_eq!(code(p.reserve(&with(8, &report))), "conflict"); // 番号が違う
    let other_task = reading(&p, "+0 seconds", json!({"id": 8, "ticket": ticket}));
    assert_eq!(code(p.reserve(&with(8, &other_task))), "conflict"); // ticket は別の Task に使えない
    assert_eq!(code(p.reserve(&Order { mode: "read-only".into(), ..with(7, &report) })), "conflict");
    assert_eq!(code(p.reserve(&Order { task_next: vec![], ..with(7, &report) })), "conflict");
    assert_eq!(code(p.reserve(&Order { tasks: vec![9], ..with(7, &report) })), "invalid"); // 9 の照合が無い
    assert_eq!(code(p.reserve_as(&program(None), &Order { for_id: None, ..with(7, &report) })), "forbidden"); // 誰が読んだか分からない
    let left: i64 = p.db.query_row("SELECT (SELECT count(*) FROM dispatches)+(SELECT count(*) FROM dispatch_tasks)", [], |r| r.get(0)).unwrap();
    assert_eq!(left, 0); // 断ったものは、何も残さない

    let other = p.another_parent();
    let new = other.owner.as_ref().unwrap().id().to_string();
    let (theirs, _) = p.ask(&new, "別の仕事");
    let used = Order { request_id: "theirs".into(), for_id: Some(theirs), ..with(7, &report) };
    assert_eq!(code(p.reserve_as(&other, &used)), "conflict"); // 持ち主が一度も使っていない段階でも渡せない
    let (d, _) = p.reserve(&with(7, &report)).unwrap();
    assert_eq!((d.tasks.clone(), p.reserve(&with(7, &report)).unwrap().0.id), (vec![7], d.id.clone()));
    p.end(&d);

    // 続きでは、渡さなくても、同じものを渡してもよい。別の依頼の、新しい担当にも使える
    let again = |key: &str| Order { worker_id: Some(d.worker.id.clone()), request_id: key.into(), ..base.clone() };
    let (later, _) = p.ask(&p.parent.clone(), "次の仕事");
    for order in [again("bare"), Order { request_id: "same".into(), worker_id: again("").worker_id, ..with(7, &report) }, Order { request_id: "new".into(), for_id: Some(later), ..with(7, &report) }] {
        let (next, _) = p.reserve(&order).unwrap();
        assert_eq!(next.tasks, [7]);
        p.end(&next);
    }
    // 誰が照合したかは、本文の名乗りではなく接続元。使い回しても、元の記録のまま
    let kept: (i64, i64, String, String, String) = p
        .db
        .query_row("SELECT count(*),count(DISTINCT used_at),max(issuer),max(state_before),max(version) FROM dispatch_tasks", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
        .unwrap();
    assert_eq!(kept, (4, 1, format!("agent:{}", p.parent), "open".into(), "3".into()));

    // 別の親には使えない。受け持ちを引き継いだ親も、自分で読む
    assert_eq!(code(p.reserve_as(&other, &used)), "conflict");
    thread::sleep(Duration::from_millis(5));
    let ticket = start_ticket(&mut p, &other, "+0 seconds");
    let unused = reading(&p, "+0 seconds", json!({"ticket": ticket}));
    thread::sleep(Duration::from_millis(5));
    p.store.transfer(&Principal::Human, &p.parent.clone(), &new).unwrap();
    let taken = |report: &str| Order { for_id: None, task_next: vec![7], task_report: vec![report.into()], ..again("taken") };
    assert_eq!(code(p.reserve_as(&other, &Order { for_id: None, ..again("taken") })), "invalid");
    assert!(p.reserve_as(&other, &taken(&unused)).unwrap_err().message.contains("not from this session"));
    thread::sleep(Duration::from_millis(5));
    let ticket = start_ticket(&mut p, &other, "+0 seconds");
    let own = reading(&p, "+0 seconds", json!({"ticket": ticket}));
    assert!(p.reserve_as(&other, &taken(&own)).unwrap().1);
}

#[test]
fn linked_edit_rejects_readings_at_or_before_task_completion() {
    let mut p = Place::new();
    let owner = program(Some("abcdef12"));
    let peer = program(Some("abcdef34"));
    let base = Order { mode: "edit".into(), ..p.order("base") };
    let start = |key: &str, report: String| Order {
        request_id: key.into(), task_next: vec![7], task_report: vec![report], ..base.clone()
    };
    let ticket = start_ticket(&mut p, &owner, "-10 seconds");
    let old = reading(&p, "-4 seconds", json!({"version": 1, "ticket": ticket}));
    let ticket = start_ticket(&mut p, &owner, "-10 seconds");
    let unused = reading(&p, "-3 seconds", json!({"ticket": ticket}));
    let observed = reading(&p, "-2 seconds", json!({"phase": "finish", "before": "next", "after": "done"}));
    let observed: Value = serde_json::from_str(&observed).unwrap();
    let ticket = start_ticket(&mut p, &owner, "-10 seconds");
    let same_time = reading(&p, "+0 seconds", json!({"read_at": observed["read_at"], "ticket": ticket}));
    let first = start("first", old.clone());
    assert_eq!(code(p.reserve_as(&peer, &start("peer-first", old.clone()))), "conflict");
    let (d, _) = p.reserve_as(&owner, &first).unwrap();
    p.end(&d);
    let follow = |key: &str| Order { worker_id: Some(d.worker.id.clone()), request_id: key.into(), ..base.clone() };
    assert_eq!(code(p.reserve_as(&peer, &start("peer", old.clone()))), "conflict");
    let shared = Order { tasks: vec![7], request_id: "shared".into(), ..base.clone() };
    assert_eq!(code(p.reserve_as(&peer, &shared)), "invalid");
    let (second, _) = p.reserve_as(&owner, &shared).unwrap();
    p.end(&second);

    let report = observed.to_string();
    let mut nested = owner.clone();
    nested.nested = true;
    for rejected in [&nested, &program(None)] {
        assert_eq!(code(task_finished(&mut p.store, rejected, &report)), "forbidden");
    }
    for (field, value) in [("confirmed", json!(false)), ("phase", json!("start")), ("after", json!("next")), ("id", json!(0))] {
        let mut wrong = observed.clone();
        wrong[field] = value;
        assert_eq!(code(task_finished(&mut p.store, &owner, &wrong.to_string())), "invalid");
    }
    let (continued, _) = p.reserve_as(&owner, &follow("before-done")).unwrap();
    p.end(&continued);

    // 完了を見た別の親から記録し、DB を開き直して、以前の照合が失効したことを確かめる。
    let parent = p.parent.clone();
    p.ask(&parent, "完了の確認");
    let claim = p.begin(&parent);
    let call = p.plan(&claim, "worker_task_finished", json!({"task_report": observed}));
    assert_eq!(p.workers.call(&mut p.store, &claim, &call).unwrap(), json!({"task": 7, "recorded": true}));
    p.store = Store::open(&p.workers.paths).unwrap();
    for order in [follow("send"), start("replay", old), start("unused", unused), start("same-time", same_time)] {
        let error = p.reserve_as(&owner, &order).unwrap_err();
        assert_eq!(error.code, "conflict", "{}", order.request_id);
        assert!(error.message.contains("confirmed done"));
    }
    // 同じ依頼キーの再送は、過去の試行を返すだけ。
    let (previous, new) = p.reserve_as(&owner, &first).unwrap();
    assert_eq!((previous.id, new), (d.id.clone(), false));
    // 既に開き直された Task なら、新しい照合から再開できる。完了記録の再送は同じ観測を残す。
    let ticket = start_ticket(&mut p, &owner, "+0 seconds");
    let fresh = reading(&p, "+0 seconds", json!({"version": 2, "ticket": ticket}));
    assert_eq!(code(task_finished(&mut p.store, &owner, &report)), "ok");
    let (reopened, _) = p.reserve_as(&owner, &start("fresh", fresh)).unwrap();
    p.end(&reopened);
    assert!(p.reserve_as(&owner, &follow("after-reopen")).unwrap().1);
}

#[test]
fn linked_edit_uses_the_managed_parents_current_conversation() {
    use crate::external::{Provider, Seen, Status, command::Start, tmux::Place as Pane};
    use crate::store::external::Reserve;

    let mut p = Place::new();
    let owner = agent("product");
    let project = Config::load(&p.workers.paths).projects.remove(0);
    let launch = Start { agent: "product".into(), run: new_id(), cwd: p.root.clone(), provider: Provider::Codex,
        conversation: None, resume: false, model: String::new(), prompt: None };
    p.store.reserve_external(&Principal::Human, &Reserve { project: &project, start: &launch, before: None, last: false }).unwrap();
    p.store.launched("product", &launch.run, &Pane { socket: "unused".into(), pane: "%1".into() }, Some(20), "then").unwrap();
    let claim = p.store.external_claim("product", &launch.run).unwrap();
    let ticket = task_start(&mut p.store, &owner, 7, Some(&claim), Some("first")).unwrap()["ticket"].clone();
    let before = p.store.external("product").unwrap().unwrap();
    assert_eq!(before.conversation.as_deref(), Some("first"));
    let report = reading(&p, "+0 seconds", json!({"ticket": ticket}));
    let old = Order { mode: "edit".into(), task_next: vec![7], task_report: vec![report],
        task_conversation: Some("first".into()), ..p.order("first") };
    let (reserved, _) = p.reserve_as(&owner, &old).unwrap();
    p.store.observed("product", &before, &Seen { status: Status::Idle, conversation: Some("second".into()), exit: None, place: None }).unwrap();
    let wrong = Order { request_id: "other".into(), task_conversation: Some("second".into()), ..old.clone() };
    assert_eq!(code(p.reserve_as(&owner, &wrong)), "conflict");
    assert!(p.store.begin_dispatch_launch(&reserved.id).unwrap());
    assert!(run::take(&mut p.store, &reserved.id, TOKEN).unwrap().is_none());
    assert_eq!(p.state(&reserved).1.as_deref(), Some("task_evidence_expired"));
    let ticket = task_start(&mut p.store, &owner, 7, Some(&claim), Some("second")).unwrap()["ticket"].clone();
    let fresh = Order { task_report: vec![reading(&p, "+0 seconds", json!({"ticket": ticket}))], ..wrong };
    assert!(p.reserve_as(&owner, &fresh).unwrap().1);
}

#[test]
fn linked_edit_requires_a_new_reading_after_upgrading_legacy_evidence() {
    let mut p = Place::new();
    let owner = program(Some("abcdef12"));
    let ticket = start_ticket(&mut p, &owner, "+0 seconds");
    let order = Order { mode: "edit".into(), task_next: vec![7],
        task_report: vec![reading(&p, "+0 seconds", json!({"ticket": ticket}))], ..p.order("old") };
    let (old, _) = p.reserve_as(&owner, &order).unwrap();
    p.db.execute("DROP TABLE task_start_tickets", []).unwrap();
    p.store = Store::open(&p.workers.paths).unwrap();
    assert_eq!(p.store.dispatch(&old.id).unwrap().tasks, vec![7]);
    assert_eq!(code(p.reserve_as(&owner, &Order { request_id: "replay".into(), ..order.clone() })), "conflict");
    assert!(p.store.begin_dispatch_launch(&old.id).unwrap());
    assert!(run::take(&mut p.store, &old.id, TOKEN).unwrap().is_none());
    let ticket = start_ticket(&mut p, &owner, "+0 seconds");
    let fresh = Order { request_id: "fresh".into(), task_report: vec![reading(&p, "+0 seconds", json!({"ticket": ticket}))], ..order };
    assert!(p.reserve_as(&owner, &fresh).unwrap().1);
}

#[test]
fn task_completion_is_recovered_from_started_native_call() {
    let mut p = Place::new();
    let parent = p.parent.clone();
    p.ask(&parent, "完了を記録");
    let claim = p.begin(&parent);
    let report: Value = serde_json::from_str(&reading(&p, "+0 seconds", json!({"phase": "finish", "after": "done"}))).unwrap();
    let call = p.plan(&claim, "worker_task_finished", json!({"task_report": report}));
    assert!(p.store.begin_call(&claim, &call, "", "").unwrap());
    let count = || p.db.query_row("SELECT count(*) FROM task_completions", [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(count(), 0);
    let cut = p.store.start_manager("m1", 1).unwrap();
    assert_eq!(cut.len(), 1);
    let recovered = p.workers.settle(&mut p.store, &cut[0].0).unwrap().unwrap();
    assert_eq!(serde_json::from_str::<Value>(&recovered).unwrap(), json!({"task": 7, "recorded": true}));
    p.store.end_call(&call, Ok(&recovered)).unwrap();
    assert_eq!(count(), 1);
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

/// 環境変数が無くても、担当を見届けるプロセスの下から呼ばれれば、担当の中。ここでは、試験を起動した側をそのプロセスとして記録する。
#[test]
fn caller_under_a_supervisor_is_nested() {
    let mut p = Place::new();
    let nested = |p: &Place| Caller::from_env(&p.store, Principal::Human, None).unwrap().nested;
    let (d, _) = p.reserve(&p.order("one")).unwrap();
    assert!(!nested(&p));
    p.store.claim_dispatch(&d.id, std::os::unix::process::parent_id(), "").unwrap().unwrap();
    assert!(nested(&p));
}

/// 空きがあるかを試すだけなら、何も残らない。空いていなければ、製品を確かめる前に分かる。
#[test]
fn trying_for_room_leaves_nothing() {
    let mut p = Place::new();
    let count = |p: &Place| -> i64 {
        p.db.query_row("SELECT (SELECT count(*) FROM dispatches)+(SELECT count(*) FROM workers)+(SELECT count(*) FROM agents)+(SELECT count(*) FROM events)", [], |r| r.get(0)).unwrap()
    };
    let (before, caller, order) = (count(&p), p.caller(), p.order("try"));
    let Planned::New(plan) = p.workers.plan(&mut p.store, &caller, &order).unwrap() else { panic!("already planned") };
    assert!(p.workers.book(&mut p.store, &caller, &order, &plan, false).unwrap().1);
    assert_eq!(count(&p), before);
    for key in ["a", "b"] {
        p.reserve(&p.order(key)).unwrap();
    }
    assert_eq!(code(p.workers.book(&mut p.store, &caller, &order, &plan, false)), "busy");
}

/// 書く操作に承認が要る親は、どの道からも、ファイルを変える担当を動かせない。本人が担当に直接頼んだものは動く。
#[test]
fn parent_without_write_cannot_continue_an_editor() {
    let mut p = Place::new();
    let me = p.parent.clone();
    p.ask(&me, "仕事");
    let claim = p.begin(&me);
    let mut input = work();
    input["mode"] = json!("edit");
    let d = p.employ(&claim, input.clone()).unwrap();
    let running = p.run(&d);
    p.finish(running, answer("done"));
    p.store.take_in(&claim).unwrap();
    p.db.execute("UPDATE agents SET permissions='[\"read\",\"write:approval\"]' WHERE id=?", [&me]).unwrap();
    assert_eq!(code(p.employ(&claim, input)), "forbidden");
    assert_eq!(code(p.employ(&claim, json!({"worker_id": d.worker.id, "prompt": "続き"}))), "forbidden");
    p.act(&claim, Op::Request { to: d.worker.id.clone(), request: None, text: "続き".into(), corrects: None, tasks: vec![] });
    assert!(p.go_on().is_empty());
    let told = p.told().pop().unwrap();
    assert!(told.kind == EventKind::Failed && told.body.contains("cannot write"), "{}", told.body);
    p.ask(&d.worker.id, "本人から");
    assert_eq!(p.go_on().len(), 1);
}

/// 提示は、起動より先に残る。残せなければ起動せず、起動できなければ提示を取り消す。どちらも、依頼は失敗として親に伝わり、もう一度は動かない。
#[test]
fn input_is_recorded_before_the_launch() {
    let presented = |p: &Place, d: &Dispatch| p.db.query_row("SELECT presented_at IS NOT NULL FROM deliveries WHERE agent_id=?", [&d.worker.id], |r| r.get::<_, bool>(0)).unwrap();
    let refusing = "CREATE TRIGGER broken BEFORE UPDATE OF presented_at ON deliveries BEGIN SELECT RAISE(ABORT,'broken'); END";
    for stage in ["launched", "unrecorded", "unlaunched"] {
        let mut p = Place::new();
        let (d, _) = p.reserve(&p.order("one")).unwrap();
        let d = run::take(&mut p.store, &d.id, TOKEN).unwrap().unwrap();
        if stage == "unrecorded" {
            p.db.execute_batch(refusing).unwrap();
        }
        let (mut store, mut launched) = (Store::open(&p.workers.paths).unwrap(), false);
        p.db.busy_timeout(Duration::ZERO).unwrap();
        let begun = run::begin(&mut store, &d, &[], || {
            launched = true;
            assert!(presented(&p, &d), "{stage}"); // この直後に落ちても、同じ依頼では動かない
            let write = p.db.execute_batch("BEGIN IMMEDIATE").unwrap_err();
            assert_eq!(write.sqlite_error_code(), Some(rusqlite::ErrorCode::DatabaseBusy));
            if stage == "unlaunched" { Err(Error::unavailable("no CLI")) } else { Ok(()) }
        });
        assert_eq!((launched, begun.is_ok(), presented(&p, &d)), (stage != "unrecorded", stage == "launched", stage == "launched"), "{stage}");
        let _ = p.db.execute_batch("DROP TRIGGER broken");
        let response = if begun.is_ok() { answer("done") } else { Response { conversation: None, ..broken("launch_failed") } };
        let folder = p.workers.folder(&d.id);
        fs::create_dir_all(&folder).unwrap();
        run::conclude(&mut p.store, &d, &folder, &response, begun.is_ok().then_some(0)).unwrap();
        let (state, kind) = if begun.is_ok() { (DispatchState::Succeeded, EventKind::Completed) } else { (DispatchState::Failed, EventKind::Failed) };
        assert_eq!((p.state(&d).0, p.told_kinds()), (state, vec![kind]), "{stage}");
        assert!(p.store.pending_workers().unwrap().is_empty(), "{stage}");
    }
}

#[test]
fn correction_survives_a_failed_product_launch() {
    for outcome in ["launch_failed", "runner_lost"] {
        let mut p = Place::new();
        let parent = p.parent.clone();
        p.ask(&parent, "最初の依頼");
        let claim = p.begin(&parent);
        let d = p.employ(&claim, work()).unwrap();
        let request_of = |p: &Place, d: &Dispatch| -> String {
            p.db.query_row("SELECT request FROM dispatches WHERE id=?", [&d.id], |row| row.get(0)).unwrap()
        };
        let request = request_of(&p, &d);
        for text in ["青に訂正", "緑に訂正"] {
            p.act(&claim, Op::Request { to: d.worker.id.clone(), request: None, text: text.into(), corrects: d.request_event.clone(), tasks: vec![] });
        }
        p.act(&claim, Op::Request { to: d.worker.id.clone(), request: None, text: "別件の入力".into(), corrects: None, tasks: vec![] });

        let fail = |p: &mut Place, d: &Dispatch| {
            let d = run::take(&mut p.store, &d.id, TOKEN).unwrap().unwrap();
            let (_, inputs) = p.prepare(&d).unwrap();
            if outcome == "launch_failed" {
                assert_eq!(code(run::begin(&mut p.store, &d, &inputs, || Err::<(), _>(Error::unavailable("no CLI")))), "unavailable");
            } else {
                run::begin(&mut p.store, &d, &inputs, || Ok(())).unwrap();
                p.act(&claim, Op::Request { to: d.worker.id.clone(), request: None, text: "起動後の訂正".into(), corrects: d.request_event.clone(), tasks: vec![] });
                assert_eq!(p.store.worker_inputs(&d).unwrap().len(), 1);
            }
            let response = Response { error: Some(outcome.into()), ..Response::default() };
            run::conclude(&mut p.store, &d, &p.workers.folder(&d.id), &response, None).unwrap();
        };
        fail(&mut p, &d);
        assert_eq!(p.told().last().unwrap().kind, EventKind::Failed);
        if outcome == "runner_lost" {
            assert_eq!(p.request_state(&d.worker.id, &request), RequestState::Failed);
            assert!(p.go_on().iter().all(|next| request_of(&p, next) != request));
            continue;
        }

        assert_eq!(p.request_state(&d.worker.id, &request), RequestState::Working);
        p.store = Store::open(&p.workers.paths).unwrap();
        let pending = p.store.pending_workers().unwrap().pop().expect("the correction should start a continuation");
        let (caller, order) = continuation(&p.store, &pending).unwrap();
        let (retry, created) = p.workers.reserve_with_probe(&mut p.store, &caller, &order, |_, resumes| {
            assert!(!resumes, "a worker without a provider conversation must start a new one");
            Ok(())
        }).unwrap();
        assert!(created);
        assert_eq!(request_of(&p, &retry), request);
        let (_, inputs) = p.prepare(&retry).unwrap();
        let prompt = fs::read_to_string(p.workers.folder(&retry.id).join("prompt.txt")).unwrap();
        assert_eq!(inputs.len(), 3);
        assert!(prompt.contains(&d.prompt) && prompt.contains("青に訂正") && prompt.contains("緑に訂正"));
        assert!(!prompt.contains("別件の入力"));

        fail(&mut p, &retry);
        assert!(p.go_on().is_empty());
        assert!(p.go_on().is_empty());
        assert_eq!(p.request_state(&d.worker.id, &request), RequestState::Working);
        p.store.take_in(&claim).unwrap();
        p.act(&claim, Op::Request { to: d.worker.id.clone(), request: None, text: "白に訂正".into(), corrects: d.request_event.clone(), tasks: vec![] });
        let next = p.go_on().pop().expect("a new correction should start a continuation");
        assert_eq!(request_of(&p, &next), request);
        let running = p.run(&next);
        assert!(running.prompt.contains("緑に訂正") && running.prompt.contains("白に訂正"));
        assert_eq!(p.finish(running, answer("done")).state, DispatchState::Succeeded);
        assert_eq!(p.request_state(&d.worker.id, &request), RequestState::Done);
    }
}

#[test]
fn worker_launch_rechecks_corrections_after_preparation() {
    for same_request in [true, false] {
        let mut p = Place::new();
        let parent = p.parent.clone();
        p.ask(&parent, "仕事");
        let claim = p.begin(&parent);
        let d = p.employ(&claim, work()).unwrap();
        let event = if same_request {
            d.request_event.clone().unwrap()
        } else {
            p.act(&claim, Op::Request { to: d.worker.id.clone(), request: None, text: "別件".into(), corrects: None, tasks: vec![] });
            p.store.requests(&d.worker.id).unwrap().remove(1).event_id
        };
        let d = run::take(&mut p.store, &d.id, TOKEN).unwrap().unwrap();
        let (_, inputs) = p.prepare(&d).unwrap();
        let call = p.plan(&claim, "op", json!({}));
        let op = Op::Request { to: d.worker.id.clone(), request: None, text: "青で作る".into(), corrects: Some(event), tasks: vec![] };
        let mut incoming = Store::open(&p.workers.paths).unwrap();
        assert!(incoming.act(&claim, &call, &op).unwrap());
        assert_eq!(incoming.worker_inputs(&d).unwrap().len(), usize::from(same_request));

        let mut launched = false;
        let first = code(run::begin(&mut p.store, &d, &inputs, || { launched = true; Ok(()) }));
        assert_eq!((first, launched), if same_request { ("worker_inputs_changed", false) } else { ("ok", true) });
        if same_request {
            let (_, fresh) = p.prepare(&d).unwrap();
            let prompt = fs::read_to_string(p.workers.folder(&d.id).join("prompt.txt")).unwrap();
            assert_eq!(fresh.len(), 1);
            assert!(prompt.contains("青で作る"));
            run::begin(&mut p.store, &d, &fresh, || Ok(())).unwrap();
        }
    }
}

#[test]
fn worker_launch_rechecks_stop_cancel_and_task_evidence() {
    for change in ["stop worker", "stop agent", "cancel", "task complete"] {
        let mut p = Place::new();
        let mut order = p.order("one");
        let owner = if change == "task complete" {
            order.mode = "edit".into();
            order.task_next = vec![7];
            let owner = program(Some("abcdef12"));
            let ticket = start_ticket(&mut p, &owner, "-10 seconds");
            order.task_report = vec![reading(&p, "-2 seconds", json!({"ticket": ticket}))];
            owner
        } else {
            p.caller()
        };
        let (d, _) = p.reserve_as(&owner, &order).unwrap();
        let d = run::take(&mut p.store, &d.id, TOKEN).unwrap().unwrap();
        let (_, inputs) = p.prepare(&d).unwrap();
        let mut incoming = Store::open(&p.workers.paths).unwrap();
        match change {
            "stop worker" => { incoming.stop_dispatch(&d.id, true).unwrap(); }
            "stop agent" => { incoming.stop(&Principal::Human, &d.worker.id).unwrap(); }
            "cancel" => {
                let request = p.store.requests(&d.worker.id).unwrap().remove(0);
                incoming.cancel(&Principal::Human, Channel::Cli, &request.id, "cancel", "やめる").unwrap();
            }
            _ => {
                let completion = reading(&p, "-1 seconds", json!({"phase": "finish", "after": "done"}));
                task_finished(&mut incoming, &owner, &completion).unwrap();
            }
        }
        let mut launched = false;
        let result = code(run::begin(&mut p.store, &d, &inputs, || { launched = true; Ok(()) }));
        let expected = if change == "task complete" { "task_evidence_expired" } else { "interrupted" };
        assert_eq!((result, launched), (expected, false), "{change}");
    }
}

#[test]
fn worker_launch_rechecks_after_presentation_commit() {
    let mut p = Place::new();
    let parent = p.parent.clone();
    p.ask(&parent, "仕事");
    let claim = p.begin(&parent);
    let d = p.employ(&claim, work()).unwrap();
    let d = run::take(&mut p.store, &d.id, TOKEN).unwrap().unwrap();
    let (_, inputs) = p.prepare(&d).unwrap();
    let call = p.plan(&claim, "op", json!({}));
    let op = Op::Request { to: d.worker.id.clone(), request: None, text: "青で作る".into(), corrects: d.request_event.clone(), tasks: vec![] };
    let mut incoming = Store::open(&p.workers.paths).unwrap();

    let presented = p.store.worker_presented(&d, &inputs).unwrap();
    assert!(incoming.act(&claim, &call, &op).unwrap());
    assert_eq!(code(p.store.lock_worker_launch(&d)), "worker_inputs_changed");
    p.store.worker_not_presented(&d, &presented).unwrap();

    let (_, fresh) = p.prepare(&d).unwrap();
    assert_eq!(fresh.len(), 1);
    run::begin(&mut p.store, &d, &fresh, || Ok(())).unwrap();
}

/// 2つのプロセスが同時に回収しても、片方が読んでいる間は、もう片方は何も決めない。
#[test]
fn only_one_process_recovers_an_attempt() {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut p = Place::new();
    let (d, _) = p.reserve(&p.order("one")).unwrap();
    let (running, folder) = (p.run(&d), p.workers.folder(&d.id));
    drop(running.lock);
    // 読む側が来るまで開けず、書く側が閉じるまで読み終わらない出力
    let output = folder.join("output.jsonl");
    fs::remove_file(&output).unwrap();
    assert!(Command::new("mkfifo").arg(&output).status().unwrap().success());
    let (workers, mut store) = (p.workers.clone(), Store::open(&p.workers.paths).unwrap());
    let first = thread::spawn(move || workers.reconcile(&mut store));
    let until = Instant::now() + Duration::from_secs(10);
    let mut pipe = loop {
        match File::options().write(true).custom_flags(libc::O_NONBLOCK).open(&output) {
            Ok(pipe) => break pipe,
            Err(e) => assert!(Instant::now() < until, "{e}"),
        }
        thread::sleep(Duration::from_millis(5));
    };
    fs::remove_file(&output).unwrap(); // 先に回収した側は、読んだものを消す
    p.workers.reconcile(&mut p.store).unwrap();
    pipe.write_all(br#"{"type":"result","subtype":"success","session_id":"c1","result":"done"}"#).unwrap();
    drop(pipe);
    first.join().unwrap().unwrap();
    assert_eq!(p.state(&d), (DispatchState::Succeeded, None));
}

/// 終わりを記録できないまま落ちても、依頼や接続の設定は残らず、結果は後から記録される。
#[test]
fn working_files_go_before_the_end_is_recorded() {
    let mut p = Place::new();
    let (d, _) = p.reserve(&p.order("one")).unwrap();
    let (running, folder) = (p.run(&d), p.workers.folder(&d.id));
    fs::write(folder.join("mcp.json"), "secret").unwrap();
    p.db.execute_batch("CREATE TRIGGER broken BEFORE UPDATE ON dispatches BEGIN SELECT RAISE(ABORT,'broken'); END").unwrap();
    assert!(run::conclude(&mut p.store, &running.d, &folder, &answer("done"), Some(0)).is_err());
    assert!(!folder.join("mcp.json").exists() && !folder.join("prompt.txt").exists());
    p.db.execute_batch("DROP TRIGGER broken").unwrap();
    drop(running.lock);
    assert_eq!(p.result(&d)["result"], "done");
}

/// 止めるよう頼んだときに、もう終わりまで出力していれば、止めた記録と一緒に結果も残り、親に届く。
#[test]
fn result_that_crossed_a_stop_is_kept() {
    for cancelled in [false, true] {
        let mut p = Place::new();
        let me = p.parent.clone();
        p.ask(&me, "仕事");
        let claim = p.begin(&me);
        let d = p.employ(&claim, work()).unwrap();
        let running = p.run(&d);
        if cancelled {
            let asked = p.store.requests(&d.worker.id).unwrap().remove(0).id;
            p.store.cancel(&Principal::Human, Channel::Cli, &asked, "c", "やめる").unwrap();
        } else {
            p.workers.stop(&mut p.store, &human(), &d.id).unwrap();
        }
        let done = p.finish(running, answer("できた"));
        assert_eq!((done.state, done.result.as_deref(), done.error), (DispatchState::Cancelled, Some("できた"), None));
        let told = p.told().pop().unwrap();
        assert!(told.kind == EventKind::Monitor && told.body.contains("できた"), "{}", told.body);
    }
}

#[test]
fn workers_belong_to_the_parent_that_started_them() {
    let mut p = Place::new();
    let order = p.order("same");
    let (own, other, unknown) = (program(Some("abcdef12")), program(Some("abcdef34")), program(None));
    // 同じ依頼キーでも、送り手が違えば別の依頼
    let mut made = vec![];
    for caller in [p.caller(), own.clone(), other.clone(), unknown.clone(), human()] {
        let (d, new) = p.reserve_as(&caller, &order).unwrap();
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
        assert_eq!(code(p.reserve_as(caller, &follow(d))), expected, "{caller:?}");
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
    let (asked, request) = p.ask(&p.parent.clone(), "please");
    for (key, from) in [("event", &asked), ("request", &request)] {
        let (d, _) = p.reserve(&Order { for_id: Some(from.clone()), tasks: vec![2, 1, 2], ..p.order(key) }).unwrap();
        assert_eq!((d.for_event.as_ref(), d.for_request.as_ref(), &d.tasks[..]), (Some(&asked), Some(&request), &[1, 2][..]));
        p.end(&d);
    }
    assert!(p.told().iter().filter(|e| e.kind == EventKind::Completed).all(|e| e.request_id.as_ref() == Some(&request)));
    // 別の親のものや、知らないものには結ばない
    let order = Order { for_id: Some(asked), ..p.order("other") };
    let other = p.another_parent();
    assert_eq!(code(p.reserve_as(&other, &order)), "not_found");
    assert_eq!(code(p.reserve(&Order { for_id: Some("none".into()), ..order.clone() })), "not_found");
    assert_eq!(code(p.reserve_as(&program(Some("abcdef12")), &order)), "invalid");
}

/// 失敗は、次にすることと一緒に残り、親に1回伝わる。
#[test]
fn failure_is_told_with_what_to_do() {
    let mut p = Place::new();
    for (key, error, state) in [("launch", "launch_failed", DispatchState::Failed), ("quit", "interrupted", DispatchState::Interrupted)] {
        let (d, _) = p.reserve(&p.order(key)).unwrap();
        let running = p.run(&d);
        let done = p.finish(running, broken(error));
        assert_eq!((done.state, done.error.as_deref(), done.exit_code), (state, Some(error), Some(3)));
        assert_eq!(public(&done).contains_key("hint"), key == "launch");
    }
    assert_eq!(p.told_kinds(), [EventKind::Failed, EventKind::Failed]);
}

#[test]
fn launch_recovery_replays_a_reservation_after_restart() {
    let mut p = Place::new();
    let order = p.order("before-launch");
    let (reserved, _) = p.reserve(&order).unwrap();
    // 予約の commit の直後に止まり、起動を一度も呼んでいない。
    p.store = Store::open(&p.workers.paths).unwrap();
    p.store.start_manager("m1", 2).unwrap();
    p.workers.patience.starting = 0;
    p.workers.reconcile(&mut p.store).unwrap();

    let caller = p.caller();
    let replay = p.workers.start(&mut p.store, &caller, &order).unwrap();
    assert_eq!(replay["dispatch_id"], reserved.id);
    // 存在しない実行ファイルなので OS が失敗を返す。製品は起動しない。
    assert_eq!(p.state(&reserved), (DispatchState::Failed, Some("launch_failed".into())));
    let log = p.workers.folder(&reserved.id).join("supervisor.log");
    fs::remove_file(&log).unwrap();
    assert_eq!(p.workers.start(&mut p.store, &caller, &order).unwrap()["dispatch_id"], reserved.id);
    assert!(!log.exists());
}

#[test]
fn launch_recovery_manager_starts_only_unattempted_reservations() {
    let mut p = Place::new();
    let (pending, _) = p.reserve(&p.order("pending")).unwrap();
    let attempted_order = p.order("attempted");
    let (attempted, _) = p.reserve(&attempted_order).unwrap();
    p.db.execute("UPDATE dispatches SET created_at=datetime('now','-1 hour') WHERE id=?", [&attempted.id]).unwrap();
    let mut other = Store::open(&p.workers.paths).unwrap();
    assert!(p.store.begin_dispatch_launch(&attempted.id).unwrap());
    assert!(!other.begin_dispatch_launch(&attempted.id).unwrap());
    // 起動する権利を得た直後に止まった。実際に起動したかは、次の管理プロセスには分からない。
    p.store = other;
    p.store.start_manager("m1", 2).unwrap();
    p.workers.recover_reserved(&mut p.store).unwrap();
    assert_eq!(p.state(&pending), (DispatchState::Failed, Some("launch_failed".into())));
    let caller = p.caller();
    let (stopped, _) = p.reserve(&p.order("stopped")).unwrap();
    p.workers.stop(&mut p.store, &caller, &stopped.id).unwrap();
    p.workers.recover_reserved(&mut p.store).unwrap();
    assert!(!p.workers.folder(&stopped.id).exists());
    assert_eq!(p.workers.start(&mut p.store, &caller, &attempted_order).unwrap()["state"], "starting");
    assert!(!p.workers.folder(&attempted.id).exists());
    p.workers.reconcile(&mut p.store).unwrap();
    assert_eq!(p.state(&attempted), (DispatchState::Starting, None)); // 待ち時間は起動を試した時点から数える
    p.workers.patience.starting = 0;
    p.workers.reconcile(&mut p.store).unwrap();
    assert_eq!(p.state(&attempted), (DispatchState::Interrupted, Some("runner_lost".into())));
}

#[test]
fn launch_recovery_rejects_edit_evidence_expired_after_reservation() {
    let mut p = Place::new();
    let owner = program(Some("abcdef12"));
    let ticket = start_ticket(&mut p, &owner, "-10 seconds");
    let order = Order {
        mode: "edit".into(), task_next: vec![7], task_report: vec![reading(&p, "-2 seconds", json!({"ticket": ticket}))], ..p.order("edit")
    };
    let (d, _) = p.reserve_as(&owner, &order).unwrap();
    let completion = reading(&p, "-1 seconds", json!({"phase": "finish", "after": "done"}));
    task_finished(&mut p.store, &owner, &completion).unwrap();
    p.store = Store::open(&p.workers.paths).unwrap();
    assert!(p.store.begin_dispatch_launch(&d.id).unwrap());
    assert!(run::take(&mut p.store, &d.id, TOKEN).unwrap().is_none());
    let ended = p.store.dispatch(&d.id).unwrap();
    assert_eq!((ended.state, ended.error.as_deref(), ended.pid), (DispatchState::Failed, Some("task_evidence_expired"), None));

    let ticket = start_ticket(&mut p, &owner, "+0 seconds");
    let fresh = Order { request_id: "fresh".into(), task_report: vec![reading(&p, "+0 seconds", json!({"ticket": ticket}))], ..order };
    let (reserved, _) = p.reserve_as(&owner, &fresh).unwrap();
    assert!(p.store.begin_dispatch_launch(&reserved.id).unwrap());
    assert!(run::take(&mut p.store, &reserved.id, TOKEN).unwrap().is_some());
    assert!(run::take(&mut p.store, &reserved.id, TOKEN).unwrap().is_none());
}

/// 1件を書き込めなくても、後の担当の終わりは拾う。
#[test]
fn launch_recovery_legacy_and_attempted_reservations_are_given_up() {
    let mut p = Place::new();
    let old_order = p.order("lost");
    let (d, _) = p.reserve(&old_order).unwrap();
    p.db.execute_batch("DROP TABLE dispatch_launches").unwrap(); // 旧版の DB には起動の記録が無い
    p.store = Store::open(&p.workers.paths).unwrap();
    p.workers.recover_reserved(&mut p.store).unwrap();
    let caller = p.caller();
    assert_eq!(p.workers.start(&mut p.store, &caller, &old_order).unwrap()["state"], "starting");
    assert!(!p.workers.folder(&d.id).exists());
    p.workers.reconcile(&mut p.store).unwrap();
    assert_eq!(p.state(&d), (DispatchState::Starting, None)); // まだ待つ
    let (later, _) = p.reserve(&p.order("later")).unwrap();
    assert!(p.store.begin_dispatch_launch(&later.id).unwrap());
    p.workers.patience.starting = 0;
    p.db.execute_batch(&format!("CREATE TRIGGER broken BEFORE UPDATE ON dispatches WHEN OLD.id='{}' BEGIN SELECT RAISE(ABORT,'broken'); END", d.id)).unwrap();
    assert!(p.workers.reconcile(&mut p.store).unwrap_err().message.contains("broken"));
    let given_up = (DispatchState::Interrupted, Some("runner_lost".to_string()));
    assert_eq!((p.state(&d), p.state(&later)), ((DispatchState::Starting, None), given_up.clone()));
    p.db.execute_batch("DROP TRIGGER broken").unwrap();
    p.workers.reconcile(&mut p.store).unwrap();
    assert_eq!(p.state(&d), given_up);
    // 見届けるプロセスが遅れて動き出しても、引き受けない
    assert!(run::take(&mut p.store, &d.id, TOKEN).unwrap().is_none());
    assert_eq!(p.told_kinds(), [EventKind::Failed, EventKind::Failed]);
}

#[test]
fn lasting_unknown_is_told_once() {
    let mut p = Place::new();
    let (d, _) = p.reserve(&p.order("unknown")).unwrap();
    let mut running = p.run(&d);
    let lock = p.workers.folder(&d.id).join("lock");
    fs::remove_file(&lock).unwrap(); // 見届けるプロセスがいるか、確かめられない
    assert_eq!((p.result(&d)["state"].as_str(), p.told().len()), (Some("unknown"), 0)); // 一時的かもしれない間は伝えない
    p.workers.patience.unknown = 0;
    for _ in 0..2 {
        p.workers.reconcile(&mut p.store).unwrap();
    }
    let told = p.told();
    assert_eq!((told.len(), told[0].kind), (1, EventKind::Monitor));
    assert!(told[0].body.contains("Do not start the same work again"));
    running.lock = process::hold(&lock, Duration::ZERO).unwrap().unwrap();
    assert_eq!(p.result(&d)["state"], "running"); // また確かめられた
    p.finish(running, answer("done"));
    assert_eq!(p.result(&d)["result"], "done");
    assert_eq!(p.told_kinds(), [EventKind::Monitor, EventKind::Completed]);
}

// ---------- meme-flow の親と合わせる ----------

/// 担当を予約する前か、予約した後に管理プロセスが落ちても、担当は1つより多くならない。
#[test]
fn crash_around_the_start_makes_one_worker() {
    let mut p = Place::new();
    let (before, after) = (p.parent.clone(), p.another_parent().sender()["agent:".len()..].to_string());
    let mut made = None;
    for parent in [&before, &after] {
        p.ask(parent, "仕事");
        let claim = p.begin(parent);
        let call = p.plan(&claim, "worker_start", work());
        assert!(p.store.begin_call(&claim, &call, "", "").unwrap());
        if *parent == after {
            let order = order_of(&p.store, &claim, &call).unwrap();
            made = Some((p.reserve_as(&agent(parent), &order).unwrap().0, order));
        }
    }
    let (d, order) = made.unwrap();
    let cut = p.store.start_manager("m1", 1).unwrap();
    assert_eq!(cut.len(), 2);
    for (call, ..) in &cut {
        match p.workers.settle(&mut p.store, call).unwrap() {
            Ok(text) => assert!(text.contains(&d.id), "{text}"),
            Err(why) => assert!(why.contains("Not started") && call.seq != cut[1].0.seq, "{why}"),
        }
    }
    assert_eq!(code(p.workers.start(&mut p.store, &agent(&after), &order)), "stale");
    let (again, new) = p.reserve_as(&agent(&after), &Order { parent_run: None, ..order }).unwrap();
    assert!(again.id == d.id && !new);
}

#[test]
fn worker_reservation_rechecks_parent_after_probe() {
    for (name, change, expected) in [
        ("worker_start", "correct", "request_changed"),
        ("worker_send", "correct", "request_changed"),
        ("worker_start", "cancel", "request_changed"),
        ("worker_start", "replace", "stale"),
        ("worker_start", "other", "ok"),
    ] {
        let mut p = Place::new();
        let parent = p.parent.clone();
        let (event, request) = p.ask(&parent, "赤で作る");
        let (other, _) = p.ask(&parent, "別件");
        let claim = p.begin(&parent);
        let mut input = work();
        input["request_id"] = json!(request);
        if name == "worker_send" {
            let worker = p.employ(&claim, work()).unwrap();
            let running = p.run(&worker);
            p.finish(running, answer("done"));
            p.store.take_in(&claim).unwrap();
            input["worker_id"] = json!(worker.worker.id);
        }
        let before = p.store.dispatches(None, Some(&parent)).unwrap().len();
        let call = p.plan(&claim, name, input);
        assert!(p.store.begin_call(&claim, &call, "", "").unwrap());
        let order = order_of(&p.store, &claim, &call).unwrap();
        let caller = p.caller();
        let Planned::New(plan) = p.workers.plan(&mut p.store, &caller, &order).unwrap() else { panic!("already planned") };
        assert!(p.workers.book(&mut p.store, &caller, &order, &plan, false).unwrap().1);

        // 仮の照合と実際の予約の間に、別の接続で入力を確定させる。
        let mut incoming = Store::open(&p.workers.paths).unwrap();
        match change {
            "cancel" => { incoming.cancel(&Principal::Human, Channel::Cli, &request, "change", "やめる").unwrap(); }
            "replace" => {
                let calls = incoming.start_manager("m1", 1).unwrap();
                assert_eq!(calls.len(), 1);
                let result = p.workers.settle(&mut incoming, &call).unwrap();
                incoming.end_call(&call, result.as_deref().map_err(String::as_str)).unwrap();
                assert_ne!(incoming.claim("m1").unwrap().unwrap().run, claim.run);
            }
            _ => {
                let corrects = if change == "other" { other } else { event };
                let send = crate::store::Send { to: parent.clone(), key: "change".into(), text: "青で作る".into(), corrects: Some(corrects), ..Default::default() };
                incoming.send(&Principal::Human, Channel::Cli, &send).unwrap();
            }
        }
        assert_eq!(code(p.workers.book(&mut p.store, &caller, &order, &plan, true)), expected, "{name} {change}");
        assert_eq!(p.store.begun_by_call(call.seq).unwrap().0.is_some(), expected == "ok", "{change}");
        assert_eq!(p.store.dispatches(None, Some(&parent)).unwrap().len(), before + usize::from(expected == "ok"), "{change}");
    }
}

#[test]
fn product_worker_cli_rechecks_corrections_after_probe() {
    use clap::Parser;
    use crate::cli::WorkerCommand;
    use crate::external::{Provider, command::Start, tmux};
    use crate::store::external::Reserve;

    #[derive(Parser)]
    struct Line {
        #[command(subcommand)]
        command: WorkerCommand,
    }

    for (subcommand, change, expected) in [
        ("start", "during", "request_changed"),
        ("send", "during_ack", "request_changed"),
        ("send", "question", "request_changed"),
        ("start", "shown_before", "request_changed"),
        ("send", "ack_before", "ok"),
        ("start", "other", "ok"),
        ("send", "other", "ok"),
    ] {
        let mut p = Place::new();
        let project = Config::load(&p.workers.paths).projects.remove(0);
        let start = Start {
            agent: new_id(), run: new_id(), cwd: p.root.clone(), provider: Provider::Codex,
            conversation: Some(new_id()), resume: false, model: String::new(), prompt: None,
        };
        let parent = &start.agent;
        p.store.reserve_external(&Principal::Human, &Reserve { project: &project, start: &start, before: None, last: false }).unwrap();
        p.store.launched(parent, &start.run, &tmux::Place { socket: "unused".into(), pane: "%0".into() }, None, "").unwrap();
        let claim = p.store.external_claim(parent, &start.run).unwrap();
        let caller = agent(parent);
        let (event, request) = p.ask(parent, "赤で作る");
        let (other, _) = p.ask(parent, "別件");
        let worker = if subcommand == "send" {
            let seed = Order { for_id: Some(request.clone()), ..p.order("seed") };
            let (d, _) = p.reserve_as(&caller, &seed).unwrap();
            let end = if change == "question" {
                Ending { question: Some("どちらの赤ですか？".into()), result: None, ..ending(&d, &answer(""), Some(0)) }
            } else {
                ending(&d, &answer("done"), Some(0))
            };
            assert!(p.store.end_dispatch(&d.id, d.pid, &end).unwrap());
            d.worker.id
        } else { String::new() };
        let mut incoming = Store::open(&p.workers.paths).unwrap();
        let correct = |store: &mut Store| {
            let corrects = if change == "other" { &other } else { &event };
            let draft = crate::store::Send { to: parent.clone(), key: "correction".into(), text: "青で作る".into(), corrects: Some(corrects.clone()), ..Default::default() };
            let correction = store.send(&Principal::Human, Channel::Cli, &draft).unwrap().event;
            if matches!(change, "shown_before" | "ack_before" | "during_ack") {
                store.external_show(&claim, 0).unwrap();
            }
            if matches!(change, "ack_before" | "during_ack") {
                store.external_read(&claim, correction.seq).unwrap();
            }
        };
        if matches!(change, "shown_before" | "ack_before") { correct(&mut incoming); }
        let for_id = if subcommand == "start" { &event } else { &request };
        let mut args = vec!["worker", subcommand, "--request-id", "cli", "--prompt", "決めた内容で作る"];
        if change != "question" { args.extend(["--for", for_id]); }
        let cwd = p.root.to_str().unwrap();
        if subcommand == "start" { args.extend(["--cwd", cwd]); } else { args.push(&worker); }
        let order = match Line::try_parse_from(args).unwrap().command {
            WorkerCommand::Start { work, cwd, mode, .. } => Order { cwd, mode, ..work.order(&p.store, Some(claim.clone())).unwrap() },
            WorkerCommand::Send { work, worker_id, .. } => Order { worker_id: Some(worker_id), ..work.order(&p.store, Some(claim.clone())).unwrap() },
            _ => unreachable!(),
        };
        let before = p.store.dispatches(None, Some(parent)).unwrap().len();
        let mut probed = false;
        let reserved = p.workers.reserve_with_probe(&mut p.store, &caller, &order, |_, resumes| {
            probed = true;
            assert_eq!(resumes, subcommand == "send");
            if !matches!(change, "shown_before" | "ack_before") { correct(&mut incoming); }
            Ok(())
        });
        assert_eq!(code(reserved), expected, "{subcommand} {change}");
        assert_eq!(probed, change != "shown_before", "{subcommand} {change}");
        assert_eq!(p.store.dispatches(None, Some(parent)).unwrap().len(), before + usize::from(expected == "ok"), "{subcommand} {change}");
    }
}

#[test]
fn parent_correction_reaches_its_reserved_and_running_workers() {
    for phase in ["reserved", "prepared", "running"] {
        let mut p = Place::new();
        p.configure(json!({"max_parallel": 4}));
        let parent = p.parent.clone();
        let (event, request) = p.ask(&parent, "赤で作る");
        let (_, unrelated) = p.ask(&parent, "別件を進める");
        let claim = p.begin(&parent);
        let employ = |p: &mut Place, request: &str| {
            let mut input = work();
            input["for"] = json!(request);
            p.employ(&claim, input).unwrap()
        };
        let worker = employ(&mut p, &request);
        let peer = employ(&mut p, &request);
        let other = employ(&mut p, &unrelated);
        let finished = employ(&mut p, &request);
        let done = p.run(&finished);
        p.finish(done, answer("完了"));
        assert_eq!(started(&worker)["event_id"], json!(worker.request_event));
        let prepared = (phase == "prepared").then(|| {
            let d = run::take(&mut p.store, &worker.id, TOKEN).unwrap().unwrap();
            let (_, inputs) = p.prepare(&d).unwrap();
            (d, inputs)
        });
        let running = (phase == "running").then(|| p.run(&worker));

        let original = "青で作る\n  画面だけ変える";
        let send = crate::store::Send {
            to: parent.clone(), key: "change".into(), text: original.into(), corrects: Some(event), tasks: vec![7],
        };
        let mut incoming = Store::open(&p.workers.paths).unwrap();
        let source = incoming.send(&Principal::Human, Channel::Tui, &send).unwrap().event;
        let repeated = incoming.send(&Principal::Human, Channel::Tui, &send).unwrap();
        assert!(repeated.duplicate && repeated.event.id == source.id);
        assert_eq!(p.store.dispatch(&other.id).unwrap().state, DispatchState::Starting);
        assert!(p.store.worker_inputs(&other).unwrap().is_empty());
        assert!(p.store.worker_inputs(&finished).unwrap().is_empty());
        assert_eq!(p.store.dispatches(None, Some(&parent)).unwrap().len(), 4);

        for d in [&worker, &peer] {
            let inputs = p.store.worker_inputs(d).unwrap();
            assert_eq!(inputs.len(), 1, "{phase}");
            let correction = p.store.event(&inputs[0].0).unwrap();
            assert_eq!(correction.kind, EventKind::Correction);
            assert_eq!((correction.origin, correction.channel, correction.tasks), (source.origin, source.channel, source.tasks.clone()));
            assert_eq!(correction.body, original);
            assert_eq!(correction.request_id.as_deref(), Some(p.store.requests(&d.worker.id).unwrap()[0].id.as_str()));
            assert_eq!(correction.corrects, d.request_event);
            assert_eq!(correction.reply_to.as_deref(), Some(source.id.as_str()));
            assert!(inputs[0].1.contains(&format!("forwarded from correction event {}", source.id)));
        }
        assert_eq!(p.run(&peer).prompt.matches(original).count(), 1);
        if let Some(running) = running {
            assert!(!running.prompt.contains(original));
            p.finish(running, answer("赤で作った"));
            let next = p.go_on();
            assert_eq!(next.len(), 1);
            assert_eq!(next[0].worker.id, worker.worker.id);
            assert_eq!(p.run(&next[0]).prompt.matches(original).count(), 1);
        } else if let Some((d, inputs)) = prepared {
            assert_eq!(code(run::begin::<()>(&mut p.store, &d, &inputs, || panic!("old input launched"))), "worker_inputs_changed");
            let (_, fresh) = p.prepare(&d).unwrap();
            let prompt = fs::read_to_string(p.workers.folder(&d.id).join("prompt.txt")).unwrap();
            assert_eq!(prompt.matches(original).count(), 1);
            run::begin(&mut p.store, &d, &fresh, || Ok(())).unwrap();
        } else {
            assert_eq!(p.run(&worker).prompt.matches(original).count(), 1);
        }
    }
}

/// 書く操作に承認が要る親のツールは、read-only の担当だけを使える。
#[test]
fn tools_of_a_limited_parent_cannot_write() {
    let p = Place::new();
    let mut limited = p.store.agent(&p.parent).unwrap();
    limited.permissions = vec!["read".into(), "write:approval".into()];
    let allowed = |mode: &str| crate::tools::worker(&limited, "worker_start", &json!({"mode": mode})).unwrap().is_ok();
    assert!(allowed("read-only") && !allowed("edit") && !allowed("inspect") && !allowed("task"));
    assert!(crate::tools::worker(&limited, "worktree_add", &json!({"name": "x"})).unwrap().is_err());
}

/// 親の依頼の取消だけが、そのための担当を止める。ほかの終わり方なら動き続け、結果が届く。
#[test]
fn only_a_cancelled_request_stops_its_worker() {
    let mut p = Place::new();
    let me = p.parent.clone();
    let (_, request) = p.ask(&me, "一つ目");
    let claim = p.begin(&me);
    let d = p.employ(&claim, work()).unwrap();
    let running = p.run(&d);
    p.store.finish(&claim, "").unwrap();
    assert_eq!((p.request_state(&me, &request), p.store.agent(&me).unwrap().state), (RequestState::WaitingReply, AgentState::Idle));
    p.store.cancel(&Principal::Human, Channel::Cli, &request, "cancel", "やめる").unwrap();
    let now = p.store.dispatch(&d.id).unwrap();
    assert!(now.state == DispatchState::Stopping && now.stop_requested_at.is_some() && now.ended_at.is_none());
    let done = p.finish(running, Response::default());
    assert!(done.state == DispatchState::Cancelled && done.ended_at.is_some());
    assert_eq!(p.agent_state(&d), AgentState::Idle);

    let (_, request) = p.ask(&me, "二つ目");
    let claim = p.begin(&me);
    let d = p.employ(&claim, work()).unwrap();
    let running = p.run(&d);
    p.act(&claim, Op::Complete { request: request.clone(), done: false, text: "できない".into() });
    p.store.finish(&claim, "").unwrap();
    assert_eq!(p.request_state(&me, &request), RequestState::Failed);
    assert_eq!(p.finish(running, answer("done")).state, DispatchState::Succeeded);
    assert_eq!((p.told().last().unwrap().kind, p.store.agent(&me).unwrap().state), (EventKind::Completed, AgentState::Runnable));
}

/// 担当が止まったことは、止め方によらず、頼んだ親に1回だけ伝わる。
#[test]
fn stopped_worker_is_told_once() {
    for how in ["agent stop", "worker stop", "cancel", "waiting"] {
        let mut p = Place::new();
        let me = p.parent.clone();
        p.ask(&me, "仕事");
        let claim = p.begin(&me);
        let d = p.employ(&claim, work()).unwrap();
        let running = p.run(&d);
        // いま進めている依頼とは別に、次の依頼も待たせておく
        p.act(&claim, Op::Request { to: d.worker.id.clone(), request: None, text: "次".into(), corrects: None, tasks: vec![] });
        let requests = p.store.requests(&d.worker.id).unwrap();
        let (now, next) = (requests[0].id.clone(), requests[1].id.clone());
        let about = |p: &Place, event: &str| p.told().into_iter().filter(|e| e.body.contains(event) || e.reply_to.as_deref() == Some(event)).map(|e| e.kind).collect::<Vec<_>>();
        let expected = match how {
            "agent stop" => {
                p.store.stop(&Principal::Human, &d.worker.id).unwrap();
                p.workers.reconcile(&mut p.store).unwrap(); // 見回りが、プロセスに止まるよう頼む
                assert_eq!(p.finish(running, Response::default()).state, DispatchState::Cancelled);
                EventKind::Monitor
            }
            "worker stop" => {
                p.workers.stop(&mut p.store, &human(), &d.id).unwrap();
                p.finish(running, Response::default());
                EventKind::Monitor
            }
            "cancel" => {
                p.store.cancel(&Principal::Human, Channel::Cli, &now, "c", "やめる").unwrap();
                p.finish(running, Response::default());
                EventKind::Failed
            }
            _ => {
                // 答えを待って休んでいる担当。動いていないので、基盤の知らせだけが届く
                p.finish(running, answer(WHICH));
                assert_eq!(about(&p, &requests[0].event_id), [EventKind::Question]);
                p.store.stop(&Principal::Human, &d.worker.id).unwrap();
                assert_eq!(about(&p, &requests[0].event_id), [EventKind::Question, EventKind::Monitor]);
                continue;
            }
        };
        assert_eq!(about(&p, &requests[0].event_id), [expected], "{how}");
        assert_eq!(p.request_state(&d.worker.id, &now), RequestState::Cancelled, "{how}");
        // 止めた担当が読まないままの依頼は開いていて、そのことも1回伝わる。取り消しただけなら、続きとして進む
        let told = if how == "cancel" { vec![] } else { vec![EventKind::Monitor] };
        assert_eq!((p.request_state(&d.worker.id, &next), about(&p, &requests[1].event_id)), (RequestState::Accepted, told), "{how}");
    }
}

/// 動いている間に訂正が届いていれば、終わっても依頼を閉じず、訂正を入力にして続ける。本人が止めていれば、待っていることを伝える。
#[test]
fn correction_while_running_keeps_the_request_open() {
    for stopped in [false, true] {
        let mut p = Place::new();
        let me = p.parent.clone();
        p.ask(&me, "仕事");
        let claim = p.begin(&me);
        let d = p.employ(&claim, work()).unwrap();
        let running = p.run(&d);
        let asked = p.store.requests(&d.worker.id).unwrap().remove(0);
        p.act(&claim, Op::Request { to: d.worker.id.clone(), request: None, text: "青で".into(), corrects: Some(asked.event_id), tasks: vec![] });
        if stopped {
            p.store.stop(&Principal::Human, &d.worker.id).unwrap();
        }
        assert_eq!(p.finish(running, answer("赤で作った")).state, DispatchState::Succeeded);
        assert_eq!(p.request_state(&d.worker.id, &asked.id), RequestState::Working);
        let told = p.told().pop().unwrap();
        assert_eq!((told.kind, told.body.contains("stopped this worker")), (if stopped { EventKind::Monitor } else { EventKind::Progress }, stopped));
        if stopped {
            assert!(p.go_on().is_empty());
            p.store.resume(&Principal::Human, &d.worker.id).unwrap();
        }
        let next = p.go_on().remove(0);
        let running = p.run(&next);
        assert!(running.prompt.contains("青で"));
        p.finish(running, answer("青で作った"));
        assert_eq!((p.request_state(&d.worker.id, &asked.id), p.told().pop().unwrap().kind), (RequestState::Done, EventKind::Completed));
    }
}

/// 担当に頼むことは、依頼の連なりの深さに数える。超えれば何も始めず、本人に1回知らせる。
/// 担当から任せた親への質問は、任された仕事の続きなので数えない。
#[test]
fn workers_count_toward_the_depth_limit() {
    let mut p = Place::new();
    let config = p.workers.paths.config_file();
    let mut limited: Value = serde_json::from_str(&fs::read_to_string(&config).unwrap()).unwrap();
    limited["limits"] = json!({"depth": 1});
    fs::write(&config, limited.to_string()).unwrap();
    p.store = Store::open(&p.workers.paths).unwrap();
    let warned = |p: &Place, agent: &str| p.store.events(agent, 0).unwrap().iter().filter(|e| e.kind == EventKind::Monitor && e.to_agent.is_none() && e.body.contains("1 deep")).count();

    let me = p.parent.clone();
    let (_, request) = p.ask(&me, "仕事");
    let claim = p.begin(&me);
    let d = p.employ(&claim, work()).unwrap();
    let running = p.run(&d);
    let done = p.finish(running, answer(WHICH));
    assert_eq!((done.state, done.error.as_deref()), (DispatchState::WaitingInput, None));
    assert_eq!((p.told().pop().unwrap().kind, warned(&p, &d.worker.id)), (EventKind::Question, 0));

    // 別の親の依頼のために動く親は、もう担当に頼めない
    let other = p.another_parent().owner.unwrap().id().to_string();
    p.store.take_in(&claim).unwrap();
    p.act(&claim, Op::Request { to: other.clone(), request: Some(request), text: "調べて".into(), corrects: None, tasks: vec![] });
    let deep = p.begin(&other);
    for _ in 0..2 {
        assert_eq!(p.employ(&deep, work()).unwrap_err().code, "too_deep");
    }
    assert_eq!((warned(&p, &other), p.store.dispatches(None, Some(&other)).unwrap().len()), (1, 0));
}

/// 交代した後の結果と質問は新しい親に届き、新しい親は、引き継いだイベントのために担当を頼める。
#[test]
fn successor_gets_the_results_and_questions() {
    let mut p = Place::new();
    let old = p.parent.clone();
    let (event, request) = p.ask(&old, "仕事");
    let claim = p.begin(&old);
    let made = [(); 2].map(|()| p.employ(&claim, work()).unwrap());
    let running = [p.run(&made[0]), p.run(&made[1])];
    p.store.finish(&claim, "").unwrap();
    let next = p.another_parent();
    let new = next.owner.as_ref().unwrap().id().to_string();
    p.store.transfer(&Principal::Human, &old, &new).unwrap();
    // 引き継いだ担当が、何をしているかまで分かる
    let record = taken_over(&p, &new);
    let subs: Vec<_> = record["subs"].as_array().unwrap().iter().map(|s| (s["agent_id"].clone(), s["dispatch_id"].clone(), s["dispatch_state"].clone())).collect();
    assert_eq!(subs, made.each_ref().map(|d| (json!(d.worker.id), json!(d.id), json!("running"))));
    for (running, text) in running.into_iter().zip(["done", WHICH]) {
        p.finish(running, answer(text));
    }
    let got: Vec<Event> = p.store.events(&new, 0).unwrap().into_iter().filter(|e| e.from_agent.is_some() && e.to_agent.as_ref() == Some(&new)).collect();
    assert!(got.iter().any(|e| e.kind == EventKind::Completed && e.request_id.as_ref() == Some(&request)));
    let question = got.iter().find(|e| e.kind == EventKind::Question).unwrap().request_id.clone().unwrap();
    assert_eq!(p.request_state(&new, &question), RequestState::Accepted);
    let order = Order { for_id: Some(event), ..p.order("for") };
    assert_eq!(code(p.reserve_as(&agent(&old), &order)), "ok"); // 元の宛先でもある
    let (d, _) = p.reserve_as(&next, &order).unwrap();
    assert_eq!(d.for_request.as_ref(), Some(&request));
    assert_eq!(code(p.workers.stop(&mut p.store, &agent(&old), &made[0].id)), "forbidden");

    // 本人が続きを頼んだ後に、また交代しても、送り直しは前の試行を返す
    let follow = Order { worker_id: Some(made[0].worker.id.clone()), request_id: "follow".into(), prompt: "続き".into(), ..Order::default() };
    let (first, _) = p.reserve_as(&human(), &follow).unwrap();
    let last = p.another_parent().owner.unwrap().id().to_string();
    p.store.transfer(&Principal::Human, &new, &last).unwrap();
    let (again, fresh) = p.reserve_as(&human(), &follow).unwrap();
    assert!(again.id == first.id && !fresh);
}

/// 交代した親の入力にある、引き継いだものの記録。
fn taken_over(p: &Place, parent: &str) -> Value {
    let told = p.store.events(parent, 0).unwrap().into_iter().find(|e| e.body.starts_with("You took over")).unwrap().body;
    serde_json::from_str(&told[told.find("\n\n{").unwrap()..]).unwrap()
}

/// 担当の質問も、待ちの一部になる。答えを、担当の終わりまで止めれば循環する。
#[test]
fn cycle_through_a_worker_is_found() {
    let mut p = Place::new();
    let me = p.parent.clone();
    let (_, request) = p.ask(&me, "仕事");
    let claim = p.begin(&me);
    let d = p.employ(&claim, work()).unwrap();
    p.store.finish(&claim, "").unwrap();
    let running = p.run(&d);
    p.finish(running, answer(WHICH));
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
    let first = p.employ(&claim, work()).unwrap();
    let running = p.run(&first);
    assert_eq!((p.finish(running, broken("provider_error")).state, p.agent_state(&first)), (DispatchState::Failed, AgentState::Failed));
    let worker = first.worker.id.clone();
    p.store.finish(&claim, "").unwrap();
    p.store.take_in(&claim).unwrap();
    p.act(&claim, Op::Request { to: worker.clone(), request: None, text: "もう一度".into(), corrects: None, tasks: vec![] });
    let second = p.go_on().remove(0);
    assert!(second.id != first.id && second.for_request.is_some());
    let running = p.run(&second);
    assert!(running.prompt.contains("もう一度"));

    // 動いている途中に頼んだものは、次の入力になる
    let send = crate::store::Send { to: worker.clone(), key: "busy".into(), text: "ついでに".into(), ..Default::default() };
    assert_eq!(p.store.send(&Principal::Human, Channel::Cli, &send).unwrap().applies, Some(Applies::NextInput));
    p.workers.stop(&mut p.store, &human(), &second.id).unwrap();
    assert_eq!((p.finish(running, Response::default()).state, p.agent_state(&first)), (DispatchState::Cancelled, AgentState::Stopped));
    p.store.take_in(&claim).unwrap();
    let (caller, order) = (agent(&me), p.order_of(&me, &json!({"worker_id": worker, "prompt": "続き"})));
    assert_eq!(code(p.reserve_as(&caller, &order)), STOPPED);
    let saved = save(&mut p.store, &caller, &order).unwrap();
    assert_eq!(save(&mut p.store, &caller, &order).unwrap()["event_id"], saved["event_id"]); // 送り直しても1つ
    assert_eq!((saved["dispatch_id"].clone(), saved["state"].as_str(), saved["applies"].as_str()), (Value::Null, Some("saved"), Some("waiting_resume")));
    assert!(p.go_on().is_empty() && p.store.active_dispatches().unwrap().is_empty());
    p.store.resume(&Principal::Human, &worker).unwrap();
    for text in ["ついでに", "続き"] {
        let d = p.go_on().remove(0);
        let running = p.run(&d);
        assert!(running.prompt.contains(text), "{text}");
        assert_eq!(p.finish(running, answer("done")).state, DispatchState::Succeeded);
    }
    assert_eq!(p.agent_state(&first), AgentState::Idle);
}

/// 親の依頼のための edit にも、Task の照合と worktree の決まりが効く。Task のある edit も、質問に答えれば、前の照合のまま続く。
#[test]
fn parents_keep_the_rules_of_edit() {
    let mut p = Place::new();
    let me = p.parent.clone();
    p.ask(&me, "仕事");
    let claim = p.begin(&me);
    let start = p.plan(&claim, "worker_task_start", json!({"task": 7}));
    let ticket = p.workers.call(&mut p.store, &claim, &start).unwrap()["ticket"].clone();
    let edit = |p: &Place, more: Value| {
        let report: Value = serde_json::from_str(&reading(p, "+0 seconds", json!({"ticket": ticket}))).unwrap();
        let mut input = work();
        input["mode"] = json!("edit");
        input["task_next"] = json!([7]);
        input["task_report"] = json!([report]);
        more.as_object().unwrap().iter().for_each(|(k, v)| input[k] = v.clone());
        input
    };
    let wrong = edit(&p, json!({"task_report": []}));
    assert_eq!(code(p.employ(&claim, wrong)), "conflict");
    fs::create_dir(p.root.join("nested/.git")).unwrap();
    let wrong = edit(&p, json!({"cwd": "nested"}));
    assert!(p.employ(&claim, wrong).unwrap_err().message.contains("worktree add"));
    let right = edit(&p, json!({}));
    let d = p.employ(&claim, right).unwrap();
    let running = p.run(&d);
    p.finish(running, answer(WHICH));
    p.store.take_in(&claim).unwrap();
    let asked = p.told().pop().unwrap();
    p.act(&claim, Op::Complete { request: asked.request_id.unwrap(), done: true, text: "左".into() });
    assert_eq!(p.go_on().remove(0).tasks, [7]);
}

/// 書く担当を動かせるか。承認が要る親は read-only だけ。製品の親には meme-flow の権限が無く、許すかは製品の側で決まる。
#[test]
fn who_can_use_workers_that_write() {
    let mut p = Place::new();
    let me = p.parent.clone();
    fs::create_dir(p.root.join(".git")).unwrap();
    for (runner, permissions, all) in [("native", r#"["read","write:approval"]"#, false), ("native", "[]", false), ("claude", "[]", true)] {
        p.db.execute("UPDATE agents SET runner=?,permissions=? WHERE id=?", [runner, permissions, &me]).unwrap();
        for mode in ["read-only", "inspect", "task"] {
            let order = Order { mode: mode.into(), ..p.order(&new_id()) };
            let (d, _) = match p.reserve(&order) {
                Ok(made) => made,
                Err(e) => {
                    assert!(e.code == "forbidden" && !all && mode != "read-only", "{runner} {permissions} {mode}: {e}");
                    continue;
                }
            };
            assert!(all || mode == "read-only", "{runner} {permissions} {mode}");
            p.end(&d);
        }
        // worktree も、断られる親のためには作らない
        let order = Order { mode: "edit".into(), worktree: Some("x".into()), ..p.order(&new_id()) };
        assert_eq!(p.reserve(&order).unwrap_err().code, if all { "invalid" } else { "forbidden" });
        assert!(!p.root.join(".claude").exists());
    }
}
