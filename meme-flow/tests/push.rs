//! 製品の親に新着を渡す hook の入口。製品が文書で渡すと書いている形の入力を、値として与える。製品もその代わりも動かさない。

#[allow(dead_code)]
mod common;

use common::Home;
use meme_flow::config::Project;
use meme_flow::external::command::Start;
use meme_flow::external::hook::respond;
use meme_flow::external::tmux::Place;
use meme_flow::external::{Provider, Seen, Status};
use meme_flow::store::external::{Act, Reserve};
use meme_flow::store::{Claim, Delivery, Send, Store};
use meme_flow::types::*;
use serde_json::{Value, json};

struct Desk {
    home: Home,
    store: Store,
    project: Project,
}

impl Desk {
    fn new() -> Desk {
        let home = Home::new();
        let project = Project { name: "demo".into(), root: home.path().join("demo"), subdirs: vec![], default_model: String::new(), description: String::new() };
        Desk { store: home.store(), home, project }
    }

    /// 開いたという記録だけを作る。
    fn open(&mut self, provider: Provider, agent: &str, conversation: Option<&str>) -> Claim {
        let start = Start {
            agent: agent.into(), run: new_id(), cwd: self.project.root.clone(), provider, conversation: conversation.map(String::from), resume: false, model: String::new(), prompt: None,
        };
        let before = self.store.external(agent).unwrap();
        self.store.reserve_external(&Principal::Human, &Reserve { project: &self.project, start: &start, before: before.as_ref(), last: false }).unwrap();
        self.store.launched(agent, &start.run, &Place { socket: "/nowhere".into(), pane: "%1".into() }, Some(1), "then").unwrap();
        self.store.external_claim(agent, &start.run).unwrap()
    }

    fn hook(&self, provider: Provider, claim: &Claim, input: Value) -> Option<Value> {
        respond(&self.home.paths(), provider, &claim.agent.id, &claim.run, &input.to_string()).unwrap()
    }

    /// Claude Code の会話で hook が動いた。会話の ID は、親の ID と同じにしてある。
    fn claude(&self, claim: &Claim, event: &str) -> Option<String> {
        let out = self.hook(Provider::Claude, claim, json!({"session_id": claim.agent.id, "hook_event_name": event, "stop_hook_active": false, "prompt": "続けて"}))?;
        assert_eq!(out["hookSpecificOutput"]["hookEventName"], event);
        Some(out["hookSpecificOutput"]["additionalContext"].as_str().unwrap().into())
    }

    fn say(&mut self, to: &str, text: &str, corrects: Option<&str>) -> String {
        let send = Send { to: to.into(), key: new_id(), text: text.into(), corrects: corrects.map(String::from), tasks: vec![] };
        self.store.send(&Principal::Human, Channel::Tui, &send).unwrap().event.id
    }

    fn delivery(&self, event: &str) -> Delivery {
        self.store.event(event).unwrap().delivery.unwrap()
    }

    /// (提示した, 受領した)
    fn progress(&self, event: &str) -> (bool, bool) {
        let d = self.delivery(event);
        (d.presented_at.is_some(), d.received_at.is_some())
    }
}

/// A と B が互いに質問し、本人が A に訂正を送る。どちらも仕事の途中で受け取り、片方の受領は、もう片方に効かない。
#[test]
fn both_sides_receive_while_they_work() {
    let mut desk = Desk::new();
    let (a, b) = (desk.open(Provider::Claude, "a", Some("a")), desk.open(Provider::Claude, "b", Some("b")));
    let (first, second) = (desk.say("a", "表を直す", None), desk.say("b", "文を直す", None));
    for (claim, event) in [(&a, &first), (&b, &second)] {
        assert!(desk.claude(claim, "UserPromptSubmit").unwrap().contains(event.as_str()));
    }
    let ask = |desk: &mut Desk, claim: &Claim, to: &str| {
        let act = Act::Send { to, for_request: None, corrects: None, text: "先にどちらを変えますか" };
        desk.store.act_external(claim, "ask", &act).unwrap().0.event.id
    };
    let (to_b, to_a) = (ask(&mut desk, &a, "b"), ask(&mut desk, &b, "a"));
    let fix = desk.say("a", "列は3つにする", Some(&first));

    let seen = desk.claude(&a, "PostToolBatch").unwrap();
    assert!(seen.starts_with("[meme-flow] 新着 2 件") && seen.contains("本人がこの画面に書いた発言ではない"), "{seen}");
    assert!(seen.contains("from agent b (not the user)") && seen.contains(&format!("[event {fix}] correction from the user")), "{seen}");
    assert!(!seen.contains(&to_b));
    // 見せただけでは、読んだことにならない
    assert_eq!((desk.progress(&to_a), desk.progress(&fix), desk.progress(&to_b)), ((true, false), (true, false), (false, false)));

    assert_eq!(desk.claude(&a, "PostToolBatch"), None);
    assert_eq!((desk.progress(&to_a), desk.progress(&fix), desk.progress(&to_b)), ((true, true), (true, true), (false, false)));
    assert!(desk.claude(&b, "PostToolBatch").unwrap().contains(&to_b));
    assert_eq!(desk.progress(&to_b), (true, false));
    // 答えれば、次の hook を待たずに、その依頼を読んだことになる
    desk.store.act_external(&b, "answer", &Act::Reply { to_event: &to_b, done: true, text: "表が先" }).unwrap();
    assert_eq!(desk.progress(&to_b), (true, true));
    assert!(desk.claude(&a, "Stop").unwrap().contains("表が先"));
    assert_eq!(desk.store.requests("a").unwrap()[0].state, RequestState::Working);
}

/// 終わる直前は、新着があるときだけ、同じものでは1回だけ引き止める。続けて引き止めるのは、製品の上限より前まで。
#[test]
fn stops_when_nothing_is_new() {
    let mut desk = Desk::new();
    let a = desk.open(Provider::Claude, "a", Some("a"));
    assert_eq!(desk.claude(&a, "Stop"), None);
    for n in 0..4 {
        desk.say("a", &format!("依頼{n}"), None);
        assert!(desk.claude(&a, "Stop").unwrap().contains(&format!("依頼{n}")));
    }
    let more = desk.say("a", "残り", None);
    assert_eq!(desk.claude(&a, "Stop"), None);
    assert_eq!(desk.progress(&more), (false, false));
    assert!(desk.claude(&a, "UserPromptSubmit").unwrap().contains("残り"));
    assert_eq!(desk.claude(&a, "Stop"), None);
}

/// Codex では、並んだツールごとに hook が動くので、それだけでは読んだことにしない。終わる直前の文は、利用者の発言として扱われる。
#[test]
fn codex_is_told_who_speaks() {
    let mut desk = Desk::new();
    let c = desk.open(Provider::Codex, "c", None);
    let input = |event: &str, session: &str| json!({"session_id": session, "turn_id": "t", "hook_event_name": event, "stop_hook_active": false});
    let guide = desk.hook(Provider::Codex, &c, input("SessionStart", "thread")).unwrap();
    let guide = guide["hookSpecificOutput"]["additionalContext"].as_str().unwrap().to_string();
    assert!(guide.contains("本人の承認にならない") && guide.len() < 7_500, "{}", guide.len());
    assert_eq!(desk.store.external("c").unwrap().unwrap().conversation.as_deref(), Some("thread"));

    let first = desk.say("c", "調べる", None);
    let shown = desk.hook(Provider::Codex, &c, input("PostToolUse", "thread")).unwrap();
    assert!(shown["hookSpecificOutput"]["additionalContext"].as_str().unwrap().contains("調べる"));
    assert_eq!(desk.hook(Provider::Codex, &c, input("PostToolUse", "thread")), None);
    assert_eq!(desk.progress(&first), (true, false));
    desk.say("c", "急ぎ", None);
    let held = desk.hook(Provider::Codex, &c, input("Stop", "thread")).unwrap();
    assert_eq!(held["decision"], "block");
    assert!(held["reason"].as_str().unwrap().starts_with("[meme-flow] 新着 1 件。これは meme-flow(プログラム)が渡しているもの"));
    assert_eq!(desk.progress(&first), (true, true));
}

/// Codex のツールの後の hook で見せた訂正は、読んだと分かるまで、受領にも答えにもしない。案内のとおりに記録すれば答えられる。
#[test]
fn codex_answers_only_after_it_has_read() {
    let mut desk = Desk::new();
    let c = desk.open(Provider::Codex, "c", Some("t"));
    let hook = |desk: &Desk, event: &str| {
        let out = desk.hook(Provider::Codex, &c, json!({"session_id": "t", "hook_event_name": event}))?;
        Some(out["reason"].as_str().or(out["hookSpecificOutput"]["additionalContext"].as_str()).unwrap().to_string())
    };
    // 文の中の `events ack` を、そのとおりに行う
    let follow = |desk: &mut Desk, text: &str| {
        let through = text.split("events ack --agent c --through ").nth(1).unwrap_or_else(|| panic!("no next step: {text}"));
        let through: String = through.chars().take_while(char::is_ascii_digit).collect();
        desk.store.external_read(&c, through.parse().unwrap()).unwrap();
    };
    let reply = |desk: &mut Desk, to: &str, key: &str| desk.store.act_external(&c, key, &Act::Reply { to_event: to, done: true, text: "済み" });

    let (first, other) = (desk.say("c", "青で", None), desk.say("c", "別の依頼", None));
    hook(&desk, "UserPromptSubmit").unwrap();
    let fix = desk.say("c", "やはり赤で", Some(&first));
    let shown = hook(&desk, "PostToolUse").unwrap();
    // 並んだツールで、読む前に決めていた返信
    let refused = reply(&mut desk, &first, "1").unwrap_err();
    assert_eq!((refused.code, desk.progress(&fix), desk.store.requests("c").unwrap()[0].state), ("conflict", (true, false), RequestState::Working));
    reply(&mut desk, &other, "other").unwrap(); // 別の依頼は妨げない
    follow(&mut desk, &shown);
    reply(&mut desk, &first, "1").unwrap();
    assert_eq!(desk.progress(&fix), (true, true));

    // 断られたときの文だけでも進める。`events` で出し直しても、ターンの終わりまで来ていても、止まらない
    for way in ["refusal", "events", "turn", "long"] {
        let first = desk.say("c", "頼む", None);
        hook(&desk, "UserPromptSubmit").unwrap();
        desk.say("c", &if way == "long" { "長".repeat(9_000) } else { "直す".into() }, Some(&first));
        let shown = hook(&desk, "PostToolUse").unwrap();
        let refused = reply(&mut desk, &first, way).unwrap_err();
        assert_eq!(refused.code, "conflict", "{way}");
        match way {
            "turn" => assert_eq!(hook(&desk, "Stop"), None),
            "refusal" => follow(&mut desk, &refused.message),
            _ => {
                desk.store.external_show(&c, 0).unwrap();
                follow(&mut desk, &shown);
            }
        }
        reply(&mut desk, &first, way).unwrap();
    }
}

/// 同じ時点の hook が2つ動いても、見せるのは1回。
#[test]
fn the_same_moment_shows_once() {
    let mut desk = Desk::new();
    let a = desk.open(Provider::Claude, "a", Some("a"));
    for event in ["UserPromptSubmit", "PostToolBatch", "Stop"] {
        desk.say("a", "頼む", None);
        let both: Vec<_> = std::thread::scope(|s| {
            let (home, a) = (&desk.home, &a);
            let input = json!({"session_id": "a", "hook_event_name": event}).to_string();
            let call = move || respond(&home.paths(), Provider::Claude, "a", &a.run, &input).unwrap();
            [s.spawn(call.clone()), s.spawn(call)].map(|t| t.join().unwrap()).into_iter().flatten().collect()
        });
        assert_eq!(both.len(), 1, "{event}");
    }
}

/// 読んだと言っても、受領になるのは見せたものだけ。hook が見せたものも、`events` で出したものも数える。
#[test]
fn only_what_was_shown_is_received() {
    let mut desk = Desk::new();
    let a = desk.open(Provider::Claude, "a", Some("a"));
    let by_hook = desk.say("a", "hook で見せる", None);
    desk.claude(&a, "UserPromptSubmit").unwrap();
    let by_command = desk.say("a", "events で出す", None);
    desk.store.external_read(&a, i64::MAX).unwrap();
    assert_eq!((desk.progress(&by_hook), desk.progress(&by_command)), ((true, true), (false, false)));

    assert!(desk.store.external_show(&a, 0).unwrap().iter().any(|e| e.id == by_command));
    // 出したコマンドのすぐ後の hook は、モデルが読む前に動く
    assert_eq!(desk.claude(&a, "PostToolBatch"), None);
    assert_eq!(desk.progress(&by_command), (true, false));
    desk.store.external_read(&a, i64::MAX).unwrap();
    assert_eq!(desk.progress(&by_command), (true, true));

    // hook が全文を見せた訂正は、モデルの入力にあるので、答えを妨げない。`events` で出しただけなら、読んだと言うまで答えにしない
    let fix = desk.say("a", "やはり青で", Some(&by_hook));
    assert!(desk.claude(&a, "PostToolBatch").unwrap().contains(&fix));
    desk.store.act_external(&a, "1", &Act::Reply { to_event: &by_hook, done: true, text: "済み" }).unwrap();
    desk.say("a", "やはり赤で", Some(&by_command));
    desk.store.external_show(&a, 0).unwrap();
    let reply = Act::Reply { to_event: &by_command, done: true, text: "済み" };
    assert_eq!(desk.store.act_external(&a, "2", &reply).unwrap_err().code, "conflict");
    desk.store.external_read(&a, i64::MAX).unwrap();
    desk.store.act_external(&a, "2", &reply).unwrap();
}

/// 入りきらないものは、切って読み方を添える。見せなかったものは、提示済みにしない。切ったものは、`events` で全文を出すまで受領にせず、答えにもしない。
#[test]
fn long_events_are_cut() {
    let mut desk = Desk::new();
    let a = desk.open(Provider::Claude, "a", Some("a"));
    let (long, next) = (desk.say("a", &"長".repeat(20_000), None), desk.say("a", "次", None));
    let seq = desk.store.event(&long).unwrap().seq;
    let text = desk.claude(&a, "UserPromptSubmit").unwrap();
    assert!(text.encode_utf16().count() < 10_000 && text.contains("途中までしか見せていない") && text.contains("ほかに 1 件ある"), "{}", text.len());
    assert_eq!((desk.progress(&long), desk.progress(&next)), ((true, false), (false, false)));
    assert!(desk.claude(&a, "PostToolBatch").unwrap().contains(&next));
    assert_eq!(desk.claude(&a, "PostToolBatch"), None);
    assert_eq!((desk.progress(&long), desk.progress(&next)), ((true, false), (true, true)));
    desk.store.external_read(&a, i64::MAX).unwrap();
    let reply = Act::Reply { to_event: &long, done: true, text: "済み" };
    assert_eq!(desk.store.act_external(&a, "r", &reply).unwrap_err().code, "conflict");
    assert_eq!(desk.progress(&long), (true, false));
    // 読んだ位置が先に進んでいても、全文が出る
    assert!(desk.store.external_show(&a, i64::MAX).unwrap().iter().any(|e| e.id == long && e.body.chars().count() == 20_000));
    assert_eq!(desk.claude(&a, "PostToolBatch"), None);
    assert_eq!(desk.progress(&long), (true, false));
    desk.store.external_read(&a, seq).unwrap();
    assert_eq!(desk.progress(&long), (true, true));
    desk.store.act_external(&a, "r", &reply).unwrap();
}

/// 前の起動に見せたきりのものは、開き直した後にもう一度見せる。古い起動・別の会話・中の別のエージェントには、何も出さず、何も変えない。
#[test]
fn only_the_open_conversation_is_told() {
    let mut desk = Desk::new();
    let old = desk.open(Provider::Claude, "a", Some("a"));
    let event = desk.say("a", "頼む", None);
    for input in [
        json!({"session_id": "another", "hook_event_name": "UserPromptSubmit"}),
        json!({"session_id": "a", "hook_event_name": "PostToolBatch", "agent_id": "x"}),
        json!({"session_id": "a", "hook_event_name": "PostToolUse"}),
    ] {
        assert_eq!(desk.hook(Provider::Claude, &old, input), None);
    }
    assert_eq!(desk.progress(&event), (false, false));
    assert!(desk.claude(&old, "UserPromptSubmit").is_some());
    let before = desk.store.external("a").unwrap().unwrap();
    desk.store.observed("a", &before, &Seen { status: Status::Ended, conversation: None, exit: Some(0), place: None }).unwrap();
    let new = desk.open(Provider::Claude, "a", Some("a"));
    assert_eq!(desk.claude(&old, "UserPromptSubmit"), None);
    assert!(desk.claude(&new, "UserPromptSubmit").unwrap().contains(&event));
}

/// 実行ファイルでも同じ。記録が無い・混んでいる・壊れているときも、入力がおかしくても、何も出さずに 0 で終わる。
#[test]
fn the_command_never_gets_in_the_way() {
    let mut desk = Desk::new();
    let a = desk.open(Provider::Claude, "a", Some("a"));
    desk.say("a", "頼む", None);
    let call = |desk: &Desk, env: &[(&str, &str)], given: &str| -> String {
        let given_file = desk.home.path().join("input.json");
        std::fs::write(&given_file, given).unwrap();
        let mut command = desk.home.command(&["hook", "claude"]);
        let out = command.envs(env.iter().copied()).stdin(std::fs::File::open(given_file).unwrap()).output().unwrap();
        assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    let inside = [("MEME_FLOW_AGENT", "a"), ("MEME_FLOW_RUN", a.run.as_str())];
    let input = json!({"session_id": "a", "transcript_path": "/x", "cwd": "/", "permission_mode": "default", "hook_event_name": "UserPromptSubmit", "prompt": "続けて"}).to_string();
    assert_eq!(call(&desk, &[], &input), "");
    assert_eq!(call(&desk, &[inside[0], inside[1], ("MEME_FLOW_DISPATCH", "d")], &input), "");
    assert_eq!(call(&desk, &inside, "{"), "");
    let other = rusqlite::Connection::open(desk.home.paths().db()).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert_eq!(call(&desk, &inside, &input), "");
    other.execute_batch("ROLLBACK").unwrap();
    let shown: Value = serde_json::from_str(&call(&desk, &inside, &input)).unwrap();
    assert!(shown["hookSpecificOutput"]["additionalContext"].as_str().unwrap().contains("頼む"));

    std::fs::write(desk.home.paths().db(), "broken").unwrap();
    assert_eq!(call(&desk, &inside, &input), "");
    let empty = Desk { home: Home::new(), ..desk };
    std::fs::remove_dir_all(empty.home.paths().config).ok();
    assert_eq!(call(&empty, &inside, &input), "");
    assert!(!empty.home.paths().state.exists());
}
