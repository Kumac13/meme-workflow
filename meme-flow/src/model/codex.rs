//! Codex の app-server を、渡したツールだけを持つ分離した会話で開いたままにし、推論だけに使う。
//!
//! 分離(isolatedDynamicTools)と生の応答(experimentalRawEvents)は、製品が実験扱い・内部用としているもの(0.180.0 のソースで確認)。

use serde_json::{Value, json};
use std::time::Duration;

use super::link::Process;
use super::talk::{GO_ON, Opened, Step, Steps, Talk, Waiting, brief, same_calls, split};
use super::{Failure, Input, Output, Stop};
use crate::types::{Block, Message, new_id};

const UNREAD: &str = "it answered without showing that it had read the new input";
/// 応答が完了した後、残りのツールの要求が届くのを待つ時間。製品が自分で断った呼び出しは届かない。
const MISSING: Duration = Duration::from_secs(10);

/// 途中で送った入力で、動いている推論とツールを打ち切らせない。
const ARGS: [&str; 3] = ["app-server", "-c", "features.instant_interrupt=false"];

pub fn start(model: &str, _: &Input) -> Result<Opened, Failure> {
    let process = Process::start("codex", &ARGS.map(String::from), &[])?;
    Ok((Box::new(process), Box::new(Codex::new(model))))
}

/// こちらから送った要求。この順に進む。
#[derive(Debug, Clone, Copy, PartialEq)]
enum Sent {
    Initialize,
    Account,
    Thread,
    History,
    Turn,
    Steer,
}

struct Asked {
    request: Value,
    call: String,
    name: String,
    input: Value,
}

pub struct Codex {
    model: String,
    next: i64,
    pending: Vec<(i64, Sent)>,
    /// 会話を始めたら渡すもの
    thread: Value,
    history: Vec<Value>,
    first: String,
    thread_id: String,
    turn: Option<String>,
    /// 応答にある呼び出しの ID。順番は応答のとおり
    expected: Vec<String>,
    asked: Vec<Asked>,
    /// 新着が受け付けられるまで送らない、ツールの結果
    results: Vec<Value>,
    complete: bool,
    /// 最後に送った入力の印
    sent: String,
    /// その入力が、次の応答より前に会話に入ったと言える
    entered: bool,
    /// 入った後の応答が始まった
    taken: bool,
    texts: Vec<String>,
    input_tokens: i64,
    output_tokens: i64,
}

impl Codex {
    pub fn new(model: &str) -> Codex {
        Codex {
            model: model.into(),
            next: 0,
            pending: vec![],
            thread: Value::Null,
            history: vec![],
            first: String::new(),
            thread_id: String::new(),
            turn: None,
            expected: vec![],
            asked: vec![],
            results: vec![],
            complete: false,
            sent: String::new(),
            entered: true,
            taken: false,
            texts: vec![],
            input_tokens: 0,
            output_tokens: 0,
        }
    }

    fn request(&mut self, kind: Sent, method: &str, params: Value) -> Step {
        self.next += 1;
        self.pending.push((self.next, kind));
        Step::Send(json!({"id": self.next, "method": method, "params": params}))
    }

    fn begin(&mut self, text: &str) -> Step {
        (self.turn, self.complete, self.entered, self.taken, self.sent) = (None, false, true, false, new_id());
        let params = json!({"threadId": self.thread_id, "clientUserMessageId": self.sent, "input": [{"type": "text", "text": text}]});
        self.request(Sent::Turn, "turn/start", params)
    }

    fn first(&mut self) -> Step {
        let text = std::mem::take(&mut self.first);
        self.begin(&text)
    }

    /// こちらの要求への応答。
    fn answered(&mut self, kind: Sent, line: &Value) -> Steps {
        if line["error"].is_object() {
            let said = brief(line["error"]["message"].as_str().unwrap_or_default());
            return match kind {
                Sent::Steer => Ok(vec![Step::Rebuild("it did not take the new input")]),
                _ => Err(Failure::Invalid(format!("Codex refused {kind:?}: {said}"))),
            };
        }
        let result = &line["result"];
        Ok(match kind {
            Sent::Initialize => {
                let account = self.request(Sent::Account, "account/read", json!({"refreshToken": false}));
                vec![Step::Send(json!({"method": "initialized"})), account]
            }
            Sent::Account => {
                if result["account"]["type"] != "chatgpt" {
                    let found = result["account"]["type"].as_str().unwrap_or("no login");
                    return Err(Failure::Auth(format!("Codex uses {found}, not a login with ChatGPT. Run codex login")));
                }
                let thread = self.thread.take();
                vec![self.request(Sent::Thread, "thread/start", thread)]
            }
            Sent::Thread => {
                // 古い版は、分離の指定を黙って無視しうる。確かめるまで、何も渡さない
                let separate = result["isolatedDynamicTools"] == true && result["instructionSources"].as_array().is_none_or(Vec::is_empty);
                let id = result["thread"]["id"].as_str().filter(|_| separate);
                let Some(id) = id else {
                    return Err(Failure::Invalid("Codex did not confirm that only the tools of meme-flow are there, so it was not used".into()));
                };
                self.thread_id = id.into();
                let items = std::mem::take(&mut self.history);
                if items.is_empty() {
                    vec![self.first()]
                } else {
                    let params = json!({"threadId": self.thread_id, "items": items});
                    vec![self.request(Sent::History, "thread/inject_items", params)]
                }
            }
            Sent::History => vec![self.first()],
            Sent::Turn => {
                self.turn = result["turn"]["id"].as_str().map(String::from).or(self.turn.take());
                vec![]
            }
            Sent::Steer => std::mem::take(&mut self.results).into_iter().map(Step::Send).collect(),
        })
    }

    fn done(&mut self, stop: Stop) -> Step {
        let texts = std::mem::take(&mut self.texts).into_iter().filter(|t| !t.trim().is_empty()).map(|text| Block::Text { text });
        // 要求は並んで届くので、応答にある順に直す
        let place = |call: &str| self.expected.iter().position(|e| e == call);
        self.asked.sort_by_key(|a| place(&a.call));
        let calls = self.asked.iter().map(|a| Block::ToolCall { id: a.call.clone(), name: a.name.clone(), input: a.input.clone() });
        let blocks = texts.chain(calls).collect();
        let (input_tokens, output_tokens) = (std::mem::take(&mut self.input_tokens), std::mem::take(&mut self.output_tokens));
        self.expected.clear();
        Step::Done(Output { blocks, stop, input_tokens, output_tokens })
    }

    /// 応答が完了し、そこにある要求が全部届いていれば、渡す。
    fn gathered(&mut self) -> Vec<Step> {
        let all = self.expected.iter().all(|e| self.asked.iter().any(|a| a.call == *e));
        match self.complete && all && !self.asked.is_empty() {
            true if !self.taken => vec![Step::Rebuild(UNREAD)],
            true => vec![self.done(Stop::Tools)],
            false => vec![],
        }
    }

    /// 応答の一部が届いた。送った入力が先に入っていれば、読まれたことになる。
    fn answering(&mut self) -> Vec<Step> {
        if !self.entered || self.taken {
            return vec![];
        }
        self.taken = true;
        vec![Step::Taken]
    }

    fn item(&mut self, item: &Value) -> Result<(), Failure> {
        match item["type"].as_str().unwrap_or_default() {
            "message" if item["role"] == "assistant" => {
                self.complete = false;
                self.texts.extend(item["content"].as_array().into_iter().flatten().filter_map(|c| c["text"].as_str()).map(String::from));
            }
            "function_call" => {
                self.complete = false;
                self.expected.push(item["call_id"].as_str().unwrap_or_default().into());
            }
            // 要求として届く前に、製品が断った
            "function_call_output" => {
                let asked = &self.asked;
                self.expected.retain(|e| item["call_id"] != e.as_str() || asked.iter().any(|a| a.call == *e));
            }
            kind @ ("custom_tool_call" | "local_shell_call" | "web_search_call" | "tool_search_call" | "image_generation_call") => {
                return Err(Failure::Invalid(format!("Codex used its own tool ({kind})")));
            }
            _ => {}
        }
        Ok(())
    }

    fn notified(&mut self, method: &str, params: &Value) -> Steps {
        if method == "turn/started" && self.pending.iter().any(|p| p.1 == Sent::Turn) && params["threadId"] == self.thread_id.as_str() {
            self.turn = params["turn"]["id"].as_str().map(String::from);
        }
        // 要約は、ターンの外でも起こる。同じ要約が2つの形で届いても、渡し直すのは1回
        let item = &params["item"];
        let compacted = method == "thread/compacted" || method == "item/completed" && item["type"] == "contextCompaction";
        if compacted && params["threadId"] == self.thread_id.as_str() {
            return Ok(vec![Step::Compacted]);
        }
        let turn = params["turnId"].as_str().or(params["turn"]["id"].as_str());
        // 渡し直した記録も同じ知らせで届くので、いまのターンのものだけを読む
        if turn.is_none() || turn != self.turn.as_deref() {
            return Ok(vec![]);
        }
        match method {
            "item/started" | "item/completed" if item["type"] == "userMessage" && item["clientId"] == self.sent.as_str() => {
                // 始まりと終わりの2回届く。2回目を、要約の後に入ったとは見ない
                (self.entered, self.sent) = (true, String::new());
                return Ok(vec![Step::Entered]);
            }
            "item/agentMessage/delta" => {
                let mut steps = self.answering();
                steps.extend(params["delta"].as_str().map(|t| Step::Text(t.into())));
                return Ok(steps);
            }
            "rawResponseItem/completed" => {
                self.item(item)?;
                let answer = item["type"] == "function_call" || item["type"] == "message" && item["role"] == "assistant";
                let mut steps = if answer { self.answering() } else { vec![] };
                steps.extend(self.gathered());
                return Ok(steps);
            }
            "rawResponse/completed" => {
                self.input_tokens += params["usage"]["inputTokens"].as_i64().unwrap_or(0);
                self.output_tokens += params["usage"]["outputTokens"].as_i64().unwrap_or(0);
                self.complete = true;
                let mut steps = self.answering();
                steps.extend(self.gathered());
                return Ok(steps);
            }
            "error" if params["willRetry"] == true => {
                if !self.asked.is_empty() {
                    return Err(Failure::Temporary("The answer was cut off".into()));
                }
                self.expected.clear();
            }
            "error" => return Err(failure(&params["error"])),
            "turn/completed" => {
                self.turn = None;
                return match params["turn"]["status"].as_str() {
                    Some("completed") if self.complete && self.asked.is_empty() && !self.taken => Ok(vec![Step::Rebuild(UNREAD)]),
                    Some("completed") if self.complete && self.asked.is_empty() => Ok(vec![self.done(Stop::End)]),
                    Some("failed") => Err(failure(&params["turn"]["error"])),
                    _ => Err(Failure::Temporary("The turn ended without a whole answer".into())),
                };
            }
            _ => {}
        }
        Ok(vec![])
    }
}

impl Talk for Codex {
    fn open(&mut self, input: &Input) -> Vec<Step> {
        let tools: Vec<Value> =
            input.tools.iter().map(|t| json!({"type": "function", "name": t.name, "description": t.description, "inputSchema": t.schema})).collect();
        self.thread = json!({
            "modelProvider": "openai", "cwd": "/", "approvalPolicy": "never", "sandbox": "read-only",
            "isolatedDynamicTools": true, "ephemeral": true, "environments": [], "experimentalRawEvents": true,
            "baseInstructions": input.system, "developerInstructions": "Use only the tools you were given.", "dynamicTools": tools,
        });
        if !self.model.is_empty() {
            self.thread["model"] = json!(self.model);
        }
        (self.history, self.first) = retell(&input.messages);
        let client = json!({"name": "meme-flow", "version": env!("CARGO_PKG_VERSION")});
        vec![self.request(Sent::Initialize, "initialize", json!({"clientInfo": client, "capabilities": {"experimentalApi": true}}))]
    }

    fn proceed(&mut self, more: &[Block]) -> Option<Vec<Step>> {
        let (results, texts) = split(more);
        if !same_calls(&results, self.asked.iter().map(|a| a.call.as_str())) {
            return None;
        }
        let text = texts.join("\n\n");
        if results.is_empty() {
            return (!texts.is_empty()).then(|| vec![self.begin(&text)]);
        }
        let turn = self.turn.clone()?;
        for asked in std::mem::take(&mut self.asked) {
            let (_, text, error) = results.iter().find(|r| r.0 == asked.call)?;
            self.results.push(json!({"id": asked.request, "result": {"success": !error, "contentItems": [{"type": "inputText", "text": text}]}}));
        }
        // 途中で送る新着は、いつ会話に入るかが決まっていないので、入った知らせを待つ
        (self.complete, self.entered, self.taken, self.sent) = (false, texts.is_empty(), false, new_id());
        if texts.is_empty() {
            return Some(std::mem::take(&mut self.results).into_iter().map(Step::Send).collect());
        }
        // 結果を返すと次の推論が始まるので、新着が受け付けられてから返す
        let params = json!({"threadId": self.thread_id, "expectedTurnId": turn, "clientUserMessageId": self.sent, "input": [{"type": "text", "text": text}]});
        Some(vec![self.request(Sent::Steer, "turn/steer", params)])
    }

    fn read(&mut self, line: &Value) -> Steps {
        let params = &line["params"];
        match (line["method"].as_str(), &line["id"]) {
            (None, id) => match self.pending.iter().position(|(sent, _)| *id == *sent) {
                Some(at) => {
                    let (_, kind) = self.pending.remove(at);
                    self.answered(kind, line)
                }
                None => Ok(vec![]),
            },
            (Some(method), Value::Null) => self.notified(method, params),
            (Some("item/tool/call"), id) => {
                self.asked.push(Asked {
                    request: id.clone(),
                    call: params["callId"].as_str().unwrap_or_default().into(),
                    name: params["tool"].as_str().unwrap_or_default().into(),
                    input: params["arguments"].clone(),
                });
                Ok(self.gathered())
            }
            (Some(_), id) => Ok(vec![Step::Send(json!({"id": id, "error": {"code": -32601, "message": "meme-flow does not support this request"}}))]),
        }
    }

    fn quiet(&mut self, passed: Duration) -> Steps {
        if self.complete && !self.asked.is_empty() && passed > MISSING {
            let asked = &self.asked;
            self.expected.retain(|e| asked.iter().any(|a| a.call == *e));
            return Ok(self.gathered());
        }
        Ok(vec![])
    }

    fn waiting(&self) -> Waiting {
        if self.pending.iter().any(|p| !matches!(p.1, Sent::Turn)) {
            Waiting::Opening
        } else if !self.asked.is_empty() {
            Waiting::Holding
        } else {
            Waiting::Response
        }
    }
}

/// 記録から、会話の項目と、最初の入力を作る。思考は記録に無く、別の会話に入れ直せるとも限らないので、渡さない。
fn retell(messages: &[Message]) -> (Vec<Value>, String) {
    let Some((last, before)) = messages.split_last() else { return (vec![], GO_ON.into()) };
    let output = |id: &str, text: &str| json!({"type": "function_call_output", "call_id": id, "output": text});
    let mut items = vec![];
    for message in before {
        let (role, kind) = if message.assistant { ("assistant", "output_text") } else { ("user", "input_text") };
        for block in &message.blocks {
            items.push(match block {
                Block::Text { text } => json!({"type": "message", "role": role, "content": [{"type": kind, "text": text}]}),
                Block::ToolCall { id, name, input } => json!({"type": "function_call", "name": name, "arguments": input.to_string(), "call_id": id}),
                Block::ToolResult { id, text, .. } => output(id, text),
                Block::Opaque { .. } => continue,
            });
        }
    }
    let (results, texts) = split(&last.blocks);
    items.extend(results.iter().map(|(id, text, _)| output(id, text)));
    (items, if texts.is_empty() { GO_ON.into() } else { texts.join("\n\n") })
}

/// 製品のエラーの種類を分ける。種類は、名前だけか、状態の番号の付いた1項目で来る。
fn failure(error: &Value) -> Failure {
    let said = brief(error["message"].as_str().unwrap_or("The turn failed"));
    let info = &error["codexErrorInfo"];
    let (kind, more) = match info.as_object().and_then(|o| o.iter().next()) {
        Some((kind, more)) => (kind.as_str(), more),
        None => (info.as_str().unwrap_or_default(), &Value::Null),
    };
    match kind {
        _ if matches!(more["httpStatusCode"].as_i64(), Some(401 | 403)) => Failure::Auth(said),
        "unauthorized" => Failure::Auth(said),
        "usageLimitExceeded" | "sessionBudgetExceeded" => Failure::Limit(said),
        _ if kind.ends_with("SpendLimitExceeded") => Failure::Limit(said),
        "rateLimitExceeded" | "flexUnavailable" | "serverOverloaded" | "policyCapacityUnavailable" | "internalServerError" | "httpConnectionFailed"
        | "responseStreamConnectionFailed" | "responseStreamDisconnected" | "responseTooManyFailedAttempts" => Failure::Temporary(said),
        _ => Failure::Invalid(said),
    }
}

#[cfg(test)]
mod tests;
