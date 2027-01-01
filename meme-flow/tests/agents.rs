//! Runtime と管理プロセスを通す。モデルは、プロセス内の決まった応答を返す模擬のもの。

mod world;

use std::collections::HashMap;
use std::ffi::CString;
use std::fs;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use meme_flow::config::{Config, Paths};
use meme_flow::manager;
use meme_flow::model::{Connect, Failure, Input, Model, OnSignal, Output, Pool, Signal, Stop};
use meme_flow::runtime::{self, End};
use meme_flow::store::{NewSub, Op, Send, Store};
use meme_flow::types::*;
use meme_flow::worker::Workers;
use serde_json::{Value, json};
use world::*;

type Inputs = Arc<Mutex<HashMap<String, Vec<String>>>>;
type Answer = std::result::Result<Vec<Block>, Failure>;

/// 決まった応答を返すモデル。reply には (エージェント, 何回目か, 届いている入力の全文) を渡す。
struct Scripted<F> {
    inputs: Inputs,
    reply: Arc<F>,
}

impl<F: Fn(&str, usize, &str) -> Answer + std::marker::Send + Sync> Model for Scripted<F> {
    fn infer(&mut self, input: &Input, _: &mut OnSignal) -> std::result::Result<Output, Failure> {
        let agent = input.system.split_once("\nagent: ").unwrap().1.lines().next().unwrap().to_string();
        let mut text = String::new();
        for block in input.messages.iter().filter(|m| !m.assistant).flat_map(|m| &m.blocks) {
            if let Block::Text { text: t } | Block::ToolResult { text: t, .. } = block {
                text += &format!("{t}\n");
            }
        }
        let n = {
            let mut inputs = self.inputs.lock().unwrap();
            let own = inputs.entry(agent.clone()).or_default();
            own.push(text.clone());
            own.len() - 1
        };
        let blocks = (self.reply)(&agent, n, &text)?;
        let stop = if blocks.iter().any(|b| matches!(b, Block::ToolCall { .. })) { Stop::Tools } else { Stop::End };
        Ok(Output { blocks, stop, input_tokens: 1, output_tokens: 1 })
    }
}

fn scripted(reply: impl Fn(&str, usize, &str) -> Answer + std::marker::Send + Sync + 'static) -> (Arc<Connect>, Inputs) {
    let (inputs, reply) = (Inputs::default(), Arc::new(reply));
    let seen = inputs.clone();
    (Arc::new(move |_: &_| Ok(Box::new(Scripted { inputs: seen.clone(), reply: reply.clone() }) as Box<dyn Model>)), inputs)
}

/// native の親と Master が使うモデルを、設定に書いた場所。
fn native() -> World {
    let w = World::new();
    w.configure(|config| {
        config["default_model"] = json!("scripted");
        config["models"] = json!({"scripted": {"kind": "scripted", "model": "x"}});
    });
    w
}

fn say(text: &str) -> Block {
    Block::Text { text: text.into() }
}

fn call(name: &str, input: Value) -> Block {
    Block::ToolCall { id: new_id(), name: name.into(), input }
}

fn write(content: &str) -> Block {
    call("write_file", json!({"path": "out.txt", "content": content, "version": "new"}))
}

/// 入力の中から、その本文の依頼の ID を読む。
fn request_in(text: &str, body: &str) -> String {
    let head = text[..text.find(&format!("\n\n{body}\n\n[end event")).unwrap()].rsplit_once("; request ").unwrap().1;
    head.split(';').next().unwrap().trim().to_string()
}

fn wait(what: &str, ready: impl Fn() -> bool) {
    let until = Instant::now() + Duration::from_secs(10);
    while !ready() {
        assert!(Instant::now() < until, "timed out: {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

fn arrived(paths: &Paths, agent: &str, body: &str) -> bool {
    Store::open(paths).unwrap().events(agent, 0).unwrap().iter().any(|e| e.to_agent.as_deref() == Some(agent) && e.body == body)
}

fn send(paths: &Paths, to: &str, text: &str, corrects: Option<String>) {
    let send = Send { to: to.into(), key: new_id(), text: text.into(), corrects, ..Send::default() };
    Store::open(paths).unwrap().send(&Principal::Human, Channel::Tui, &send).unwrap();
}

/// 管理プロセスの本体をこの中で動かし、ready になったら止める。
fn manage(w: &World, connect: &Arc<Connect>, ready: impl Fn(&Store) -> bool) {
    let (paths, quit) = (&w.paths, AtomicBool::new(false));
    thread::scope(|scope| {
        let manager = scope.spawn(|| manager::run(paths, connect.clone(), &quit));
        let until = Instant::now() + Duration::from_secs(20);
        let mut done = false;
        while !done && Instant::now() < until && !manager.is_finished() {
            thread::sleep(Duration::from_millis(20));
            done = ready(&w.store);
        }
        quit.store(true, Ordering::Relaxed);
        manager.join().unwrap().unwrap();
        assert!(done, "timed out");
    });
}

fn run(w: &mut World, connect: &Arc<Connect>) -> End {
    run_with(w, &Pool::new(connect.clone()))
}

fn run_with(w: &mut World, pool: &Pool) -> End {
    let claim = w.store.claim("m0").unwrap().expect("nothing to run");
    let workers = Workers::new(&w.paths).unwrap();
    runtime::run(&mut w.store, &Config::load(&w.paths), pool, &workers, &claim, &AtomicBool::new(false)).unwrap()
}

/// A と B が長い推論をしている間に、互いの質問と本人の訂正が届き、待機コマンドなしで次の操作に反映される。
#[test]
fn parents_answer_each_other_while_working() {
    let mut w = native();
    let (a, b) = (w.parent(), w.parent());
    let (to_a, to_b) = (w.say(&a, "赤で書く"), w.say(&b, "枠を作る"));
    let (paths, a2, b2, original) = (w.paths.clone(), a.clone(), b.clone(), to_a.event.id.clone());
    let started = Mutex::new(vec![]);
    let (connect, inputs) = scripted(move |me, n, text| {
        started.lock().unwrap().push((me.to_string(), n));
        let begun = |agent: &str, n: usize| started.lock().unwrap().contains(&(agent.to_string(), n));
        Ok(match (me == a2, n) {
            (true, 0) => {
                wait("B starts", || begun(&b2, 0));
                vec![call("ask_agent", json!({"to": b2, "question": "幅は?", "step": "幅"}))]
            }
            (true, 1) => {
                wait("B asks A", || arrived(&paths, &a2, "色は?"));
                send(&paths, &a2, "やはり青で", Some(original.clone()));
                vec![write("赤")]
            }
            (true, 2) => vec![call("complete_request", json!({"request_id": request_in(text, "色は?"), "outcome": "done", "text": "青です"})), write("青")],
            (true, _) => vec![say("A 終わり")],
            (false, 0) => {
                wait("A asks B", || arrived(&paths, &b2, "幅は?"));
                vec![call("list_files", json!({"path": "."}))]
            }
            (false, 1) => vec![
                call("complete_request", json!({"request_id": request_in(text, "幅は?"), "outcome": "done", "text": "幅は100"})),
                call("ask_agent", json!({"to": a2, "question": "色は?", "step": "色"})),
            ],
            // 待っていると書いている間に、A の答えが届く
            (false, 2) => {
                wait("A answers B", || arrived(&paths, &b2, "青です"));
                vec![say("色を待っています")]
            }
            (false, _) => vec![say(if text.contains("青です") { "B 終わり" } else { "答えを読んでいない" })],
        })
    });
    let (ra, rb) = (request_of(&to_a), request_of(&to_b));
    manage(&w, &connect, |_| w.request_state(&a, &ra) == RequestState::Done && w.request_state(&b, &rb) == RequestState::Done);

    let inputs = inputs.lock().unwrap();
    for text in ["色は?", "やはり青で", "幅は100", "Not executed"] {
        assert!(inputs[&a][2].contains(text), "{text}");
    }
    assert!(inputs[&b][1].contains("幅は?"));
    assert_eq!(fs::read_to_string(w.demo().join("out.txt")).unwrap(), "青");
    assert_eq!(w.heard(&a).pop().unwrap(), (EventKind::Reply, "A 終わり".to_string()));
    assert_eq!(w.heard(&b), [(EventKind::Progress, "色を待っています".to_string()), (EventKind::Reply, "B 終わり".to_string())]);
}

/// ツールの実行中、推論中、終了直前に届いたものが、それぞれ最初の取り込みで入力に入る。
#[test]
fn input_enters_at_the_first_boundary() {
    let mut w = native();
    let a = w.parent();
    let first = w.say(&a, "赤で書く").event.id;
    // 読み終わらないツールの代わりに、書く側が来るまで待つパイプを読ませる
    let pipe = w.demo().join("pipe");
    let name = CString::new(pipe.to_str().unwrap()).unwrap();
    // SAFETY: 終端のある文字列を渡している
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let (paths, to, original) = (w.paths.clone(), a.clone(), first.clone());
    let writer = thread::spawn(move || {
        let _open = fs::OpenOptions::new().write(true).open(pipe).unwrap();
        send(&paths, &to, "青で", Some(original));
    });
    let paths = w.paths.clone();
    let (connect, inputs) = scripted(move |me, n, _| {
        Ok(match n {
            0 => vec![call("read_file", json!({"path": "pipe"})), write("赤")],
            1 => {
                send(&paths, me, "枠も", Some(first.clone()));
                vec![write("青")]
            }
            2 => vec![write("青と枠")],
            3 => {
                send(&paths, me, "別件", None);
                vec![say("一つ目の答え")]
            }
            _ => vec![say("別件の答え")],
        })
    });
    assert_eq!(run(&mut w, &connect), End::Idle);
    writer.join().unwrap();
    let inputs = &inputs.lock().unwrap()[&a];
    assert_eq!(inputs.len(), 5);
    for (n, text) in [(1, "青で"), (2, "枠も"), (4, "別件")] {
        assert!(!inputs[n - 1].contains(text) && inputs[n].contains(text), "{text}");
    }
    assert_eq!(fs::read_to_string(w.demo().join("out.txt")).unwrap(), "青と枠");
    let replies: Vec<String> = w.heard(&a).into_iter().map(|(_, body)| body).collect();
    assert_eq!(replies, ["一つ目の答え", "別件の答え"]);
}

/// 保存直後、予約後、結果の保存直前、答えの確定前に落ちても続きから動き、操作も担当も2つにならない。
#[test]
fn restart_continues_without_repeating() {
    let mut w = native();
    let agents = [w.parent(), w.parent(), w.parent(), w.parent(), w.parent()];
    let [planned, written, lost, answered, delegated] = agents.clone();
    let path = |w: &World, name: &str| w.demo().join(name).to_string_lossy().into_owned();
    let input = |name: &str| json!({"path": name, "content": "中身", "version": "new"});

    w.say(&planned, "書く");
    let run = w.begin(&planned);
    w.plan(&run, "write_file", input("planned.txt"));

    w.say(&written, "書く");
    let run = w.begin(&written);
    let started = w.plan(&run, "write_file", input("written.txt"));
    assert!(w.store.begin_call(&run, &started, &path(&w, "written.txt"), "new").unwrap());
    fs::write(w.demo().join("written.txt"), "中身").unwrap();

    w.say(&lost, "書く");
    let run = w.begin(&lost);
    let started = w.plan(&run, "write_file", input("lost.txt"));
    assert!(w.store.begin_call(&run, &started, &path(&w, "lost.txt"), "new").unwrap());

    w.say(&answered, "答える");
    let run = w.begin(&answered);
    w.store.save_response(&run, &[say("もう出した答え")], 1, 1).unwrap();

    w.say(&delegated, "任せる");
    let run = w.begin(&delegated);
    let started = w.plan(&run, "delegate", json!({}));
    let sub = NewSub {
        title: "調査".into(),
        runner: "external".into(),
        model: "m".into(),
        cwd: "/".into(),
        permissions: vec![],
        text: "調査する".into(),
        tasks: vec![],
    };
    assert!(w.store.act(&run, &started, &Op::Delegate { request: None, sub }).unwrap());

    let saved = w.parent();
    w.say(&saved, "保存しただけ");

    let retried = planned.clone();
    let (connect, inputs) = scripted(move |me, n, _| Ok(vec![if me == retried && n == 0 { write("書き直し") } else { say("終わり") }]));
    manage(&w, &connect, |store| {
        let ended = |agent: &String| store.requests(agent).unwrap()[0].state;
        [&planned, &written, &lost, &answered, &saved].into_iter().all(|x| ended(x) == RequestState::Done) && ended(&delegated) == RequestState::WaitingReply
    });

    let inputs = inputs.lock().unwrap();
    assert!(inputs[&planned][0].contains("Not executed: the run stopped") && !w.demo().join("planned.txt").exists());
    assert!(inputs[&written][0].contains("Written."));
    assert!(inputs[&lost][0].contains("Result unknown") && !w.demo().join("lost.txt").exists());
    assert!(!inputs.contains_key(&answered));
    assert_eq!(w.heard(&answered), [(EventKind::Reply, "もう出した答え".to_string())]);
    assert_eq!(inputs[&saved].len(), 1);
    assert_eq!(w.store.agents().unwrap().iter().filter(|x| x.role == Role::Sub).count(), 1);
}

/// ふつうに待っているだけならモデルを呼ばず、循環待ちなら Master だけを1回動かす。解けていなければ、本人に1回知らせる。
#[test]
fn master_runs_once_for_a_cycle() {
    let mut w = native();
    let (connect, inputs) = scripted(|_, _, _| Ok(vec![say("調整しました")]));
    let calm = w.parent();
    w.say(&calm, "直す");
    let claim = w.begin(&calm);
    w.act(&claim, ask("色は?")).unwrap();
    w.store.finish(&claim, "").unwrap();

    // 別の依頼への応答で、管理側が循環を調べてから実行を始めたことを確かめる。
    let probe = w.parent();
    let first = request_of(&w.say(&probe, "最初の実行を確認"));
    let done = |store: &Store, request: &str| store.request(request).unwrap().state == RequestState::Done;
    manage(&w, &connect, |store| done(store, &first));
    assert_eq!(inputs.lock().unwrap().keys().collect::<Vec<_>>(), [&probe]);

    let (a, b) = (w.parent(), w.parent());
    deadlock(&mut w, &a, &b);
    // 本人への通知は、Master の応答後に循環を見直したときに出る。
    manage(&w, &connect, |store| {
        store.master().unwrap().is_some_and(|master| {
            store.events(&master.id, 0).unwrap().iter().any(|e| e.kind == EventKind::Monitor && e.to_agent.is_none())
        })
    });
    let restarted = request_of(&w.say(&probe, "再起動後の実行を確認"));
    manage(&w, &connect, |store| done(store, &restarted));
    let masters: Vec<_> = w.store.agents().unwrap().into_iter().filter(|x| x.role == Role::Master).collect();
    assert_eq!(masters.len(), 1);
    let inputs = inputs.lock().unwrap();
    assert_eq!((inputs.len(), inputs[&probe].len(), inputs[&masters[0].id].len()), (2, 2, 1));
    assert!(inputs[&masters[0].id][0].contains("wait for each other"));
    assert_eq!(w.store.requests(&masters[0].id).unwrap().len(), 1);
    let kinds: Vec<EventKind> = w.heard(&masters[0].id).into_iter().map(|(kind, _)| kind).collect();
    assert_eq!(kinds, [EventKind::Reply, EventKind::Monitor]);
}

/// 承認が要る操作は、本人が承認した後にだけ動く。
#[test]
fn approval_is_needed_before_writing() {
    let mut w = native();
    let a = w.parent_in("demo", &["read", "write:approval"]);
    let sent = w.say(&a, "書く");
    let (connect, _) = scripted(|_, n, _| Ok(vec![if n % 2 == 0 { write("中身") } else { say("終わり") }]));
    assert_eq!(run(&mut w, &connect), End::Idle);
    assert!(!w.demo().join("out.txt").exists());
    assert_eq!(w.request_state(&a, &request_of(&sent)), RequestState::WaitingReply);
    let asked = w.store.open_approvals(&a).unwrap().remove(0).event_id;
    w.store.approve(&Principal::Human, Channel::Tui, &asked, "ok", true).unwrap();
    assert_eq!(run(&mut w, &connect), End::Idle);
    assert_eq!(fs::read_to_string(w.demo().join("out.txt")).unwrap(), "中身");
    assert_eq!(w.request_state(&a, &request_of(&sent)), RequestState::Done);
}

/// 送られたものをそのまま残し、思考の付いた答えを返すモデル。
struct Thinking(Arc<Mutex<Vec<Input>>>);

impl Model for Thinking {
    fn infer(&mut self, input: &Input, _: &mut OnSignal) -> std::result::Result<Output, Failure> {
        let mut seen = self.0.lock().unwrap();
        seen.push(input.clone());
        Ok(Output { blocks: vec![thought(seen.len()), say("答え")], stop: Stop::End, input_tokens: 1, output_tokens: 1 })
    }
}

fn thought(n: usize) -> Block {
    Block::Opaque { provider: "anthropic".into(), value: json!({"type": "thinking", "thinking": "", "signature": n.to_string()}) }
}

/// 前の思考を送り返せるように、分岐しても、モデルや指示が変わっても、前に送った指示・ツール・会話を変えない。変わったことは後ろに足す。
#[test]
fn what_was_sent_stays_the_same() {
    let mut w = native();
    let skill = w.demo().join("skill.md");
    w.configure(|config| {
        config["projects"][0]["skills"] = json!(["skill.md"]);
        config["models"]["another"] = config["models"]["scripted"].clone();
    });
    let inputs = Arc::new(Mutex::new(vec![]));
    let seen = inputs.clone();
    let connect: Arc<Connect> = Arc::new(move |_: &_| Ok(Box::new(Thinking(seen.clone())) as Box<dyn Model>));
    let go = |w: &mut World| -> Input {
        assert_eq!(run(w, &connect), End::Idle);
        inputs.lock().unwrap().last().unwrap().clone()
    };
    let next = |w: &mut World, agent: &str| {
        w.say(agent, "続き");
        go(w)
    };
    let last = |input: &Input| format!("{:?}", input.messages.last().unwrap());
    let db = rusqlite::Connection::open(w.paths.db()).unwrap();

    fs::write(&skill, "色は青").unwrap();
    let a = w.parent();
    let first = next(&mut w, &a);
    assert!(first.system.contains("色は青") && !last(&first).contains("instructions have changed"));

    // 別のモデルの分岐
    let f = w.store.fork(&Principal::Human, &a, "another").unwrap().id;
    fs::write(&skill, "色は赤").unwrap();
    let forked = next(&mut w, &f);
    assert_eq!((&forked.system, &forked.tools), (&first.system, &first.tools));
    assert_eq!(forked.messages[0], first.messages[0]);
    assert_eq!(forked.messages[1].blocks, [thought(1), say("答え")]);
    let told = last(&forked);
    assert!(told.contains(&format!("agent: {f}")) && told.contains("色は赤") && !told.contains("You are a parent agent"), "{told}");

    // 同じことは2度伝えない。無くなった指示は、無くなったと伝える
    let again = next(&mut w, &f);
    assert!(again.messages.starts_with(&forked.messages) && !last(&again).contains("instructions have changed"));
    w.configure(|config| config["projects"][0]["skills"] = json!([]));
    let gone = next(&mut w, &f);
    assert_eq!(gone.system, first.system);
    assert!(last(&gone).contains("no longer apply: # Skill: skill.md."), "{}", last(&gone));

    // ツールが変わっていれば、ツールの結果を返し終えてから、思考を全部除いて替える
    db.execute("UPDATE prefixes SET tools='[]' WHERE agent_id=?", [&f]).unwrap();
    w.say(&f, "読む");
    let claim = w.begin(&f);
    let started = w.plan(&claim, "list_files", json!({}));
    w.store.end_call(&started, Ok("")).unwrap();
    w.store.save_results(&claim).unwrap();
    w.store.interrupt(&claim).unwrap();
    let thoughts = |input: &Input| input.messages.iter().flat_map(|m| &m.blocks).filter(|b| matches!(b, Block::Opaque { .. })).count();
    let halfway = go(&mut w);
    assert_eq!((halfway.tools.len(), thoughts(&halfway)), (0, 4));
    let replaced = next(&mut w, &f);
    assert_eq!((&replaced.tools, thoughts(&replaced)), (&first.tools, 0));
    assert_eq!(thoughts(&next(&mut w, &f)), 1);
}

/// 1回の推論について: 何本目の接続か、提示済みだったか(取り込んだ知らせの前と後)、渡された原文。
type Inferred = (usize, Vec<bool>, Vec<String>);

/// 何本目の接続かを覚えるモデル。
struct Numbered {
    n: usize,
    paths: Paths,
    seen: Arc<Mutex<Vec<Inferred>>>,
}

impl Model for Numbered {
    fn infer(&mut self, input: &Input, on: &mut OnSignal) -> std::result::Result<Output, Failure> {
        let store = Store::open(&self.paths).unwrap();
        let agent = input.system.split_once("\nagent: ").unwrap().1.lines().next().unwrap();
        let presented = || store.events(agent, 0).unwrap().iter().rfind(|e| e.origin == Origin::Human).unwrap().delivery.as_ref().unwrap().presented_at.is_some();
        let before = presented();
        if input.messages.last().is_some_and(|m| format!("{m:?}").contains("落ちる")) && self.n == 3 {
            self.seen.lock().unwrap().push((self.n, vec![before], input.originals.clone()));
            return Err(Failure::Temporary("ended".into()));
        }
        assert!(on(Signal::Taken));
        self.seen.lock().unwrap().push((self.n, vec![before, presented()], input.originals.clone()));
        Ok(Output { blocks: vec![say("答え")], stop: Stop::End, input_tokens: 1, output_tokens: 1 })
    }
}

/// 続きの実行は同じ接続を使い、止めた後・指示を変えた後・落ちた後は使わない。
/// 取り込んだ知らせまでは提示したことにせず、その前に落ちたら、同じイベントをもう一度渡す。
#[test]
fn a_connection_is_kept_only_while_nothing_changed() {
    let mut w = native();
    let a = w.parent();
    let (seen, made) = (Arc::new(Mutex::new(vec![])), AtomicUsize::new(0));
    let (log, paths) = (seen.clone(), w.paths.clone());
    let pool = Pool::new(Arc::new(move |_: &_| {
        Ok(Box::new(Numbered { n: made.fetch_add(1, Ordering::Relaxed) + 1, paths: paths.clone(), seen: log.clone() }) as Box<dyn Model>)
    }));
    let used = || seen.lock().unwrap().iter().map(|s| s.0).collect::<Vec<_>>();
    w.say(&a, "一");
    assert_eq!(run_with(&mut w, &pool), End::Idle);
    w.say(&a, "二");
    assert_eq!(run_with(&mut w, &pool), End::Idle);
    assert_eq!(used(), [1, 1]);

    // 管理プロセスが見に来る前に再開しても、止める前の接続は使わない
    w.store.stop(&Principal::Human, &a).unwrap();
    w.store.resume(&Principal::Human, &a).unwrap();
    w.say(&a, "三");
    assert_eq!(run_with(&mut w, &pool), End::Idle);
    fs::write(w.demo().join("skill.md"), "色は青").unwrap();
    w.configure(|config| config["projects"][0]["skills"] = json!(["skill.md"]));
    // 3本目は、取り込んだ知らせの前に落ちる
    let sent = w.say(&a, "落ちる").event.id;
    assert!(matches!(run_with(&mut w, &pool), End::Deferred(_)));
    w.skip_wait();
    assert_eq!(run_with(&mut w, &pool), End::Idle);
    assert_eq!(used(), [1, 1, 2, 3, 4]);

    let seen = seen.lock().unwrap();
    assert_eq!(seen[0].1, [false, true]);
    assert_eq!((&seen[3].1, &seen[4].1), (&vec![false], &vec![false, true]));
    // 終わった依頼の原文は含めず、開いている依頼のものだけを、同じイベント ID で渡す
    for (_, _, originals) in &seen[3..] {
        assert!(matches!(&originals[..], [one] if one.contains(&sent) && one.contains("落ちる")), "{originals:?}");
    }
}

/// 捨てられたことを数えるモデル。
struct Counted(Arc<AtomicUsize>);

impl Model for Counted {
    fn infer(&mut self, _: &Input, _: &mut OnSignal) -> std::result::Result<Output, Failure> {
        Ok(Output { blocks: vec![say("答え")], stop: Stop::End, input_tokens: 1, output_tokens: 1 })
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

/// 管理プロセスは、待っている親の接続を残し、止めた親の接続だけを捨てる。
#[test]
fn the_manager_drops_the_connection_of_a_stopped_agent() {
    let mut w = native();
    let (a, b) = (w.parent(), w.parent());
    w.say(&a, "一");
    w.say(&b, "一");
    let dropped = Arc::new(AtomicUsize::new(0));
    let count = dropped.clone();
    let connect: Arc<Connect> = Arc::new(move |_: &_| Ok(Box::new(Counted(count.clone())) as Box<dyn Model>));
    let mut other = Store::open(&w.paths).unwrap();
    let since = Mutex::new((None::<Instant>, false));
    let after = |t: &Option<Instant>| t.is_some_and(|t| t.elapsed() > Duration::from_millis(500));
    let other = Mutex::new(&mut other);
    manage(&w, &connect, |store| {
        let (at, stopped) = &mut *since.lock().unwrap();
        if at.is_none() && [&a, &b].into_iter().all(|x| store.agent(x).unwrap().state == AgentState::Idle) {
            *at = Some(Instant::now());
        }
        if !*stopped && after(at) {
            assert_eq!(dropped.load(Ordering::Relaxed), 0);
            other.lock().unwrap().stop(&Principal::Human, &a).unwrap();
            (*at, *stopped) = (Some(Instant::now()), true);
        }
        *stopped && after(at) && {
            assert_eq!(dropped.load(Ordering::Relaxed), 1);
            true
        }
    });
}

/// 1回目は、要約された後に決めた書き込みを返すモデル。
struct Summarized(Arc<Mutex<Vec<Input>>>);

impl Model for Summarized {
    fn infer(&mut self, input: &Input, _: &mut OnSignal) -> std::result::Result<Output, Failure> {
        let mut seen = self.0.lock().unwrap();
        seen.push(input.clone());
        let (blocks, stop) = match seen.len() {
            1 => (vec![write("赤"), write("青")], Stop::Summarized),
            2 => (vec![write("確定")], Stop::Tools),
            _ => (vec![say("終わり")], Stop::End),
        };
        Ok(Output { blocks, stop, input_tokens: 1, output_tokens: 1 })
    }
}

/// 要約の後、原文を読まずに決めた操作は、1つも動かさずに返す。
#[test]
fn calls_made_after_a_summary_do_not_run() {
    let mut w = native();
    let a = w.parent();
    let sent = w.say(&a, "書く");
    let seen = Arc::new(Mutex::new(vec![]));
    let log = seen.clone();
    let connect: Arc<Connect> = Arc::new(move |_: &_| Ok(Box::new(Summarized(log.clone())) as Box<dyn Model>));
    assert_eq!(run(&mut w, &connect), End::Idle);
    let calls = w.store.calls(&a, 3).unwrap();
    assert_eq!((&calls[0]["state"], &calls[1]["state"], &calls[2]["state"]), (&json!("held"), &json!("held"), &json!("succeeded")));
    assert!(calls[0]["started_at"].is_null() && calls[1]["started_at"].is_null() && !calls[2]["started_at"].is_null());
    assert_eq!(fs::read_to_string(w.demo().join("out.txt")).unwrap(), "確定");
    assert_eq!(w.heard(&a), [(EventKind::Reply, "終わり".into())]);
    assert_eq!(w.request_state(&a, &request_of(&sent)), RequestState::Done);
    let seen = seen.lock().unwrap();
    let held = seen[1].messages[2].blocks.iter().filter(|b| matches!(b, Block::ToolResult { text, error: true, .. } if text.contains("had been summarized")));
    assert_eq!((held.count(), seen[1].originals.len()), (2, 1));
}

struct SummarizedAnswer(Arc<Mutex<Vec<Input>>>);

impl Model for SummarizedAnswer {
    fn infer(&mut self, input: &Input, _: &mut OnSignal) -> std::result::Result<Output, Failure> {
        let turn = {
            let mut seen = self.0.lock().unwrap();
            seen.push(input.clone());
            seen.len()
        };
        let (text, stop) = match turn {
            1 => ("訂正前の答え", Stop::Summarized),
            2 => std::panic::resume_unwind(Box::new("再判断の途中で停止")),
            3 => ("訂正後の答え", Stop::End),
            _ => panic!("unexpected model turn {turn}"),
        };
        Ok(Output { blocks: vec![say(text)], stop, input_tokens: 1, output_tokens: 1 })
    }
}

/// 答え直す途中で実行を失い、DB から続けても、保留した文を返信として確定しない。
#[test]
fn final_answer_after_summary_is_reconsidered_after_restart() {
    let mut w = native();
    let a = w.parent();
    let sent = w.say(&a, "赤について答える");
    w.correct(&a, &sent.event.id, "青について答える");
    let request = request_of(&sent);
    let seen = Arc::new(Mutex::new(vec![]));
    let log = seen.clone();
    let connect: Arc<Connect> = Arc::new(move |_: &_| Ok(Box::new(SummarizedAnswer(log.clone())) as Box<dyn Model>));
    let before = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&mut w, &connect)))
        .map_err(|error| error.downcast_ref::<&str>().copied());
    w.store = Store::open(&w.paths).unwrap();
    assert_eq!(
        (before, w.request_state(&a, &request), w.heard(&a), w.store.calls(&a, 1).unwrap()),
        (Err(Some("再判断の途中で停止")), RequestState::Working, vec![], json!([])),
    );
    assert!(w.store.start_manager("m1", 2).unwrap().is_empty());
    let claim = w.store.claim("m1").unwrap().unwrap();
    let workers = Workers::new(&w.paths).unwrap();
    let end = runtime::run(&mut w.store, &Config::load(&w.paths), &Pool::new(connect), &workers, &claim, &AtomicBool::new(false)).unwrap();
    assert_eq!((end, w.request_state(&a, &request), w.heard(&a)), (End::Idle, RequestState::Done, vec![(EventKind::Reply, "訂正後の答え".into())]));

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 3);
    assert_eq!(seen[1].messages, seen[2].messages);
    assert_eq!(seen[2].originals, seen[0].originals);
    let [request, correction] = &seen[2].originals[..] else { panic!("{:?}", seen[2].originals) };
    assert!(request.contains("\n\n赤について答える\n\n") && correction.contains("\n\n青について答える\n\n"));
    let last = seen[2].messages.last().unwrap();
    assert!(!last.assistant && !last.blocks.is_empty());
}

/// 自分の会話を、番号の範囲で読み返せる。長ければ切れ、示されたとおりに呼べば続きが読める。ほかの親のものは出ない。
#[test]
fn an_agent_reads_its_own_record_again() {
    let mut w = native();
    let (a, b) = (w.parent(), w.parent());
    w.say(&b, "ほかの親の話");
    w.begin(&b);
    w.say(&a, &"長".repeat(30_000));
    let claim = w.begin(&a);
    let mut read = |input: Value| -> String {
        let call = w.plan(&claim, "events", input);
        let op = meme_flow::tools::op("events", &call.input).unwrap().unwrap();
        assert!(w.store.act(&claim, &call, &op).unwrap());
        w.store.save_results(&claim).unwrap();
        w.store.calls(&a, 1).unwrap()[0]["result"].as_str().unwrap().to_string()
    };
    let first = read(json!({}));
    let (part, next) = first.rsplit_once("\n[cut here: ").unwrap();
    assert!(next.ends_with("call events with after 0, through 2, offset 20000]"), "{next}");
    let rest = read(json!({"after": 0, "through": 2, "offset": 20000}));
    assert_eq!(format!("{part}{rest}").matches('長').count(), 30_000);
    // 前に読み返した結果は、もう一度は載せない
    let own = read(json!({"after": 1}));
    assert!(own.contains(r#""call":"events""#) && own.contains("an earlier reading") && !own.contains('長'), "{own}");
    assert!(![first, rest, own].iter().any(|t| t.contains("ほかの親の話")));
    assert!(read(json!({"after": 99})).contains("messages 1 to 8"));
    assert!(meme_flow::tools::op("events", &json!({"after": -1})).unwrap().is_err());
}

/// 推論の接続が無ければ、何が無いかを示して失敗にする。依頼は開いたまま残る。
#[test]
fn a_missing_connection_is_told() {
    let mut w = native();
    let a = w.parent();
    let sent = w.say(&a, "直す");
    let connect: Arc<Connect> = Arc::new(meme_flow::model::connect);
    assert!(matches!(run(&mut w, &connect), End::Failed(_)));
    let found = w.store.agent(&a).unwrap();
    assert!(found.state == AgentState::Failed && found.failure.contains("no model connection of kind \"scripted\""), "{}", found.failure);
    assert_eq!(w.request_state(&a, &request_of(&sent)), RequestState::Working);
}

/// 一時的な失敗は、間を置いて自動で続ける。
#[test]
fn temporary_failure_is_retried() {
    let mut w = native();
    let a = w.parent();
    w.say(&a, "直す");
    let (connect, _) = scripted(|_, n, _| if n == 0 { Err(Failure::Temporary("busy".into())) } else { Ok(vec![say("直した")]) });
    assert!(matches!(run(&mut w, &connect), End::Deferred(_)));
    assert!(w.store.claim("m0").unwrap().is_none());
    w.skip_wait();
    assert_eq!(run(&mut w, &connect), End::Idle);
    assert_eq!(w.heard(&a).pop().unwrap().1, "直した");
}
