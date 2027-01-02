//! Claude Code。引数と出力の形は 2.1.358 で確かめた。

use std::collections::HashMap;

use serde_json::Value;

use super::{Access, Content, Launch, Narrator, Outcome, Reader, Said, Touch, Usage};
use crate::events::Kind;

pub const PROGRAM: &str = "claude";

/// `CLAUDE` で始まる環境変数のうち、利用者が選んだ設定。ほかは、親の Claude Code が子に付けた印なので渡さない。
/// `*` で終わるものは、その前までが同じ名前のすべて。
const SETTINGS: &[&str] = &[
    "CLAUDE_CONFIG_DIR",
    "CLAUDE_CODE_OAUTH_*",
    "CLAUDE_CODE_CLIENT_*",
    "CLAUDE_CODE_CERT_STORE",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "CLAUDE_CODE_USE_MANTLE",
    "CLAUDE_CODE_USE_ANTHROPIC_AWS",
    "CLAUDE_CODE_SKIP_*",
    "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC",
];

pub fn is_mark(name: &str) -> bool {
    let chosen = |s: &&str| s.strip_suffix('*').map_or(*s == name, |head| name.starts_with(head));
    name.starts_with("CLAUDE") && !SETTINGS.iter().any(chosen)
}

pub fn arguments(launch: &Launch) -> Vec<String> {
    let tools = if launch.access == Access::Edit { "Read,Glob,Grep,Bash,Edit,Write" } else { "Read,Glob,Grep,Bash" };
    let mut list = vec!["-p", "--output-format", "stream-json", "--verbose", "--strict-mcp-config", "--permission-mode", "auto"];
    list.extend(["--model", launch.model, "--session-id", launch.session, "--tools", tools]);
    list.extend(["--allowedTools", "Bash(mflw *)", "Bash(mgtd *)"]);
    list.extend(["--disallowedTools", "mcp__*", "Bash(gh pr merge *)"]);
    // commit、push、PR の作成は parent が行う
    list.extend((launch.access != Access::Parent).then_some("Bash(git push *)"));
    list.into_iter().map(str::to_string).collect()
}

pub fn touch(tool: &str, input: &str) -> Option<Touch> {
    let input: Value = serde_json::from_str(input).ok()?;
    match tool {
        "Bash" => Some(Touch::Command(input["command"].as_str()?.to_string())),
        "Read" | "Edit" | "Write" => Some(Touch::File(input["file_path"].as_str()?.to_string())),
        _ => None,
    }
}

#[derive(Default)]
pub struct Stream {
    outcome: Outcome,
    /// result の行にあった合計
    total: Option<Usage>,
    /// 前に読んだ発言の message.id と、そのトークン。同じ発言は、複数の行に分かれて続けて届く
    last: Option<(String, Usage)>,
    /// 終わった発言のトークンの合計。result が来ないときに使う
    sum: Usage,
}

fn usage(value: &Value) -> Usage {
    let count = |name: &str| value[name].as_u64().unwrap_or(0);
    Usage {
        input: count("input_tokens"),
        cache_write: count("cache_creation_input_tokens"),
        cache_read: count("cache_read_input_tokens"),
        output: count("output_tokens"),
    }
}

fn add(a: Usage, b: Usage) -> Usage {
    Usage {
        input: a.input + b.input,
        cache_write: a.cache_write + b.cache_write,
        cache_read: a.cache_read + b.cache_read,
        output: a.output + b.output,
    }
}

impl Reader for Stream {
    fn line(&mut self, line: &[u8]) {
        let Ok(value) = serde_json::from_slice::<Value>(line) else { return };
        match value["type"].as_str() {
            Some("assistant") => self.assistant(&value["message"]),
            Some("result") => self.result(&value),
            _ => {}
        }
    }

    fn outcome(&self) -> Outcome {
        let counted = self.last.as_ref().map_or(self.sum, |(_, last)| add(self.sum, *last));
        Outcome { usage: self.total.unwrap_or(counted), ..self.outcome.clone() }
    }
}

impl Stream {
    fn assistant(&mut self, message: &Value) {
        let now = usage(&message["usage"]);
        let id = message["id"].as_str().unwrap_or_default();
        if let Some((_, done)) = self.last.take_if(|(last, _)| last != id) {
            self.sum = add(self.sum, done);
        }
        self.last = Some((id.to_string(), now));
        self.outcome.peak_context = self.outcome.peak_context.max(now.context());
        let blocks = message["content"].as_array().into_iter().flatten();
        let text: Vec<_> = blocks.filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect();
        if !text.is_empty() {
            self.outcome.report = Some(text.join("\n"));
        }
    }

    fn result(&mut self, value: &Value) {
        self.outcome.finished = true;
        self.total = Some(usage(&value["usage"]));
        let text = value["result"].as_str().filter(|t| !t.is_empty());
        if let Some(text) = text {
            self.outcome.report = Some(text.to_string());
        }
        self.outcome.error = (value["is_error"] == true).then(|| {
            let listed: Vec<_> = value["errors"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            match (listed.is_empty(), text) {
                (false, _) => listed.join("; "),
                (true, Some(text)) => text.to_string(),
                (true, None) => value["subtype"].as_str().unwrap_or("unknown error").to_string(),
            }
        });
    }
}

/// 会話の中身。道具の結果には名前が無いので、呼び出しの ID から引く。
#[derive(Default)]
pub struct Talk {
    tools: HashMap<String, String>,
}

impl Narrator for Talk {
    fn line(&mut self, line: &[u8]) -> Vec<Said> {
        let Ok(value) = serde_json::from_slice::<Value>(line) else { return Vec::new() };
        // 製品のサブエージェントの中の会話は含めない
        if value["parent_tool_use_id"].is_string() {
            return Vec::new();
        }
        let at = value["timestamp"].as_str().map(str::to_string);
        let blocks = value["message"]["content"].as_array().into_iter().flatten();
        let said = |block: &Value| {
            let (kind, tool, content) = match (value["type"].as_str()?, block["type"].as_str()?) {
                ("assistant", "text") => (Kind::Assistant, None, Content::Text(block["text"].as_str()?.to_string())),
                ("assistant", "tool_use") => {
                    let name = block["name"].as_str()?.to_string();
                    self.tools.insert(block["id"].as_str()?.to_string(), name.clone());
                    (Kind::ToolCall, Some(name), Content::Input(block["input"].clone()))
                }
                // 1回だけ動かすセッションに人の発言は無い。user の行の文章は、製品が差し込んだもの
                ("user", "tool_result") => {
                    let kind = if block["is_error"] == true { Kind::Error } else { Kind::ToolResult };
                    let tool = block["tool_use_id"].as_str().and_then(|id| self.tools.get(id)).cloned();
                    (kind, tool, Content::Text(plain(&block["content"])))
                }
                _ => return None,
            };
            Some(Said { at: at.clone(), kind, tool, content })
        };
        blocks.filter_map(said).collect()
    }
}

/// 道具の結果の文章。画像など、文章でないものは種類だけを残す。
fn plain(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => {
            let part = |p: &Value| p["text"].as_str().map_or_else(|| format!("[{}]", p["type"].as_str().unwrap_or("?")), str::to_string);
            parts.iter().map(part).collect::<Vec<_>>().join("\n")
        }
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Outcome {
        let mut stream = Stream::default();
        text.lines().for_each(|line| stream.line(line.as_bytes()));
        stream.outcome()
    }

    const READ: &str = include_str!("../testdata/claude/read.jsonl");

    #[test]
    fn the_result_line_gives_the_report_and_the_total() {
        let outcome = read(READ);
        assert!(outcome.finished && outcome.error.is_none());
        assert!(outcome.report.unwrap().starts_with("## 結論\n"));
        assert_eq!(outcome.usage, Usage { input: 6, cache_write: 5253, cache_read: 22577, output: 984 });
        assert_eq!(outcome.peak_context, 2 + 657 + 9224);
    }

    #[test]
    fn without_a_result_each_message_is_counted_once() {
        // 最後の発言は、同じ message.id で2行に分かれている
        let cut = READ.lines().filter(|l| !l.contains(r#""type": "result""#)).collect::<Vec<_>>().join("\n") + "\n{broken";
        let outcome = read(&cut);
        assert!(!outcome.finished && outcome.report.is_some());
        assert_eq!(outcome.usage, Usage { input: 6, cache_write: 5253, cache_read: 22577, output: 40 });
    }

    #[test]
    fn a_failure_is_known_by_is_error_and_not_by_subtype() {
        let outcome = read(include_str!("../testdata/claude/failed.jsonl"));
        assert!(outcome.finished && outcome.error.unwrap().contains("issue with the selected model"));
    }

    #[test]
    fn the_talk_has_calls_results_and_replies_but_no_thoughts() {
        let mut talk = Talk::default();
        let said: Vec<_> = READ.lines().flat_map(|line| talk.line(line.as_bytes())).collect();
        let kinds: Vec<_> = said.iter().map(|s| (s.kind, s.tool.as_deref())).collect();
        let (call, result) = ((Kind::ToolCall, Some("Bash")), (Kind::ToolResult, Some("Bash")));
        assert_eq!(kinds, [call, result, call, result, (Kind::Assistant, None)]);
        assert!(said.iter().all(|s| s.at.as_ref().is_some_and(|at| at.ends_with('Z'))));
    }

    #[test]
    fn a_failed_tool_and_text_that_nobody_said_are_told_apart() {
        let mut talk = Talk::default();
        let text = include_str!("../testdata/claude/stopped.jsonl");
        let kinds: Vec<_> = text.lines().flat_map(|line| talk.line(line.as_bytes())).map(|s| s.kind).collect();
        assert_eq!(kinds, [Kind::ToolCall, Kind::Error]);
        let inserted = br#"{"type":"user","message":{"content":[{"type":"text","text":"x"}]}}"#;
        assert!(talk.line(inserted).is_empty() && talk.line(b"{broken").is_empty());
        let parts = serde_json::json!([{"type": "text", "text": "a"}, {"type": "image"}]);
        assert_eq!(plain(&parts), "a\n[image]");
    }

    #[test]
    fn nobody_merges_and_only_a_parent_pushes() {
        for access in [Access::Read, Access::Edit, Access::Parent] {
            let list = arguments(&Launch { model: "opus", session: "u", access });
            let denied = &list[list.iter().position(|a| a == "--disallowedTools").unwrap()..];
            assert!(denied.iter().any(|a| a == "Bash(gh pr merge *)"), "{access:?}");
            assert_eq!(denied.iter().any(|a| a == "Bash(git push *)"), access != Access::Parent);
            assert_eq!(list.iter().any(|a| a.contains("Edit,Write")), access == Access::Edit);
        }
    }

    #[test]
    fn files_and_commands_are_found_in_the_input_of_tools() {
        assert_eq!(touch("Bash", r#"{"command":"ls","description":"x"}"#), Some(Touch::Command("ls".into())));
        assert_eq!(touch("Read", r#"{"file_path":"/a"}"#), Some(Touch::File("/a".into())));
        assert_eq!([touch("Grep", r#"{"pattern":"a"}"#), touch("Bash", "{broken")], [None, None]);
    }

    #[test]
    fn marks_of_the_calling_conversation_are_told_from_settings() {
        let marks = ["CLAUDECODE", "CLAUDE_CODE_SESSION_ID", "CLAUDE_CODE_CHILD_SESSION", "CLAUDE_PID", "CLAUDE_CODE_USE_CCR_V2"];
        assert!(marks.iter().all(|name| is_mark(name)));
        let settings = ["CLAUDE_CONFIG_DIR", "CLAUDE_CODE_OAUTH_TOKEN", "CLAUDE_CODE_USE_BEDROCK", "ANTHROPIC_BASE_URL", "PATH"];
        assert!(!settings.iter().any(|name| is_mark(name)));
    }
}
