//! Claude Code。引数と出力の形は 2.1.358 で確かめた。

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{Access, Activity, Content, Launch, Narrator, Outcome, Reader, Said, Touch, Usage};
use crate::config;
use crate::error::Result;
use crate::events::Kind;
use crate::state;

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

pub fn arguments(launch: &Launch, access: Access) -> Vec<String> {
    let tools = if access == Access::Edit { "Read,Glob,Grep,Bash,Edit,Write" } else { "Read,Glob,Grep,Bash" };
    let mut list = vec!["-p", "--output-format", "stream-json", "--verbose", "--strict-mcp-config", "--permission-mode", "auto"];
    list.extend(["--model", launch.model, "--session-id", launch.session, "--tools", tools]);
    list.extend(["--allowedTools", "Bash(mflw *)", "Bash(mgtd *)"]);
    // commit、push、PR の作成は slot の対話が行う
    list.extend(["--disallowedTools", "mcp__*", "Bash(gh pr merge *)", "Bash(git push *)", "Bash(git commit *)"]);
    list.into_iter().map(str::to_string).collect()
}

/// 許可の確認は、利用者の設定のとおりに人へ出る。
pub fn talk_arguments(launch: &Launch, skills: Option<&Path>) -> Vec<OsString> {
    let mut list: Vec<OsString> = ["--session-id", launch.session, "--model", launch.model, "--strict-mcp-config"].map(Into::into).into();
    // プラグインのフォルダとして渡す。製品は、その中の skills/ を読む
    if let Some(folder) = skills.and_then(Path::parent) {
        list.extend(["--plugin-dir".into(), folder.into()]);
    }
    list.extend(["--disallowedTools", "mcp__*", "Bash(gh pr merge *)"].map(Into::into));
    list
}

/// `projects/<場所>/<会話の ID>.jsonl`。場所の名前の付け方には頼らず、ID で探す。
pub fn record(session: &str) -> Result<Option<PathBuf>> {
    Ok(find_record(&folder()?, session))
}

fn folder() -> Result<PathBuf> {
    state::env("CLAUDE_CONFIG_DIR").map_or_else(|| config::home().map(|home| home.join(".claude")), |dir| Ok(dir.into()))
}

/// `sessions/<pid>.json` の status。製品の内部の形式なので、読めなければ None。
pub fn activity(session: &str) -> Option<Activity> {
    let files = std::fs::read_dir(folder().ok()?.join("sessions")).ok()?.flatten().map(|file| file.path());
    files.filter(|file| file.extension().is_some_and(|e| e == "json")).find_map(|file| read_activity(&std::fs::read(file).ok()?, session))
}

fn read_activity(text: &[u8], session: &str) -> Option<Activity> {
    let value: Value = serde_json::from_slice(text).ok()?;
    match value["status"].as_str().filter(|_| value["sessionId"] == session)? {
        "busy" => Some(Activity::Busy),
        // waiting は許可の確認など。shell は、裏のコマンドだけが動いている
        "idle" | "waiting" | "shell" => Some(Activity::Idle),
        _ => None,
    }
}

fn find_record(root: &Path, session: &str) -> Option<PathBuf> {
    let folders = std::fs::read_dir(root.join("projects")).ok()?.flatten();
    folders.map(|folder| folder.path().join(format!("{session}.jsonl"))).find(|file| file.is_file())
}

/// 記録は長くなるので、後ろから読む。道具の結果が大きくて見つからなければ、もっと前から読む。
pub fn context(record: &Path) -> Option<u64> {
    const PARTS: [u64; 2] = [1 << 20, 1 << 25];
    let mut file = std::fs::File::open(record).ok()?;
    let length = file.metadata().ok()?.len();
    PARTS.into_iter().find_map(|part| {
        let mut bytes = Vec::new();
        file.seek(SeekFrom::Start(length.saturating_sub(part))).ok()?;
        file.read_to_end(&mut bytes).ok()?;
        last_context(&bytes)
    })
}

/// 途中で切れた行は読み飛ばす。
fn last_context(bytes: &[u8]) -> Option<u64> {
    bytes.rsplit(|b| *b == b'\n').find_map(|line| {
        let value: Value = serde_json::from_slice(line).ok()?;
        let size = usage(&value["message"]["usage"]).context();
        // 製品が自分で書いた発言(失敗の知らせなど)は 0 になっている
        (value["type"] == "assistant" && !is_aside(&value) && size > 0).then_some(size)
    })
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
        self.outcome.report = spoken(message).or(self.outcome.report.take());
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

/// 対話の会話記録。製品の内部の形式なので、知らない行は読み飛ばす。
#[derive(Default)]
pub struct Record {
    outcome: Outcome,
    /// message.id ごとのトークン。同じ発言が複数の行に分かれ、間に道具の結果が入ることもある
    usages: HashMap<String, Usage>,
}

/// サブエージェントの会話と、製品が差し込んだ行か。
fn is_aside(value: &Value) -> bool {
    ["isSidechain", "isMeta", "isCompactSummary"].iter().any(|mark| value[*mark] == true)
}

impl Reader for Record {
    fn line(&mut self, line: &[u8]) {
        let Ok(value) = serde_json::from_slice::<Value>(line) else { return };
        let message = &value["message"];
        if is_aside(&value) || value["type"] != "assistant" || !message["content"].is_array() {
            return;
        }
        self.outcome.finished = true;
        let now = usage(&message["usage"]);
        self.usages.insert(message["id"].as_str().unwrap_or_default().to_string(), now);
        self.outcome.peak_context = self.outcome.peak_context.max(now.context());
        self.outcome.report = spoken(message).or(self.outcome.report.take());
    }

    fn outcome(&self) -> Outcome {
        Outcome { usage: self.usages.values().fold(Usage::default(), |sum, now| add(sum, *now)), ..self.outcome.clone() }
    }
}

/// 発言の文章。
fn spoken(message: &Value) -> Option<String> {
    let blocks = message["content"].as_array().into_iter().flatten();
    let text: Vec<_> = blocks.filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect();
    (!text.is_empty()).then(|| text.join("\n"))
}

/// 会話の中身。道具の結果には名前が無いので、呼び出しの ID から引く。
#[derive(Default)]
pub struct Talk {
    tools: HashMap<String, String>,
    /// 人の発言がある会話(対話)か
    people: bool,
}

impl Talk {
    pub fn of_people() -> Talk {
        Talk { people: true, ..Talk::default() }
    }

    /// 人が打った文章。製品が user の行に書く印や出力は除く。
    fn typed(&self, value: &Value) -> Option<String> {
        const MADE: [&str; 7] = ["<command-", "<local-command-", "<bash-stdout", "<bash-stderr", "<task-notification", "<system-reminder", "[Request interrupted"];
        if !self.people || value["type"] != "user" {
            return None;
        }
        let message = &value["message"];
        let text = message["content"].as_str().map(str::to_string).or_else(|| spoken(message))?;
        (!MADE.iter().any(|mark| text.trim_start().starts_with(mark))).then_some(text)
    }
}

impl Narrator for Talk {
    fn line(&mut self, line: &[u8]) -> Vec<Said> {
        let Ok(value) = serde_json::from_slice::<Value>(line) else { return Vec::new() };
        // 製品のサブエージェントの中の会話は含めない
        if value["parent_tool_use_id"].is_string() || is_aside(&value) {
            return Vec::new();
        }
        let at = value["timestamp"].as_str().map(str::to_string);
        if let Some(text) = self.typed(&value) {
            return vec![Said { at, kind: Kind::User, tool: None, content: Content::Text(text) }];
        }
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
    fn a_sub_neither_commits_nor_pushes_nor_merges() {
        for access in [Access::Read, Access::Edit] {
            let list = arguments(&Launch { model: "opus", session: "u" }, access);
            let denied = &list[list.iter().position(|a| a == "--disallowedTools").unwrap()..];
            assert!(["Bash(gh pr merge *)", "Bash(git push *)", "Bash(git commit *)"].iter().all(|tool| denied.iter().any(|a| a == tool)), "{access:?}");
            assert_eq!(list.iter().any(|a| a.contains("Edit,Write")), access == Access::Edit);
        }
    }

    #[test]
    fn a_talk_starts_without_a_message_and_refuses_merges() {
        let list = talk_arguments(&Launch { model: "opus", session: "u" }, None);
        assert!(list.ends_with(&["Bash(gh pr merge *)".into()]) && !list.contains(&"--plugin-dir".into()), "{list:?}");
    }

    #[test]
    fn skills_are_given_to_talks_and_not_to_subs() {
        let launch = Launch { model: "opus", session: "u" };
        let list = talk_arguments(&launch, Some(Path::new("/c/meme-flow/skills")));
        assert!(list.windows(2).any(|pair| pair == ["--plugin-dir", "/c/meme-flow"]), "{list:?}");
        assert!(!arguments(&launch, Access::Read).contains(&"--plugin-dir".to_string()));
    }

    #[test]
    fn a_record_has_what_people_typed_but_not_what_the_product_wrote() {
        let text = include_str!("../testdata/claude/talk.jsonl");
        let mut talk = Talk::of_people();
        let said: Vec<_> = text.lines().flat_map(|line| talk.line(line.as_bytes())).collect();
        let kinds: Vec<_> = said.iter().map(|s| s.kind).collect();
        assert_eq!(kinds, [Kind::Assistant, Kind::User, Kind::ToolCall, Kind::Error, Kind::Assistant]);
        assert!(matches!(&said[1].content, Content::Text(text) if text == "ファイルを読んで"));

        let mut record = Record::default();
        text.lines().for_each(|line| record.line(line.as_bytes()));
        let outcome = record.outcome();
        // 分かれた発言は1回だけ数え、サブエージェントの分は足さない
        assert_eq!(outcome.usage, Usage { input: 6, cache_write: 120, cache_read: 1500, output: 60 });
        assert_eq!((outcome.report.as_deref(), outcome.peak_context, outcome.finished), (Some("読めませんでした"), 602, true));
        assert!(!Record::default().outcome().finished);
    }

    #[test]
    fn the_size_of_a_talk_is_that_of_its_last_message() {
        let text = include_str!("../testdata/claude/talk.jsonl");
        // 途中から読んでも、サブエージェントの行は数えない
        let cut = text.find("isSidechain").unwrap();
        assert_eq!([last_context(text.as_bytes()), last_context(&text.as_bytes()[cut..])], [Some(512), Some(512)]);
        let aside = text.lines().filter(|line| !line.contains("\"m3\"") && !line.contains("\"m2\"")).collect::<Vec<_>>().join("\n");
        assert_eq!([last_context(aside.as_bytes()), last_context(b"{broken\n")], [Some(602), None]);
    }

    #[test]
    fn what_a_talk_is_doing_is_read_only_when_it_is_known() {
        let text = include_str!("../testdata/claude/session.json");
        let read = |status: &str, session| read_activity(text.replace("busy", status).as_bytes(), session);
        assert_eq!([read("busy", "u"), read("idle", "u"), read("waiting", "u")], [Some(Activity::Busy), Some(Activity::Idle), Some(Activity::Idle)]);
        assert_eq!([read("new", "u"), read("busy", "other"), read_activity(b"{broken", "u")], [None, None, None]);
    }

    #[test]
    fn a_record_is_found_by_its_id_in_any_folder() {
        let root = tempfile::tempdir().unwrap();
        let folder = root.path().join("projects/-work-app");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("u.jsonl"), "").unwrap();
        assert_eq!(find_record(root.path(), "u"), Some(folder.join("u.jsonl")));
        assert_eq!(find_record(root.path(), "x"), None);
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
