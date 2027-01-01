//! 製品の CLI で開く親の、記録と、中からの操作。起動したという記録だけを作り、製品もその代わりも動かさない。
//! 起動に進むコマンド(parent open --provider、製品の親の session handoff と agent resume)と external::open は、ここでは呼ばない。

mod common;

use common::Home;
use meme_flow::config::Project;
use meme_flow::external::command::Start;
use meme_flow::external::tmux::Place;
use meme_flow::external::{Provider, Seen, Status};
use meme_flow::store::external::{Act, Reserve};
use meme_flow::store::{Claim, Event, Limits, NewMaster, NewSub, Op, Send, Sent, Store, Successor, WaitState};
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
    let (start, before) = (start(project, agent, None), store.external(agent).unwrap());
    store.reserve_external(&Principal::Human, &Reserve { project, start: &start, before: before.as_ref(), last: false }).unwrap();
    assert_eq!(store.external_claim(agent, &start.run).unwrap_err().code, "busy");
    let place = Place { socket: "/nowhere".into(), pane: "%1".into() };
    store.launched(agent, &start.run, &place, Some(1), "then").unwrap();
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

fn act(store: &mut Store, claim: &Claim, key: &str, act: &Act) -> Result<Sent> {
    store.act_external(claim, key, act).map(|(sent, _)| sent)
}

/// いまの起動として書く権利。
fn now(store: &Store, agent: &str) -> Claim {
    store.external_claim(agent, &store.external(agent).unwrap().unwrap().run.unwrap()).unwrap()
}

/// agent に届いた、meme-flow からの知らせ。
fn told(store: &Store, agent: &str) -> Vec<Event> {
    store.events(agent, 0).unwrap().into_iter().filter(|e| e.kind == EventKind::Monitor && e.to_agent.as_deref() == Some(agent)).collect()
}

fn code<T: std::fmt::Debug>(result: Result<T>) -> &'static str {
    result.unwrap_err().code
}

const ALL: i64 = i64::MAX;

/// 届いたものを出して、全部読んだことにする。
fn read(store: &mut Store, claim: &Claim) -> Result<()> {
    store.external_show(claim, 0)?;
    store.external_read(claim, ALL)
}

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

    // 新しい会話で始めるときも、その ID が分かるまで、前の ID を残す
    store.release_external(&first, &start.run, false).unwrap();
    let before = store.external(&first).unwrap();
    let fresh = self::start(&project, &first, None);
    store.reserve_external(&Principal::Human, &Reserve { project: &project, start: &fresh, before: before.as_ref(), last: false }).unwrap();
    assert_eq!(store.external(&first).unwrap().unwrap().conversation.as_deref(), Some("same"));
    // 遅れて、引き受けを失った起動は、記録されない
    let place = Place { socket: "/nowhere".into(), pane: "%9".into() };
    assert_eq!(code(store.launched(&first, &start.run, &place, None, "")), "conflict");
    store.launched(&first, &fresh.run, &place, None, "").unwrap();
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
    let unbound = act(&mut store, &claim,"0", &to_other("画面で頼まれた", None)).unwrap();
    assert_eq!(purpose(&store, &unbound), None);
    read(&mut store, &claim).unwrap();
    let delivery = store.event(&asked).unwrap().delivery.unwrap();
    assert_eq!((delivery.presented_run.as_ref(), delivery.received_at.is_some(), delivery.handled_at), (Some(&claim.run), true, None));
    assert_eq!(store.request(&mine).unwrap().state, RequestState::Working);

    // 開いている依頼が1つなら、それに結ぶ。送り直しは前の結果を返す
    let sent = act(&mut store, &claim,"1", &to_other("頼む", None)).unwrap();
    assert_eq!((sent.event.origin, sent.event.from_run.as_ref(), purpose(&store, &sent).as_ref()), (Origin::Agent, Some(&claim.run), Some(&mine)));
    let again = act(&mut store, &claim,"1", &to_other("頼む", None)).unwrap();
    assert_eq!((&again.event.id, again.duplicate), (&sent.event.id, true));
    assert_eq!(code(act(&mut store, &claim,"1", &to_other("別", None))), "conflict");

    // 2つ以上あれば、どれのためかを決めない
    let (second_event, second) = ask(&mut store, &me, "もう1つ");
    read(&mut store, &claim).unwrap();
    assert_eq!(code(act(&mut store, &claim,"2", &to_other("どれ", None))), "invalid_input");
    let for_second = act(&mut store, &claim,"2", &to_other("どれ", Some(&second))).unwrap();
    assert_eq!(purpose(&store, &for_second).as_ref(), Some(&second));

    // 頼んだものを待っている間は答えられない。取り消せるのは、自分が頼んだものだけ
    let answer = Act::Reply { to_event: &asked, done: true, text: "済み" };
    assert_eq!(code(act(&mut store, &claim,"3", &answer)), "conflict");
    assert_eq!(code(act(&mut store, &claim,"4", &Act::Cancel { request: &second, text: "やめる" })), "forbidden");
    let child = sent.event.request_id.clone().unwrap();
    for duplicate in [false, true] {
        assert_eq!(act(&mut store, &claim,"4", &Act::Cancel { request: &child, text: "やめる" }).unwrap().duplicate, duplicate);
    }
    assert_eq!(store.request(&child).unwrap().state, RequestState::Cancelled);

    // 読んでいない訂正があれば、答えにしない
    let fix = Send { to: me.clone(), key: new_id(), text: "こちらを調べる".into(), corrects: Some(asked.clone()), tasks: vec![] };
    let fixed = store.send(&Principal::Human, Channel::Cli, &fix).unwrap().event.id;
    assert_eq!(code(act(&mut store, &claim,"3", &answer)), "conflict");
    read(&mut store, &claim).unwrap();
    for duplicate in [false, true] {
        assert_eq!(act(&mut store, &claim,"3", &answer).unwrap().duplicate, duplicate);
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
    read(&mut store, &claim).unwrap();
    let back = store.events(&me, 0).unwrap().into_iter().rfind(|e| e.kind == EventKind::Reply && e.from_agent.as_ref() == Some(&other)).unwrap();
    assert_eq!(code(act(&mut store, &claim,"5", &Act::Reply { to_event: &back.id, done: true, text: "了解" })), "invalid_input");
    assert_eq!(store.request(&second).unwrap().state, RequestState::Working);
    act(&mut store, &claim,"6", &Act::Reply { to_event: &second_event, done: true, text: "済み" }).unwrap();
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
    assert_eq!(code(act(&mut store, &old,"1", &send)), "stale");
    let new = launch(&mut store, &project, &from);
    for refused in [read(&mut store, &old), act(&mut store, &old,"1", &send).map(drop), store.external_claim(&from, &old.run).map(drop)] {
        assert_eq!(code(refused), "stale");
    }
    read(&mut store, &new).unwrap();
    act(&mut store, &new,"1", &send).unwrap();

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
    read(&mut store, &successor).unwrap();
    for duplicate in [false, true] {
        assert_eq!(act(&mut store, &successor,"w", &Act::Withdraw { question: &question }).unwrap().duplicate, duplicate);
    }
    assert!(store.open_questions(&to).unwrap().is_empty());
    assert_eq!(store.request(&blocked).unwrap().state, RequestState::Working);

    store.transfer(&Principal::Human, &from, &to).unwrap();
    let refused = act(&mut store, &new,"2", &send).unwrap_err();
    assert!(refused.code == "stale" && refused.message.contains(&to), "{refused}");
    assert_eq!(code(read(&mut store, &new)), "stale");
    seen(&mut store, &from, Status::Idle);
    assert_eq!(store.agent(&from).unwrap().state, AgentState::Stopped);
    assert_eq!(store.event(&event).unwrap().delivery.unwrap().presented_run, None);
    read(&mut store, &successor).unwrap();
    let delivery = store.event(&event).unwrap().delivery.unwrap();
    assert_eq!((delivery.agent_id, delivery.original_agent, delivery.presented_run), (to, from, Some(now)));
    assert_eq!(store.request(&request).unwrap().state, RequestState::Working);
}

/// 引き継いだ訂正は、読んだ位置より前の番号でも見せる。受け取ったことになるのは見せたものだけで、大きな番号で ack しても変わらない。
#[test]
fn only_what_was_shown_is_received() {
    let home = Home::new();
    let (mut store, project) = (home.store(), project(&home));
    let from = launch(&mut store, &project, &new_id());
    let (asked, _) = ask(&mut store, &from.agent.id, "赤で書く");
    read(&mut store, &from).unwrap();
    let fix = Send { to: from.agent.id.clone(), key: new_id(), text: "やはり青で".into(), corrects: Some(asked.clone()), tasks: vec![] };
    let fix = store.send(&Principal::Human, Channel::Cli, &fix).unwrap().event;

    let to = launch(&mut store, &project, &new_id());
    let me = to.agent.id.clone();
    let (_, other) = ask(&mut store, &me, "別の件");
    read(&mut store, &to).unwrap();
    let position = store.ack(&Principal::Agent { id: me.clone() }, &me, ALL).unwrap();
    assert!(position > fix.seq);
    store.transfer(&Principal::Human, &from.agent.id, &me).unwrap();

    // 見せる前に、番号だけを進めても、受け取ったことにはならない
    let received = |store: &Store, id: &str| store.event(id).unwrap().delivery.unwrap().received_at.is_some();
    store.external_read(&to, ALL).unwrap();
    assert!(!received(&store, &fix.id));
    let shown: Vec<String> = store.external_show(&to, position).unwrap().into_iter().map(|e| e.id).collect();
    assert!(shown.starts_with(&[asked.clone(), fix.id.clone()]), "{shown:?}");
    // 見せただけで、読んだと言われるまでは、答えにしない。その後に届いたものは、まだ見せていない
    let reply = Act::Reply { to_event: &asked, done: true, text: "赤で書いた" };
    assert_eq!(code(act(&mut store, &to, "1", &reply)), "conflict");
    let (late, _) = ask(&mut store, &me, "後から");
    store.external_read(&to, ALL).unwrap();
    assert!(received(&store, &fix.id) && !received(&store, &late));
    act(&mut store, &to, "1", &reply).unwrap();
    assert_eq!(store.external_show(&to, ALL).unwrap().into_iter().map(|e| e.id).collect::<Vec<_>>(), [late]);

    // できなかったと答えれば、依頼は失敗として終わる
    let event = store.request(&other).unwrap().event_id;
    let failed = act(&mut store, &to, "2", &Act::Reply { to_event: &event, done: false, text: "権限が無い" }).unwrap();
    assert_eq!((failed.event.kind, store.request(&other).unwrap().state), (EventKind::Failed, RequestState::Failed));
}

/// 管理プロセスが動かすエージェントと同じ決まり。読んでいない返事、深さの上限、止まった相手、キーの照合の順。
#[test]
fn the_same_rules_apply_inside_a_product() {
    let home = Home::new();
    std::fs::create_dir_all(home.paths().config).unwrap();
    std::fs::write(home.paths().config_file(), json!({"limits": {"depth": 1, "exchanges": 1}}).to_string()).unwrap();
    let (mut store, project) = (home.store(), project(&home));
    store.start_manager("m", 1).unwrap();
    let claim = launch(&mut store, &project, &new_id());
    let me = claim.agent.id.clone();
    let native = store.create_parent(&Principal::Human, &project, "m", &project.root, &[]).unwrap().id;
    ask(&mut store, &native, "調べる");
    let run = store.claim("m").unwrap().unwrap();
    store.take_in(&run).unwrap();
    store.act_with_key(&run, "a", &Op::Request { to: me.clone(), request: None, text: "頼む".into(), corrects: None, tasks: vec![] }).unwrap();
    read(&mut store, &claim).unwrap();
    let mine = store.requests(&me).unwrap().remove(0);

    // 深さの上限を超えたものは送られず、本人に1回だけ知らせる
    let third = store.create_parent(&Principal::Human, &project, "m", &project.root, &[]).unwrap().id;
    let deeper = Act::Send { to: &third, for_request: None, corrects: None, text: "さらに" };
    for _ in 0..2 {
        assert_eq!(code(act(&mut store, &claim, "1", &deeper)), "too_deep");
    }
    assert!(store.requests(&third).unwrap().is_empty());
    let notices: Vec<Event> = store.events(&me, 0).unwrap().into_iter().filter(|e| e.kind == EventKind::Monitor && e.to_agent.is_none()).collect();
    assert_eq!((notices.len(), notices[0].request_id.as_ref()), (1, Some(&mine.id)));

    // 読んでいない返事があれば、訂正でなくても、答えにしない。キーの照合は、ほかの判定より先
    let question = store.ask(&run, None, "s", "本人への質問").unwrap();
    store.reply(&Principal::Human, Channel::Cli, &notices[0].id, "n", "そのまま続ける").unwrap();
    let answer = Act::Reply { to_event: &mine.event_id, done: true, text: "済み" };
    assert_eq!(code(act(&mut store, &claim, "2", &answer)), "conflict");
    read(&mut store, &claim).unwrap();
    act(&mut store, &claim, "2", &answer).unwrap();
    store.reply(&Principal::Human, Channel::Cli, &notices[0].id, "n2", "もう1つ").unwrap();
    assert!(act(&mut store, &claim, "2", &answer).unwrap().duplicate);
    assert_eq!(code(act(&mut store, &claim, "2", &Act::Reply { to_event: &question.id, done: true, text: "x" })), "conflict");

    // 止まっている相手には、保存だけしたと返す
    read(&mut store, &claim).unwrap();
    store.stop(&Principal::Human, &third).unwrap();
    let (sent, text) = store.act_external(&claim, "3", &deeper).unwrap();
    assert_eq!(sent.applies, Some(Applies::WaitingResume));
    assert!(text.contains("will not read it until the user resumes it"), "{text}");

    // 別の依頼の訂正は、答えを妨げない。その依頼の訂正なら、読むまで答えにしない
    let ((one, _), (two, second)) = (ask(&mut store, &me, "一つ"), ask(&mut store, &me, "二つ"));
    read(&mut store, &claim).unwrap();
    let fix = Send { to: me.clone(), key: new_id(), text: "青で".into(), corrects: Some(two.clone()), tasks: vec![] };
    store.send(&Principal::Human, Channel::Cli, &fix).unwrap();
    act(&mut store, &claim, "4", &Act::Reply { to_event: &one, done: true, text: "一つの答え" }).unwrap();
    assert_eq!(code(act(&mut store, &claim, "5", &Act::Reply { to_event: &two, done: true, text: "二つの答え" })), "conflict");

    // 同じ相手へ何度も送れば、本人に1回だけ知らせる
    for (n, times) in [0, 1, 1].into_iter().enumerate() {
        act(&mut store, &claim, &format!("again{n}"), &Act::Send { to: &third, for_request: Some(&second), corrects: None, text: "調べて" }).unwrap();
        let heard = store.events(&me, 0).unwrap();
        assert_eq!(heard.iter().filter(|e| e.to_agent.is_none() && e.body.contains("limits.exchanges")).count(), times);
    }
}

/// 製品が終わるか、本人が止めたら、頼んで待っているエージェントに1回だけ知らせる。依頼は開いたまま残る。
#[test]
fn askers_are_told_when_a_product_ends() {
    let home = Home::new();
    let (mut store, project) = (home.store(), project(&home));
    store.start_manager("m", 1).unwrap();
    let native = store.create_parent(&Principal::Human, &project, "m", &project.root, &[]).unwrap().id;
    let (_, request) = ask(&mut store, &native, "調べる");
    let run = store.claim("m").unwrap().unwrap();
    store.take_in(&run).unwrap();
    for (n, (exit, why)) in [(Some(3), "codex ended with status 3"), (Some(0), "Its codex session has ended"), (None, "The user stopped it")].into_iter().enumerate() {
        let product = record(&mut store, &project);
        seen(&mut store, &product, Status::Idle);
        store.act_with_key(&run, &product, &Op::Request { to: product.clone(), request: None, text: "頼む".into(), corrects: None, tasks: vec![] }).unwrap();
        if exit.is_none() {
            store.stop(&Principal::Human, &product).unwrap();
        }
        let before = store.external(&product).unwrap().unwrap();
        for _ in 0..2 {
            store.observed(&product, &before, &Seen { status: Status::Ended, conversation: None, exit, place: None }).unwrap();
        }
        let told = told(&store, &native);
        assert_eq!((told.len(), told[n].request_id.as_ref()), (n + 1, Some(&request)));
        assert!(told[n].body.contains(why) && told[n].body.contains(&product), "{}", told[n].body);
        assert_eq!(store.requests(&product).unwrap()[0].state, RequestState::Accepted);
    }

    // 読む前に開き直していれば、終わったとは伝えず、起こしもしない
    let product = record(&mut store, &project);
    seen(&mut store, &product, Status::Idle);
    store.act_with_key(&run, &product, &Op::Request { to: product.clone(), request: None, text: "頼む".into(), corrects: None, tasks: vec![] }).unwrap();
    store.take_in(&run).unwrap();
    store.receive(&run).unwrap();
    store.finish(&run, "").unwrap();
    assert_eq!(store.agent(&native).unwrap().state, AgentState::Idle);
    // 前の3つは止まっているので、取り消して、発言を待っている製品の親だけを待つ
    for other in store.agents().unwrap().into_iter().filter(|a| a.runner == "codex" && a.id != product) {
        let left = store.requests(&other.id).unwrap().remove(0).id;
        store.cancel(&Principal::Human, Channel::Cli, &left, &left, "やめる").unwrap();
    }
    assert_eq!(store.waits().unwrap()[0].state, WaitState::NextInput, "no one is working on it");
    let run = store.claim("m").unwrap().unwrap();
    store.take_in(&run).unwrap();
    store.receive(&run).unwrap();
    store.finish(&run, "").unwrap();
    seen(&mut store, &product, Status::Ended);
    assert_eq!(store.agent(&native).unwrap().state, AgentState::Runnable);
    launch(&mut store, &project, &product);
    seen(&mut store, &product, Status::Idle);
    assert_eq!(store.agent(&native).unwrap().state, AgentState::Idle);
    assert!(store.claim("m").unwrap().is_none());
}

/// 交代した後の親は、済んだ操作・質問・頼んだ依頼・担当を、届いたイベントで読める。native と製品のどちらからでも、動かす側は混ざらない。
#[test]
fn successors_read_what_was_done() {
    let home = Home::new();
    let (mut store, project) = (home.store(), project(&home));
    store.start_manager("m", 1).unwrap();
    let parent = |store: &mut Store| store.create_parent(&Principal::Human, &project, "m", &project.root, &[]).unwrap().id;
    let record_of = |store: &Store, agent: &str| -> (Event, Value) {
        let event = told(store, agent).pop().unwrap();
        let value = serde_json::from_str(event.body.split_once("\n\n").unwrap().1).unwrap();
        (event, value)
    };
    let (native, helper) = (parent(&mut store), parent(&mut store));
    let (_, request) = ask(&mut store, &native, "書く");
    let run = store.claim("m").unwrap().unwrap();
    store.take_in(&run).unwrap();
    let call = store.save_response(&run, &[Block::ToolCall { id: "1".into(), name: "write_file".into(), input: json!({}) }], 1, 1).unwrap().remove(0);
    assert!(store.begin_call(&run, &call, "/done.txt", "v1").unwrap());
    store.end_call(&call, Ok("written")).unwrap();
    store.act_with_key(&run, "s", &Op::Request { to: helper.clone(), request: None, text: "調べて".into(), corrects: None, tasks: vec![] }).unwrap();
    store.act_with_key(&run, "d", &Op::Delegate { request: None, sub: NewSub { title: "担当".into(), runner: "other".into(), text: "試す".into(), ..NewSub::default() } }).unwrap();
    store.ask(&run, None, "書く前", "どちらですか").unwrap();

    let product = record(&mut store, &project);
    store.transfer(&Principal::Human, &native, &product).unwrap();
    let claim = now(&store, &product);
    read(&mut store, &claim).unwrap();
    let (event, left) = record_of(&store, &product);
    assert!(event.delivery.unwrap().received_at.is_some() && event.body.contains(&request));
    assert!(!event.body.contains("is not in this record"));
    assert_eq!((&left["done"][0]["target"], &left["open_questions"][0]["question"]), (&json!("/done.txt"), &json!("どちらですか")));
    assert_eq!((&left["sent_requests"][0]["agent_id"], &left["subs"][0]["title"]), (&json!(helper), &json!("担当")));
    // 動かすのは、頼まれた native だけ。引き継いだ製品の親は、管理プロセスが動かさない
    assert_eq!(store.claim("m").unwrap().unwrap().agent.id, helper);
    assert!(store.claim("m").unwrap().is_none());

    // 製品の中でしたことは、CLI で行ったものだけが記録にある。多ければ、新しいものだけを渡し、省いた数を添える
    for n in 0..50 {
        act(&mut store, &claim, &format!("n{n}"), &Act::Send { to: &helper, for_request: None, corrects: None, text: "途中" }).unwrap();
    }
    act(&mut store, &claim, "more", &Act::Send { to: &helper, for_request: None, corrects: None, text: "続き" }).unwrap();
    let heir = parent(&mut store);
    store.transfer(&Principal::Human, &product, &heir).unwrap();
    let (event, left) = record_of(&store, &heir);
    assert!(event.body.contains("is not in this record"));
    let operations = left["operations"].as_array().unwrap();
    // 省いたのは、native の2件と、製品の最初の1件
    assert_eq!((operations.len(), &operations[0]["request_key"], &left["operations_omitted"]["count"]), (50, &json!("n1"), &json!(3)));
    let last = operations.last().unwrap();
    assert_eq!((&last["agent_id"], &last["request_key"]), (&json!(product), &json!("more")));
    assert_eq!(left["done"][0]["target"], "/done.txt");
    assert_eq!(store.claim("m").unwrap().unwrap().agent.id, heir);

    // Master は、管理プロセスが動かすものだけ。製品の親とは交代できない
    let master = store.open_master(&Principal::Human, &NewMaster { project: project.clone(), model: "m".into() }).unwrap();
    let other = record(&mut store, &project);
    assert_eq!(master.runner, "native");
    for (from, to) in [(&other, &master.id), (&master.id, &other)] {
        assert_eq!(code(store.transfer(&Principal::Human, from, to)), "invalid_input");
    }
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
    read(&mut store, &claim).unwrap();
    let sent = act(&mut store, &claim,"1", &Act::Send { to: &other, for_request: None, corrects: None, text: "先にそちら" }).unwrap();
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
