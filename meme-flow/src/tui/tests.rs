//! 画面を文字の格子に描き、meme-workflow の記録(contract/tui.json)と比べる。続けて、遅い応答と着信で、操作の対象がずれないことを確かめる。

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::Value;

use super::app::{App, Ask, Detail, Did, Do, Level};
use super::canvas::plain;
use super::chat::{self, Chat, Feed, Mode};
use super::list::{Key, Records};
use super::text::{pad, width};
use super::tmux::{Layout, Pane, SESSION};
use super::{draw, read_detail, read_feed, read_records, send};
use crate::config::{Auth, Config, ModelConfig, Paths, Project};
use crate::store::view::{Seen, Situation, Talk};
use crate::store::{Agent, Store};
use crate::types::{AgentState, Principal, RequestState, Role};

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
        root: "/usr".into(),
        request: None,
        tasks: vec![],
    }
}

/// contract/capture.py の画面と同じ内容の記録。サーバーの行は、まだ作らない。
fn records() -> Records {
    let project = |name: &str, root: &str| Project { name: name.into(), root: root.into(), subdirs: vec![], default_model: String::new(), description: String::new(), skills: vec![] };
    let main = Project { subdirs: vec!["client".into()], default_model: "demo".into(), description: "架空の仕事".into(), ..project("main", "/usr") };
    let model = ModelConfig { kind: "anthropic".into(), model: "x".into(), base_url: String::new(), max_tokens: 1, auth: Auth::Env("NONE".into()) };
    let mut config = Config { projects: vec![main, project("other", "/var")], default_model: "demo".into(), ..Config::default() };
    config.models.insert("demo".into(), model);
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
    Records { seen, config, manager: true, at: NOW }
}

fn detail(id: &str) -> Detail {
    Detail { situation: Some(Situation { agent: id.into(), request: None, more: vec![], questions: vec![], called: vec![], waiting: 0 }), talk: None }
}

fn app() -> App {
    let paths = Paths { state: "/nonexistent".into(), config: "/nonexistent".into() };
    let mut app = App::new(paths, None);
    app.on_records(records());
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

/// 一覧の部分を読み替える。サーバーの2行は、まだ作らないので詰める。
fn translate_list(lines: &[String], w: usize) -> Vec<String> {
    let mut out: Vec<String> = lines.iter().filter(|l| !l.starts_with(" (servers)") && !l.starts_with("   main/api")).map(|l| translate(l, w)).collect();
    out.resize(lines.len(), String::new());
    out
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
        let rest: Vec<String> = old[from..].iter().map(|l| translate(l, w as usize)).collect();
        assert_eq!(new[from..], rest, "{at}");
    }
    assert_eq!(compared, 7);
}

/// 現行と違う文にしたもの。(開始の位置, キー, meme-flow の文)
const SAID: [(&str, &str, &str); 12] = [
    ("empty project", "Enter", "No sessions in other. Press n to start one"),
    ("ended", "f", "未対応: f (fork)"),
    ("ended", "R", "未対応: R (rotate)"),
    ("ended", "m", "未対応: m (move project)"),
    ("session", "x", "Close session \"架空の画面を直す\" (running)? (y/n)"),
    ("session", "r", "Only stopped, failed or unknown sessions can be resumed"),
    ("session", "f", "未対応: f (fork)"),
    ("session", "R", "未対応: R (rotate)"),
    ("session", "m", "未対応: m (move project)"),
    ("session", "o", "This session is not in a tmux pane"),
    ("*", "a", "Showing panes without an agent"),
    ("*", "p", ""),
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
                for (y, line) in case["changed"].as_object().unwrap() {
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
                (_, "n") => assert!(matches!(app.ask, Some(Ask::Model { .. })), "{at}"),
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
    // n は、モデルを選ぶまで作らない
    let mut app = app();
    assert!(!press(&mut app, &["n"]).iter().any(|d| matches!(d, Do::Create { .. })));
    assert!(press(&mut app, &["Enter"]).iter().any(|d| matches!(d, Do::Create { model, .. } if model == "demo")));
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
    press(&mut app, &["k", "k", "k", "k", "x"]);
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

#[test]
fn any_width_keeps_wide_letters_whole() {
    let mut app = app();
    press(&mut app, &["j"]);
    let mut talk = Chat::default();
    talk.aim("a1", true);
    talk.on_feed(feed("a1"));
    talk.paste(&"長い日本語の下書きを折り返す".repeat(4));
    for w in 20..120 {
        for (h, rows) in [(24, lines(&mut app, w, 24)), (24, { let (buf, _) = talk.draw(w, 24); (0..24).map(|y| plain(&buf, y)).collect() })] {
            assert_eq!(rows.len(), h);
            assert!(rows.iter().all(|r| width(r) <= w as usize), "{w}: {rows:#?}");
        }
        let (_, cursor) = talk.draw(w, 24);
        assert!(cursor.unwrap().0 < w, "{w}");
    }
}

fn feed(agent: &str) -> Feed {
    Feed {
        agent: agent.into(),
        seen: None,
        titles: Default::default(),
        talk: Talk { said: vec![], partial: String::new(), older: false },
        questions: vec![],
        own: vec![],
        manager: true,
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
        app.on_records(read_records(&paths, store).unwrap());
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
