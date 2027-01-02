//! Claude Code。引数と出力の形は 2.1.358 で確かめた。

use std::process::Command;

use serde_json::Value;

use super::{Launch, Outcome, Reader, Usage};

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

fn is_mark(name: &str) -> bool {
    let chosen = |s: &&str| s.strip_suffix('*').map_or(*s == name, |head| name.starts_with(head));
    name.starts_with("CLAUDE") && !SETTINGS.iter().any(chosen)
}

pub fn command(launch: &Launch) -> Command {
    let mut command = Command::new(PROGRAM);
    command.args(["-p", "--output-format", "stream-json", "--verbose", "--strict-mcp-config", "--permission-mode", "auto"]);
    command.args(["--model", launch.model, "--session-id", launch.session]);
    command.args(["--tools", if launch.edit { "Read,Glob,Grep,Bash,Edit,Write" } else { "Read,Glob,Grep,Bash" }]);
    command.args(["--allowedTools", "Bash(mflw *)", "Bash(mgtd *)"]);
    command.args(["--disallowedTools", "mcp__*", "Bash(gh pr merge *)", "Bash(git push *)"]);
    for (name, _) in std::env::vars_os() {
        if name.to_str().is_some_and(is_mark) {
            command.env_remove(name);
        }
    }
    command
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

#[cfg(test)]
mod tests {
    use super::*;

    fn read(lines: &[&str]) -> Outcome {
        let mut stream = Stream::default();
        lines.iter().for_each(|line| stream.line(line.as_bytes()));
        stream.outcome()
    }

    const FIRST: &str = r#"{"type":"assistant","message":{"id":"m1","content":[{"type":"text","text":"調べる"}],"usage":{"input_tokens":2,"cache_creation_input_tokens":100,"cache_read_input_tokens":0,"output_tokens":5}}}"#;
    const FIRST_MORE: &str = r#"{"type":"assistant","message":{"id":"m1","content":[{"type":"tool_use","name":"Bash","input":{}}],"usage":{"input_tokens":2,"cache_creation_input_tokens":100,"cache_read_input_tokens":0,"output_tokens":5}}}"#;
    const SECOND: &str = r#"{"type":"assistant","message":{"id":"m2","content":[],"usage":{"input_tokens":2,"cache_creation_input_tokens":10,"cache_read_input_tokens":100,"output_tokens":7}}}"#;

    #[test]
    fn a_message_split_over_lines_is_counted_once() {
        let outcome = read(&[FIRST, FIRST_MORE, "broken", r#"{"type":"new"}"#, SECOND]);
        assert!(!outcome.finished);
        assert_eq!(outcome.usage, Usage { input: 4, cache_write: 110, cache_read: 100, output: 12 });
        assert_eq!(outcome.peak_context, 112);
        assert_eq!(outcome.report.as_deref(), Some("調べる"));
    }

    #[test]
    fn the_result_line_decides() {
        let good = read(&[FIRST, r#"{"type":"result","is_error":false,"result":"終わり","usage":{"input_tokens":9,"output_tokens":1}}"#]);
        assert!(good.finished && good.error.is_none());
        assert_eq!((good.report.as_deref(), good.usage.input), (Some("終わり"), 9));
        let bad = read(&[FIRST, r#"{"type":"result","is_error":true,"subtype":"error_during_execution","errors":["a","b"]}"#]);
        assert_eq!((bad.error.as_deref(), bad.report.as_deref()), (Some("a; b"), Some("調べる")));
    }

    #[test]
    fn marks_of_the_calling_conversation_are_dropped() {
        for mark in ["CLAUDECODE", "CLAUDE_CODE_SESSION_ID", "CLAUDE_CODE_CHILD_SESSION", "CLAUDE_PID", "CLAUDE_EFFORT", "CLAUDE_CODE_USE_CCR_V2"] {
            assert!(is_mark(mark), "{mark}");
        }
        for setting in ["CLAUDE_CONFIG_DIR", "CLAUDE_CODE_OAUTH_TOKEN", "CLAUDE_CODE_USE_BEDROCK", "ANTHROPIC_BASE_URL", "PATH"] {
            assert!(!is_mark(setting), "{setting}");
        }
    }
}
