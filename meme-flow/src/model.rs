//! モデル接続の共通の型と、Anthropic の Messages API への接続。

use std::io::{BufRead, BufReader, Read};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::{Auth, ModelConfig};
use crate::types::{Block, Message};

/// モデルに見せるツール。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub schema: Value,
}

#[derive(Debug, Clone)]
pub struct Input {
    pub system: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
}

/// 受け取っている途中の知らせ。
#[derive(Debug, PartialEq)]
pub enum Signal<'a> {
    Text(&'a str),
    /// 文の無い、つながっている知らせ。取消を確かめる機会になる
    Alive,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Stop {
    /// 言い終えた
    End,
    /// ツールの結果を待っている
    Tools,
    /// 出力の上限で切れた
    Limit,
    Refused,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Output {
    pub blocks: Vec<Block>,
    pub stop: Stop,
    pub input_tokens: i64,
    pub output_tokens: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Failure {
    /// こちらから取り消した
    Cancelled,
    /// 認証情報が取れないか、拒まれた
    Auth(String),
    /// 混雑や接続の問題。同じ入力で、後からやり直せる
    Temporary(String),
    /// 送った内容か、返ってきた内容の問題
    Invalid(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => f.write_str("Cancelled"),
            Self::Auth(m) => write!(f, "Model authentication failed: {m}"),
            Self::Temporary(m) => write!(f, "Model is temporarily unavailable: {m}"),
            Self::Invalid(m) => write!(f, "Model request failed: {m}"),
        }
    }
}

/// 途中の知らせを受け取る。false を返すと取り消す。
pub type OnSignal<'a> = dyn FnMut(Signal) -> bool + 'a;

pub trait Model {
    /// 1回の推論。終わるか、失敗するか、取り消されるまで戻らない。
    fn infer(&mut self, input: &Input, on: &mut OnSignal) -> Result<Output, Failure>;
}

/// 設定からモデルを作る。試験では、決まった応答を返すものに替える。
pub type Connect = dyn Fn(&ModelConfig) -> Result<Box<dyn Model>, Failure> + Send + Sync;

pub fn connect(config: &ModelConfig) -> Result<Box<dyn Model>, Failure> {
    match config.kind.as_str() {
        "anthropic" => Ok(Box::new(Anthropic { config: config.clone() })),
        other => Err(Failure::Invalid(format!("unknown kind \"{other}\" in models of config.json"))),
    }
}

/// 認証情報を取る。値は、エラーにも記録にも出さない。
fn secret(auth: &Auth) -> Result<String, Failure> {
    let value = match auth {
        Auth::Env(name) => std::env::var(name).map_err(|_| Failure::Auth(format!("environment variable {name} is not set for the manager")))?,
        Auth::Command(argv) => {
            let (program, args) = argv.split_first().ok_or_else(|| Failure::Auth("auth command is empty".into()))?;
            let out = Command::new(program).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output();
            let out = out.map_err(|e| Failure::Auth(format!("could not run {program} ({e})")))?;
            if !out.status.success() {
                return Err(Failure::Auth(format!("{program} failed ({})", out.status)));
            }
            String::from_utf8(out.stdout).map_err(|_| Failure::Auth(format!("{program} did not print text")))?
        }
    };
    match value.trim() {
        "" => Err(Failure::Auth("the configured credential is empty".into())),
        value => Ok(value.to_string()),
    }
}

struct Anthropic {
    config: ModelConfig,
}

impl Model for Anthropic {
    fn infer(&mut self, input: &Input, on: &mut OnSignal) -> Result<Output, Failure> {
        let base = if self.config.base_url.is_empty() { "https://api.anthropic.com" } else { self.config.base_url.trim_end_matches('/') };
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(20)))
            .timeout_recv_response(Some(Duration::from_secs(120)))
            .timeout_recv_body(Some(Duration::from_secs(900)))
            .build()
            .into();
        let sent = agent
            .post(format!("{base}/v1/messages"))
            .header("x-api-key", secret(&self.config.auth)?)
            .header("anthropic-version", "2023-06-01")
            .header("content-type", "application/json")
            .send(body(&self.config, input).to_string());
        let mut response = sent.map_err(|e| Failure::Temporary(e.to_string()))?;
        let status = response.status().as_u16();
        if status != 200 {
            let mut text = String::new();
            let _ = response.body_mut().as_reader().take(4096).read_to_string(&mut text);
            return Err(refusal(status, &text));
        }
        receive(BufReader::new(response.body_mut().as_reader()), on)
    }
}

fn refusal(status: u16, text: &str) -> Failure {
    let parsed = serde_json::from_str::<Value>(text).ok();
    let detail = parsed.as_ref().and_then(|v| v["error"]["message"].as_str()).unwrap_or("no detail");
    let message = format!("HTTP {status}: {detail}");
    match status {
        401 | 403 => Failure::Auth(message),
        408 | 409 | 429 | 500.. => Failure::Temporary(message),
        _ => Failure::Invalid(message),
    }
}

/// 送る JSON。system と最後の入力までを、次の回に使い回せるよう印を付ける。
fn body(config: &ModelConfig, input: &Input) -> Value {
    let mut messages: Vec<Value> = input
        .messages
        .iter()
        .map(|m| json!({"role": if m.assistant { "assistant" } else { "user" }, "content": m.blocks.iter().filter_map(block).collect::<Vec<_>>()}))
        .collect();
    let cache = json!({"type": "ephemeral"});
    if let Some(last) = messages.last_mut().and_then(|m| m["content"].as_array_mut()).and_then(|c| c.last_mut()) {
        last["cache_control"] = cache.clone();
    }
    let tools: Vec<Value> = input.tools.iter().map(|t| json!({"name": t.name, "description": t.description, "input_schema": t.schema})).collect();
    json!({
        "model": config.model, "max_tokens": config.max_tokens, "stream": true,
        "system": [{"type": "text", "text": input.system, "cache_control": cache}],
        "tools": tools, "messages": messages,
    })
}

fn block(block: &Block) -> Option<Value> {
    match block {
        Block::Text { text } => Some(json!({"type": "text", "text": text})),
        Block::ToolCall { id, name, input } => Some(json!({"type": "tool_use", "id": id, "name": name, "input": input})),
        Block::ToolResult { id, text, error } => Some(json!({"type": "tool_result", "tool_use_id": id, "content": text, "is_error": error})),
        Block::Opaque { provider, value } => (provider == "anthropic").then(|| value.clone()),
    }
}

/// 届く SSE を読み、中身を組み立てる。message_stop まで届かなければ、途中で切れたものとして扱う。
fn receive(reader: impl BufRead, on: &mut OnSignal) -> Result<Output, Failure> {
    let bad = |what: &str| Failure::Invalid(format!("unexpected response ({what})"));
    let mut blocks: Vec<(Value, String)> = vec![];
    let (mut stop, mut input_tokens, mut output_tokens) = (None, 0, 0);
    for line in reader.lines() {
        let line = line.map_err(|e| Failure::Temporary(format!("connection lost ({e})")))?;
        let Some(data) = line.strip_prefix("data:") else { continue };
        let event: Value = serde_json::from_str(data.trim()).map_err(|_| bad("not JSON"))?;
        let mut going = true;
        match event["type"].as_str().unwrap_or_default() {
            "message_start" => {
                let usage = &event["message"]["usage"];
                let count = |key: &str| usage[key].as_i64().unwrap_or(0);
                input_tokens = count("input_tokens") + count("cache_read_input_tokens") + count("cache_creation_input_tokens");
            }
            "content_block_start" => blocks.push((event["content_block"].clone(), String::new())),
            "content_block_delta" => {
                let (block, json) = blocks.last_mut().ok_or_else(|| bad("delta before block"))?;
                let delta = &event["delta"];
                let mut grow = |key: &str| {
                    let more = delta[key].as_str().unwrap_or_default();
                    block[key] = Value::String(block[key].as_str().unwrap_or_default().to_string() + more);
                };
                match delta["type"].as_str().unwrap_or_default() {
                    "text_delta" => {
                        grow("text");
                        going = on(Signal::Text(delta["text"].as_str().unwrap_or_default()));
                    }
                    "thinking_delta" => grow("thinking"),
                    "signature_delta" => grow("signature"),
                    "input_json_delta" => json.push_str(delta["partial_json"].as_str().unwrap_or_default()),
                    _ => {}
                }
            }
            "message_delta" => {
                stop = event["delta"]["stop_reason"].as_str().map(String::from);
                output_tokens = event["usage"]["output_tokens"].as_i64().unwrap_or(output_tokens);
            }
            "message_stop" => {
                let stop = match stop.as_deref() {
                    Some("end_turn" | "stop_sequence") => Stop::End,
                    Some("tool_use") => Stop::Tools,
                    Some("max_tokens" | "model_context_window_exceeded") => Stop::Limit,
                    Some("refusal") => Stop::Refused,
                    other => return Err(bad(&format!("stop reason {}", other.unwrap_or("none")))),
                };
                // 上限で切れた応答は使わないので、途中までのツール入力を読まない
                let blocks = if stop == Stop::Limit { vec![] } else { blocks.into_iter().map(finished).collect::<Option<_>>().ok_or_else(|| bad("tool input"))? };
                return Ok(Output { blocks, stop, input_tokens, output_tokens });
            }
            "error" => {
                let message = event["error"]["message"].as_str().unwrap_or("no detail").to_string();
                return Err(match event["error"]["type"].as_str() {
                    Some("overloaded_error" | "rate_limit_error" | "api_error" | "timeout_error") => Failure::Temporary(message),
                    _ => Failure::Invalid(message),
                });
            }
            _ => {}
        }
        if !going || !on(Signal::Alive) {
            return Err(Failure::Cancelled);
        }
    }
    Err(Failure::Temporary("connection closed before the response ended".into()))
}

fn finished((value, json): (Value, String)) -> Option<Block> {
    let text = |key: &str| value[key].as_str().unwrap_or_default().to_string();
    Some(match value["type"].as_str()? {
        "text" => Block::Text { text: text("text") },
        "tool_use" => {
            let input = if json.trim().is_empty() { json!({}) } else { serde_json::from_str(&json).ok()? };
            Block::ToolCall { id: text("id"), name: text("name"), input }
        }
        _ => Block::Opaque { provider: "anthropic".into(), value },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const STREAM: &str = r#"event: message_start
data: {"type":"message_start","message":{"usage":{"input_tokens":10,"cache_read_input_tokens":5}}}

data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}
data: {"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"abc"}}
data: {"type":"content_block_stop","index":0}
data: {"type":"ping"}
data: {"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}
data: {"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"読み"}}
data: {"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"ます"}}
data: {"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"t1","name":"read_file","input":{}}}
data: {"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}
data: {"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"\"a.txt\"}"}}
data: {"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":7}}
data: {"type":"message_stop"}
"#;

    /// 届いたものを組み立て、次の入力にそのまま戻せる。本物の API は呼ばず、決まったバイト列を読ませる。
    #[test]
    fn stream_round_trip() {
        let mut heard = String::new();
        let out = receive(STREAM.as_bytes(), &mut |s| {
            if let Signal::Text(t) = s {
                heard.push_str(t);
            }
            true
        })
        .unwrap();
        assert_eq!((heard.as_str(), out.stop, out.input_tokens, out.output_tokens), ("読みます", Stop::Tools, 15, 7));
        assert_eq!(out.blocks[2], Block::ToolCall { id: "t1".into(), name: "read_file".into(), input: json!({"path": "a.txt"}) });

        let config = ModelConfig { kind: "anthropic".into(), model: "m".into(), base_url: String::new(), max_tokens: 9, auth: Auth::Env("X".into()) };
        let result = Block::ToolResult { id: "t1".into(), text: "中身".into(), error: false };
        let messages = vec![Message { assistant: true, blocks: out.blocks }, Message { assistant: false, blocks: vec![result] }];
        let sent = body(&config, &Input { system: "s".into(), messages, tools: vec![] });
        assert_eq!(sent["messages"][0]["content"][0], json!({"type": "thinking", "thinking": "", "signature": "abc"}));
        assert_eq!(sent["messages"][0]["content"][2], json!({"type": "tool_use", "id": "t1", "name": "read_file", "input": {"path": "a.txt"}}));
        assert_eq!(sent["messages"][1]["content"][0]["tool_use_id"], "t1");
    }

    #[test]
    fn stream_that_does_not_end_normally() {
        let cut = STREAM.replace("data: {\"type\":\"message_stop\"}\n", "");
        assert!(matches!(receive(cut.as_bytes(), &mut |_| true), Err(Failure::Temporary(_))));
        assert_eq!(receive(STREAM.as_bytes(), &mut |_| false), Err(Failure::Cancelled));
        let error = r#"data: {"type":"error","error":{"type":"overloaded_error","message":"busy"}}"#;
        assert_eq!(receive(error.as_bytes(), &mut |_| true), Err(Failure::Temporary("busy".into())));
        assert!(matches!(refusal(401, "{}"), Failure::Auth(_)));
        assert!(matches!(refusal(529, "x"), Failure::Temporary(_)));
        assert!(matches!(refusal(400, r#"{"error":{"message":"bad"}}"#), Failure::Invalid(m) if m.contains("bad")));
    }
}
