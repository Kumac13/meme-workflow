//! 外部の製品(Claude Code と Codex)の、起動の引数と出力の読み方。対応の確認に、モデルは動かさない。

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::process;

/// Task の担当が使ってよい、ただ1つの MCP サーバーと、そのツール。
const GTD: &str = "meme-gtd";
pub const GTD_TOOLS: [&str; 15] = [
    // Task の照合、next、PR リンク、done と、それぞれの再読
    "get_task",
    "list_task_comments",
    "update_task",
    "list_url_links",
    "create_url_link",
    "close_task",
    // 本人が明示的に頼んだときの、新しい Task の作成
    "list_tasks",
    "keyword_search",
    "list_templates",
    "get_template",
    "list_labels",
    "create_task",
    "assign_label_to_issue",
    "create_link",
    "list_issue_links",
];

/// 製品が返したもの。終わりの記録(result.json)にも、この形で残す。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub conversation: Option<String>,
    pub text: Option<String>,
    pub error: Option<String>,
    /// 製品が、終わりまで出力した
    pub complete: bool,
}

impl Response {
    fn identify(&mut self, value: &Value) -> Result<(), ()> {
        match value.as_str() {
            None if value.is_null() => return Ok(()),
            Some("") => return Ok(()),
            Some(id) if !id.starts_with('-') && id.chars().count() <= 200 && self.conversation.as_deref().is_none_or(|c| c == id) => {
                self.conversation = Some(id.into());
            }
            _ => return Err(()),
        }
        Ok(())
    }
}

/// MCP の接続に使う引数と環境変数。秘密を含みうる値は、引数に出さない。
#[derive(Debug, Default, PartialEq)]
pub struct Connection {
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    /// 登録が名前で参照している環境変数。値は、利用者の環境から渡す
    pub wanted: Vec<String>,
}

pub struct Provider {
    pub name: &'static str,
    /// モデルの指定が無いときに使うモデル。CLI の既定に任せると、fable や astra で動くことがある
    pub default_model: &'static str,
    /// meme-flow report / ask を実行できる mode。ほかは最終応答で返す
    pub reports: &'static [&'static str],
    help: &'static [&'static str],
    resume: &'static str,
    required: &'static [(&'static str, &'static [&'static str])],
    pub command: fn(mode: &str, model: &str, resume: Option<&str>, connection: &[String]) -> Vec<String>,
    consume: fn(&mut Response, &Value) -> Result<(), ()>,
    task_server: fn(cwd: &Path) -> Option<Value>,
    connect: fn(server: &Value, folder: &Path) -> io::Result<Connection>,
}

/// この環境の製品が対応すること。
#[derive(Debug, Clone, Serialize)]
pub struct Probe {
    pub path: Option<PathBuf>,
    pub version: String,
    pub modes: Vec<&'static str>,
    pub resume: bool,
}

const CLAUDE_COMMON: [&str; 9] =
    ["--print", "--output-format", "stream-json", "--verbose", "--permission-mode", "--model", "--tools", "--strict-mcp-config", "--disallowedTools"];
const CODEX_COMMON: [&str; 4] = ["--json", "--model", "--sandbox", "--config"];

pub static CLAUDE: Provider = Provider {
    name: "claude",
    default_model: "opus",
    reports: &["inspect", "edit", "task"],
    help: &["--help"],
    resume: "--resume",
    required: &[
        ("read-only", &["--restricted", "dontAsk"]),
        ("inspect", &["\"auto\"", "--allowedTools"]),
        ("edit", &["\"auto\"", "--allowedTools"]),
        ("task", &["--restricted", "dontAsk", "--allowedTools", "--mcp-config"]),
    ],
    command: claude_command,
    consume: claude_consume,
    task_server: claude_task_server,
    connect: claude_connect,
};

// sandbox が作業ディレクトリの外(状態の DB)への書き込みを止めるので、結果は最終応答で返す。
// inspect(コマンドは動かし、ファイルは変えない)に当たる sandbox は無いので対応しない
pub static CODEX: Provider = Provider {
    name: "codex",
    default_model: "gpt-6.2-sol",
    reports: &[],
    help: &["exec", "--help"],
    resume: "resume",
    required: &[
        ("read-only", &["read-only", "--ignore-user-config", "--ignore-rules"]),
        ("edit", &["workspace-write"]),
        ("task", &["--enable", "--disable", "--ignore-user-config", "--ignore-rules"]),
    ],
    command: codex_command,
    consume: codex_consume,
    task_server: codex_task_server,
    connect: codex_connect,
};

pub fn find(name: &str) -> Option<&'static Provider> {
    [&CLAUDE, &CODEX].into_iter().find(|p| p.name == name)
}

impl Provider {
    pub fn modes(&self) -> Vec<&'static str> {
        self.required.iter().map(|(mode, _)| *mode).collect()
    }

    /// --help に出る引数から、対応する mode を調べる。
    pub fn probe(&self) -> Probe {
        self.probe_with(|path, args| process::output(path, args, None))
    }

    pub(super) fn probe_with(&self, output: impl Fn(&Path, &[&str]) -> String) -> Probe {
        let path = process::which(self.name);
        let run = |args: &[&str]| path.as_deref().map(|p| output(p, args)).unwrap_or_default();
        let (modes, resume) = self.supported(&run(self.help));
        let version = run(&["--version"]).lines().next().unwrap_or_default().chars().take(128).collect();
        Probe { version, modes, resume, path }
    }

    pub fn supported(&self, help: &str) -> (Vec<&'static str>, bool) {
        let common: &[&str] = if self.name == "codex" { &CODEX_COMMON } else { &CLAUDE_COMMON };
        let has = |flags: &[&str]| flags.iter().all(|f| help.contains(f));
        let modes = self.required.iter().filter(|(_, flags)| has(common) && has(flags)).map(|(mode, _)| *mode).collect();
        (modes, help.replace(',', " ").split_whitespace().any(|w| w == self.resume))
    }

    /// Task の担当が使う meme-gtd が、利用者の設定に登録されていて、そのまま渡せるか。渡せなければ、その理由。
    pub fn check_task_server(&self, cwd: &Path) -> Result<(), String> {
        let server = (self.task_server)(cwd).ok_or_else(|| format!("Task workers need the meme-gtd MCP server registered in {}", self.name))?;
        if self.name == "codex" { check_url(&server).map_err(String::from) } else { Ok(()) }
    }

    /// folder には、担当が終わったら消すファイルを置く。
    pub fn connection(&self, mode: &str, cwd: &Path, folder: &Path) -> io::Result<Connection> {
        if mode != "task" {
            return Ok(Connection::default());
        }
        let server = (self.task_server)(cwd).ok_or_else(|| io::Error::other("meme-gtd is not configured"))?;
        (self.connect)(&server, folder)
    }

    /// 出力の1行を読む。読めない行があれば、その試行は失敗になる。
    pub fn read_line(&self, response: &mut Response, line: &[u8]) {
        let read = serde_json::from_slice::<Value>(line).map_err(drop).and_then(|event| (self.consume)(response, &event));
        if read.is_err() {
            response.error = Some("invalid_output".into());
        }
    }
}

/// 製品のエラーを、次にすることを決められる種類に分ける。原文は、依頼や資格を含みうるので残さない。
pub fn failure(message: &str) -> &'static str {
    let message = message.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| message.contains(w));
    if has(&["auth", "401", "api key", "login", "log in", "sign in"]) {
        "authentication"
    } else if has(&["limit", "quota", "429", "credit"]) {
        "limit"
    } else if has(&["resume", "no conversation", "session not found"]) {
        "resume_failed"
    } else {
        "provider_error"
    }
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| a.to_string()).collect()
}

// ---------- Claude Code ----------

fn claude_command(mode: &str, model: &str, resume: Option<&str>, connection: &[String]) -> Vec<String> {
    const REPORTING: [&str; 2] = ["Bash(meme-flow report *)", "Bash(meme-flow ask *)"];
    let mut args = strings(&["claude", "--print", "--verbose", "--output-format", "stream-json", "--strict-mcp-config"]);
    args.extend_from_slice(connection);
    if mode == "task" {
        // dontAsk は、--allowedTools に無いものをすべて拒否する
        args.extend(strings(&["--restricted", "--tools", "Read,Glob,Grep,Bash", "--permission-mode", "dontAsk", "--disallowedTools"]));
        args.push(format!("mcp__{GTD}__delete_*"));
        args.push("--allowedTools".into());
        args.extend(GTD_TOOLS.iter().map(|tool| format!("mcp__{GTD}__{tool}")));
        args.extend(strings(&["Bash(gh pr view *)"]));
        args.extend(strings(&REPORTING));
    } else {
        // merge は、本人の許可を得た親だけが行う。シミュレータは、後で消す仕組みが無いので作らせない
        args.extend(strings(&["--disallowedTools", "mcp__*", "Bash(gh pr merge *)", "Bash(xcrun simctl create *)", "Bash(xcrun simctl clone *)"]));
        let tools = match mode {
            "edit" => "Read,Glob,Grep,Edit,Write,Bash",
            "inspect" => "Read,Glob,Grep,Bash",
            _ => "Read,Glob,Grep",
        };
        if matches!(mode, "inspect" | "edit") {
            // acceptEdits は --print ではテストの実行も report も拒否する。auto は1つずつ判定して通す
            // inspect では、別途 worker::inspect が OS で checkout の書き込みを拒む。
            args.extend(strings(&["--tools", tools, "--permission-mode", "auto", "--allowedTools"]));
            args.extend(strings(&REPORTING));
        } else {
            args.extend(strings(&["--restricted", "--tools", tools, "--permission-mode", "dontAsk"]));
        }
    }
    args.extend(strings(&["--model", model]));
    if let Some(conversation) = resume {
        args.extend(strings(&["--resume", conversation]));
    }
    args
}

fn claude_consume(response: &mut Response, event: &Value) -> Result<(), ()> {
    let event = event.as_object().ok_or(())?;
    if event.get("parent_tool_use_id").is_some_and(|v| !v.is_null()) {
        return Ok(());
    }
    let kind = event.get("type").and_then(Value::as_str).ok_or(())?;
    let text = || Value::Object(event.clone()).to_string();
    if matches!(kind, "result" | "system") {
        response.identify(event.get("session_id").unwrap_or(&Value::Null))?;
    }
    if kind == "result" {
        response.complete = true;
        let failed = event.get("is_error").and_then(Value::as_bool).unwrap_or(false);
        if failed || event.get("subtype").is_some_and(|s| s != "success") {
            response.error = Some(failure(&text()).into());
        } else {
            response.text = event.get("result").and_then(Value::as_str).map(String::from);
        }
    } else if kind == "error" {
        response.error = Some(failure(&text()).into());
    }
    Ok(())
}

/// 利用者が Claude Code に登録した meme-gtd の接続。リポジトリの .mcp.json は使わない。
fn claude_task_server(cwd: &Path) -> Option<Value> {
    let folder = std::env::var("CLAUDE_CONFIG_DIR").ok().filter(|d| !d.is_empty()).unwrap_or_else(|| "~".into());
    let text = std::fs::read_to_string(crate::config::expand(&folder).join(".claude.json")).ok()?;
    registered(&serde_json::from_str(&text).ok()?, cwd)
}

fn registered(settings: &Value, cwd: &Path) -> Option<Value> {
    let projects = cwd.ancestors().map(|p| &settings["projects"][p.to_string_lossy().as_ref()]);
    projects.chain([settings]).map(|scope| &scope["mcpServers"][GTD]).find(|s| s.is_object()).cloned()
}

fn claude_connect(server: &Value, folder: &Path) -> io::Result<Connection> {
    let path = folder.join("mcp.json");
    let servers = json!({"mcpServers": {GTD: server}});
    io::Write::write_all(&mut process::private(&path)?, servers.to_string().as_bytes())?;
    let mut wanted = vec![];
    references(server, &mut wanted);
    Ok(Connection { args: vec!["--mcp-config".into(), path.to_string_lossy().into()], env: BTreeMap::new(), wanted })
}

/// 登録の中の `${NAME}` と `${NAME:-既定}`。Claude Code が、自分の環境変数から埋める。
fn references(value: &Value, found: &mut Vec<String>) {
    match value {
        Value::String(text) => found.extend(text.split("${").skip(1).filter_map(|rest| Some(rest.split_once('}')?.0.split(":-").next()?.to_string()))),
        Value::Array(all) => all.iter().for_each(|v| references(v, found)),
        Value::Object(all) => all.values().for_each(|v| references(v, found)),
        _ => {}
    }
}

// ---------- Codex ----------

/// ChatGPT の連携(apps)と plugins も MCP のツールを足すので、Task の担当でだけ止める。
const NO_PLUGINS: [&str; 4] = ["--disable", "apps", "--disable", "plugins"];
/// Task の担当は、ファイルを読むだけで、通信は PR の照会先だけ。proxy が無いと domains は効かず、手元の meme-gtd の API を直接呼べてしまう。
const TASK_ACCESS: [&str; 10] = [
    "--enable",
    "network_proxy",
    "--config",
    "default_permissions=\"meme-flow-task\"",
    "--config",
    "permissions.meme-flow-task.extends=\":read-only\"",
    "--config",
    "permissions.meme-flow-task.network.enabled=true",
    "--config",
    "permissions.meme-flow-task.network.domains={\"api.github.com\"=\"allow\"}",
];

/// --sandbox などの exec の引数は、resume より前に置く。
fn codex_command(mode: &str, model: &str, resume: Option<&str>, connection: &[String]) -> Vec<String> {
    let mut args = strings(&["codex", "exec", "--json", "--config", "approval_policy=\"never\""]);
    match mode {
        "task" => {
            args.extend(strings(&NO_PLUGINS));
            args.extend_from_slice(connection);
            args.extend(strings(&["--ignore-user-config", "--ignore-rules"]));
            args.extend(strings(&TASK_ACCESS));
        }
        "edit" => args.extend(strings(&["--sandbox", "workspace-write"])),
        _ => args.extend(strings(&["--sandbox", "read-only", "--ignore-user-config", "--ignore-rules"])),
    }
    args.extend(strings(&["--model", model]));
    if let Some(conversation) = resume {
        args.extend(strings(&["resume", conversation]));
    }
    args.push("-".into());
    args
}

fn codex_consume(response: &mut Response, event: &Value) -> Result<(), ()> {
    match event["type"].as_str().ok_or(())? {
        "thread.started" => response.identify(event.get("thread_id").ok_or(())?)?,
        "item.completed" => {
            let item = event.get("item").ok_or(())?;
            if item["type"].as_str().ok_or(())? == "agent_message" {
                response.text = Some(item["text"].as_str().ok_or(())?.into());
            }
        }
        "turn.completed" => response.complete = true,
        "turn.failed" | "error" => response.error = Some(failure(&event.to_string()).into()),
        _ => {}
    }
    Ok(())
}

fn codex_task_server(cwd: &Path) -> Option<Value> {
    let args = [&NO_PLUGINS[..], &["mcp", "get", GTD, "--json"]].concat();
    let server: Value = serde_json::from_str(&process::output(&process::which("codex")?, &args, Some(cwd))).ok()?;
    let transport = &server["transport"];
    let usable = server["enabled"].as_bool().unwrap_or(true) && ["command", "url"].iter().any(|k| transport[k].as_str().is_some_and(|v| !v.is_empty()));
    usable.then(|| transport.clone())
}

/// Codex には、接続の設定を引数でしか渡せない。資格を含みうる形の URL は、ほかの利用者のプロセスからも見えるので渡さない。
fn check_url(server: &Value) -> Result<(), &'static str> {
    let url = server["url"].as_str().unwrap_or_default();
    let host = url.split_once("://").map_or(url, |(_, rest)| rest).split('/').next().unwrap_or_default();
    if host.contains('@') || url.contains(['?', '#']) {
        return Err("The URL of the meme-gtd MCP server in codex may carry a credential (user info or a query), and it would show in the process list. Use bearer_token_env_var or env_http_headers instead");
    }
    Ok(())
}

fn codex_connect(server: &Value, folder: &Path) -> io::Result<Connection> {
    check_url(server).map_err(io::Error::other)?;
    let object = |key: &str| server[key].as_object().cloned().unwrap_or_default();
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let filled = |key: &str| server[key].as_str().filter(|v| !v.is_empty());
    let mut env: BTreeMap<String, String> = object("env").iter().map(|(k, v)| (k.clone(), text(v))).collect();
    let mut wanted: Vec<String> = object("env_http_headers").values().map(text).collect();
    wanted.extend(filled("bearer_token_env_var").map(String::from));
    let mut values = Map::new();
    for key in ["cwd", "url", "bearer_token_env_var"] {
        if let Some(value) = filled(key) {
            values.insert(key.into(), json!(value));
        }
    }
    if let Some(command) = filled("command") {
        // コマンドの引数にも資格が入りうるので、利用者だけが読めるファイルに書いて、そのファイルを動かす
        let path = folder.join("mcp.sh");
        let words = [command].into_iter().chain(server["args"].as_array().into_iter().flatten().filter_map(Value::as_str)).map(super::text::quote);
        io::Write::write_all(&mut process::private(&path)?, format!("exec {}\n", words.collect::<Vec<_>>().join(" ")).as_bytes())?;
        values.insert("command".into(), json!("/bin/sh"));
        values.insert("args".into(), json!([path.to_string_lossy()]));
        // 名前だけか、{"name": 名前, …} の形
        let given = server["env_vars"].as_array().into_iter().flatten().filter_map(|v| v.as_str().or(v["name"].as_str())).map(String::from);
        wanted.extend(given);
        values.insert("env_vars".into(), json!(wanted.iter().chain(env.keys()).collect::<Vec<_>>()));
    }
    values.insert("enabled_tools".into(), json!(GTD_TOOLS));
    values.insert("default_tools_approval_mode".into(), json!("approve"));
    let mut headers = object("env_http_headers");
    for (i, (name, value)) in object("http_headers").iter().enumerate() {
        let variable = format!("MEME_FLOW_GTD_HEADER_{i}");
        env.insert(variable.clone(), text(value));
        headers.insert(name.clone(), json!(variable));
    }
    let mut args = vec![];
    for (key, value) in &values {
        args.extend(["--config".into(), format!("mcp_servers.{GTD}.{key}={value}")]);
    }
    for (name, variable) in &headers {
        args.extend(["--config".into(), format!("mcp_servers.{GTD}.env_http_headers.{name}={variable}")]);
    }
    Ok(Connection { args, env, wanted })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(provider: &Provider, lines: &[Value]) -> Response {
        let mut response = Response::default();
        lines.iter().for_each(|l| provider.read_line(&mut response, l.to_string().as_bytes()));
        response
    }

    fn after<'a>(args: &'a [String], flag: &str) -> &'a str {
        args.iter().position(|a| a == flag).map(|i| args[i + 1].as_str()).unwrap_or_default()
    }

    #[test]
    fn claude_gets_only_the_tools_of_its_mode() {
        for (mode, tools, permission) in [
            ("read-only", "Read,Glob,Grep", "dontAsk"),
            ("inspect", "Read,Glob,Grep,Bash", "auto"),
            ("edit", "Read,Glob,Grep,Edit,Write,Bash", "auto"),
            ("task", "Read,Glob,Grep,Bash", "dontAsk"),
        ] {
            let args = (CLAUDE.command)(mode, "opus", Some("conversation"), &[]);
            assert_eq!((after(&args, "--tools"), after(&args, "--permission-mode")), (tools, permission), "{mode}");
            assert_eq!((after(&args, "--model"), after(&args, "--resume")), ("opus", "conversation"));
            assert!(args.contains(&"--strict-mcp-config".into()));
            assert_eq!(args.contains(&"--restricted".into()), permission == "dontAsk");
            assert_eq!(args.contains(&"Bash(meme-flow report *)".into()), mode != "read-only");
            assert_eq!(args.contains(&"Bash(gh pr merge *)".into()), mode != "task"); // task では、許可したもの以外をすべて断る
            assert!(!args.iter().any(|a| a.contains("skip-permissions") || a.contains("bypass")));
        }
        assert!(!(CLAUDE.command)("edit", "opus", None, &[]).contains(&"--resume".into()));
    }

    #[test]
    fn codex_gets_the_sandbox_of_its_mode() {
        for (mode, sandbox) in [("read-only", "read-only"), ("edit", "workspace-write"), ("task", "")] {
            let args = (CODEX.command)(mode, "gpt", Some("thread"), &[]);
            assert_eq!(after(&args, "--sandbox"), sandbox);
            assert_eq!(args[args.len() - 3..], strings(&["resume", "thread", "-"]));
            assert!(args.contains(&"approval_policy=\"never\"".into()));
        }
        assert!(!CODEX.modes().contains(&"inspect"));
    }

    #[test]
    fn task_connection_keeps_secrets_out_of_arguments() {
        let server = json!({"command": "gtd", "args": ["--key", "secret 3", "${A:-x}"], "env": {"KEY": "secret-1", "B": "${B}"}, "env_vars": ["C"], "http_headers": {"X-Auth": "secret-2"}});
        let folder = tempfile::tempdir().unwrap();
        let codex = codex_connect(&server, folder.path()).unwrap();
        assert!(!codex.args.join(" ").contains("secret"));
        assert!(codex.args.contains(&"mcp_servers.meme-gtd.env_vars=[\"C\",\"B\",\"KEY\"]".into()), "{:?}", codex.args);
        assert_eq!((codex.env["KEY"].as_str(), codex.env["MEME_FLOW_GTD_HEADER_0"].as_str(), &codex.wanted), ("secret-1", "secret-2", &strings(&["C"])));
        // 引数は、利用者だけが読めるファイルに入る
        let script = folder.path().join("mcp.sh");
        assert!(codex.args.contains(&format!("mcp_servers.meme-gtd.args={}", json!([script]))) && codex.args.contains(&"mcp_servers.meme-gtd.command=\"/bin/sh\"".into()));
        assert_eq!(std::fs::read_to_string(&script).unwrap(), "exec gtd --key 'secret 3' '${A:-x}'\n");
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&script).unwrap().permissions()) & 0o777, 0o600);
        for (url, fine) in [("http://127.0.0.1:1/mcp", true), ("https://u:secret@host/mcp", false), ("https://host/mcp?key=secret", false)] {
            assert_eq!(codex_connect(&json!({"url": url}), folder.path()).is_ok(), fine, "{url}");
        }

        let claude = claude_connect(&server, folder.path()).unwrap();
        assert!(!claude.args.join(" ").contains("secret"));
        assert!(std::fs::read_to_string(&claude.args[1]).unwrap().contains("secret-1"));
        assert_eq!(claude.wanted, ["A", "B"]);

        let settings = json!({"mcpServers": {"meme-gtd": {"url": "user"}}, "projects": {"/a": {"mcpServers": {"meme-gtd": {"url": "project"}}}}});
        assert_eq!(registered(&settings, Path::new("/a/b")).unwrap()["url"], "project");
        assert_eq!(registered(&settings, Path::new("/c")).unwrap()["url"], "user");
        assert_eq!(registered(&json!({}), Path::new("/c")), None);
    }

    #[test]
    fn output_is_read_without_trusting_it() {
        let result = json!({"type": "result", "subtype": "success", "session_id": "c", "result": "done"});
        let good = Response { conversation: Some("c".into()), text: Some("done".into()), error: None, complete: true };
        assert_eq!(read(&CLAUDE, &[json!({"type": "system", "session_id": "c"}), json!({"type": "assistant"}), result.clone()]), good);
        // 担当の中の別の会話の出力は、結果にしない
        assert_eq!(read(&CLAUDE, &[json!({"type": "result", "parent_tool_use_id": "t", "result": "inner"})]), Response::default());
        let codex = [
            json!({"type": "thread.started", "thread_id": "c"}),
            json!({"type": "item.completed", "item": {"type": "command_execution"}}),
            json!({"type": "item.completed", "item": {"type": "agent_message", "text": "done"}}),
            json!({"type": "turn.completed"}),
        ];
        assert_eq!(read(&CODEX, &codex), good);
        assert!(!read(&CODEX, &codex[..3]).complete);

        let error = |provider, line: Value| read(provider, &[line]).error;
        assert_eq!(error(&CLAUDE, json!({"type": "result", "is_error": true, "result": "usage limit reached"})).as_deref(), Some("limit"));
        assert_eq!(error(&CODEX, json!({"type": "turn.failed", "error": {"message": "401"}})).as_deref(), Some("authentication"));
        for broken in [json!("text"), json!({"session_id": "c"}), json!({"type": "result", "session_id": "--flag"}), json!({"type": "result", "session_id": 1})] {
            assert_eq!(error(&CLAUDE, broken).as_deref(), Some("invalid_output"));
        }
        assert_eq!(read(&CLAUDE, &[result, json!({"type": "system", "session_id": "other"})]).error.as_deref(), Some("invalid_output"));
    }

    #[test]
    fn modes_come_from_the_help_text() {
        let help = CLAUDE_COMMON.join(" ") + " --restricted dontAsk -r, --resume [value]";
        assert_eq!(CLAUDE.supported(&help), (vec!["read-only"], true));
        assert_eq!(CLAUDE.supported(""), (vec![], false));
    }
}
