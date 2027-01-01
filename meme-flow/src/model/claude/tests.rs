//! メッセージの組み立てと読み取りと、会話の続け方。Claude Code は起動しない。

use super::super::Model;
use super::super::talk::script::{call, connect, input, model, result, say, user};
use super::*;

fn event(event: Value) -> Value {
    json!({"type": "stream_event", "event": event, "parent_tool_use_id": null})
}

fn start(id: &str) -> Value {
    event(json!({"type": "message_start", "message": {"id": id, "usage": {"input_tokens": 3, "cache_read_input_tokens": 4}}}))
}

/// 1つの部分。製品と同じく、組み立て終わったものは content_block_stop の前に届く。
fn block(id: &str, block: Value) -> Vec<Value> {
    vec![
        event(json!({"type": "content_block_start", "content_block": {"type": block["type"]}})),
        json!({"type": "assistant", "message": {"id": id, "content": [block]}, "parent_tool_use_id": null}),
        event(json!({"type": "content_block_stop"})),
    ]
}

fn used(id: &str, path: &str) -> Value {
    json!({"type": "tool_use", "id": id, "name": "mcp__meme__read_file", "input": {"path": path}})
}

fn stop(reason: &str) -> Vec<Value> {
    vec![event(json!({"type": "message_delta", "delta": {"stop_reason": reason}, "usage": {"output_tokens": 5}})), event(json!({"type": "message_stop"}))]
}

fn answer(id: &str, text: &str) -> Vec<Value> {
    [vec![start(id)], block(id, json!({"type": "text", "text": text})), stop("end_turn")].concat()
}

fn asks(request: &str, path: &str) -> Value {
    let message = json!({"jsonrpc": "2.0", "id": request, "method": "tools/call", "params": {"name": "read_file", "arguments": {"path": path}}});
    json!({"type": "control_request", "request_id": request, "request": {"subtype": "mcp_message", "server_name": "meme", "message": message}})
}

fn feed(talk: &mut Claude, lines: impl IntoIterator<Item = Value>) -> Steps {
    lines.into_iter().try_fold(vec![], |mut all, line| {
        all.extend(talk.read(&line)?);
        Ok(all)
    })
}

/// 2つの呼び出しのある応答を受け取った会話。1つ目の要求は、応答の途中で届いている。
fn called() -> Claude {
    let mut talk = Claude::new(&input(vec![]).tools);
    let early = [vec![start("m1")], block("m1", used("a", "1")), vec![asks("r1", "1")], block("m1", used("b", "2"))].concat();
    assert_eq!(feed(&mut talk, early), Ok(vec![Step::Taken]));
    assert_eq!(talk.waiting(), Waiting::Holding);
    let whole = feed(&mut talk, stop("tool_use")).unwrap();
    assert_eq!(whole, [Step::Done(Output { blocks: vec![call("a", "1"), call("b", "2")], stop: Stop::Tools, input_tokens: 7, output_tokens: 5 })]);
    talk
}

fn answered(step: &Step) -> (&str, &str, bool) {
    let Step::Send(line) = step else { panic!("{step:?}") };
    let result = &line["response"]["response"]["mcp_response"]["result"];
    (line["response"]["request_id"].as_str().unwrap(), result["content"][0]["text"].as_str().unwrap(), result["isError"].as_bool().unwrap())
}

/// 応答が完了するまで要求を渡さず、全部そろえて渡す。結果は元の要求に返り、新着は最後の結果より先に送る。その後も続けられる。
#[test]
fn calls_wait_for_the_whole_answer_and_results_go_back_with_new_input() {
    let mut talk = called();
    let steps = talk.proceed(&[result("b", "Not executed", true), result("a", "one", false), say("止めて")]).unwrap();
    let Step::Send(new) = &steps[0] else { panic!() };
    assert_eq!((&new["type"], &new["message"]["content"], &new["priority"]), (&json!("user"), &json!("止めて"), &json!("next")));
    assert_eq!((steps.len(), answered(&steps[1])), (2, ("r1", "one", false)));
    assert_eq!(answered(&talk.read(&asks("r2", "2")).unwrap()[0]), ("r2", "Not executed", true));

    // 途中で送った新着は、読まれたと分かるまで、取り込まれたことにしない
    let read = new["uuid"].clone();
    let end = json!({"type": "result", "subtype": "success", "is_error": false, "user_message_uuids": ["first", read]});
    assert_eq!(feed(&mut talk, answer("m2", "はい")), Ok(vec![]));
    assert!(matches!(&talk.read(&end).unwrap()[..], [Step::Taken, Step::Done(out)] if out.blocks == [say("はい")] && out.stop == Stop::End));

    // 最終回答の後も、同じ会話で続く。新しい入力を読まずに答えたら、その答えは使わない
    assert!(matches!(&talk.proceed(&[say("次")]).unwrap()[..], [Step::Send(line)] if line["message"]["content"] == "次"));
    feed(&mut talk, answer("m3", "古い答え")).unwrap();
    assert!(matches!(&talk.read(&end).unwrap()[..], [Step::Rebuild(_)]));

    // 続けてツールを使う応答も、新着が先に入った知らせがあるときだけ使う
    for shown in [true, false] {
        let mut talk = called();
        let steps = talk.proceed(&[result("a", "one", false), result("b", "two", false), say("止めて")]).unwrap();
        let Step::Send(new) = &steps[0] else { panic!() };
        let replay = json!({"type": "user", "isReplay": true, "uuid": if shown { new["uuid"].clone() } else { json!("other") }});
        let more = [vec![asks("r2", "2"), replay, start("m2")], block("m2", used("c", "3")), stop("tool_use")].concat();
        let steps = feed(&mut talk, more).unwrap();
        match shown {
            true => assert!(matches!(&steps[1..], [Step::Taken, Step::Done(out)] if out.blocks == [call("c", "3")]), "{steps:?}"),
            false => assert!(matches!(&steps[1..], [Step::Rebuild(_)]), "{steps:?}"),
        }
    }
}

#[test]
fn a_cut_answer_is_not_used() {
    let part = [vec![start("m1")], block("m1", used("a", "1"))].concat();
    // 理由の無い終わり。呼び出しが途中のままの終わり。ターンだけの終わり
    let open = event(json!({"type": "content_block_start", "content_block": {"type": "tool_use"}}));
    let over = json!({"type": "result", "subtype": "success", "is_error": false});
    for rest in [vec![event(json!({"type": "message_stop"}))], [vec![open], stop("tool_use")].concat(), vec![over]] {
        let end = feed(&mut Claude::new(&[]), [part.clone(), rest].concat());
        assert!(matches!(end, Err(Failure::Temporary(_))), "{end:?}");
    }
    // 結果を返す前に次の応答が始まったら、製品の側の記録は食い違っている
    let mut talk = called();
    talk.proceed(&[result("a", "one", false), result("b", "two", false)]).unwrap();
    assert!(matches!(talk.read(&start("m2")).unwrap()[..], [Step::Rebuild(_)]));
}

#[test]
fn only_own_tools_and_the_login_are_accepted() {
    let init = |tools: Value, key: &str| json!({"type": "system", "subtype": "init", "tools": tools, "apiKeySource": key});
    let own = ["mcp__meme__write_file", "mcp__meme__read_file"];
    let read = |line: &Value| Claude::new(&input(vec![]).tools).read(line);
    assert_eq!(read(&init(json!(own), "none")), Ok(vec![]));
    assert!(matches!(read(&init(json!([own[0], own[1], "Bash"]), "none")), Err(Failure::Invalid(_))));
    assert!(matches!(read(&init(json!([]), "none")), Err(Failure::Temporary(_))));
    assert!(matches!(read(&init(json!(own), "/login managed key")), Err(Failure::Auth(_))));

    let failed = |status: i64| json!({"type": "result", "subtype": "success", "is_error": true, "api_error_status": status, "result": "x"});
    let limited = json!({"type": "rate_limit_event", "rate_limit_info": {"status": "rejected"}});
    assert!(matches!(read(&failed(401)), Err(Failure::Auth(_))));
    assert!(matches!(read(&failed(529)), Err(Failure::Temporary(_))));
    assert!(matches!(read(&failed(400)), Err(Failure::Invalid(_))));
    assert!(matches!(feed(&mut Claude::new(&[]), [limited, failed(429)]), Err(Failure::Limit(_))));
}

/// 準備ができるまで会話を渡さない。要約されたら、次の入力に原文を1回だけ足す。記録と食い違うか、落ちていたら、新しい会話に記録の全部を渡し直す。
#[test]
fn a_conversation_that_differs_or_ended_is_told_again_from_the_records() {
    fn react(_: usize, line: &Value) -> Vec<Value> {
        let request = |id: &str, method: &str| {
            let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": {"protocolVersion": "x"}});
            json!({"type": "control_request", "request_id": id, "request": {"subtype": "mcp_message", "server_name": "meme", "message": message}})
        };
        if line["type"] == "control_request" {
            let ready = json!({"subtype": "success", "request_id": INITIALIZE, "response": {"account": {"apiProvider": "firstParty"}}});
            return vec![request("i", "initialize"), json!({"type": "control_response", "response": ready}), request("l", "tools/list")];
        }
        if line["type"] == "user" {
            let mut lines = [answer("m", "はい"), vec![json!({"type": "result", "subtype": "success", "is_error": false})]].concat();
            if line["message"]["content"] == "二" {
                lines.push(json!({"type": "system", "subtype": "compact_boundary"}));
            }
            return lines;
        }
        vec![]
    }
    let (mut connection, log) = connect(|input| Box::new(Claude::new(&input.tools)), react);
    let mut infer = |messages: Vec<Message>| {
        let input = Input { originals: vec!["一".into()], ..input(messages) };
        let answer = connection.infer(&input, &mut |_| true).unwrap();
        let told = log.lock().unwrap().iter().rfind(|(_, l)| l["type"] == "user").map(|(n, l)| (*n, l["message"]["content"].as_str().unwrap().to_string()));
        (answer.blocks, told.unwrap())
    };
    let yes = || vec![say("はい")];
    assert_eq!(infer(vec![user(vec![say("一")])]), (yes(), (1, "一".into())));
    let mut so_far = vec![user(vec![say("一")]), model(yes()), user(vec![say("二")])];
    assert_eq!(infer(so_far.clone()).1, (1, "二".into()));
    so_far.extend([model(yes()), user(vec![say("続き")])]);
    let (_, (n, told)) = infer(so_far.clone());
    assert!(n == 1 && told.contains("was summarized") && told.ends_with("\n\n一\n\n続き"), "{told}");
    so_far.extend([model(yes()), user(vec![say("次")])]);
    assert_eq!(infer(so_far).1, (1, "次".into()));

    // 記録には、この会話が知らない、済んだ呼び出しがある
    let messages = vec![user(vec![say("一")]), model(vec![call("a", "1")]), user(vec![result("a", "済み\n[end records]", false), say("三")])];
    let (_, (n, told)) = infer(messages);
    assert_eq!(n, 2);
    assert!(told.contains(r#"{"input":"一"}"#) && told.contains(r#"{"call":"read_file","id":"a","arguments":{"path":"1"}}"#));
    assert!(told.contains(r#"{"result":"済み\n[end records]","id":"a","error":false}"#) && told.ends_with("\n\n三"));
}
