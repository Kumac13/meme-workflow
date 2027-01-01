//! 製品の CLI で開く親の、記録と、中からの操作。起動したという記録だけを作り、製品もその代わりも動かさない。
//! 起動に進むコマンド(parent open --provider、製品の親の session handoff と agent resume)と external::open は、ここでは呼ばない。

mod common;

use common::Home;
use meme_flow::config::Project;
use meme_flow::external::command::Start;
use meme_flow::external::process::Processes;
use meme_flow::external::tmux::Place;
use meme_flow::external::{Provider, Seen, Status};
use meme_flow::store::external::{Act, Reserve};
use meme_flow::store::{Claim, Limits, Op, Send, Sent, Store, Successor};
use meme_flow::types::*;
use serde_json::{Value, json};

fn project(home: &Home) -> Project {
    Project { name: "demo".into(), root: home.path().join("demo"), subdirs: vec![], default_model: String::new(), description: String::new(), skills: vec![] }
}

fn start(project: &Project, agent: &str, conversation: Option<&str>) -> Start {
    Start {
        agent: agent.into(),
        run: new_id(),
        cwd: project.root.clone(),
        provider: Provider::Codex,
        conversation: conversation.map(String::from),
        resume: false,
        model: String::new(),
        prompt: None,
    }
}

/// 起動の記録だけを作る。何も動かさない。返すのは、その起動として書く権利。
fn launch(store: &mut Store, project: &Project, agent: &str) -> Claim {
    launch_in(store, project, agent, 1, "then")
}

/// pid のプロセスで開いた、という記録を作る。
fn launch_in(store: &mut Store, project: &Project, agent: &str, pid: u32, started: &str) -> Claim {
    let (start, before) = (start(project, agent, None), store.external(agent).unwrap());
    store.reserve_external(&Principal::Human, &Reserve { project, start: &start, before: before.as_ref(), last: false }).unwrap();
    assert_eq!(store.external_claim(agent, &start.run).unwrap_err().code, "busy");
    let place = Place { socket: "/nowhere".into(), pane: "%1".into() };
    store.launched(agent, &start.run, &place, Some(pid), started).unwrap();
    store.external_claim(agent, &start.run).unwrap()
}

fn record(store: &mut Store, project: &Project) -> String {
    launch(store, project, &new_id()).agent.id
}

fn seen(store: &mut Store, agent: &str, status: Status) {
    let before = store.external(agent).unwrap().unwrap();
    store.observed(agent, &before, &Seen { status, conversation: None, exit: None, place: None }).unwrap();
}

/// 本人からの依頼。(イベント, 依頼)
fn ask(store: &mut Store, to: &str, text: &str) -> (String, String) {
    let send = Send { to: to.into(), key: new_id(), text: text.into(), ..Send::default() };
    let event = store.send(&Principal::Human, Channel::Cli, &send).unwrap().event;
    (event.id, event.request_id.unwrap())
}

fn code<T: std::fmt::Debug>(result: Result<T>) -> &'static str {
    result.unwrap_err().code
}

const ALL: i64 = i64::MAX;

#[test]
fn a_conversation_belongs_to_one_parent() {
    let home = Home::new();
    let (mut store, project) = (home.store(), project(&home));
    let (first, second) = (record(&mut store, &project), record(&mut store, &project));
    for id in [&first, &second] {
        let before = store.external(id).unwrap().unwrap();
        store.observed(id, &before, &Seen { status: Status::Idle, conversation: Some("same".into()), exit: None, place: None }).unwrap();
    }
    assert_eq!(store.external(&first).unwrap().unwrap().conversation.as_deref(), Some("same"));
    assert_eq!(store.external(&second).unwrap().unwrap().conversation, None);

    // 同じ記録を見て開こうとした2つのうち、引き受けるのは1つだけ
    let before = store.external(&first).unwrap();
    let start = start(&project, &first, Some("same"));
    let reserve = Reserve { project: &project, start: &start, before: before.as_ref(), last: true };
    store.reserve_external(&Principal::Human, &reserve).unwrap();
    assert_eq!(store.reserve_external(&Principal::Human, &reserve).unwrap_err().code, "busy");
    assert_eq!(store.reserve_external(&Principal::Agent { id: second }, &reserve).unwrap_err().code, "forbidden");
}

/// 送る・答える・取り消すは、その依頼のためのものとして残り、同じキーでは1回だけ行う。
#[test]
fn acts_for_its_own_requests() {
    let home = Home::new();
    let (mut store, project) = (home.store(), project(&home));
    let claim = launch(&mut store, &project, &new_id());
    let me = claim.agent.id.clone();
    let other = store.create_parent(&Principal::Human, &project, "m", &project.root, &[]).unwrap().id;
    let to_other = |text, for_request| Act::Send { to: &other, for_request, corrects: None, text };
    let purpose = |store: &Store, sent: &Sent| store.request(sent.event.request_id.as_ref().unwrap()).unwrap().for_request;

    // 読むまでは、依頼を始めていない。読めば受け取ったことになるが、終わりにはならない
    let (asked, mine) = ask(&mut store, &me, "調べる");
    let unbound = store.act_external(&claim, "0", &to_other("画面で頼まれた", None)).unwrap();
    assert_eq!(purpose(&store, &unbound), None);
    store.external_read(&claim, ALL).unwrap();
    let delivery = store.event(&asked).unwrap().delivery.unwrap();
    assert_eq!((delivery.presented_run.as_ref(), delivery.received_at.is_some(), delivery.handled_at), (Some(&claim.run), true, None));
    assert_eq!(store.request(&mine).unwrap().state, RequestState::Working);

    // 開いている依頼が1つなら、それに結ぶ。送り直しは前の結果を返す
    let sent = store.act_external(&claim, "1", &to_other("頼む", None)).unwrap();
    assert_eq!((sent.event.origin, sent.event.from_run.as_ref(), purpose(&store, &sent).as_ref()), (Origin::Agent, Some(&claim.run), Some(&mine)));
    let again = store.act_external(&claim, "1", &to_other("頼む", None)).unwrap();
    assert_eq!((&again.event.id, again.duplicate), (&sent.event.id, true));
    assert_eq!(code(store.act_external(&claim, "1", &to_other("別", None))), "conflict");

    // 2つ以上あれば、どれのためかを決めない
    let (second_event, second) = ask(&mut store, &me, "もう1つ");
    store.external_read(&claim, ALL).unwrap();
    assert_eq!(code(store.act_external(&claim, "2", &to_other("どれ", None))), "invalid_input");
    let for_second = store.act_external(&claim, "2", &to_other("どれ", Some(&second))).unwrap();
    assert_eq!(purpose(&store, &for_second).as_ref(), Some(&second));

    // 頼んだものを待っている間は答えられない。取り消せるのは、自分が頼んだものだけ
    let answer = Act::Reply { to_event: &asked, text: "済み" };
    assert_eq!(code(store.act_external(&claim, "3", &answer)), "conflict");
    assert_eq!(code(store.act_external(&claim, "4", &Act::Cancel { request: &second, text: "やめる" })), "forbidden");
    let child = sent.event.request_id.clone().unwrap();
    for duplicate in [false, true] {
        assert_eq!(store.act_external(&claim, "4", &Act::Cancel { request: &child, text: "やめる" }).unwrap().duplicate, duplicate);
    }
    assert_eq!(store.request(&child).unwrap().state, RequestState::Cancelled);

    // 読んでいない訂正があれば、答えにしない
    let fix = Send { to: me.clone(), key: new_id(), text: "こちらを調べる".into(), corrects: Some(asked.clone()), tasks: vec![] };
    let fixed = store.send(&Principal::Human, Channel::Cli, &fix).unwrap().event.id;
    assert_eq!(code(store.act_external(&claim, "3", &answer)), "conflict");
    store.external_read(&claim, ALL).unwrap();
    for duplicate in [false, true] {
        assert_eq!(store.act_external(&claim, "3", &answer).unwrap().duplicate, duplicate);
    }
    assert_eq!(store.request(&mine).unwrap().state, RequestState::Done);
    for event in [&asked, &fixed] {
        assert_eq!(store.event(event).unwrap().delivery.unwrap().outcome.as_deref(), Some("done"));
    }

    // 頼んだものの答えに返信しても、自分の依頼は終わらない
    store.start_manager("m", 1).unwrap();
    let run = store.claim("m").unwrap().unwrap();
    store.take_in(&run).unwrap();
    let done = Op::Complete { request: for_second.event.request_id.clone().unwrap(), done: true, text: "答え".into() };
    store.act_with_key(&run, "k", &done).unwrap();
    store.external_read(&claim, ALL).unwrap();
    let back = store.events(&me, 0).unwrap().into_iter().rfind(|e| e.kind == EventKind::Reply && e.from_agent.as_ref() == Some(&other)).unwrap();
    assert_eq!(code(store.act_external(&claim, "5", &Act::Reply { to_event: &back.id, text: "了解" })), "invalid_input");
    assert_eq!(store.request(&second).unwrap().state, RequestState::Working);
    store.act_external(&claim, "6", &Act::Reply { to_event: &second_event, text: "済み" }).unwrap();
    assert!(store.event(&back.id).unwrap().delivery.unwrap().handled_at.is_some());

    // 本人としては送れない。実行の権利を通さない入口も、エージェントを断る
    let direct = Send { to: other.clone(), key: "7".into(), text: "t".into(), ..Send::default() };
    assert_eq!(code(store.send(&Principal::Agent { id: me }, Channel::Cli, &direct)), "forbidden");
}

/// 開き直した後の前の起動と、交代した前の親は、何も書けない。移した配送は、後の親だけが読む。
#[test]
fn old_launches_and_predecessors_cannot_write() {
    let home = Home::new();
    let (mut store, project) = (home.store(), project(&home));
    let old = launch(&mut store, &project, &new_id());
    let (from, to) = (old.agent.id.clone(), record(&mut store, &project));
    let (event, request) = ask(&mut store, &from, "調べる");
    let send = Act::Send { to: &to, for_request: None, corrects: None, text: "t" };
    seen(&mut store, &from, Status::Ended);
    assert_eq!(code(store.act_external(&old, "1", &send)), "stale");
    let new = launch(&mut store, &project, &from);
    for refused in [store.external_read(&old, ALL), store.act_external(&old, "1", &send).map(drop), store.external_claim(&from, &old.run).map(drop)] {
        assert_eq!(code(refused), "stale");
    }
    store.external_read(&new, ALL).unwrap();
    store.act_external(&new, "1", &send).unwrap();

    // 質問を持つ native の親からも、依頼と一緒に引き取れる。取り下げは、引き取った親ができる
    store.start_manager("m", 1).unwrap();
    let native = store.create_parent(&Principal::Human, &project, "m", &project.root, &[]).unwrap().id;
    let (_, blocked) = ask(&mut store, &native, "書く");
    let run = store.claim("m").unwrap().unwrap();
    store.take_in(&run).unwrap();
    let question = store.ask(&run, None, "書く前", "どちらですか").unwrap().id;
    store.transfer(&Principal::Human, &native, &to).unwrap();
    let now = store.external(&to).unwrap().unwrap().run.unwrap();
    let successor = store.external_claim(&to, &now).unwrap();
    store.external_read(&successor, ALL).unwrap();
    for duplicate in [false, true] {
        assert_eq!(store.act_external(&successor, "w", &Act::Withdraw { question: &question }).unwrap().duplicate, duplicate);
    }
    assert!(store.open_questions(&to).unwrap().is_empty());
    assert_eq!(store.request(&blocked).unwrap().state, RequestState::Working);

    store.transfer(&Principal::Human, &from, &to).unwrap();
    let refused = store.act_external(&new, "2", &send).unwrap_err();
    assert!(refused.code == "stale" && refused.message.contains(&to), "{refused}");
    assert_eq!(code(store.external_read(&new, ALL)), "stale");
    seen(&mut store, &from, Status::Idle);
    assert_eq!(store.agent(&from).unwrap().state, AgentState::Stopped);
    assert_eq!(store.event(&event).unwrap().delivery.unwrap().presented_run, None);
    store.external_read(&successor, ALL).unwrap();
    let delivery = store.event(&event).unwrap().delivery.unwrap();
    assert_eq!((delivery.agent_id, delivery.original_agent, delivery.presented_run), (to, from, Some(now)));
    assert_eq!(store.request(&request).unwrap().state, RequestState::Working);
}

/// 依頼のために頼んだものが返らず、相手もこちらを待っていれば、循環待ちになる。製品が動いている間は決めない。
#[test]
fn waiting_for_each_other_is_found() {
    let home = Home::new();
    let (mut store, project) = (home.store(), project(&home));
    store.start_manager("m", 1).unwrap();
    let claim = launch(&mut store, &project, &new_id());
    let me = claim.agent.id.clone();
    let other = store.create_parent(&Principal::Human, &project, "m", &project.root, &[]).unwrap().id;
    let (_, mine) = ask(&mut store, &me, "調べる");
    store.external_read(&claim, ALL).unwrap();
    let sent = store.act_external(&claim, "1", &Act::Send { to: &other, for_request: None, corrects: None, text: "先にそちら" }).unwrap();
    let run = store.claim("m").unwrap().unwrap();
    store.take_in(&run).unwrap();
    store.act_with_key(&run, "h", &Op::Hold { request: sent.event.request_id.unwrap(), on: mine.clone() }).unwrap();
    store.finish(&run, "").unwrap();
    seen(&mut store, &me, Status::Busy);
    assert!(store.cycles().unwrap().is_empty());
    seen(&mut store, &me, Status::Idle);
    assert_eq!(store.request(&mine).unwrap().state, RequestState::WaitingReply);
    assert_eq!(store.cycles().unwrap().len(), 1);
}

/// 管理プロセスは、製品で動く親の入力を作らず、同時実行の枠にも数えない。native の親には作る。
#[test]
fn the_manager_leaves_them_alone() {
    let home = Home::new();
    let (mut store, project) = (home.store(), project(&home));
    let external = record(&mut store, &project);
    let native = store.create_parent(&Principal::Human, &project, "m", &project.root, &[]).unwrap().id;
    store.start_manager("m", std::process::id()).unwrap();
    for to in [&external, &native] {
        let send = Send { to: to.clone(), key: to.clone(), text: "t".into(), corrects: None, tasks: vec![] };
        store.send(&Principal::Program, Channel::Cli, &send).unwrap();
    }
    seen(&mut store, &external, Status::Busy);
    let one = Limits { running: 1, per_project: 1, ..Limits::default() };
    assert_eq!(store.claim_within("m", &one).unwrap().unwrap().agent.id, native);
    seen(&mut store, &external, Status::Idle);
    assert!(store.claim("m").unwrap().is_none());
    store.start_manager("n", std::process::id()).unwrap();
    let runs = store.runs(&external, 9).unwrap();
    assert_eq!((runs.as_array().unwrap().len(), &runs[0]["manager_id"], &runs[0]["state"]), (1, &json!("external"), &json!("running")));
    assert_eq!(store.last_parent(&project).unwrap().unwrap().id, native);
    assert_eq!(store.last_parent_on(&project.root, "native").unwrap().unwrap().id, native);
    assert_eq!(store.last_parent_on(&project.root, "codex").unwrap().unwrap().id, external);
}

/// 起動できなかったものと、すぐ終わったものの記録。引き継ぎで渡した依頼は、開けなくても残る。
#[test]
fn failed_launches_are_recorded() {
    let home = Home::new();
    let (mut store, project) = (home.store(), project(&home));
    let reserve = |store: &mut Store, agent: &str, last| {
        let (start, before) = (start(&project, agent, None), store.external(agent).unwrap());
        store.reserve_external(&Principal::Human, &Reserve { project: &project, start: &start, before: before.as_ref(), last }).map(|()| start.run)
    };
    let fail = |store: &mut Store, agent: &str| {
        let before = store.external(agent).unwrap().unwrap();
        store.observed(agent, &before, &Seen { status: Status::Ended, conversation: None, exit: Some(3), place: None }).unwrap();
    };

    // 最後の親が無いと見て、2つが同時に作ろうとしても、できるのは1つ。作ったばかりなら、失敗すれば消す
    let id = new_id();
    let run = reserve(&mut store, &id, true).unwrap();
    assert_eq!(reserve(&mut store, &new_id(), true).unwrap_err().code, "busy");
    store.release_external(&id, &run, true).unwrap();
    assert!(store.agents().unwrap().is_empty());

    // 前からある親は、起動できなくても消さない。すぐ終わったものは、終了値を残す
    launch(&mut store, &project, &id);
    fail(&mut store, &id);
    let run = reserve(&mut store, &id, false).unwrap();
    store.release_external(&id, &run, false).unwrap();
    assert_eq!(store.external(&id).unwrap().unwrap().status, Status::Ended);
    let runs = store.runs(&id, 9).unwrap();
    assert_eq!((runs.as_array().unwrap().len(), &runs[0]["state"], &runs[0]["error"]), (1, &json!("failed"), &json!("codex ended with status 3")));

    // 引き継ぎのやり直しは、同じ親で行う。一度開けたものと、本人が止めたものは、やり直さない
    let next = Successor { title: "続き".into(), project: project.clone(), model: String::new(), cwd: project.root.clone(), permissions: vec![] };
    let handoff = |store: &mut Store| store.handoff_on("codex", &Principal::Program, Some(&id), &next, "h", "d", "直す").unwrap();
    let handed = handoff(&mut store);
    let heir = &handed.agent_id;
    assert_eq!((handed.source_agent.as_ref(), handed.duplicate, store.agent(heir).unwrap().runner.as_str()), (Some(&id), false, "codex"));
    assert!(store.handed_over(heir).unwrap() && store.handoff_unstarted(heir).unwrap());
    launch(&mut store, &project, heir);
    assert!(!store.handoff_unstarted(heir).unwrap());
    fail(&mut store, heir);
    assert!(handoff(&mut store).duplicate && store.handoff_unstarted(heir).unwrap());
    launch(&mut store, &project, heir);
    store.stop(&Principal::Human, heir).unwrap();
    seen(&mut store, heir, Status::Ended);
    assert!(!store.handoff_unstarted(heir).unwrap());
    assert_eq!((store.agents().unwrap().len(), store.requests(heir).unwrap()[0].state), (2, RequestState::Accepted));
}

/// 記録したプロセスの中から動かしたコマンドは、その親のもの。ここでは、この試験のプロセスを、開いた製品とみなさせる。
#[test]
fn commands_from_inside_belong_to_the_parent() {
    let home = Home::new();
    assert_eq!(home.run(&["project", "add", home.path().join("demo").to_str().unwrap()], "").exit, 0);
    let (mut store, project) = (home.store(), project(&home));
    let pid = std::process::id();
    let started = Processes::read().unwrap().get(pid).unwrap().started.clone();
    let claim = launch_in(&mut store, &project, &new_id(), pid, &started);
    let (id, other) = (claim.agent.id.clone(), record(&mut store, &project));
    let say = |agent: &str, run: &str, args: &[&str]| -> Value {
        let mut command = home.command(&[args, &["--json"]].concat());
        serde_json::from_slice(&command.env("MEME_FLOW_AGENT", agent).env("MEME_FLOW_RUN", run).output().unwrap().stdout).unwrap()
    };
    let inside = |args: &[&str]| say(&id, &claim.run, args);

    let current = inside(&["project", "current"]);
    assert_eq!((&current["data"]["reason"], &current["data"]["parent_id"]), (&json!("parent"), &json!(id)));
    let (event, _) = ask(&mut store, &id, "依頼");
    let seq = store.event(&event).unwrap().seq.to_string();
    assert_eq!(inside(&["events", "ack", "--agent", &id, "--through", &seq])["ok"], true);
    assert_eq!(inside(&["events", "--agent", &id, "--after", "0"])["data"]["events"][0]["status"], "received");
    let reply = inside(&["agent", "reply", "--in-reply-to", &event, "--request-id", "r", "--text", "済み"]);
    assert_eq!((&reply["data"]["origin"], &reply["data"]["from"]), (&json!("agent"), &json!(id)));
    let sent = inside(&["agent", "send", "--to", &other, "--request-id", "s", "--text", "頼む"]);
    assert_eq!((&sent["data"]["origin"], &sent["data"]["from"]), (&json!("agent"), &json!(id)));
    let cancel = inside(&["agent", "cancel", "--request", sent["data"]["request_id"].as_str().unwrap(), "--request-id", "c", "--text", "やめる"]);
    assert_eq!(cancel["data"]["kind"], "cancel");
    assert_eq!(inside(&["agent", "withdraw", "--question", &event, "--request-id", "w"])["error"]["code"], "not_found");
    assert_eq!(inside(&["agent", "stop", &id])["error"]["code"], "forbidden");
    let shown = home.run(&["agent", "show", &id, "--json"], "").json();
    assert_eq!(shown["data"]["requests"][0]["state"], "done");

    // 名乗るだけでは、その親にならない。開き直した後は、前の起動から残ったコマンドに書かせない
    let run = store.external(&other).unwrap().unwrap().run.unwrap();
    assert_eq!(say(&other, &run, &["doctor"])["data"]["caller"]["origin"], "program");
    seen(&mut store, &id, Status::Ended);
    let new = launch_in(&mut store, &project, &id, pid, &started);
    let send = ["agent", "send", "--to", &other, "--request-id", "late", "--text", "t"];
    assert_eq!(inside(&send)["error"]["code"], "stale");
    assert_eq!(say(&id, &new.run, &send)["data"]["origin"], "agent");
}
