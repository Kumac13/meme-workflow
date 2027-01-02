//! 画面を文字の格子に描き、meme-workflow の記録(contract/tui.json)と比べる。続けて、遅い応答と着信で、操作の対象がずれないことを確かめる。

use std::collections::HashMap;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::Value;

use super::app::{App, Ask, Detail, Did, Do, Level, Machine};
use super::canvas::plain;
use super::chat::{self, Chat, Feed, Mode};
use super::list::{Key, Product, Records};
use super::subs::{self, Sub};
use super::text::{pad, width};
use super::tmux::{Layout, Pane, SESSION};
use super::transcript::{Info, Reader};
use super::{Readers, draw, follow, read_detail, read_feed, read_records, rotate, send};
use crate::cli::{Look, show_under};
use crate::config::{Config, ModelConfig, Paths, Project};
use crate::external::tmux::Place;
use crate::external::product::Homes;
use crate::external::{self, Provider, Status};
use crate::manager;
use crate::store::view::{Seen, Situation, Talk};
use crate::store::{Agent, Approval, Call, Claim, NewSub, Op, Store};
use crate::store::external::{External, Reserve};
use crate::types::{AgentState, Block, Error, Principal, RequestState, Role, now_ms};

const HOUR: i64 = 90 * 60 * 1000;
const NOW: i64 = 1_800_000_000_000;

fn agent(id: &str, title: &str, state: AgentState) -> Seen {
    Seen {
        agent: Agent {
            id: id.into(),
            project_id: "p".into(),
            project: "main".into(),
            role: Role::Parent,
            owner_id: None,
            title: title.into(),
            runner: "native".into(),
            model: "demo".into(),
            cwd: "/usr".into(),
            permissions: vec![],
            state,
            state_since: NOW - HOUR,
            generation: 0,
            failure: String::new(),
            transferred_to: None,
            forked_from: None,
            open_questions: 0,
            unread: 0,
        },
        unwatched: false,
        root: "/usr".into(),
        request: None,
        tasks: vec![],
        approvals: 0,
    }
}

/// contract/capture.py の画面と同じ内容の記録。サーバーの行は、まだ作らない。
fn records() -> Records {
    let project = |name: &str, root: &str| Project { name: name.into(), root: root.into(), subdirs: vec![], default_model: String::new(), description: String::new(), skills: vec![] };
    let main = Project { subdirs: vec!["client".into()], default_model: "demo".into(), description: "架空の仕事".into(), ..project("main", "/usr") };
    let mut config = Config { projects: vec![main, project("other", "/var")], default_model: "demo".into(), ..Config::default() };
    config.models.insert("demo".into(), ModelConfig { kind: "none".into(), model: "x".into() });
    let mut first = agent("a1", "架空の画面を直す", AgentState::Running);
    (first.tasks, first.request) = (vec![7], Some(RequestState::Working));
    let mut helper = agent("s1", "helper detail", AgentState::Running);
    (helper.agent.role, helper.agent.owner_id) = (Role::Sub, Some("a1".into()));
    let mut review = agent("a2", "Review", AgentState::Idle);
    review.agent.cwd = "/usr/client".into();
    let mut seen = vec![first, helper, review];
    for i in 0..5 {
        let mut old = agent(&format!("old{i}"), &format!("Old {i}"), AgentState::Stopped);
        old.agent.state_since -= i;
        seen.push(old);
    }
    Records { seen, config, manager: true, at: NOW, ..Records::default() }
}

fn detail(id: &str) -> Detail {
    Detail { situation: Some(Situation { agent: id.into(), request: None, more: vec![], open: vec![], approvals: vec![], questions: vec![], called: vec![], waiting: 0 }), talk: None }
}

fn app() -> App {
    let paths = Paths { state: "/nonexistent".into(), config: "/nonexistent".into() };
    let mut app = App::new(paths, None);
    // この端末に製品があるかで、結果が変わらないようにする
    app.machine = Machine { available: |_| Ok(()), codex_models: || vec!["gpt-x".into()] };
    app.on_records(records());
    // 記録は、並べ替える前の行を画面に渡して作ってある(capture.py の build_rows)。その並びのまま止めておく
    let main = app.groups.iter_mut().find(|g| g.name == "main").unwrap();
    main.rows[..3].rotate_left(1);
    app.moving = true;
    serve(&mut app);
    app
}

/// 頼まれたことのうち、記録の照会と、右へ入る操作だけに答える。
fn serve(app: &mut App) -> Vec<Do> {
    let mut all = vec![];
    while !app.todo.is_empty() {
        for todo in std::mem::take(&mut app.todo) {
            match &todo {
                Do::Detail { agent, .. } => app.on_detail(agent.clone(), detail(agent)),
                Do::Enter(_) => app.on_done(Did::Entered(Ok(true))),
                _ => {}
            }
            all.push(todo);
        }
    }
    all
}

fn key(name: &str) -> KeyEvent {
    let code = match name {
        "Up" => KeyCode::Up,
        "Down" => KeyCode::Down,
        "Enter" => KeyCode::Enter,
        "Esc" => KeyCode::Esc,
        "C-j" => KeyCode::F(11),
        "C-k" => KeyCode::F(12),
        "C-d" | "C-u" => return KeyEvent::new(KeyCode::Char(name.chars().nth(2).unwrap()), KeyModifiers::CONTROL),
        name => KeyCode::Char(name.chars().next().unwrap()),
    };
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn press(app: &mut App, keys: &[&str]) -> Vec<Do> {
    keys.iter().flat_map(|k| { app.key(key(k)); serve(app) }).collect()
}

fn lines(app: &mut App, w: u16, h: u16) -> Vec<String> {
    let buf = draw::draw(app, w, h);
    (0..h).map(|y| plain(&buf, y).trim_end().to_string()).collect()
}

fn strings(value: &Value) -> Vec<&str> {
    value.as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect()
}

fn contract() -> Value {
    serde_json::from_str::<Value>(include_str!("../../contract/tui.json")).unwrap()["data"].take()
}

/// 現行の行を、meme-flow の行に読み替える。ここに書いたものだけが、意図した違い。
fn translate(line: &str, w: usize) -> String {
    let row = |left: &str, right: &str| (pad(left, w - 1 - width(right)) + right).trim_end().to_string();
    if line.starts_with("   架空の画面を直す") {
        return row("   Parent 架空の画面を直す", "#7  running  1h");
    }
    if line.starts_with("   [client] Review") {
        return row("   Parent [client] Review", "idle   1h");
    }
    if let Some(n) = line.strip_prefix("   Old ") {
        return row(&format!("   Parent Old {}", &n[..1]), "stopped    ");
    }
    line.replace("   ~/demo", "   /usr").replace("e: edit note", "e: details").replace(">  架空の画面を直す", ">  Parent 架空の画面を直す")
}

/// 一覧の部分を読み替える。先頭に Master の2行が増え、サーバーの2行は、まだ作らないので詰める。
fn translate_list(lines: &[String], w: usize) -> Vec<String> {
    let mut out = vec![" (master)".to_string(), pad("   Master", w - 1 - "not started".len()) + "not started"];
    out.extend(lines.iter().filter(|l| !l.is_empty() && !l.starts_with(" (servers)") && !l.starts_with("   main/api")).map(|l| translate(l, w)));
    out.resize(lines.len(), String::new());
    out
}

/// Project が1つも無ければ、することを出し、N の欄に、画面を開いたフォルダを入れておく。1つでもあれば、入れない。
#[test]
fn the_first_project_is_the_folder_it_was_opened_in() {
    let mut app = app();
    let from = Some("/usr/lib".to_string());
    app.on_records(Records { from: from.clone(), at: NOW + 1, ..records() });
    press(&mut app, &["N"]);
    assert!(!lines(&mut app, 80, 24).join("\n").contains("/usr/lib"));
    press(&mut app, &["Esc"]);
    app.on_records(Records { config: Config::default(), from, at: NOW + 2, ..Records::default() });
    app.level = Level::Projects;
    assert!(lines(&mut app, 80, 24).join("\n").contains("Press N to register a project."));
    press(&mut app, &["N"]);
    let form = lines(&mut app, 80, 24).join("\n");
    assert!(form.contains("   /usr/lib") && form.contains("Name         lib"), "{form}");
}

#[test]
fn the_screen_matches_the_recorded_one() {
    let mut compared = 0;
    for frame in contract()["frames"].as_array().unwrap() {
        if frame["project"] == "(servers)" {
            continue;
        }
        let (h, w) = (frame["size"][0].as_u64().unwrap() as u16, frame["size"][1].as_u64().unwrap() as u16);
        let (keys, old) = (strings(&frame["keys"]), strings(&frame["lines"]).into_iter().map(String::from).collect::<Vec<_>>());
        let mut app = app();
        press(&mut app, &keys);
        let new = lines(&mut app, w, h);
        let at = format!("{w}x{h} {keys:?}\n{}", new.join("\n"));
        compared += 1;
        let Some(rule) = old.iter().position(|l| l.starts_with('─')) else {
            assert_eq!(new, old, "{at}");
            continue;
        };
        assert_eq!(app.level.name(), frame["level"], "{at}");
        assert_eq!(new[..rule], translate_list(&old[..rule], w as usize), "{at}");
        // Note の代わりに記録を出すので、下段の中身は別に確かめる
        let foot = old.iter().position(|l| l.starts_with(&format!(" {} ", app.level.name())) || *l == format!(" {}", app.level.name())).unwrap();
        let from = if app.level == Level::Projects { rule } else { foot - 1 };
        // 親の段の h は、その親の subs を出し入れする
        let h = if app.level == Level::Sessions { "h: all subs" } else { "h: all ended" };
        let rest: Vec<String> = old[from..].iter().map(|l| translate(l, w as usize).replace("h: all ended", h)).collect();
        assert_eq!(new[from..], rest, "{at}");
    }
    assert_eq!(compared, 7);
}

/// 左の幅は、狭い画面でも右の会話を残す。右が 20 桁を切ると、会話は描けない(chat.rs)。
#[test]
fn a_narrow_window_leaves_room_for_the_chat() {
    assert_eq!([50, 80, 200, 400].map(super::tmux::list_width), [24, 39, 50, 72]);
}

/// 現行と違う文にしたもの。(開始の位置, キー, meme-flow の文)
const SAID: [(&str, &str, &str); 14] = [
    ("project", "p", "Starting Claude Code"),
    ("empty project", "p", "Starting Claude Code"),
    ("empty project", "Enter", "No sessions in other. Press n to start one"),
    ("ended", "f", "Fork = new session from its history: \"Old 0\""),
    ("ended", "R", "Session has ended. Press r to resume it, or f to fork from its history"),
    ("session", "x", "Close session \"架空の画面を直す\" (running)? (y/n)"),
    ("session", "r", "Only stopped, failed or unknown sessions can be resumed"),
    ("session", "f", "Fork = new session from its history: \"架空の画面を直す\""),
    ("session", "R", "Rotate (running) = stop it, continue in a new session: \"架空の画面を直す\""),
    ("session", "o", "This session is not in a tmux pane"),
    ("session", "h", "Showing all subs of this session"),
    ("ended", "h", "Showing all subs of this session"),
    ("*", "a", "Showing panes without an agent"),
    ("*", "p", ""),
];

/// 先頭に Master の行が増えたので、現行より上まで行けるもの。(開始の位置, キー, 着く場所)
const ABOVE: [(&str, &str, &str); 6] = [
    ("project", "k", "SESSIONS"),
    ("project", "Up", "SESSIONS"),
    ("project", "g", "PROJECTS"),
    ("session", "g", "PROJECTS"),
    ("ended", "g", "PROJECTS"),
    ("empty project", "g", "PROJECTS"),
];

#[test]
fn each_key_does_what_it_did() {
    let data = contract();
    let base: Vec<String> = strings(&data["frames"][0]["lines"]).into_iter().map(String::from).collect();
    let rule = base.iter().position(|l| l.starts_with('─')).unwrap();
    let (mut compared, mut skipped) = (0, 0);
    for (place, before) in [("project", vec![]), ("session", vec!["j"]), ("ended", vec!["j"; 3]), ("empty project", vec!["G"])] {
        for case in data["keys"][place].as_array().unwrap() {
            // サーバーの行へ移るものは、比べる相手が無い
            if case["project"] == "(servers)" {
                skipped += 1;
                continue;
            }
            let name = *strings(&case["keys"]).last().unwrap();
            let mut app = app();
            press(&mut app, &before);
            let did = press(&mut app, &[name]);
            let at = format!("{place} {name}: {did:?}");
            compared += 1;
            if let Some((.., level)) = ABOVE.iter().find(|a| (a.0, a.1) == (place, name)) {
                assert_eq!((app.project.as_deref(), app.level.name(), app.message.as_str()), (Some("(master)"), *level, ""), "{at}");
                continue;
            }

            let said = SAID.iter().find(|s| (s.0 == place || s.0 == "*") && s.1 == name).map_or(case["message"].as_str().unwrap(), |s| s.2);
            assert_eq!(app.message, said, "{at}");
            assert_eq!(app.project.as_deref(), case["project"].as_str(), "{at}");
            // 現行の記録では、p と R は開く前に止めてある
            if name != "p" {
                assert_eq!(app.level.name(), case["level"], "{at}");
            }
            let view: Value = serde_json::from_str(case["view"].as_str().unwrap()).unwrap();
            if app.level != Level::Projects {
                let old = view["inner"]["main"][1].as_str().unwrap_or("%1");
                let id = match old {
                    "%1" => "a1".to_string(),
                    "%2" => "a2".to_string(),
                    old => format!("old{}", &old[old.len() - 1..]),
                };
                if app.project.as_deref() == Some("main") {
                    assert_eq!(app.current().map(|r| r.key.clone()), Some(Key::Agent(id)), "{at}");
                }
            }
            if app.ask.is_none() {
                let mut old = base[..rule].to_vec();
                // 親の段の h は、終わった親を増やさない
                let same = name == "h" && app.level == Level::Sessions;
                for (y, line) in case["changed"].as_object().unwrap().iter().filter(|_| !same) {
                    if let Some(row) = y.parse::<usize>().ok().filter(|y| *y < rule) {
                        old[row] = line.as_str().unwrap().into();
                    }
                }
                assert_eq!(lines(&mut app, 72, 42)[..rule], translate_list(&old, 72), "{at}");
            }
            // 頼む操作と、その相手
            let asked = |found: fn(&Do) -> bool| did.iter().any(found);
            match (place, name) {
                ("session", "i" | "Enter") | ("project", "i") => assert!(asked(|d| matches!(d, Do::Enter(t) if t.agent == "a1")), "{at}"),
                ("session", "p") => assert!(asked(|d| matches!(d, Do::Enter(t) if t.agent == "a1")), "{at}"),
                ("project" | "empty project", "p") => assert!(asked(|d| matches!(d, Do::Parent(_))), "{at}"),
                ("ended", "r" | "p") => assert!(asked(|d| matches!(d, Do::Resume { agent } if agent == "old0")), "{at}"),
                ("project" | "empty project", "q" | "Esc") => assert!(asked(|d| matches!(d, Do::Leave(None))), "{at}"),
                (_, "n") => assert!(matches!(app.ask, Some(Ask::Start { .. })), "{at}"),
                ("session" | "ended", "f") => assert!(matches!(app.ask, Some(Ask::Model { rotate: false, .. })), "{at}"),
                ("session" | "ended", "m") => assert!(matches!(app.ask, Some(Ask::Move { .. })), "{at}"),
                (_, "N") => assert!(matches!(app.ask, Some(Ask::Form(_))), "{at}"),
                ("session", "e") => assert!(asked(|d| matches!(d, Do::Detail { agent, full: true } if agent == "a1")), "{at}"),
                _ => {}
            }
        }
    }
    assert_eq!((compared, skipped), (106, 10));

    // 閉じるのは y のときだけ
    for (answer, closed) in [("y", true), ("n", false), ("j", false)] {
        let mut app = app();
        let did = press(&mut app, &["j", "x", answer]);
        assert_eq!(did.iter().any(|d| matches!(d, Do::Stop { agent, .. } if agent == "a1")), closed);
        assert_eq!(app.message, if closed { "" } else { "Cancelled" });
    }
}

/// 始めるものを選び、場所が2つ以上あれば場所を選ぶ。聞くことと順は現行と同じで、モデルは聞かず、Claude Code には登録したものを渡す。
#[test]
fn starting_asks_what_it_asked() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("client")).unwrap();
    let in_two_folders = || {
        let mut app = app();
        let mut next = records();
        next.config.projects[0].root = root.clone();
        next.seen.iter_mut().for_each(|s| s.root = root.to_string_lossy().into());
        next.at += 1;
        app.on_records(next);
        app
    };
    let made = |did: &[Do]| did.iter().find_map(|d| if let Do::Create { start, cwd, model, .. } = d { Some((*start, cwd.clone(), model.clone())) } else { None });
    for (answer, start, model) in [("Enter", Some(Provider::Claude), "demo"), ("1", Some(Provider::Claude), "demo"), ("2", Some(Provider::Codex), ""), ("3", None, "")] {
        let mut one = app();
        assert!(made(&press(&mut one, &["n"])).is_none());
        has(&lines(&mut one, 100, 42).join("\n"), &["Start:   [1] Claude Code (default)   [2] Codex   [3] native   Esc: cancel", " PROJECTS  main"]);
        assert_eq!(made(&press(&mut one, &[answer])), Some((start, "/usr".into(), model.into())), "{answer}");

        let mut two = in_two_folders();
        assert!(made(&press(&mut two, &["n", answer])).is_none(), "{answer}");
        has(&lines(&mut two, 100, 42).join("\n"), &["Dir:", "[2] client"]);
        assert_eq!(made(&press(&mut two, &["2"])), Some((start, root.join("client"), model.into())), "{answer}");
    }
    for answer in ["Esc", "4"] {
        let mut app = app();
        assert!(made(&press(&mut app, &["n", answer])).is_none());
        assert_eq!(app.ask.is_none(), answer == "Esc");
    }
    // 製品が無ければ、場所を聞く前に伝える
    let mut app = in_two_folders();
    app.machine.available = |_| Err(Error::unavailable("not installed"));
    press(&mut app, &["n", "2"]);
    assert_eq!((app.ask.is_none(), app.message.as_str()), (true, "not installed"));
    // native はモデルの設定が無ければ、同じように伝える
    app.on_records(Records { config: Config { projects: records().config.projects, ..Config::default() }, at: NOW + 9, ..records() });
    press(&mut app, &["n", "3"]);
    assert!(app.ask.is_none() && app.message.contains("model"), "{}", app.message);
}

fn open(provider: Provider, conversation: Option<&str>) -> Product {
    Product { provider, closed: false, approval: false, place: Some(Place { socket: "s".into(), pane: "%7".into() }), conversation: conversation.map(String::from), mismatch: false, waiting: vec!["next_input"], note: String::new(), info: Info::default() }
}

/// a1 を製品で動く親にし、そのペインが tmux にある画面。その行を選んである。
fn with_product(product: Product, pane: bool) -> App {
    let mut app = app();
    press(&mut app, &["j"]);
    let mut next = records();
    next.seen[0].agent.unread = 2;
    next.products.insert("a1".into(), product);
    next.at += 1;
    app.on_records(next);
    if pane {
        let mut lay = layout(false);
        lay.panes.push(Pane::of("%7", "a1"));
        app.on_layout(lay, app.turn);
    }
    app.todo.clear();
    app
}

#[test]
fn product_conversation_mismatch_blocks_pane_actions() {
    for provider in [Provider::Claude, Provider::Codex] {
        for (active, mismatch) in [("a-thread", false), ("b-thread", true)] {
            let mut agent = records().seen[0].agent.clone();
            agent.runner = provider.as_str().into();
            let place = Place { socket: "s".into(), pane: "%7".into() };
            let external = External {
                agent: agent.id.clone(), provider, conversation: Some("a-thread".into()), socket: place.socket.clone(), pane: Some(place.pane.clone()),
                pid: Some(1), pid_started: "then".into(), launching: false, run: Some("run".into()), launched_at: NOW, status: Status::Approval, exit: None,
            };
            let seen = external::Seen { status: Status::Approval, conversation: Some(active.into()), place: Some(place), exit: None };
            let look = Look { manager: manager::Status { state: "stopped", pid: None, started_at: None }, sessions: [(agent.id.clone(), (external, seen))].into(), states: Default::default() };
            let product = Product::of(&agent, &look).unwrap();
            assert_eq!(product.conversation.as_deref(), Some("a-thread"));
            assert_eq!(product.approval, !mismatch);
            assert_eq!(product.waiting.contains(&"switch_conversation"), mismatch);
            let mut app = with_product(product, true);
            assert_eq!(app.current().unwrap().pane.is_none(), mismatch);
            let actions = press(&mut app, &["Enter"]);
            assert_eq!(actions.iter().any(|d| matches!(d, Do::Enter(_) | Do::Codex { .. })), !mismatch);
            if mismatch {
                assert!(app.message.contains("different conversation"));
                press(&mut app, &["x"]);
                assert!(app.ask.is_none());
            }
        }
    }
}

#[test]
fn stale_product_row_cannot_enter_a_different_registered_conversation() {
    for provider in [Provider::Claude, Provider::Codex] {
        let mut desk = Desk::new();
        for (agent, thread, pane) in [("a1", "a-thread", "%7"), ("b1", "b-thread", "%8")] {
            let start = external::command::Start {
                run: format!("run-{agent}"), cwd: desk.project.root.clone(), prompt: None, provider,
                conversation: Some(thread.into()), resume: false, model: String::new(), agent: agent.into(),
            };
            let place = Place { socket: "s".into(), pane: pane.into() };
            desk.store.reserve_external(&Principal::Human, &Reserve { project: &desk.project, start: &start, before: None, last: false }).unwrap();
            desk.store.launched(agent, &start.run, &place, None, "").unwrap();
        }
        let store = Store::open_to_read(&desk.paths).unwrap();
        let observe = |agent: &str, active: &str| {
            let record = store.external(agent)?.unwrap();
            let place = Place { socket: "s".into(), pane: "%7".into() };
            let seen = external::Seen { status: Status::Approval, conversation: Some(active.into()), place: Some(place), exit: None };
            Ok(Some((record, seen)))
        };
        let mut app = with_product(open(provider, Some("a-thread")), true);
        app.key(key("Enter"));
        let actions = std::mem::take(&mut app.todo);
        let target = actions.iter().find_map(|action| match action {
            Do::Enter(target) | Do::Codex { target, refused: None, .. } => Some(target),
            _ => None,
        }).unwrap();
        assert_eq!((target.agent.as_str(), target.pane.as_str()), ("a1", "%7"));
        assert!(super::with_current_pane(target, |id| observe(id, "a-thread"), || "s".into(), || Ok(true)).unwrap());

        // 一覧を更新する前に、A のペインで B が開かれ、利用者は入室を待ってキーを打った。
        app.key(key("x"));
        app.key(key("y"));
        let result = super::with_current_pane(target, |id| observe(id, "b-thread"), || "s".into(), || {
            panic!("a mismatched pane must not be written to, moved, or focused")
        });
        app.on_done(Did::Entered(result.map_err(|e| e.message)));
        assert_eq!((app.level, app.message.as_str()), (Level::Sessions, external::DIFFERENT_CONVERSATION));
        assert!(app.ask.is_none());
        assert!(!app.todo.iter().any(|d| matches!(d, Do::Select(_) | Do::Type(_) | Do::Stop { .. } | Do::Enter(_) | Do::Codex { .. })));
    }
}

#[test]
fn a_product_is_entered_closed_and_resumed() {
    let closed = |provider, conversation| Product { closed: true, place: None, waiting: vec!["resume"], ..open(provider, conversation) };
    let mut app = with_product(open(Provider::Claude, Some("c")), true);
    assert!(press(&mut app, &["Enter"]).iter().any(|d| matches!(d, Do::Enter(t) if t.pane == "%7")));

    // Codex は、Desktop で開いているかを先に見る。閉じていても、Desktop では開いていることがある
    let mut app = with_product(open(Provider::Codex, Some("thread-1")), true);
    let did = press(&mut app, &["Enter"]);
    assert!(did.iter().any(|d| matches!(d, Do::Codex { conversation, target, refused: None } if conversation == "thread-1" && target.pane == "%7")), "{did:?}");
    assert!(!did.iter().any(|d| matches!(d, Do::Enter(_))), "{did:?}");
    let mut app = with_product(closed(Provider::Codex, Some("thread-1")), false);
    assert!(press(&mut app, &["Enter"]).iter().any(|d| matches!(d, Do::Codex { refused: Some(why), .. } if why.contains("Press r"))));

    let other = open(Provider::Claude, None);
    for (product, why) in [(closed(Provider::Claude, None), "Session is not open. Press r to resume"), (Product { place: None, ..other.clone() }, "This session is not in a tmux pane"), (other, "This session is in another tmux server (s)")] {
        let mut app = with_product(product, false);
        assert!(!press(&mut app, &["Enter"]).iter().any(|d| matches!(d, Do::Enter(_) | Do::Codex { .. })));
        assert_eq!(app.message, why);
    }
    assert_eq!(super::desktop_url("thread-1"), "codex://threads/thread-1");

    let mut app = with_product(open(Provider::Codex, None), true);
    press(&mut app, &["r"]);
    assert_eq!(app.message, "Only ended sessions can be resumed");
    press(&mut app, &["x"]);
    assert_eq!(app.message, "Close Codex session \"架空の画面を直す\" (running)? (y/n)");
    assert!(press(&mut app, &["y"]).iter().any(|d| matches!(d, Do::Stop { agent, .. } if agent == "a1")));
    for name in ["r", "p"] {
        let mut app = with_product(closed(Provider::Claude, None), false);
        assert!(press(&mut app, &[name]).iter().any(|d| matches!(d, Do::Resume { agent } if agent == "a1")));
        assert_eq!(app.message, "Starting Claude Code");
    }
}

/// 起動を待つ間に打ったキーは、一覧の操作にも、製品の画面への入力にもならない。
#[test]
fn keys_typed_while_a_product_starts_are_not_sent() {
    let closed = Product { closed: true, place: None, ..open(Provider::Claude, None) };
    let mut app = with_product(closed.clone(), false);
    press(&mut app, &["r", "x", "y", "あ"]);
    assert!(app.ask.is_none());
    app.on_done(Did::Opened { agent: "a1".into(), pane: "%7".into(), group: None, said: String::new() });
    let did = serve(&mut app);
    assert!(did.iter().any(|d| matches!(d, Do::Enter(t) if t.pane == "%7")), "{did:?}");
    assert!(did.iter().any(|d| matches!(d, Do::Notify(_))) && !did.iter().any(|d| matches!(d, Do::Type(_) | Do::Stop { .. })), "{did:?}");
    assert_eq!(app.level, Level::Input);

    // 中に居る間の着信では、ペインにも居場所にも触らない
    app.todo.clear();
    let mut next = records();
    next.seen[0].agent.unread = 9;
    next.products.insert("a1".into(), open(Provider::Claude, None));
    next.at += 2;
    app.on_records(next);
    app.settle();
    assert!(app.todo.iter().all(|d| matches!(d, Do::Detail { .. } | Do::SaveView(_))), "{:?}", app.todo);

    // 開けなければ、理由を出して、打ったキーは捨てる
    let mut app = with_product(closed, false);
    press(&mut app, &["r", "x", "y"]);
    app.on_done(Did::NotOpened("could not start".into()));
    assert!(!serve(&mut app).iter().any(|d| matches!(d, Do::Stop { .. } | Do::Type(_) | Do::Enter(_))));
    assert_eq!((app.message.as_str(), app.ask.is_none(), app.level), ("could not start", true, Level::Sessions));
}

/// 借りていたペインがほかから閉じられたら、右の画面を戻す。
#[test]
fn a_pane_closed_elsewhere_gives_the_right_side_back() {
    let mut app = with_product(open(Provider::Claude, None), true);
    let mut lay = layout(false);
    lay.panes[1].session = "mflow-demo".into();
    app.on_layout(lay, app.turn);
    app.settle();
    assert!(app.todo.iter().any(|d| matches!(d, Do::Show(_))), "{:?}", app.todo);
}

/// 製品の親に届いたものは右に出ないので、下段に出したら読んだことにする。
#[test]
fn what_a_product_received_is_read_in_the_details() {
    let mut app = with_product(Product { note: "codex reads it at its next input".into(), ..open(Provider::Codex, None) }, true);
    let mut read = detail("a1");
    read.situation.as_mut().unwrap().waiting = 1;
    app.on_detail("a1".into(), read.clone());
    has(&lines(&mut app, 100, 60).join("\n"), &["codex reads it at its next input", "e: read 2 unread"]);
    assert!(!app.todo.iter().any(|d| matches!(d, Do::Ack { .. })));
    let mut desk = Desk::new();
    let id = desk.parent("届いた依頼");
    read.talk = Some(desk.store.talk(&id, 10).unwrap());
    press(&mut app, &["e"]);
    app.on_detail("a1".into(), read);
    assert!(app.todo.iter().any(|d| matches!(d, Do::Ack { agent, through } if agent == "a1" && *through > 0)));
}

/// f と R は、同じ手順でモデルを選んでから頼む。Esc なら何もしない。
#[test]
fn forking_and_rotating_ask_for_the_model() {
    let asked = |did: Vec<Do>| {
        did.into_iter().find_map(|d| match d {
            Do::Fork { agent, model, .. } => Some(("fork", agent, model)),
            Do::Rotate { agent, model, .. } => Some(("rotate", agent, model)),
            _ => None,
        })
    };
    // native は、config.json の models から選ぶ
    for (name, verb) in [("f", "fork"), ("R", "rotate")] {
        for (answer, model) in [("Enter", Some("demo")), ("1", Some("demo")), ("2", Some("second")), ("Esc", None), ("9", None)] {
            let mut app = app();
            let mut next = records();
            next.config.models.insert("second".into(), ModelConfig { kind: "none".into(), model: "y".into() });
            next.at += 1;
            app.on_records(next);
            assert!(asked(press(&mut app, &["j", name])).is_none());
            has(&lines(&mut app, 100, 42).join("\n"), &["Model:", "[1] demo (default)   [2] second", &format!("main  >  {verb}")]);
            assert_eq!(asked(press(&mut app, &[answer])), model.map(|m| (verb, "a1".to_string(), m.to_string())), "{name} {answer}");
        }
    }
    // 製品のモデルから選ぶ。既定は、Claude Code では Project に登録したモデルで、Codex では何も指定しない
    for (provider, shown) in [(Provider::Claude, "[1] default (demo)   [2] fable   [3] opus   [4] sonnet"), (Provider::Codex, "[1] default (codex default)   [2] gpt-x")] {
        for (name, verb) in [("f", "fork"), ("R", "rotate")] {
            let (first, second) = if provider == Provider::Claude { ("demo", "fable") } else { ("", "gpt-x") };
            for (answer, model) in [("Enter", Some(first)), ("1", Some(first)), ("2", Some(second)), ("Esc", None), ("9", None)] {
                let mut app = with_product(open(provider, None), true);
                assert!(asked(press(&mut app, &[name])).is_none());
                assert!(app.message.contains("from its records"), "{}", app.message);
                has(&lines(&mut app, 120, 42).join("\n"), &[shown, &format!("main  >  {verb}")]);
                assert_eq!(asked(press(&mut app, &[answer])), model.map(|m| (verb, "a1".to_string(), m.to_string())), "{name} {answer}");
            }
        }
    }
    // Master は1つだけなので、分岐の代わりに理由を出す
    let mut app = app();
    let mut next = records();
    let mut master = agent("m", "Master", AgentState::Idle);
    master.agent.role = Role::Master;
    next.seen.push(master);
    next.products.insert("m".into(), open(Provider::Claude, None));
    next.at += 1;
    app.on_records(next);
    press(&mut app, &["h", "g", "j", "f"]);
    assert!(app.ask.is_none() && app.message.starts_with("There is only one Master"), "{}", app.message);
    press(&mut app, &["R"]);
    has(&lines(&mut app, 100, 42).join("\n"), &["(master)  >  rotate", "[1] default (claude default)"]);

    let mut app = with_product(open(Provider::Codex, None), true);
    app.machine.available = |_| Err(Error::unavailable("not installed"));
    press(&mut app, &["R"]);
    assert_eq!((app.ask.is_none(), app.message.as_str()), (true, "not installed"));
}

fn layout(inside: bool) -> Layout {
    let pane = |id: &str, active| {
        let mut pane = Pane::default();
        (pane.id, pane.session, pane.active, pane.attached, pane.window_width) = (id.into(), SESSION.into(), active, true, 200);
        pane
    };
    Layout { panes: vec![pane("%1", !inside), pane("%2", inside)], ui: "%1".into(), slot: "%2".into(), asked: false }
}

#[test]
fn slow_answers_do_not_reach_another_row() {
    // 続けて移る間、照会は答えず、後から順に届く
    let mut app = app();
    for name in ["j", "j", "j"] {
        app.key(key(name));
    }
    let asked: Vec<String> = app.todo.iter().filter_map(|d| if let Do::Detail { agent, .. } = d { Some(agent.clone()) } else { None }).collect();
    assert_eq!(asked, ["a1", "a2", "old0"]);
    assert!(!app.todo.iter().any(|d| matches!(d, Do::Show(_))), "移っている間は、右を切り替えない");
    app.todo.clear();
    let mut late = detail("a1");
    late.situation.as_mut().unwrap().questions = vec![crate::store::Question { event_id: "e".into(), request_id: "r".into(), step: "s".into(), body: "別の行の質問".into() }];
    app.on_detail("a1".into(), late);
    let shown = lines(&mut app, 72, 42);
    assert!(!shown.iter().any(|l| l.contains("別の行の質問") || l.contains("# Next")), "{shown:#?}");
    app.on_detail("old0".into(), detail("old0"));
    assert!(lines(&mut app, 72, 42).iter().any(|l| l == "   r: resume"));
    app.settle();
    assert!(app.todo.iter().any(|d| matches!(d, Do::Show(t) if t.agent == "old0")));

    // キーの前に読み始めた tmux の配置は、いまの居場所を変えない
    let before = app.turn;
    press(&mut app, &["k"]);
    app.on_layout(layout(true), before);
    assert_eq!(app.level, Level::Sessions);
    app.on_layout(layout(true), app.turn);
    assert_eq!(app.level, Level::Input);

    // 開く間に打ったキーは、左では扱わず、開いた相手へ順に渡す
    let mut app = self::app();
    press(&mut app, &["j"]);
    for name in ["Enter", "x", "y"] {
        app.key(key(name));
    }
    assert!(app.ask.is_none() && !app.todo.iter().any(|d| matches!(d, Do::Stop { .. })));
    app.on_done(Did::Entered(Ok(true)));
    assert!(app.todo.iter().any(|d| matches!(d, Do::Type(keys) if keys.len() == 2)));
}

#[test]
fn arrivals_do_not_move_the_selection() {
    let mut app = app();
    press(&mut app, &["j", "j"]);
    let chosen = app.current().unwrap().key.clone();
    // 前に新しい会話と Master が入り、未読が付き、選んでいるものは件数外の終了済みになる
    let mut next = records();
    let mut master = agent("m", "Master", AgentState::Idle);
    (master.agent.role, master.agent.unread, master.agent.open_questions) = (Role::Master, 2, 1);
    next.seen.insert(0, master);
    next.seen.insert(0, agent("new", "新しい会話", AgentState::Running));
    next.at += 1;
    app.on_records(next.clone());
    assert_eq!((app.current().unwrap().key.clone(), app.level), (chosen.clone(), Level::Sessions));
    let shown = lines(&mut app, 72, 42);
    assert!(shown[0].starts_with(" (master)") && shown[1].contains("2 unread  1 question"), "{shown:#?}");
    for seen in &mut next.seen {
        if seen.agent.id == "a2" {
            (seen.agent.state, seen.agent.state_since) = (AgentState::Stopped, 0);
        }
    }
    next.at += 1;
    app.on_records(next.clone());
    assert_eq!(app.current().unwrap().key, chosen);

    // 閉じる問いの途中で、相手が終われば取り消す。別の行には向かない
    press(&mut app, &["k", "x"]);
    assert!(matches!(&app.ask, Some(Ask::Close { key: Key::Agent(id), .. }) if id == "a1"));
    next.seen.iter_mut().filter(|s| s.agent.id == "a1").for_each(|s| s.agent.state = AgentState::Stopped);
    next.at += 1;
    app.on_records(next.clone());
    assert!(app.ask.is_none() && !press(&mut app, &["y"]).iter().any(|d| matches!(d, Do::Stop { .. })));

    // 読み始めの古い一覧が後から届いても、戻らない。閉じて開き直しても、同じ行を選ぶ
    app.on_records(records());
    assert!(app.records.as_ref().unwrap().seen("new").is_some());
    app.settle();
    let saved = app.todo.iter().find_map(|d| if let Do::SaveView(v) = d { Some(v.clone()) } else { None }).unwrap();
    let mut again = App::new(app.paths.clone(), Some(&saved));
    again.on_records(next);
    assert_eq!((again.current().unwrap().key.clone(), again.level), (app.current().unwrap().key.clone(), Level::Sessions));
}

fn feed(agent: &str) -> Feed {
    Feed {
        agent: agent.into(),
        seen: None,
        titles: Default::default(),
        talk: Talk { said: vec![], partial: String::new(), older: false },
        questions: vec![],
        approvals: vec![],
        open: vec![],
        own: vec![],
        manager: true,
        product: None,
        draft: None,
        limit: 100,
        at: NOW,
    }
}

fn types(chat: &mut Chat, text: &str) {
    text.chars().for_each(|c| chat.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)));
}

#[test]
fn what_is_typed_stays_with_its_session() {
    let mut chat = Chat::default();
    chat.aim("a1", true);
    types(&mut chat, "入力の途");
    // 着信で、下書き・種類・カーソルは変わらない
    let mut asked = feed("a1");
    asked.questions = vec![crate::store::Question { event_id: "q1".into(), request_id: "r".into(), step: "s".into(), body: "どちらにしますか".into() }];
    let before = chat.draw(60, 20).1;
    chat.on_feed(asked.clone());
    assert!(before.is_some());
    types(&mut chat, "中");
    // 相手を変えると、下書きを残して空の入力欄になる。遅れて届いた前の会話は出さない
    chat.aim("a2", true);
    chat.on_feed(asked.clone());
    types(&mut chat, "別");
    assert!(chat.todo.iter().any(|d| matches!(d, chat::Do::SaveDraft { agent, draft } if agent == "a1" && draft.contains("入力の途中"))));
    chat.todo.clear();
    chat.key(key("Enter"));
    let sent = |chat: &mut Chat| std::mem::take(&mut chat.todo).into_iter().find_map(|d| if let chat::Do::Send { agent, key, mode, text } = d { Some((agent, key, mode, text)) } else { None });
    let (to, _, mode, text) = sent(&mut chat).unwrap();
    assert_eq!((to.as_str(), mode, text.as_str()), ("a2", Mode::Request, "別"));
    // 戻ると続きから打てる。送れなければ残り、同じ内容は同じキーで送り直す
    chat.aim("a1", true);
    chat.on_sent("a2", Ok(String::new()));
    chat.on_feed(asked);
    chat.key(key("Enter"));
    let first = sent(&mut chat).unwrap();
    assert_eq!((first.0.as_str(), &first.2, first.3.as_str()), ("a1", &Mode::Request, "入力の途中"));
    chat.on_sent("a1", Err("database is locked".into()));
    chat.key(key("Enter"));
    assert_eq!(sent(&mut chat).unwrap(), first);
    // 送り終えたら、待っている質問への返信になる
    chat.on_sent("a1", Ok(String::new()));
    types(&mut chat, "左");
    chat.key(key("Enter"));
    assert_eq!(sent(&mut chat).unwrap().2, Mode::Reply("q1".into()));

    let mut open = feed("a3");
    open.open.push(crate::store::Request {
        id: "r3".into(), agent_id: "a3".into(), event_id: "e3".into(), parent_id: None, for_request: None,
        waits_on: None, state: RequestState::Accepted, body: "取消す依頼".into(), result_event: None, created_at: NOW, updated_at: NOW,
    });
    chat.aim("a3", true);
    chat.on_feed(open);
    chat.key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    chat.key(key("Enter"));
    assert!(sent(&mut chat).is_none());
    types(&mut chat, "不要になった");
    chat.key(key("Enter"));
    let (to, _, mode, reason) = sent(&mut chat).unwrap();
    assert_eq!((to.as_str(), mode, reason.as_str()), ("a3", Mode::Cancel("r3".into()), "不要になった"));
}

/// 現行と同じ並び(待ちの長い順、作業中、終了の新しい順)。続けて移っている間は並べ替えず、止まったら直す。
#[test]
fn rows_hold_still_while_moving() {
    let mut app = App::new(Paths { state: "/nonexistent".into(), config: "/nonexistent".into() }, None);
    let mut next = records();
    let mut long = agent("a3", "長く待つ", AgentState::Idle);
    long.agent.state_since = NOW - 2 * HOUR;
    next.seen.push(long);
    app.on_records(next.clone());
    let order = |app: &App| app.group().unwrap().rows.iter().filter_map(|r| r.agent().map(String::from)).collect::<Vec<_>>();
    assert_eq!(order(&app), ["a3", "a2", "a1", "s1", "old0", "old1", "old2"]);

    // j を押している途中に、次の行が作業中に、いまの行が終了に変わり、新しい待ちが前に入る
    press(&mut app, &["j"]);
    let mut state = |app: &mut App, id: &str, state: AgentState, since: i64| {
        let seen = next.seen.iter_mut().find(|s| s.agent.id == id).unwrap();
        (seen.agent.state, seen.agent.state_since) = (state, since);
        next.at += 1;
        app.on_records(next.clone());
    };
    state(&mut app, "a2", AgentState::Running, NOW);
    state(&mut app, "a3", AgentState::Stopped, NOW);
    state(&mut app, "a1", AgentState::Idle, NOW - 3 * HOUR);
    assert_eq!(app.current().unwrap().agent(), Some("a3"));
    let mut visited = vec![];
    for _ in 0..3 {
        press(&mut app, &["j"]);
        visited.push(app.current().unwrap().agent().unwrap().to_string());
    }
    assert_eq!(visited, ["a2", "a1", "old0"]);
    press(&mut app, &["k"]);
    assert_eq!(app.current().unwrap().agent(), Some("a1"));

    // 止まったら本来の並びになる。選択も、右に出す相手も替わらない
    app.settle();
    app.todo.clear();
    app.rest();
    assert_eq!(order(&app)[..4], ["a1", "s1", "a2", "a3"]);
    assert_eq!(app.current().unwrap().agent(), Some("a1"));
    // 右の会話の中に居る間に並び替わっても、同じ相手に居る
    press(&mut app, &["Enter"]);
    state(&mut app, "a1", AgentState::Running, NOW);
    assert_eq!((app.level, app.current().unwrap().agent()), (Level::Input, Some("a1")));
    app.settle();
    assert!(!app.todo.iter().any(|d| matches!(d, Do::Show(_))), "{:?}", app.todo);
}

fn approval(id: &str, target: &str, body: &str) -> Approval {
    Approval { event_id: id.into(), request_id: None, state: "requested".into(), action: "write_file".into(), target: target.into(), version: "new".into(), body: body.into() }
}

#[test]
fn only_the_approval_on_the_screen_is_answered() {
    let shown = |chat: &mut Chat| {
        let (buf, _) = chat.draw(60, 20);
        (0..20).map(|y| plain(&buf, y)).collect::<Vec<_>>().join("\n")
    };
    let answers = |chat: &mut Chat| {
        let found = std::mem::take(&mut chat.todo).into_iter().filter_map(|d| if let chat::Do::Approve { event, granted, .. } = d { Some((event, granted)) } else { None });
        found.collect::<Vec<_>>()
    };
    let tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
    let mut asked = feed("a1");
    let long = (0..40).map(|i| format!("{i} 行目")).collect::<Vec<_>>().join("\n");
    asked.approvals = vec![approval("e1", "/tmp/one.txt", &format!("{long}\n見えない\u{202e}文字"))];
    let mut chat = Chat::default();
    chat.aim("a1", true);
    chat.on_feed(asked.clone());
    types(&mut chat, "下書き");
    assert!(shown(&mut chat).contains("Tab: review 1 approval"));

    // 描く前に打たれた y と、最後まで出していない間の y は受けない
    chat.key(tab);
    chat.key(key("y"));
    assert!(shown(&mut chat).contains("対象  /tmp/one.txt"));
    chat.key(key("y"));
    assert!(answers(&mut chat).is_empty());
    // 読んでいる間に、別の承認が前に入っても、出しているものは替わらない
    asked.approvals.insert(0, approval("e0", "/tmp/zero.txt", "先に入った"));
    chat.on_feed(asked.clone());
    for _ in 0..4 {
        chat.key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
        let text = shown(&mut chat);
        assert!(text.contains("/tmp/one.txt") && !text.contains("zero"), "{text}");
    }
    assert!(shown(&mut chat).contains("見えない<U+202E>文字"));
    chat.key(key("y"));
    chat.key(key("y"));
    assert_eq!(answers(&mut chat), [("e1".to_string(), true)]);
    // 済んだら会話に戻り、下書きは残る。次の承認は、自分で開くまで出さない
    chat.on_answered("e1", Ok("Approved".into()));
    let text = shown(&mut chat);
    assert!(text.contains("Approved") && text.contains("下書き"), "{text}");
    chat.key(key("y"));
    assert!(shown(&mut chat).contains("下書きy") && answers(&mut chat).is_empty());

    // 出している間に無くなったら、受けない
    asked.approvals.pop();
    chat.on_feed(asked.clone());
    chat.key(tab);
    assert!(shown(&mut chat).contains("/tmp/zero.txt"));
    asked.approvals.clear();
    chat.on_feed(asked.clone());
    chat.key(key("y"));
    assert!(shown(&mut chat).contains("no longer open") && answers(&mut chat).is_empty());
    // 相手が替わったら閉じる。前の相手の承認には向かわない
    asked.approvals = vec![approval("e2", "/tmp/two.txt", "短い")];
    chat.key(key("Esc"));
    chat.on_feed(asked.clone());
    chat.key(tab);
    shown(&mut chat);
    chat.aim("a2", true);
    chat.key(key("y"));
    assert!(answers(&mut chat).is_empty());
    // 断る
    chat.aim("a1", true);
    chat.on_feed(asked);
    chat.key(tab);
    shown(&mut chat);
    chat.key(key("n"));
    assert_eq!(answers(&mut chat), [("e2".to_string(), false)]);
}

/// 会話の記録を、一時フォルダの中だけから読む。
fn no_files(paths: &Paths) -> Readers {
    Readers::new(Homes { claude: paths.state.join("claude"), codex: paths.state.join("codex") }, paths.state.join("workflow.db"))
}

/// 一時フォルダの DB と、その画面。
struct Desk {
    _temp: tempfile::TempDir,
    paths: Paths,
    project: Project,
    store: Store,
    keys: usize,
}

impl Desk {
    fn new() -> Desk {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths { state: temp.path().join("state"), config: temp.path().join("config") };
        let root = temp.path().canonicalize().unwrap().join("demo");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&paths.config).unwrap();
        let config = serde_json::json!({"projects": [{"name": "demo", "root": root}]});
        std::fs::write(paths.config_file(), config.to_string()).unwrap();
        let project = Project { name: "demo".into(), root, subdirs: vec![], default_model: String::new(), description: String::new(), skills: vec![] };
        let mut store = Store::open(&paths).unwrap();
        store.start_manager("m", 0).unwrap();
        Desk { _temp: temp, paths, project, store, keys: 0 }
    }
    fn parent(&mut self, title: &str) -> String {
        let id = self.store.create_parent(&Principal::Human, &self.project, "demo", &self.project.root, &["read", "write:approval"]).unwrap().id;
        self.say(&id, &Mode::Request, title);
        id
    }
    fn say(&mut self, to: &str, mode: &Mode, text: &str) {
        self.keys += 1;
        send(&self.paths, &mut self.store, to, &format!("k{}", self.keys), mode, text).unwrap();
    }
    fn begin(&mut self, agent: &str) -> Claim {
        let claim = self.store.claim("m").unwrap().unwrap();
        assert_eq!(claim.agent.id, agent);
        self.store.take_in(&claim).unwrap();
        claim
    }
    fn plan(&mut self, claim: &Claim) -> Call {
        self.keys += 1;
        let block = Block::ToolCall { id: format!("c{}", self.keys), name: "write_file".into(), input: Value::Null };
        self.store.save_response(claim, &[block], 1, 1).unwrap().remove(0)
    }
    fn act(&mut self, claim: &Claim, op: Op) {
        let call = self.plan(claim);
        assert!(self.store.act(claim, &call, &op).unwrap());
        self.store.save_results(claim).unwrap();
    }
    fn request(&self, agent: &str) -> String {
        self.store.requests(agent).unwrap().last().unwrap().id.clone()
    }
    /// 管理プロセスが動いているように見せる。返したものを捨てるまで続く。
    fn watch(&self) -> std::fs::File {
        let lock = std::fs::File::create(self.paths.lock()).unwrap();
        lock.lock().unwrap();
        lock
    }
    fn talk(&self, id: &str) -> String {
        let (buf, _) = self.chat(id).draw(200, 60);
        (0..60).map(|y| plain(&buf, y)).collect::<Vec<_>>().join("\n")
    }
    /// 一覧と下段。id の行を選ぶ。
    fn screen(&self, id: &str) -> String {
        let mut app = App::new(self.paths.clone(), None);
        app.on_records(read_records(&self.paths, &self.store, &mut no_files(&self.paths)).unwrap());
        app.todo.clear();
        press(&mut app, &["h", "g"]);
        while app.current().and_then(|r| r.agent()) != Some(id) || app.level != Level::Sessions {
            press(&mut app, &["j"]);
            assert_ne!(app.message, "No more rows", "{id}");
        }
        app.on_detail(id.into(), read_detail(&self.store, id, false).unwrap());
        lines(&mut app, 100, 90).join("\n")
    }
    fn chat(&self, id: &str) -> Chat {
        let mut chat = Chat::default();
        chat.aim(id, true);
        chat.on_feed(read_feed(&self.paths, &self.store, id, 100).unwrap());
        chat.draw(80, 40);
        chat
    }
}

fn has(shown: &str, texts: &[&str]) {
    for text in texts {
        assert!(shown.contains(text), "{text}\n{shown}");
    }
}

/// 交代は、仕事を移して元を止める。できなければ元のまま。分岐は、元を残して仕事を持っていかない。
#[test]
fn rotating_moves_the_work_and_forking_leaves_it() {
    let mut desk = Desk::new();
    let (old, project) = (desk.parent("画面を直す"), desk.project.clone());
    let run = desk.begin(&old);
    let sub = NewSub { title: "調べる担当".into(), runner: "cli".into(), model: "demo".into(), cwd: "/tmp".into(), permissions: vec![], text: "調べて".into(), tasks: vec![] };
    desk.act(&run, Op::Delegate { request: None, sub });
    desk.act(&run, Op::Ask { to: None, request: None, step: "色".into(), text: "何色ですか".into() });
    // 操作の途中は、交代できない。余分な会話も作らない
    let call = desk.plan(&run);
    assert!(desk.store.begin_call(&run, &call, "/tmp/x", "1").unwrap());
    let agents = desk.store.agents().unwrap().len();
    assert!(rotate(&mut desk.store, &old, &project, "demo").unwrap_err().message.contains("Not rotated"));
    assert_eq!((desk.store.agents().unwrap().len(), desk.store.agent(&old).unwrap().state), (agents, AgentState::Running));
    desk.store.end_call(&call, Ok("ok")).unwrap();
    desk.store.save_results(&run).unwrap();

    let fork = desk.store.fork(&Principal::Human, &old, "demo").unwrap().id;
    has(&desk.screen(&fork), &["Parent [fork] 画面を直す", "Forked from 画面を直す", "Enter: send a request"]);
    assert!(desk.store.requests(&fork).unwrap().is_empty() && desk.store.open_questions(&fork).unwrap().is_empty());

    let new = rotate(&mut desk.store, &old, &project, "demo").unwrap();
    assert!(desk.store.check(&run).is_err(), "元の実行は、もう書けない");
    assert_eq!(desk.store.agent(&old).unwrap().state, AgentState::Stopped);
    has(&desk.screen(&old), &["Rotated to "]);
    has(&desk.screen(&new), &["Rotated from 画面を直す", "(taken over from 画面を直す)", "# Questions", "何色ですか", "# Subs", "調べる担当", "1 question"]);
    // 引き継いだ質問に、右の会話から答えられる
    let mut chat = desk.chat(&new);
    types(&mut chat, "赤");
    chat.key(key("Enter"));
    let Some(chat::Do::Send { agent, mode, text, .. }) = chat.todo.pop() else { panic!() };
    desk.say(&agent, &mode, &text);
    assert!(desk.store.open_questions(&new).unwrap().is_empty());
    // もう一度は交代できず、後から作ったものは止める
    assert!(rotate(&mut desk.store, &old, &project, "demo").is_err());
    let running = desk.store.agents().unwrap().iter().filter(|a| a.state != AgentState::Stopped && a.role == Role::Parent).count();
    assert_eq!(running, 2, "後継と分岐だけが残る");
}

/// 一覧で移す。コマンド(project assign)と同じ関数なので、どちらで変えても一覧に出る。
#[test]
fn a_session_is_moved_to_another_project() {
    let mut desk = Desk::new();
    let text = std::fs::read_to_string(desk.paths.config_file()).unwrap();
    let mut config: Value = serde_json::from_str(&text).unwrap();
    let other = desk.project.root.parent().unwrap().join("other");
    config["projects"].as_array_mut().unwrap().push(serde_json::json!({"name": "other", "root": other}));
    std::fs::write(desk.paths.config_file(), config.to_string()).unwrap();
    let id = desk.parent("移す仕事");
    let mut app = App::new(desk.paths.clone(), None);
    let mut at = 1;
    let mut reload = |app: &mut App, desk: &Desk| {
        at += 1;
        app.on_records(Records { at, ..read_records(&desk.paths, &desk.store, &mut no_files(&desk.paths)).unwrap() });
    };
    reload(&mut app, &desk);
    let place = |app: &App| app.groups.iter().find(|g| g.find(&Key::Agent(id.clone())).is_some()).unwrap().name.clone();
    let assign = |desk: &Desk, name: Option<&str>| show_under(&desk.paths, &Config::load(&desk.paths), || Ok(Principal::Human), &id, name).map(|(_, written)| written.map(String::from));

    press(&mut app, &["j"]);
    for (answer, group, said) in [("2", "other", "Moved to \"other\""), ("1", "demo", "Already in \"demo\" by its directory. Override removed"), ("2", "other", "Moved to \"other\""), ("0", "demo", "Override removed. Now in demo")] {
        press(&mut app, &["m"]);
        has(&lines(&mut app, 100, 42).join("\n"), &["Move to:   [1] demo   [2] other   [0] clear (use cwd)   Esc: cancel"]);
        let did = press(&mut app, &[answer]);
        let Some(Do::Move { agent, project }) = did.into_iter().find(|d| matches!(d, Do::Move { .. })) else { panic!() };
        let written = assign(&desk, project.as_deref()).unwrap();
        reload(&mut app, &desk);
        app.on_done(Did::Moved { agent, asked: project, written });
        // 選んでいる行は、移った先へ付いていく
        assert_eq!((place(&app).as_str(), app.project.as_deref(), app.message.as_str()), (group, Some(group), said));
        assert_eq!(app.current().unwrap().agent(), Some(id.as_str()));
    }
    assert!(!press(&mut app, &["m", "9", "Esc"]).iter().any(|d| matches!(d, Do::Move { .. })));
    // 画面の外から変えた
    assign(&desk, Some("other")).unwrap();
    reload(&mut app, &desk);
    assert_eq!(place(&app), "other");
    assert!(assign(&desk, Some("none")).is_err());

    // 後継は、移した先に出す
    let new = desk.parent("続き");
    follow(&mut desk.store, &id, &new).unwrap();
    assert_eq!(desk.store.shown_under().unwrap().get(&new).map(String::as_str), Some("other"));
}

/// 止まった・失敗した・深すぎる・解けない循環の知らせは、本人が見る所に出る。
#[test]
fn notices_reach_the_user() {
    let mut desk = Desk::new();
    let text = std::fs::read_to_string(desk.paths.config_file()).unwrap();
    let mut config: Value = serde_json::from_str(&text).unwrap();
    config["limits"] = serde_json::json!({"depth": 1});
    std::fs::write(desk.paths.config_file(), config.to_string()).unwrap();
    desk.store = Store::open(&desk.paths).unwrap();
    let _lock = desk.watch();

    // 頼んだ相手を本人が止めた
    let (a, b) = (desk.parent("頼む側"), desk.parent("頼まれる側"));
    let run = desk.begin(&a);
    desk.act(&run, Op::Request { to: b.clone(), request: None, text: "頼む".into(), corrects: None, tasks: vec![] });
    desk.store.finish(&run, "").unwrap();

    // 深さの上限を超えて頼んだ
    let run = desk.begin(&b);
    let c = desk.store.create_parent(&Principal::Human, &desk.project, "demo", &desk.project.root, &["read"]).unwrap().id;
    let (call, for_b) = (desk.plan(&run), desk.request(&b));
    let deeper = Op::Request { to: c.clone(), request: Some(for_b), text: "さらに頼む".into(), corrects: None, tasks: vec![] };
    let _ = desk.store.act(&run, &call, &deeper);
    desk.store.save_results(&run).unwrap();
    has(&desk.screen(&b), &["1 unread"]);
    has(&desk.talk(&b), &["── 知らせ", "1 deep"]);

    desk.store.stop(&Principal::Human, &b).unwrap();
    has(&desk.screen(&a), &["waits: stopped"]);
    has(&desk.talk(&a), &["── 知らせ", "is not running"]);

    // 実行が失敗した
    let run = desk.begin(&a);
    desk.store.fail(&run, "モデルにつながらない").unwrap();
    has(&desk.screen(&a), &["failed", "unread", "モデルにつながらない", "r: resume"]);
    has(&desk.talk(&a), &["── 知らせ", "モデルにつながらない"]);
}

/// 管理プロセスが居ない間の「実行中」は、分からないと出し、再開ではなく実行待ちにする。
#[test]
fn a_run_nobody_watches_is_unknown() {
    let mut desk = Desk::new();
    let id = desk.parent("途中の仕事");
    desk.begin(&id);
    let row = |shown: &str| shown.lines().find(|l| l.contains("途中の仕事")).unwrap().to_string();
    let lock = desk.watch();
    assert!(row(&desk.screen(&id)).contains("running"));
    drop(lock);
    let shown = desk.screen(&id);
    assert!(row(&shown).contains("unknown") && shown.contains("保存済み・実行待ち") && !shown.lines().any(|l| l == "   r: resume"), "{shown}");
    has(&desk.talk(&id), &["保存済み・実行待ち (manager not running)"]);
    let mut app = App::new(desk.paths.clone(), None);
    app.on_records(read_records(&desk.paths, &desk.store, &mut no_files(&desk.paths)).unwrap());
    let mut keys = vec!["h", "g"];
    keys.extend(["j"; 3]);
    press(&mut app, &keys);
    assert_eq!(app.current().and_then(|r| r.agent()), Some(id.as_str()));
    let did = press(&mut app, &["r"]);
    assert!(!did.iter().any(|d| matches!(d, Do::Resume { .. })) && app.message.contains("manager not running"), "{}", app.message);
}

/// 記録(DB)から画面までを通す。モデルも管理プロセスも動かさない。
#[test]
fn what_the_user_sends_is_recorded_and_shown() {
    let temp = tempfile::tempdir().unwrap();
    let paths = Paths { state: temp.path().join("state"), config: temp.path().join("config") };
    let root = temp.path().join("demo");
    std::fs::create_dir_all(&root).unwrap();
    let project = Project { name: "demo".into(), root: root.clone(), subdirs: vec![], default_model: String::new(), description: String::new(), skills: vec![] };
    let (mut store, me) = (Store::open(&paths).unwrap(), Principal::Human);
    let id = store.create_parent(&me, &project, "demo", &root, &["read"]).unwrap().id;
    let screen = |store: &Store| {
        let mut app = App::new(paths.clone(), None);
        app.on_records(read_records(&paths, store, &mut no_files(&paths)).unwrap());
        app.todo.clear();
        press(&mut app, &["j"]);
        app.on_detail(id.clone(), read_detail(store, &id, true).unwrap());
        lines(&mut app, 72, 60).join("\n")
    };

    // 管理プロセスが止まっていれば、保存だけされたことを伝える
    assert_eq!(send(&paths, &mut store, &id, "k1", &Mode::Request, "画面を直して").unwrap(), "保存済み・実行待ち");
    let shown = screen(&store);
    assert!(shown.contains("保存済み・実行待ち") && shown.contains("# Request  accepted  from human") && shown.contains("   画面を直して"), "{shown}");
    let first = store.own_events(&id, 5).unwrap()[0].id.clone();
    send(&paths, &mut store, &id, "k2", &Mode::Correct(first), "色も直して").unwrap();
    assert!(screen(&store).contains("# correction  from human"));

    // 実行に入り、質問で待つ
    store.start_manager("m", 0).unwrap();
    let claim = store.claim("m").unwrap().unwrap();
    store.take_in(&claim).unwrap();
    store.ask(&claim, None, "色を決める", "赤と青のどちらですか").unwrap();
    store.interrupt(&claim).unwrap();
    let shown = screen(&store);
    assert!(shown.contains("# Questions") && shown.contains("赤と青のどちらですか") && shown.contains("1 question"), "{shown}");

    // 右の会話に入ると返信になり、記録では質問に結ばれる
    store.save_view("draft:x", "").unwrap();
    let mut chat = Chat::default();
    chat.aim(&id, true);
    chat.on_feed(read_feed(&paths, &store, &id, 100).unwrap());
    let (buf, _) = chat.draw(80, 30);
    let shown = (0..30).map(|y| plain(&buf, y)).collect::<Vec<_>>().join("\n");
    for text in ["── 依頼  human", "画面を直して", "── 訂正  human", "── 質問", "── 返信: 赤と青のどちらですか"] {
        assert!(shown.contains(text), "{text}\n{shown}");
    }
    assert!(chat.todo.iter().any(|d| matches!(d, chat::Do::Ack { through, .. } if *through > 0)));
    chat.todo.clear();
    types(&mut chat, "青");
    chat.key(key("Enter"));
    let Some(chat::Do::Send { agent, key, mode, text }) = chat.todo.pop() else { panic!() };
    send(&paths, &mut store, &agent, &key, &mode, &text).unwrap();
    assert!(store.open_questions(&id).unwrap().is_empty());

    // 止めた相手への依頼は、再開を待つ
    store.stop(&me, &id).unwrap();
    assert!(send(&paths, &mut store, &id, "k3", &Mode::Request, "続き").unwrap().starts_with("保存済み・再開待ち"));
}

/// 名前・モデル・コンテキスト量は、Claude Code と Codex の記録から読む。読めない記録は空になる。
#[test]
fn names_and_tokens_come_from_the_records_on_disk() {
    let temp = tempfile::tempdir().unwrap();
    let homes = Homes { claude: temp.path().join("claude"), codex: temp.path().join("codex") };
    let (sessions, folder) = (homes.claude.join("sessions"), homes.claude.join("projects/p"));
    for dir in [&sessions, &folder, &homes.codex] {
        std::fs::create_dir_all(dir).unwrap();
    }
    std::fs::write(sessions.join("1.json"), r#"{"sessionId":"c1","name":"前の名前","updatedAt":1}"#).unwrap();
    std::fs::write(sessions.join("2.json"), r#"{"sessionId":"c1","name":"画面の\n 相談","updatedAt":2}"#).unwrap();
    std::fs::write(sessions.join("3.json"), "{壊れた").unwrap();
    let said = |tokens: u64, side: bool| format!(r#"{{"type":"assistant","isSidechain":{side},"message":{{"model":"claude-fable-5-2","usage":{{"input_tokens":{tokens},"cache_creation_input_tokens":1000,"cache_read_input_tokens":3000}}}}}}"#);
    // 最後の発言の後に、末尾の読み取り幅(128KB)より大きい結果が続く。subs の行と、書きかけの行は数えない
    let big = format!(r#"{{"type":"user","text":"{}"}}"#, "x".repeat(300 * 1024));
    let log = folder.join("c1.jsonl");
    std::fs::write(&log, [said(1, false), said(40_000, false), big, said(900_000, true), r#"{"type":"assistant","mess"#.into()].join("\n")).unwrap();
    std::fs::write(folder.join("c2.jsonl"), "[]\nnot json\n{\"type\":\"assistant\"}\n").unwrap();

    let rollout = homes.codex.join("r1.jsonl");
    let count = |last: &str| format!(r#"{{"type":"event_msg","payload":{{"type":"token_count","info":{last}}}}}"#);
    std::fs::write(&rollout, [count(r#"{"total_token_usage":{"input_tokens":9000000},"last_token_usage":{"input_tokens":81200}}"#), count("null")].join("\n")).unwrap();
    let db = rusqlite::Connection::open(homes.codex.join("state_5.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE threads(id TEXT, name TEXT, title TEXT, model TEXT, rollout_path TEXT)").unwrap();
    db.execute("INSERT INTO threads VALUES('x1','集計','最初の発言の全文','gpt-6.2-sol',?)", [rollout.to_str().unwrap()]).unwrap();
    db.execute("INSERT INTO threads VALUES('x2',NULL,'最初の発言の全文',NULL,'/nonexistent')", []).unwrap();

    let mut reader = Reader::new(homes);
    let info = |name: &str, model: &str, tokens| Info { name: name.into(), model: model.into(), tokens };
    assert_eq!(reader.read(Provider::Claude, "c1"), info("画面の 相談", "fable", 44_000));
    assert_eq!(reader.read(Provider::Codex, "x1"), info("集計", "sol", 81_200));
    assert_eq!(reader.read(Provider::Codex, "x2"), info("最初の発言の全文", "", 0));
    for (provider, id) in [(Provider::Claude, "c2"), (Provider::Claude, "none"), (Provider::Codex, "none")] {
        assert_eq!(reader.read(provider, id), Info::default(), "{id}");
    }
    // 閉じた会話は、記録に残った題。自分で付けた題が先
    let titles = [r#"{"type":"custom-title","customTitle":"付けた題"}"#, r#"{"type":"ai-title","aiTitle":"自動の題"}"#];
    std::fs::write(folder.join("c3.jsonl"), titles.join("\n")).unwrap();
    std::fs::write(folder.join("c4.jsonl"), titles[1]).unwrap();
    assert_eq!((reader.read(Provider::Claude, "c3").name, reader.read(Provider::Claude, "c4").name), ("付けた題".into(), "自動の題".into()));
    // 増えた記録は読み直す
    std::fs::write(&log, said(210_000, false)).unwrap();
    assert_eq!(reader.read(Provider::Claude, "c1").tokens, 214_000);
}

/// 題のある親はその題、無い親は会話の名前、それも無ければ ID の先頭。モデルとコンテキスト量は、幅に合わせて縮めて省く。
#[test]
fn parents_are_told_apart_by_name_and_tokens() {
    let mut records = records();
    let named = |name: &str, model: &str, tokens| Product { info: Info { name: name.into(), model: model.into(), tokens }, ..open(Provider::Claude, Some("c")) };
    records.seen = vec![agent("a1", "付けた題", AgentState::Running), agent("a2", "", AgentState::Idle), agent("0123456789", "", AgentState::Idle), agent("old", "終わった親", AgentState::Stopped)];
    records.products = [("a1", named("使わない名前", "fable", 214_000)), ("a2", named("会話の名前", "sol", 81_200)), ("0123456789", named("", "", 0)), ("old", named("", "opus", 50_000))].map(|(id, p)| (id.to_string(), p)).into();
    let mut app = app();
    app.on_records(Records { at: NOW + 1, ..records });
    press(&mut app, &["h", "g"]);
    let row = |shown: &[String], word: &str| shown.iter().find(|l| l.contains(word)).cloned().unwrap_or_else(|| panic!("{word}: {shown:#?}"));

    let wide = lines(&mut app, 72, 30);
    println!("{}", wide.join("\n"));
    assert!(row(&wide, "Parent 付けた題").contains("F:214k  running"));
    assert!(row(&wide, "Parent 会話の名前").contains("S:81k  idle"));
    assert!(row(&wide, "Parent 01234567").ends_with("    idle   1h") && !wide.iter().any(|l| l.contains("012345678") || l.contains("50k") || l.contains("使わない名前")));
    while app.current().and_then(|r| r.agent()) != Some("a1") || app.level != Level::Sessions {
        press(&mut app, &["j"]);
        assert_ne!(app.message, "No more rows");
    }
    let chosen = lines(&mut app, 72, 30);
    println!("{}", chosen.join("\n"));
    let rule = row(&chosen, "─ NOTE");
    assert!(rule.contains("  fable 214k ─"), "{rule}");

    // 50桁の画面の一覧は24桁
    let narrow = lines(&mut app, 24, 30);
    println!("{}", narrow.join("\n"));
    assert!(narrow.iter().all(|l| width(l) <= 24) && narrow.iter().any(|l| l.contains("running")), "{narrow:#?}");
}

/// 親のすぐ下に、meme-flow、meme-workflow、内蔵の順で subs が並ぶ。終わったものは、その親で h を押したときだけ出る。行は選べない。
#[test]
fn subs_are_listed_under_their_parent() {
    let mut records = records();
    let mut owned = |id: &str, title: &str, state: AgentState| {
        let mut sub = agent(id, title, state);
        (sub.agent.role, sub.agent.owner_id) = (Role::Sub, Some("a1".into()));
        records.seen.push(sub);
    };
    owned("s2", "失敗した読み取り", AgentState::Failed);
    owned("s3", "古い下調べの担当", AgentState::Stopped);
    let sub = |title: &str, state: &str, finished: bool| Sub { title: title.into(), state: state.into(), finished };
    let found = vec![
        sub("一覧の表示を直す", "succeeded", true),
        sub("配色の案を比べる", "waiting_input", false),
        sub("結果の集計を待つ", "unknown", false),
        sub("余白の幅を調べる", "done", true),
        sub("記録の形を調べる", "running", false),
    ];
    // old0 は閉じた親
    records.subs.insert("old0".into(), found.clone());
    records.subs.insert("a1".into(), found);
    let mut app = app();
    app.on_records(Records { at: NOW + 1, ..records });
    let under = |app: &App, title: &str| -> Vec<(String, String)> {
        let rows = &app.groups.iter().find(|g| g.name == "main").unwrap().rows;
        let at = rows.iter().position(|r| r.left.contains(title)).unwrap();
        rows[at + 1..].iter().take_while(|r| !r.selectable()).map(|r| (format!("{}{}", r.tree, r.title), r.right[0][0].0.clone())).collect()
    };
    let expect = |rows: &[(&str, &str)]| rows.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>();
    let open = [("├ helper detail", "running"), ("├ 配色の案を比べる", "waiting_input"), ("├ 結果の集計を待つ", "unknown"), ("└ 記録の形を調べる", "running")];
    let closed = [("├ 結果の集計を待つ", "unknown"), ("└ 記録の形を調べる", "running")];
    press(&mut app, &["g"]);
    assert_eq!(under(&app, "架空の画面を直す"), expect(&open));
    assert_eq!(under(&app, "Old 0"), expect(&closed));
    for w in [49, 24] {
        let shown = lines(&mut app, w, 60);
        println!("{w}:\n{}", shown.join("\n"));
        assert!(shown.iter().all(|l| width(l) <= w as usize), "{shown:#?}");
        for (_, state) in open {
            assert!(shown.iter().any(|l| l.ends_with(state) && (l.contains('├') || l.contains('└'))), "{w} {state}: {shown:#?}");
        }
    }

    // 選べるのは親だけで、subs の行は飛ばす
    for _ in 0..12 {
        press(&mut app, &["j"]);
        assert!(app.current().is_none_or(|r| r.selectable()));
    }

    // h は、選んだ親の終わった subs だけを出し入れする
    let all = [
        ("├ helper detail", "running"), ("├ 失敗した読み取り", "failed"), ("├ 古い下調べの担当", "stopped"), ("├ 一覧の表示を直す", "succeeded"),
        ("├ 配色の案を比べる", "waiting_input"), ("├ 結果の集計を待つ", "unknown"), ("├ 余白の幅を調べる", "done"), ("└ 記録の形を調べる", "running"),
    ];
    let closed_all = [
        ("├ 一覧の表示を直す", "succeeded"), ("├ 配色の案を比べる", "succeeded"), ("├ 結果の集計を待つ", "unknown"), ("├ 余白の幅を調べる", "done"), ("└ 記録の形を調べる", "running"),
    ];
    let go = |app: &mut App, id: &str| {
        press(app, &["g"]);
        while app.current().and_then(|r| r.agent()) != Some(id) || app.level != Level::Sessions {
            press(app, &["j"]);
            assert_ne!(app.message, "No more rows");
        }
    };
    let parents = |app: &App| app.groups.iter().flat_map(|g| &g.rows).filter(|r| r.selectable()).count();
    let count = parents(&app);
    go(&mut app, "a1");
    press(&mut app, &["h"]);
    assert_eq!((under(&app, "架空の画面を直す"), under(&app, "Old 0"), parents(&app)), (expect(&all), expect(&closed), count));
    go(&mut app, "old0");
    press(&mut app, &["h"]);
    assert_eq!((under(&app, "架空の画面を直す"), under(&app, "Old 0"), parents(&app)), (expect(&all), expect(&closed_all), count));
    press(&mut app, &["h"]);
    assert_eq!((under(&app, "架空の画面を直す"), under(&app, "Old 0")), (expect(&all), expect(&closed)));
    go(&mut app, "a1");
    press(&mut app, &["h"]);
    assert_eq!(under(&app, "架空の画面を直す"), expect(&open));

    // Project の段の h は、終わった親だけを出し入れする
    press(&mut app, &["q", "h"]);
    assert!(parents(&app) > count);
    assert_eq!((under(&app, "架空の画面を直す"), under(&app, "Old 0")), (expect(&open), expect(&closed)));
    press(&mut app, &["h"]);
    assert_eq!(parents(&app), count);

    // 下端の親を選ぶと subs の行まで送る。入りきらなくても、選んだ親の行は見える
    let list = |app: &mut App, h: u16| lines(app, 49, h).into_iter().take_while(|l| !l.contains("─ NOTE")).collect::<Vec<_>>();
    press(&mut app, &["g"]);
    while app.current().and_then(|r| r.agent()) != Some("old0") || app.level != Level::Sessions {
        list(&mut app, 24);
        press(&mut app, &["j"]);
        assert_ne!(app.message, "No more rows");
    }
    let fits = list(&mut app, 24);
    assert!(fits.iter().any(|l| l.contains("Old 0")) && fits.last().unwrap().contains("記録の形を調べる"), "{fits:#?}");
    press(&mut app, &["h"]);
    let tight = list(&mut app, 16);
    assert!(tight.len() < 6 && tight[0].contains("Old 0"), "{tight:#?}");
}

/// subs は、親の会話の ID で3つの記録から読む。無い・形が違う・ロック中の記録は、その subs だけが出ない。
#[test]
fn subs_come_from_the_records_on_disk() {
    let temp = tempfile::tempdir().unwrap();
    let homes = Homes { claude: temp.path().join("claude"), codex: temp.path().join("codex") };
    let (sessions, folder, locks) = (homes.claude.join("sessions"), homes.claude.join("projects/p/c1/subagents"), homes.codex.join("thread-writer-locks"));
    for dir in [&sessions, &folder, &locks] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let parents = [("a1".to_string(), Provider::Claude, "c1".to_string()), ("a2".to_string(), Provider::Codex, "e1".to_string())];
    let shown = |found: &HashMap<String, Vec<Sub>>, agent: &str| -> Vec<String> { found.get(agent).into_iter().flatten().map(|s| format!("{} {} {}", s.title, s.state, s.finished)).collect() };
    let path = temp.path().join("workflow.db");

    // どの記録も無い。ファイルも作らない
    assert!(subs::Reader::new(homes.clone(), path.clone()).read(&parents).is_empty());
    assert!(!path.exists());

    // 親は、このテスト自身が動かしていることにする
    std::fs::write(sessions.join("1.json"), format!(r#"{{"sessionId":"c1","pid":{},"startedAt":1,"updatedAt":1}}"#, std::process::id())).unwrap();
    let spawn = |id: &str, age: u64, meta: &str, log: &str| {
        let meta_path = folder.join(format!("agent-{id}.meta.json"));
        std::fs::write(&meta_path, meta).unwrap();
        std::fs::File::open(&meta_path).unwrap().set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(age)).unwrap();
        std::fs::write(folder.join(format!("agent-{id}.jsonl")), log).unwrap();
    };
    let (busy, end) = (r#"{"type":"assistant","message":{"stop_reason":"tool_use"}}"#, r#"{"type":"assistant","message":{"stop_reason":"end_turn"}}"#);
    spawn("0123456789", 10, "{}", busy);
    spawn("b", 30, r#"{"description":"形を\n調べる","name":"使わない"}"#, &format!("{busy}\n{end}\n"));
    spawn("c", 20, r#"{"name":"付けた名前"}"#, r#"{"type":"user","message":{"content":[{"type":"text","text":"[Request interrupted by user]"}]}}"#);
    spawn("d", 5, r#"{"description":"孫","spawnDepth":2}"#, busy);

    let threads = rusqlite::Connection::open(homes.codex.join("state_5.sqlite")).unwrap();
    threads.execute_batch("CREATE TABLE threads(id TEXT, source TEXT, updated_at_ms INTEGER, name TEXT, title TEXT, model TEXT, rollout_path TEXT)").unwrap();
    let turns = rusqlite::Connection::open(homes.codex.join("thread_history_1.sqlite")).unwrap();
    turns.execute_batch("CREATE TABLE thread_turns(thread_id TEXT, status TEXT, rollout_ordinal INTEGER)").unwrap();
    for (id, parent, path, status) in [("t1", "e1", r#""/root/count""#, "inProgress"), ("t2-0123456789", "e1", "null", "completed"), ("t3", "e1", r#""/root/left""#, "inProgress"), ("t4", "other", r#""/root/other""#, "inProgress")] {
        let source = format!(r#"{{"subagent":{{"thread_spawn":{{"parent_thread_id":"{parent}","depth":1,"agent_path":{path}}}}}}}"#);
        threads.execute("INSERT INTO threads VALUES(?,?,?,'付けた題','','gpt-6.2-sol','')", rusqlite::params![id, source, now_ms()]).unwrap();
        turns.execute("INSERT INTO thread_turns VALUES(?,?,1)", [id, status]).unwrap();
    }
    let _held = std::fs::File::create(locks.join("t1.lock")).unwrap();
    // 誰も開いていない WAL の DB を読んでも、横にファイルを作らない
    for db in [threads, turns] {
        db.execute_batch("PRAGMA journal_mode=WAL").unwrap();
    }
    let beside = || ["state_5", "thread_history_1"].iter().flat_map(|n| ["wal", "shm"].map(|end| homes.codex.join(format!("{n}.sqlite-{end}")))).filter(|p| p.exists()).count();
    assert_eq!(beside(), 0);

    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("CREATE TABLE dispatches(id TEXT, worker_id TEXT, title TEXT, state TEXT, parent_session TEXT, created_at TEXT, updated_at TEXT);
        INSERT INTO dispatches VALUES('w0','w2','前の依頼','succeeded','c1','2027-01-01T00:00:00+00:00','2027-01-01T00:00:01+00:00');
        INSERT INTO dispatches VALUES('w5','w4','別の親に移る前の依頼','succeeded','c1','2027-01-01T00:00:00+00:00','2027-01-01T00:00:01+00:00');
        INSERT INTO dispatches VALUES('w2','w2','後の依頼','waiting_input','c1','2027-01-01T00:00:02+00:00','2027-01-01T00:00:03+00:00');
        INSERT INTO dispatches VALUES('w1-0123456789','w1','','failed','c1','2027-01-01T00:00:01+00:00','2027-01-01T00:00:09+00:00');
        INSERT INTO dispatches VALUES('w3','w3','別の親','running','zz','2027-01-01T00:00:01+00:00','2027-01-01T00:00:01+00:00');
        INSERT INTO dispatches VALUES('w4','w4','集計の依頼','running','e1','2027-01-01T00:00:01+00:00','2027-01-01T00:00:01+00:00');").unwrap();

    // w0 と w5 は、同じ担当に続きを頼んだので出ない
    let built_in = ["形を 調べる done true", "付けた名前 done true", "01234567 running false"];
    let mut reader = subs::Reader::new(homes.clone(), path.clone());
    let found = reader.read(&parents);
    assert_eq!(shown(&found, "a1"), [&["w1-01234 failed true", "後の依頼 waiting_input false"][..], &built_in].concat());
    // t3 は、ロックを開いているものが居ないので終わっている
    assert_eq!(shown(&found, "a2"), ["集計の依頼 running false", "count running false", "t2-01234 done true", "left done true"]);

    assert_eq!(homes.codex_thread("t1").unwrap().0, "付けた題");
    assert_eq!(beside(), 0);

    // 終わった記録は読み直し、親が終われば、終わりの印が無くても終わり
    std::fs::write(folder.join("agent-0123456789.jsonl"), format!("{busy}\n{end}\n")).unwrap();
    assert_eq!(shown(&reader.read(&parents), "a1")[4], "01234567 done true");
    std::fs::write(folder.join("agent-0123456789.jsonl"), busy).unwrap();
    std::fs::remove_file(sessions.join("1.json")).unwrap();
    assert_eq!(shown(&reader.read(&parents), "a1")[4], "01234567 done true");

    // ロック中、形が違う、DB でない
    db.execute_batch("BEGIN EXCLUSIVE").unwrap();
    assert_eq!(shown(&reader.read(&parents), "a1").len(), 3);
    db.execute_batch("ROLLBACK; ALTER TABLE dispatches RENAME COLUMN parent_session TO parent").unwrap();
    assert_eq!(shown(&reader.read(&parents), "a1").len(), 3);
    drop(db);
    std::fs::write(&path, "x".repeat(5000)).unwrap();
    rusqlite::Connection::open(homes.codex.join("state_5.sqlite")).unwrap().execute_batch("DROP TABLE threads").unwrap();
    let found = reader.read(&parents);
    assert_eq!((shown(&found, "a1").len(), shown(&found, "a2").len()), (3, 0));
}
