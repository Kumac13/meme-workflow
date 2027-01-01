//! メッセージの組み立てと読み取りと、会話の続け方。Codex は起動しない。

use super::super::Model;
use super::super::talk::script::{call, connect, input, model, result, say, user};
use super::*;

fn note(method: &str, more: Value) -> Value {
    let mut params = json!({"threadId": "t", "turnId": "u"});
    params.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    json!({"method": method, "params": params})
}

fn item(item: Value) -> Value {
    note("rawResponseItem/completed", json!({"item": item}))
}

fn said(text: &str) -> Value {
    item(json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": text}]}))
}

fn used(id: &str) -> Value {
    item(json!({"type": "function_call", "call_id": id, "name": "read_file", "arguments": "{}"}))
}

fn asks(request: i64, id: &str, path: &str) -> Value {
    let params = json!({"threadId": "t", "turnId": "u", "callId": id, "tool": "read_file", "arguments": {"path": path}});
    json!({"id": request, "method": "item/tool/call", "params": params})
}

fn complete() -> Value {
    note("rawResponse/completed", json!({"usage": {"inputTokens": 7, "outputTokens": 5}}))
}

fn ended(status: &str, error: Value) -> Value {
    json!({"method": "turn/completed", "params": {"threadId": "t", "turn": {"id": "u", "status": status, "error": error}}})
}

fn feed(talk: &mut Codex, lines: impl IntoIterator<Item = Value>) -> Steps {
    lines.into_iter().try_fold(vec![], |mut all, line| {
        all.extend(talk.read(&line)?);
        Ok(all)
    })
}

/// ターンの中にいる会話。
fn running() -> Codex {
    let mut talk = Codex::new("");
    (talk.thread_id, talk.turn) = ("t".into(), Some("u".into()));
    talk
}

/// 2つの呼び出しを受け取った会話。要求は、応答の途中に、逆の順で届いている。
fn called() -> Codex {
    let mut talk = running();
    assert_eq!(feed(&mut talk, [used("a"), used("b"), asks(9, "b", "2"), asks(8, "a", "1")]), Ok(vec![Step::Taken]));
    assert_eq!(talk.waiting(), Waiting::Holding);
    let whole = talk.read(&complete()).unwrap();
    assert_eq!(whole, [Step::Done(Output { blocks: vec![call("a", "1"), call("b", "2")], stop: Stop::Tools, input_tokens: 7, output_tokens: 5 })]);
    talk
}

fn sent(steps: &[Step]) -> Vec<&Value> {
    steps.iter().map(|s| if let Step::Send(line) = s { line } else { panic!("{s:?}") }).collect()
}

/// 応答が完了するまで要求を渡さず、全部そろえて渡す。新着が受け付けられてから、結果を元の要求に返す。その後も続けられる。
#[test]
fn calls_wait_for_the_whole_answer_and_results_go_back_with_new_input() {
    let mut talk = called();
    let steps = talk.proceed(&[result("a", "one", false), result("b", "Not executed", true), say("止めて")]).unwrap();
    let steer = sent(&steps)[0].clone();
    assert_eq!((steps.len(), &steer["method"], &steer["params"]["expectedTurnId"]), (1, &json!("turn/steer"), &json!("u")));
    assert_eq!(steer["params"]["input"][0]["text"], "止めて");
    let steps = talk.read(&json!({"id": steer["id"], "result": {"turnId": "u"}})).unwrap();
    let found: Vec<_> = sent(&steps).into_iter().map(|l| (l["id"].clone(), l["result"]["success"].clone(), l["result"]["contentItems"][0]["text"].clone())).collect();
    assert_eq!(found, [(json!(8), json!(true), json!("one")), (json!(9), json!(false), json!("Not executed"))]);

    let entered = |steer: &Value| note("item/started", json!({"item": {"type": "userMessage", "clientId": steer["params"]["clientUserMessageId"]}}));
    assert_eq!(feed(&mut talk, [entered(&steer), said("はい"), complete()]), Ok(vec![Step::Entered, Step::Taken]));
    assert!(matches!(&talk.read(&ended("completed", Value::Null)).unwrap()[..], [Step::Done(out)] if out.blocks == [say("はい")] && out.stop == Stop::End));
    let steps = talk.proceed(&[say("次")]).unwrap();
    assert_eq!((&sent(&steps)[0]["method"], &sent(&steps)[0]["params"]["input"][0]["text"]), (&json!("turn/start"), &json!("次")));

    // 新着が断られたら、結果だけで先に進ませない
    let mut talk = called();
    let steps = talk.proceed(&[result("a", "one", false), result("b", "two", false), say("止めて")]).unwrap();
    let refused = json!({"id": sent(&steps)[0]["id"], "error": {"code": -32600, "message": "no active turn"}});
    assert!(matches!(talk.read(&refused).unwrap()[..], [Step::Rebuild(_)]));

    // 受け付けられても、会話に入った知らせの無い応答は使わない
    let mut talk = called();
    let steps = talk.proceed(&[result("a", "one", false), result("b", "two", false), say("止めて")]).unwrap();
    let accepted = json!({"id": sent(&steps)[0]["id"], "result": {"turnId": "u"}});
    let steps = feed(&mut talk, [accepted, used("c"), asks(10, "c", "3"), complete()]).unwrap();
    assert!(matches!(&steps[2..], [Step::Rebuild(_)]), "{steps:?}");
}

#[test]
fn a_cut_answer_is_not_used() {
    let retry = note("error", json!({"willRetry": true, "error": {"message": "x"}}));
    for lines in [vec![used("a"), asks(1, "a", "1"), retry], vec![said("途中"), ended("completed", Value::Null)], vec![ended("interrupted", Value::Null)]] {
        let end = feed(&mut running(), lines);
        assert!(matches!(end, Err(Failure::Temporary(_))), "{end:?}");
    }
    // 製品が自分で断った呼び出しの要求は届かない。届いたものだけを渡す
    let mut talk = running();
    assert_eq!(feed(&mut talk, [used("a"), used("bad"), asks(1, "a", "1"), complete()]), Ok(vec![Step::Taken]));
    assert_eq!(talk.quiet(MISSING), Ok(vec![]));
    assert!(matches!(&talk.quiet(MISSING * 2).unwrap()[..], [Step::Done(out)] if out.blocks == [call("a", "1")]));
}

/// 要約は、ターンの外で起きても分かる。ほかの会話のものは読まない。
#[test]
fn a_summary_is_noticed_outside_a_turn() {
    let mut talk = running();
    talk.turn = None;
    let summary = |thread: &str| json!({"method": "item/completed", "params": {"threadId": thread, "turnId": "x", "item": {"type": "contextCompaction"}}});
    assert_eq!(talk.read(&summary("t")), Ok(vec![Step::Compacted]));
    assert_eq!(talk.read(&summary("other")), Ok(vec![]));
}

#[test]
fn failures_are_told_apart() {
    let read = |info: Value| running().read(&ended("failed", json!({"message": "x", "codexErrorInfo": info})));
    assert!(matches!(read(json!("unauthorized")), Err(Failure::Auth(_))));
    assert!(matches!(read(json!({"responseTooManyFailedAttempts": {"httpStatusCode": 401}})), Err(Failure::Auth(_))));
    assert!(matches!(read(json!("usageLimitExceeded")), Err(Failure::Limit(_))));
    assert!(matches!(read(json!({"responseStreamDisconnected": {"httpStatusCode": null}})), Err(Failure::Temporary(_))));
    assert!(matches!(read(json!("badRequest")), Err(Failure::Invalid(_))));
    assert!(matches!(running().read(&item(json!({"type": "local_shell_call"}))), Err(Failure::Invalid(_))));
}

/// 相手の役。1本目の会話は普通に答え、3回目のターンの前に落ちる。
fn react(_: usize, line: &Value) -> Vec<Value> {
    let result = match line["method"].as_str().unwrap_or_default() {
        "account/read" => json!({"account": {"type": "chatgpt"}}),
        "thread/start" => json!({"thread": {"id": "t"}, "isolatedDynamicTools": true, "instructionSources": []}),
        "turn/start" if line["params"]["input"][0]["text"] == "落ちる" => return vec![],
        "turn/start" => {
            let started = json!({"method": "turn/started", "params": {"threadId": "t", "turn": {"id": "u"}}});
            // 渡し直した記録も、別のターンのものとして届く
            let mut old = said("昔の答え");
            old["params"]["turnId"] = json!("old");
            let response = json!({"id": line["id"], "result": {"turn": {"id": "u"}}});
            return vec![old, started, response, said("はい"), complete(), ended("completed", Value::Null)];
        }
        _ => json!({}),
    };
    if line["id"].is_null() { vec![] } else { vec![json!({"id": line["id"], "result": result})] }
}

/// 記録と食い違うか、落ちていたら、新しい会話に記録の項目を入れ直す。
#[test]
fn a_conversation_that_differs_or_ended_is_made_again_from_the_records() {
    let (mut connection, log) = connect(|_| Box::new(Codex::new("x")), react);
    let mut infer = |messages: Vec<Message>| connection.infer(&input(messages), &mut |_| true);
    let yes = || vec![say("はい")];
    let made = |method: &str| -> Vec<(usize, Value)> { log.lock().unwrap().iter().filter(|(_, l)| l["method"] == method).cloned().collect() };
    assert_eq!(infer(vec![user(vec![say("一")])]).unwrap().blocks, yes());
    infer(vec![user(vec![say("一")]), model(yes()), user(vec![say("二")])]).unwrap();
    assert_eq!((made("thread/start").len(), made("thread/inject_items").len()), (1, 0));
    assert_eq!(made("thread/start")[0].1["params"]["dynamicTools"][0]["name"], "read_file");

    // 記録には、この会話が知らない、済んだ呼び出しがある
    let done = vec![user(vec![say("一")]), model(vec![call("a", "1")]), user(vec![result("a", "済み", false)])];
    assert_eq!(infer(done).unwrap().blocks, yes());
    let (n, items) = made("thread/inject_items").pop().unwrap();
    let kinds: Vec<_> = items["params"]["items"].as_array().unwrap().iter().map(|i| i["type"].as_str().unwrap().to_string()).collect();
    assert_eq!((n, kinds), (2, vec!["message".into(), "function_call".into(), "function_call_output".into()]));
    assert_eq!(made("turn/start").pop().unwrap().1["params"]["input"][0]["text"], GO_ON);

    // 続けようとしたら落ちていた。組み直しても落ちるなら、答えたことにはしない
    let messages = vec![user(vec![say("一")]), model(vec![call("a", "1")]), user(vec![result("a", "済み", false)]), model(yes()), user(vec![say("落ちる")])];
    assert!(matches!(infer(messages), Err(Failure::Temporary(_))));
    assert_eq!(made("thread/start").len(), 3);
}

/// 要約の知らせが、ツールの要求より前・後・完了と同時のどれで届いても、要求を動かさずに返し、原文を結果と一緒に渡す。
/// 原文が要約の後に入っていれば、止めない。
#[test]
fn calls_made_after_a_summary_wait_for_the_exact_words() {
    fn answer(_: usize, line: &Value) -> Vec<Value> {
        let entered = || note("item/started", json!({"item": {"type": "userMessage", "clientId": line["params"]["clientUserMessageId"]}}));
        let ok = || json!({"id": line["id"], "result": {"turn": {"id": "u"}}});
        if line["method"] == "turn/steer" {
            return vec![ok(), entered()];
        }
        if line["method"].is_null() {
            return vec![said("はい"), complete(), ended("completed", Value::Null)];
        }
        if line["method"] != "turn/start" {
            return react(1, line);
        }
        let summary = || note("item/completed", json!({"item": {"type": "contextCompaction"}}));
        let (used, asks) = (used("a"), asks(100, "a", "1"));
        let order = match line["params"]["input"][0]["text"].as_str().unwrap() {
            "前" => vec![entered(), summary(), used, asks, complete()],
            "後" => vec![entered(), used, asks, summary(), complete()],
            "同時" => vec![entered(), used, asks, complete(), summary()],
            _ => vec![summary(), entered(), used, asks, complete()],
        };
        [vec![ok()], order].concat()
    }
    for (order, held) in [("前", true), ("後", true), ("同時", true), ("要約の後に入った", false)] {
        let (mut connection, log) = connect(|_| Box::new(Codex::new("")), answer);
        let mut infer = |messages: &[Message]| connection.infer(&Input { originals: vec![order.into()], ..input(messages.to_vec()) }, &mut |_| true).unwrap();
        let mut messages = vec![user(vec![say(order)])];
        let out = infer(&messages);
        assert_eq!((out.stop, &out.blocks), (if held { Stop::Summarized } else { Stop::Tools }, &vec![call("a", "1")]), "{order}");
        messages.extend([model(out.blocks), user(vec![result("a", "Not executed", true)])]);
        assert_eq!(infer(&messages).stop, Stop::End, "{order}");
        let log = log.lock().unwrap();
        let steered: Vec<&str> = log.iter().filter(|(_, l)| l["method"] == "turn/steer").map(|(_, l)| l["params"]["input"][0]["text"].as_str().unwrap()).collect();
        assert_eq!(steered.len(), usize::from(held), "{order}");
        assert!(steered.iter().all(|t| t.contains("was summarized") && t.ends_with(order)), "{steered:?}");
        assert!(log.iter().all(|(n, _)| *n == 1), "{order}");
    }
}

/// 最終文も原文を読まずに出たなら保留し、原文を一度だけ渡して答え直させる。
#[test]
fn final_answer_after_summary_requires_the_exact_words() {
    fn reply(_: usize, line: &Value) -> Vec<Value> {
        if line["method"] != "turn/start" {
            return react(1, line);
        }
        let entered = note("item/started", json!({"item": {"type": "userMessage", "clientId": line["params"]["clientUserMessageId"]}}));
        let summary = note("item/completed", json!({"item": {"type": "contextCompaction"}}));
        let end = vec![said("はい"), complete(), ended("completed", Value::Null)];
        let events = match line["params"]["input"][0]["text"].as_str().unwrap() {
            "要約の後に入った" => [vec![summary, entered], end].concat(),
            "完了前に要約" => [vec![entered, summary], end].concat(),
            "完了直後に要約" => [vec![entered], end, vec![summary]].concat(),
            _ => [vec![entered], end].concat(),
        };
        [vec![json!({"id": line["id"], "result": {"turn": {"id": "u"}}})], events].concat()
    }

    let cases = ["要約の後に入った", "完了前に要約", "完了直後に要約"];
    let observed = cases.map(|original| {
        let (mut connection, log) = connect(|_| Box::new(Codex::new("")), reply);
        let mut infer = |messages| connection.infer(&Input { originals: vec![original.into()], ..input(messages) }, &mut |_| true).unwrap();
        let first = user(vec![say(original)]);
        let answer = infer(vec![first.clone()]);
        assert_eq!(answer.blocks, [say("はい")]);
        let next = infer(vec![first, model(answer.blocks), user(vec![say("答え直す")])]);
        let log = log.lock().unwrap();
        let turns: Vec<_> = log.iter().filter(|(_, line)| line["method"] == "turn/start").collect();
        assert_eq!(turns.len(), 2);
        let (connection, line) = turns[1];
        let text = line["params"]["input"][0]["text"].as_str().unwrap();
        assert!(*connection == 1 && text.ends_with("答え直す"), "{text}");
        (original, answer.stop, text.matches(original).count(), next.stop)
    });
    assert_eq!(observed, [
        (cases[0], Stop::End, 0, Stop::End),
        (cases[1], Stop::Summarized, 1, Stop::End),
        (cases[2], Stop::Summarized, 1, Stop::End),
    ]);
}

/// 分離とログインを確かめられなければ、会話を渡さずに失敗する。
#[test]
fn nothing_is_told_before_the_isolation_is_confirmed() {
    fn ignores(_: usize, line: &Value) -> Vec<Value> {
        if line["method"] == "thread/start" { vec![json!({"id": line["id"], "result": {"thread": {"id": "t"}}})] } else { react(1, line) }
    }
    fn key(_: usize, line: &Value) -> Vec<Value> {
        if line["method"] == "account/read" { vec![json!({"id": line["id"], "result": {"account": {"type": "apiKey"}}})] } else { react(1, line) }
    }
    let end = |react| {
        let (mut connection, log) = connect(|_| Box::new(Codex::new("")), react);
        let end = connection.infer(&input(vec![user(vec![say("秘密")])]), &mut |_| true);
        assert!(!log.lock().unwrap().iter().any(|(_, l)| l.to_string().contains("秘密")));
        end
    };
    assert!(matches!(end(ignores), Err(Failure::Invalid(_))));
    assert!(matches!(end(key), Err(Failure::Auth(_))));
}
