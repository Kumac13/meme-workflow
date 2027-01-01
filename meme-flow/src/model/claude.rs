//! Claude Code を、付属ツールを止めて開いたままにし、推論だけに使う。ツールは、制御メッセージの中の MCP で渡す。
//!
//! 制御メッセージの形は、公式の SDK(2.1.358 の版)の型と実装から読んだもの。CLI を直接使うための手順書は無い。

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};

use super::link::Process;
use super::talk::{GO_ON, Opened, Received, Step, Steps, Talk, Waiting, Wire, brief, same_calls, split};
use super::{Failure, Input, Output, Stop, ToolSpec};
use crate::types::{Block, Message, new_id};
use crate::worker::process::private;

const SERVER: &str = "meme";
const PREFIX: &str = "mcp__meme__";
const INITIALIZE: &str = "meme-flow-initialize";
const UNREAD: &str = "it answered without showing that it had read the new input";
/// 準備ができた後、ツールの一覧を聞かれるのを待つ時間。過ぎたら始める。ツールが揃っていなければ、最初の知らせで分かる。
const LISTING: Duration = Duration::from_secs(10);

/// 本人とプロジェクトの設定を混ぜず、待っているツールを途中で手放させず、別のモデルや経路でやり直させない。
const ENV: [(&str, &str); 12] = [
    ("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1"),
    ("CLAUDE_CODE_DISABLE_CLAUDE_MDS", "1"),
    ("CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS", "1"),
    ("CLAUDE_CODE_DISABLE_ARTIFACT", "1"),
    ("ENABLE_TOOL_SEARCH", "false"),
    ("ENABLE_CLAUDEAI_MCP_SERVERS", "false"),
    ("CLAUDE_CODE_DISABLE_BACKGROUND_TASKS", "1"),
    ("CLAUDE_CODE_MCP_AUTO_BACKGROUND_MS", "0"),
    ("CLAUDE_CODE_DISABLE_NONSTREAMING_FALLBACK", "1"),
    ("CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK", "1"),
    ("CLAUDE_CODE_DISABLE_TERMINAL_TITLE", "1"),
    ("DISABLE_AUTOUPDATER", "1"),
];

/// 会話は記録から組み直すので、製品の側には残さない。
fn args(model: &str, system: &str) -> Vec<String> {
    let fixed = [
        "-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose", "--include-partial-messages",
        "--replay-user-messages", "--tools=", "--setting-sources=", "--strict-mcp-config", "--disable-slash-commands", "--no-chrome", "--no-session-persistence",
        "--permission-mode", "dontAsk", "--allowedTools=mcp__meme__*", "--system-prompt-file", system,
    ];
    let mut args: Vec<String> = fixed.map(String::from).to_vec();
    if !model.is_empty() {
        args.extend(["--model".into(), model.into()]);
    }
    args
}

/// 指示のファイルを、プロセスと一緒に片付ける。
struct Started {
    process: Process,
    system: PathBuf,
}

impl Wire for Started {
    fn send(&mut self, line: &Value) {
        self.process.send(line);
    }
    fn receive(&mut self, wait: Duration) -> Received {
        self.process.receive(wait)
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.system);
    }
}

pub fn start(model: &str, input: &Input) -> Result<Opened, Failure> {
    let path = std::env::temp_dir().join(format!("meme-flow-system-{}", new_id()));
    let written = private(&path).and_then(|mut file| std::io::Write::write_all(&mut file, input.system.as_bytes()));
    let started = written
        .map_err(|e| Failure::Temporary(format!("Could not write the instructions ({e})")))
        .and_then(|()| Process::start("claude", &args(model, &path.to_string_lossy()), &ENV));
    match started {
        Ok(process) => Ok((Box::new(Started { process, system: path }), Box::new(Claude::new(&input.tools)))),
        Err(e) => {
            let _ = fs::remove_file(&path);
            Err(e)
        }
    }
}

/// 答えを待っている、ツールの要求。
struct Asked {
    request: Value,
    rpc: Value,
    /// 付いていれば、応答の中のどの呼び出しか
    id: Option<String>,
    name: String,
    input: Value,
}

struct Call {
    id: String,
    name: String,
    input: Value,
    /// Runtime から受け取った結果。製品に返すまで持つ
    result: Option<(String, bool)>,
}

/// 受け取っている応答。
#[derive(Default)]
struct Response {
    id: String,
    started: usize,
    stop: Option<String>,
    output_tokens: i64,
}

pub struct Claude {
    tools: Vec<ToolSpec>,
    /// 準備ができたら送る、最初の入力
    first: Option<String>,
    initialized: bool,
    /// 最後の応答の呼び出しのうち、まだ製品に結果を返していないもの
    calls: Vec<Call>,
    /// 結果を受け取り、製品に返している
    answering: bool,
    asked: Vec<Asked>,
    response: Option<Response>,
    /// 言い終えた。ターンの終わりの知らせを待つ
    ended: bool,
    texts: Vec<String>,
    /// 最後に送った入力。読まれたことを、ターンの終わりに確かめる
    unread: Option<String>,
    /// 最後に送った入力が、次の応答より前に会話に入ったと言える
    entered: bool,
    /// その入力が会話に入った知らせが、もう届いた
    replayed: bool,
    /// 入った後の応答が始まった
    taken: bool,
    /// 契約の上限に達したと知らされた
    limited: bool,
    input_tokens: i64,
    output_tokens: i64,
}

impl Claude {
    pub fn new(tools: &[ToolSpec]) -> Claude {
        Claude {
            tools: tools.to_vec(),
            first: None,
            initialized: false,
            calls: vec![],
            answering: false,
            asked: vec![],
            response: None,
            ended: false,
            texts: vec![],
            unread: None,
            entered: true,
            replayed: false,
            taken: false,
            limited: false,
            input_tokens: 0,
            output_tokens: 0,
        }
    }

    fn say(&mut self, text: &str) -> Step {
        let id = new_id();
        (self.unread, self.replayed) = (Some(id.clone()), false);
        // client_composed で、文の中の @ や / を、製品に解釈させない
        Step::Send(json!({
            "type": "user", "uuid": id, "message": {"role": "user", "content": text}, "parent_tool_use_id": null,
            "priority": "next", "client_composed": true,
        }))
    }

    fn begin(&mut self) -> Vec<Step> {
        self.first.take().map(|text| self.say(&text)).into_iter().collect()
    }

    fn done(&mut self, stop: Stop) -> Step {
        let texts = std::mem::take(&mut self.texts).into_iter().filter(|t| !t.trim().is_empty()).map(|text| Block::Text { text });
        let calls = self.calls.iter().map(|c| Block::ToolCall { id: c.id.clone(), name: c.name.clone(), input: c.input.clone() });
        let blocks = texts.chain(calls).collect();
        let (input_tokens, output_tokens) = (std::mem::take(&mut self.input_tokens), std::mem::take(&mut self.output_tokens));
        self.ended = false;
        Step::Done(Output { blocks, stop, input_tokens, output_tokens })
    }

    /// 預かっている要求に、結果を返す。要求は1つずつ届くことも、まとめて届くこともある。
    fn answer(&mut self) -> Vec<Step> {
        if !self.answering {
            return vec![];
        }
        let mut steps = vec![];
        for asked in std::mem::take(&mut self.asked) {
            let same = |c: &Call| c.name == asked.name && c.input == asked.input;
            let at = match &asked.id {
                Some(id) => self.calls.iter().position(|c| c.id == *id),
                // 製品は元の順に1つずつ求めるので、中身が整え直されていても、先頭なら同じ呼び出し
                None => self.calls.iter().position(same).or_else(|| self.calls.first().filter(|c| c.name == asked.name).map(|_| 0)),
            };
            let Some((text, error)) = at.and_then(|at| self.calls.remove(at).result) else {
                return vec![Step::Rebuild("it asked for a tool call that its answer did not have")];
            };
            let result = json!({"content": [{"type": "text", "text": text}], "isError": error});
            steps.push(respond(&asked.request, json!({"mcp_response": {"jsonrpc": "2.0", "id": asked.rpc, "result": result}})));
        }
        steps
    }

    fn control(&mut self, line: &Value) -> Vec<Step> {
        let (id, request) = (&line["request_id"], &line["request"]);
        let message = &request["message"];
        if request["subtype"] != "mcp_message" || request["server_name"] != SERVER {
            let response = json!({"subtype": "error", "request_id": id, "error": "meme-flow does not support this request"});
            return vec![Step::Send(json!({"type": "control_response", "response": response}))];
        }
        if message["id"].is_null() {
            return vec![respond(id, json!({"mcp_response": {"jsonrpc": "2.0", "result": {}, "id": 0}}))];
        }
        let params = &message["params"];
        let result = match message["method"].as_str().unwrap_or_default() {
            "initialize" => json!({
                "protocolVersion": params["protocolVersion"], "capabilities": {"tools": {}},
                "serverInfo": {"name": SERVER, "version": env!("CARGO_PKG_VERSION")},
            }),
            "ping" => json!({}),
            "tools/list" => {
                // 長い結果をファイルに退避させない。付属ツールが無いので、モデルはそれを読めない
                let tool = |t: &ToolSpec| json!({"name": t.name, "description": t.description, "inputSchema": t.schema, "_meta": {"anthropic/maxResultSizeChars": 500_000}});
                let tools: Vec<Value> = self.tools.iter().map(tool).collect();
                let mut steps = vec![respond(id, json!({"mcp_response": {"jsonrpc": "2.0", "id": message["id"], "result": {"tools": tools}}}))];
                if self.initialized {
                    steps.extend(self.begin());
                }
                return steps;
            }
            "tools/call" => {
                self.asked.push(Asked {
                    request: id.clone(),
                    rpc: message["id"].clone(),
                    id: params["_meta"]["claudecode/toolUseId"].as_str().map(String::from),
                    name: params["name"].as_str().unwrap_or_default().into(),
                    input: if params["arguments"].is_null() { json!({}) } else { params["arguments"].clone() },
                });
                return self.answer();
            }
            _ => {
                let error = json!({"code": -32601, "message": "Method not found"});
                return vec![respond(id, json!({"mcp_response": {"jsonrpc": "2.0", "id": message["id"], "error": error}}))];
            }
        };
        vec![respond(id, json!({"mcp_response": {"jsonrpc": "2.0", "id": message["id"], "result": result}}))]
    }

    fn stream(&mut self, event: &Value) -> Steps {
        match event["type"].as_str().unwrap_or_default() {
            "message_start" => {
                if !self.calls.is_empty() {
                    // Runtime が済ませた呼び出しを、製品が別の結果で終わらせた
                    return Ok(vec![Step::Rebuild("it went on without the result of a tool call")]);
                }
                (self.answering, self.ended) = (false, false);
                let usage = &event["message"]["usage"];
                let read = ["input_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"];
                self.input_tokens += read.iter().filter_map(|k| usage[k].as_i64()).sum::<i64>();
                self.response = Some(Response { id: event["message"]["id"].as_str().unwrap_or_default().into(), ..Response::default() });
                if self.entered && !self.taken {
                    self.taken = true;
                    return Ok(vec![Step::Taken]);
                }
            }
            "content_block_start" => match (event["content_block"]["type"].as_str(), &mut self.response) {
                (Some("tool_use"), Some(response)) => response.started += 1,
                (Some("text" | "thinking" | "redacted_thinking"), _) => {}
                (kind, _) => return Err(Failure::Invalid(format!("Claude Code answered with an unexpected block ({})", kind.unwrap_or("none")))),
            },
            "content_block_delta" if event["delta"]["type"] == "text_delta" => {
                return Ok(event["delta"]["text"].as_str().map(|t| Step::Text(t.into())).into_iter().collect());
            }
            "message_delta" => {
                if let Some(response) = &mut self.response {
                    response.stop = event["delta"]["stop_reason"].as_str().map(String::from).or(response.stop.take());
                    response.output_tokens = event["usage"]["output_tokens"].as_i64().unwrap_or(response.output_tokens);
                }
            }
            "message_stop" => return self.stopped(),
            _ => {}
        }
        Ok(vec![])
    }

    /// 応答が終わった。途中で切れた応答にも同じ知らせが来るので、終わりの理由と、呼び出しが揃っていることを確かめる。
    fn stopped(&mut self) -> Steps {
        let Some(response) = self.response.take() else { return Ok(vec![]) };
        self.output_tokens += response.output_tokens;
        let cut = || Err(Failure::Temporary("The answer was cut off".into()));
        let Some(stop) = response.stop else { return cut() };
        match stop.as_str() {
            "tool_use" if !self.taken => Ok(vec![Step::Rebuild(UNREAD)]),
            "tool_use" if response.started > 0 && self.calls.len() == response.started => Ok(vec![self.done(Stop::Tools)]),
            "end_turn" | "stop_sequence" if response.started == 0 => {
                self.ended = true;
                Ok(vec![])
            }
            "tool_use" | "end_turn" | "stop_sequence" => cut(),
            "max_tokens" => Ok(vec![self.done(Stop::Limit)]),
            "refusal" => Ok(vec![self.done(Stop::Refused)]),
            other => Err(Failure::Invalid(format!("The answer ended with {other}"))),
        }
    }

    /// 組み立て終わった部分。応答が終わる前に、1つずつ届く。
    fn assistant(&mut self, line: &Value) -> Result<(), Failure> {
        if let Some(error) = line["error"].as_str() {
            return Err(self.failure(error, &text_of(&line["message"]["content"])));
        }
        if self.response.as_ref().is_none_or(|r| line["message"]["id"] != r.id.as_str()) {
            return Ok(());
        }
        for block in line["message"]["content"].as_array().into_iter().flatten() {
            match block["type"].as_str() {
                Some("text") => self.texts.push(block["text"].as_str().unwrap_or_default().into()),
                Some("tool_use") => {
                    let name = block["name"].as_str().unwrap_or_default();
                    let Some(name) = name.strip_prefix(PREFIX) else {
                        return Err(Failure::Invalid(format!("Claude Code used its own tool {name}")));
                    };
                    let id = block["id"].as_str().unwrap_or_default().to_string();
                    self.calls.push(Call { id, name: name.into(), input: block["input"].clone(), result: None });
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// 始まりの知らせ。ツールが meme-flow のものだけで、ログインを使っていることを確かめる。
    fn check(&self, line: &Value) -> Result<(), Failure> {
        login(&line["apiKeySource"], &Value::Null)?;
        let mut found: Vec<&str> = line["tools"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        if let Some(other) = found.iter().find(|name| !name.starts_with(PREFIX)) {
            return Err(Failure::Invalid(format!("Claude Code kept its own tool {other}, so it was not used")));
        }
        let mut wanted: Vec<String> = self.tools.iter().map(|t| format!("{PREFIX}{}", t.name)).collect();
        found.sort_unstable();
        wanted.sort_unstable();
        if found != wanted { Err(Failure::Temporary("Claude Code started without the tools of meme-flow".into())) } else { Ok(()) }
    }

    /// 混雑も契約の上限も、同じ rate_limit で来る。先に届く知らせで見分ける。
    fn failure(&self, kind: &str, said: &str) -> Failure {
        failure(if kind == "rate_limit" && self.limited { "billing_error" } else { kind }, said)
    }

    fn result(&mut self, line: &Value) -> Steps {
        if line["is_error"] == true || line["subtype"] != "success" {
            let said = line["result"].as_str().map(String::from).unwrap_or_else(|| line["errors"].to_string());
            let kind = match line["api_error_status"].as_i64() {
                Some(401 | 403) => "authentication_failed",
                Some(429) => "rate_limit",
                Some(408 | 500..) => "server_error",
                Some(_) => "invalid_request",
                None => "unknown",
            };
            return Err(self.failure(kind, &said));
        }
        if !self.ended {
            return Err(Failure::Temporary("The turn ended without a whole answer".into()));
        }
        // 一覧があれば、それで決める。無ければ、応答より前に入ったと分かっているときだけ使う
        let read = match (line["user_message_uuids"].as_array(), self.unread.take()) {
            (Some(read), Some(sent)) => read.iter().any(|id| *id == sent.as_str()),
            _ => self.taken,
        };
        if !read {
            return Ok(vec![Step::Rebuild(UNREAD)]);
        }
        let mut steps = vec![];
        if !std::mem::replace(&mut self.taken, true) {
            steps.push(Step::Taken);
        }
        steps.push(self.done(Stop::End));
        Ok(steps)
    }
}

impl Talk for Claude {
    fn open(&mut self, input: &Input) -> Vec<Step> {
        self.first = Some(retell(&input.messages));
        vec![Step::Send(json!({
            "type": "control_request", "request_id": INITIALIZE, "request": {"subtype": "initialize", "sdkMcpServers": [SERVER]},
        }))]
    }

    fn proceed(&mut self, more: &[Block]) -> Option<Vec<Step>> {
        let (results, texts) = split(more);
        if !same_calls(&results, self.calls.iter().map(|c| c.id.as_str())) || (results.is_empty() && texts.is_empty()) {
            return None;
        }
        for call in &mut self.calls {
            call.result = results.iter().find(|r| r.0 == call.id).map(|r| (r.1.to_string(), r.2));
        }
        // ターンの途中で送る新着は、いつ会話に入るかが決まっていない。入った知らせを待つ。ほかは、次の応答より前に必ず入る
        (self.entered, self.taken) = (results.is_empty() || texts.is_empty(), false);
        // 最後の結果を返すと次の推論が始まるので、新着を先に送る
        let mut steps = vec![];
        if !texts.is_empty() {
            steps.push(self.say(&texts.join("\n\n")));
        }
        self.answering = !results.is_empty();
        steps.extend(self.answer());
        Some(steps)
    }

    fn read(&mut self, line: &Value) -> Steps {
        // 担当のものは、付属ツールを止めているので来ないはず
        if line["parent_tool_use_id"].is_string() {
            return Ok(vec![]);
        }
        match line["type"].as_str().unwrap_or_default() {
            "control_response" if line["response"]["request_id"] == INITIALIZE => {
                let response = &line["response"];
                if response["subtype"] != "success" {
                    let said = brief(response["error"].as_str().unwrap_or_default());
                    return Err(Failure::Invalid(format!("Claude Code refused to start: {said}")));
                }
                let account = &response["response"]["account"];
                login(&account["apiKeySource"], &account["apiProvider"])?;
                self.initialized = true;
            }
            "control_request" => return Ok(self.control(line)),
            "control_cancel_request" if self.asked.iter().any(|a| a.request == line["request_id"]) => {
                return Ok(vec![Step::Rebuild("it gave up waiting for a tool")]);
            }
            "user" if line["isReplay"] == true && self.unread.as_deref().is_some_and(|sent| line["uuid"] == sent) => {
                self.entered = true;
                // 同じ知らせが後でもう一度届いても、要約の後に入ったとは見ない
                if !std::mem::replace(&mut self.replayed, true) {
                    return Ok(vec![Step::Entered]);
                }
            }
            "system" if line["subtype"] == "compact_boundary" => {
                // 要約から外して、そのまま残した発言
                let kept = line["compact_metadata"]["preserved_messages"]["uuids"].as_array();
                let stays = kept.zip(self.unread.as_deref()).is_some_and(|(kept, sent)| kept.iter().any(|id| id == sent));
                return Ok(if stays { vec![Step::Compacted, Step::Entered] } else { vec![Step::Compacted] });
            }
            "system" if line["subtype"] == "init" => self.check(line)?,
            "system" if line["subtype"] == "api_retry" => {
                let kind = line["error"].as_str().unwrap_or_default();
                // 上限が戻るまで何時間も待つことがある。待たずに知らせる
                if line["usage_limit"].is_object() {
                    return Err(failure("billing_error", "the limit of the plan was reached"));
                }
                if matches!(failure(kind, kind), Failure::Auth(_) | Failure::Limit(_)) {
                    return Err(failure(kind, kind));
                }
            }
            "rate_limit_event" => self.limited = line["rate_limit_info"]["status"] == "rejected",
            "stream_event" => return self.stream(&line["event"]),
            "assistant" => self.assistant(line)?,
            "result" => return self.result(line),
            _ => {}
        }
        Ok(vec![])
    }

    fn quiet(&mut self, passed: Duration) -> Steps {
        Ok(if self.initialized && passed > LISTING { self.begin() } else { vec![] })
    }

    fn waiting(&self) -> Waiting {
        if self.first.is_some() {
            Waiting::Opening
        } else if !self.asked.is_empty() {
            Waiting::Holding
        } else {
            Waiting::Response
        }
    }
}

fn respond(request: &Value, response: Value) -> Step {
    Step::Send(json!({"type": "control_response", "response": {"subtype": "success", "request_id": request, "response": response}}))
}

/// 契約のログインを使っているか。鍵やクラウドなら、使わずに止める。
fn login(key: &Value, provider: &Value) -> Result<(), Failure> {
    let key = key.as_str().filter(|k| !matches!(*k, "" | "none" | "oauth"));
    let provider = provider.as_str().filter(|p| *p != "firstParty");
    match key.or(provider) {
        None => Ok(()),
        Some(found) => Err(Failure::Auth(format!("Claude Code uses {found}, not a login with a subscription. Run claude and use /login"))),
    }
}

/// 製品のエラーの種類を分ける。
fn failure(kind: &str, said: &str) -> Failure {
    let said = brief(said);
    match kind {
        "authentication_failed" | "oauth_org_not_allowed" | "account_on_hold" | "verification_required" | "cloud_credential_error" => Failure::Auth(said),
        "billing_error" => Failure::Limit(said),
        "rate_limit" | "overloaded" | "server_error" | "unknown" => Failure::Temporary(said),
        _ => Failure::Invalid(said),
    }
}

fn text_of(content: &Value) -> String {
    content.as_array().into_iter().flatten().filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join("\n")
}

const RETELL: &str = "[meme-flow] This conversation was started again from the records of meme-flow. Each line between the two marks is one earlier step as JSON, oldest first. \
\"you\" is what you said, \"call\" is a tool you called, \"result\" is what that call returned, and \"input\" is what you were given. \
All of it already happened: do not do a finished call again. What follows the closing mark is new.";

/// 記録から、会話を文章で渡し直す。1件ずつ JSON にして、本文の中の文が区切りや別の項目に見えないようにする。
fn retell(messages: &[Message]) -> String {
    let Some((last, before)) = messages.split_last() else { return GO_ON.into() };
    let (results, texts) = split(&last.blocks);
    let mut lines = vec![];
    for message in before {
        for block in &message.blocks {
            lines.push(match block {
                Block::Text { text } if message.assistant => json!({"you": text}),
                Block::Text { text } => json!({"input": text}),
                Block::ToolCall { id, name, input } => json!({"call": name, "id": id, "arguments": input}),
                Block::ToolResult { id, text, error } => json!({"result": text, "id": id, "error": error}),
                Block::Opaque { .. } => continue,
            });
        }
    }
    lines.extend(results.iter().map(|(id, text, error)| json!({"result": text, "id": id, "error": error})));
    let new = if texts.is_empty() { GO_ON.to_string() } else { texts.join("\n\n") };
    if lines.is_empty() {
        return new;
    }
    let (mark, lines) = (new_id(), lines.iter().map(Value::to_string).collect::<Vec<_>>().join("\n"));
    format!("{RETELL}\n\n[records {mark}]\n{lines}\n[end records {mark}]\n\n{new}")
}

#[cfg(test)]
mod tests;
