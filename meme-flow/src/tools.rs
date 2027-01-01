//! エージェントが使うツール。権限・作業場所・対象の版は、実行の直前にここで確かめる。

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::model::ToolSpec;
use crate::store::{Agent, Op, write_whole};
use crate::types::{Role, digest};
use crate::worker::MODES;
use crate::worker::task::{FINISH_SHAPE, SHAPE};

/// まだ無いファイルの版。
const NEW: &str = "new";
const MAX_BYTES: u64 = 256 * 1024;

pub fn specs(agent: &Agent) -> Vec<ToolSpec> {
    let text = |description: &str| json!({"type": "string", "description": description});
    let request = text("Your open request this belongs to. May be omitted only when you have exactly one");
    let tool = |name: &str, description: &str, required: &[&str], properties: Value| ToolSpec {
        name: name.into(),
        description: description.into(),
        schema: json!({"type": "object", "required": required, "properties": properties}),
    };
    let mut out = vec![
        tool(
            "complete_request",
            "Answer one open request and close it. The text goes to whoever sent the request. Set outcome to failed if it cannot be done, and say why.",
            &["request_id", "outcome", "text"],
            json!({"request_id": text("The request to close"), "outcome": {"type": "string", "enum": ["done", "failed"]}, "text": text("The answer")}),
        ),
        tool(
            "ask_user",
            "Ask the user a question. Only the given step waits; keep working on everything else. Use it only when the step cannot go on without the answer, which arrives later as an event.",
            &["question", "step"],
            json!({"question": text("The question"), "step": text("The step that waits for the answer"), "request_id": request}),
        ),
        tool(
            "ask_agent",
            "Ask another agent a question. Only the given step waits. The answer arrives later as an event and is never an approval by the user.",
            &["to", "question", "step"],
            json!({"to": text("Agent ID"), "question": text("The question"), "step": text("The step that waits for the answer"), "request_id": request}),
        ),
        tool(
            "send_request",
            "Ask another agent to do something, or correct what you asked before. When a correction to your request arrives, workers with open assignments linked to that request receive it automatically. Do not resend that correction to those workers. Your request stays open until theirs ends. The result arrives later as an event.",
            &["to", "text"],
            json!({"to": text("Agent ID"), "text": text("What to do"), "request_id": request,
                "corrects": text("The event of yours that this corrects. For a worker, use event_id from worker_start or worker_send and the worker_id as to. Corrections arrive in the worker's next input."), "tasks": {"type": "array", "items": {"type": "integer"}}}),
        ),
        tool(
            "hold_request",
            "Stop working on one of your requests until another request ends.",
            &["request_id", "until"],
            json!({"request_id": text("Your request that cannot go on"), "until": text("The request that has to end first")}),
        ),
        tool(
            "withdraw_question",
            "Withdraw a question you no longer need an answer to, or an approval you asked for and no longer need.",
            &["event_id"],
            json!({"event_id": text("The event of the question or of the approval you asked for")}),
        ),
        tool(
            "cancel_request",
            "Cancel a request you sent to another agent. What was already done stays done.",
            &["request_id", "reason"],
            json!({"request_id": text("The request you sent"), "reason": text("Why")}),
        ),
        tool("list_agents", "List the other agents, with what each is working on.", &[], json!({})),
        tool(
            "events",
            "Read your own record again: the events you were given, what you said, your calls and their results, as JSON lines. Messages are numbered from 1, oldest first. Use it when an earlier part was summarized or left out.",
            &[],
            json!({"after": {"type": "integer", "minimum": 0, "description": "Only messages after this number. Default: 0"},
                "through": {"type": "integer", "minimum": 0, "description": "Up to and including this number. Default: the latest"},
                "offset": {"type": "integer", "minimum": 0, "description": "Characters of this range to skip, as told where the last reading was cut"}}),
        ),
    ];
    if grant(agent, "read") != Grant::Denied {
        let path = text("Absolute, or relative to the working directory");
        out.push(tool("read_file", "Read a text file. Returns its version on the first line, then the content.", &["path"], json!({"path": path})));
        out.push(tool("list_files", "List the entries of one folder. Folders end with /.", &["path"], json!({"path": path})));
    }
    if grant(agent, "write") != Grant::Denied {
        out.push(tool(
            "write_file",
            "Replace a whole file, or create it. It is refused if the file changed since the given version. It may need the approval of the user.",
            &["path", "content", "version"],
            json!({"path": text("Absolute, or relative to the working directory"), "content": text("The whole new content"),
                "version": text("The version read_file returned, or new for a file that does not exist yet"), "request_id": request}),
        ));
    }
    if agent.role == Role::Parent && grant(agent, "read") != Grant::Denied {
        let numbers = |description: &str| json!({"type": "array", "items": {"type": "integer"}, "description": description});
        let mut work = json!({
            "prompt": text("Everything the worker needs to know. It sees nothing of this conversation"),
            "title": text("Short name of this piece of work"), "request_id": request,
            "tasks": numbers("Related Task numbers"),
            "task_next": numbers("Tasks that mode edit works on, with a start reading in this parent session"),
            "task_report": {"type": "array", "items": {"type": "object"}, "description": format!("Start reading for each task_next: {SHAPE}")},
        });
        let sent = work.clone();
        let modes: &[&str] = if grant(agent, "write") == Grant::Allowed { &MODES } else { &MODES[..1] };
        work["cwd"] = text("Folder of the project to work in. Default: your working directory. Mode edit does not run in the main checkout of a git repository: pass the path worktree_add returned, also to workers that check the change");
        work["mode"] = json!({"type": "string", "enum": modes, "description": "read-only (default); inspect also runs commands; edit changes files; task works on meme-gtd Tasks"});
        work["provider"] = json!({"type": "string", "enum": ["claude", "codex"]});
        work["model"] = text("Model of the provider");
        out.push(tool(
            "worker_start",
            "Start a worker: a separate agent that does one piece of work in the background. Your request stays open until it ends. Its result, question or failure arrives later as an event, so end your turn instead of waiting.",
            &["prompt"],
            work,
        ));
        let mut sent = sent;
        sent["worker_id"] = text("The worker");
        out.push(tool(
            "worker_send",
            "Give a worker that is not running its next piece of work, or the answer to its question. It keeps its conversation, folder and mode.",
            &["worker_id", "prompt"],
            sent,
        ));
        let dispatch = json!({"dispatch_id": text("The dispatch_id returned when the work started")});
        out.push(tool("worker_stop", "Ask a worker to stop. What it already did stays done. The end arrives later as an event.", &["dispatch_id"], dispatch.clone()));
        out.push(tool("worker_result", "Read the state and result of one piece of work.", &["dispatch_id"], dispatch));
        out.push(tool(
            "worker_task_start",
            "Before reading a Task for edit, get the ticket for this Task in the calling parent session. Include it as ticket in the start report.",
            &["task"],
            json!({"task": {"type": "integer", "minimum": 1}}),
        ));
        out.push(tool(
            "worker_task_finished",
            "Record that the Task service confirmed done and invalidate earlier start readings for the Task.",
            &["task_report"],
            json!({"task_report": {"type": "object", "description": format!("Confirmed done observation: {FINISH_SHAPE}")}}),
        ));
        if grant(agent, "write") == Grant::Allowed {
            out.push(tool(
                "worktree_add",
                "Make a git worktree with a new branch for workers that change files, and return its path. Make it only once files are to be changed. Each request has one: asking again returns the same one, and later fixes of the same change go there too. It starts from the commit the main checkout is on. Never remove it: it is put away with all its changes after every agent that used it was stopped, and comes back when one is resumed or a worker starts in it.",
                &["name"],
                json!({"name": text("Name of the branch and the folder, without /"), "request_id": request,
                    "cwd": text("A folder of the project in the repository to change. Default: your working directory")}),
            ));
        }
    }
    if agent.role == Role::Sub {
        // 担当は、任せた親とだけ話す
        out.retain(|t| !matches!(t.name.as_str(), "ask_agent" | "send_request" | "hold_request" | "cancel_request" | "list_agents"));
    }
    out
}

/// 記録の上だけで済むツールなら、その操作。ファイルを触るツールでは None。
pub fn op(name: &str, input: &Value) -> Option<Result<Op, String>> {
    let text = |key: &str| input[key].as_str().map(String::from).ok_or_else(|| format!("Missing \"{key}\""));
    let optional = |key: &str| input[key].as_str().filter(|s| !s.is_empty()).map(String::from);
    let parsed = || -> Result<Option<Op>, String> {
        Ok(Some(match name {
            "complete_request" => {
                let done = match text("outcome")?.as_str() {
                    "done" => true,
                    "failed" => false,
                    other => return Err(format!("Unknown outcome: {other}")),
                };
                Op::Complete { request: text("request_id")?, done, text: text("text")? }
            }
            "ask_user" => Op::Ask { to: None, request: optional("request_id"), step: text("step")?, text: text("question")? },
            "ask_agent" => Op::Ask { to: Some(text("to")?), request: optional("request_id"), step: text("step")?, text: text("question")? },
            "send_request" => Op::Request {
                to: text("to")?,
                request: optional("request_id"),
                text: text("text")?,
                corrects: optional("corrects"),
                tasks: input["tasks"].as_array().into_iter().flatten().filter_map(Value::as_i64).collect(),
            },
            "hold_request" => Op::Hold { request: text("request_id")?, on: text("until")? },
            "withdraw_question" => Op::Withdraw { question: text("event_id")? },
            "cancel_request" => Op::Cancel { request: text("request_id")?, text: text("reason")? },
            "list_agents" => Op::Agents,
            "events" => {
                let number = |key: &str| match &input[key] {
                    Value::Null => Ok(None),
                    given => given.as_u64().map(|n| Some(n as usize)).ok_or_else(|| format!("\"{key}\" must be a whole number, 0 or more")),
                };
                Op::Events { after: number("after")?.unwrap_or(0), through: number("through")?, offset: number("offset")?.unwrap_or(0) }
            }
            _ => return Ok(None),
        }))
    };
    parsed().transpose()
}

/// 担当のツールなら、この親が使ってよいか。中身は worker::Workers が確かめる。担当のツールでなければ None。
/// 担当が書く操作には、1回ごとの承認を求められないので、書く権限に承認が要る親は read-only だけを使える。
pub fn worker(agent: &Agent, name: &str, input: &Value) -> Option<Result<(), String>> {
    if !matches!(name, "worker_start" | "worker_send" | "worker_stop" | "worker_result" | "worker_task_start" | "worker_task_finished" | "worktree_add") {
        return None;
    }
    if agent.role != Role::Parent || grant(agent, "read") == Grant::Denied {
        return Some(Err("This agent cannot use workers".into()));
    }
    if name == "worktree_add" && grant(agent, "write") != Grant::Allowed {
        return Some(Err("Making a worktree needs the write permission".into()));
    }
    let mode = input["mode"].as_str().filter(|m| !m.is_empty()).unwrap_or(MODES[0]);
    if name == "worker_start" && mode != MODES[0] && grant(agent, "write") != Grant::Allowed {
        return Some(Err(format!("Mode {mode} needs the write permission")));
    }
    Some(Ok(()))
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Grant {
    Denied,
    /// 1回ごとに、本人の承認が要る
    Approval,
    Allowed,
}

/// 権限は "write" か、1回ごとに承認の要る "write:approval" の形で書く。
fn grant(agent: &Agent, permission: &str) -> Grant {
    let has = |name: &str| agent.permissions.iter().any(|p| p == name);
    match (has(permission), has(&format!("{permission}:approval"))) {
        (true, _) => Grant::Allowed,
        (false, true) => Grant::Approval,
        _ => Grant::Denied,
    }
}

/// 実行してよいと確かめた操作。
#[derive(Debug)]
pub struct Checked {
    pub target: PathBuf,
    /// 実行の前提にした対象の版
    pub version: String,
    /// 承認が要るときの (承認を結ぶ中身, 本人に見せる文)
    pub approval: Option<(String, String)>,
    action: Action,
}

#[derive(Debug)]
enum Action {
    Read,
    List,
    Write(String),
}

/// 権限と作業場所を確かめる。まだ何も変えない。scope は、この Project のフォルダ。
pub fn check(agent: &Agent, scope: &[PathBuf], name: &str, input: &Value) -> Result<Checked, String> {
    let text = |key: &str| input[key].as_str().ok_or_else(|| format!("Missing \"{key}\""));
    let (permission, action, version) = match name {
        "read_file" => ("read", Action::Read, String::new()),
        "list_files" => ("read", Action::List, String::new()),
        "write_file" => ("write", Action::Write(text("content")?.to_string()), text("version")?.to_string()),
        other => return Err(format!("Unknown tool: {other}")),
    };
    let grant = grant(agent, permission);
    if grant == Grant::Denied {
        return Err(format!("This agent does not have the {permission} permission"));
    }
    let target = inside(scope, &Path::new(&agent.cwd).join(text("path")?))?;
    let content = if let Action::Write(content) = &action { content.as_str() } else { "" };
    let shown = format!("{name} {}\nversion: {version}\n\n{content}", target.display());
    let approval = (grant == Grant::Approval).then(|| (content.to_string(), shown));
    Ok(Checked { target, version, approval, action })
}

/// リンクを解決した後の場所が、範囲の中にあるか。
fn inside(scope: &[PathBuf], path: &Path) -> Result<PathBuf, String> {
    let real = match path.canonicalize() {
        Ok(real) => real,
        // まだ無いファイル。親のフォルダはあること
        Err(_) => match (path.parent().and_then(|p| p.canonicalize().ok()), path.file_name()) {
            (Some(parent), Some(name)) if fs::symlink_metadata(path).is_err() => parent.join(name),
            _ => return Err(format!("No such file or folder: {}", path.display())),
        },
    };
    let real_scope = scope.iter().filter_map(|s| s.canonicalize().ok());
    if real_scope.into_iter().any(|s| real.starts_with(s)) { Ok(real) } else { Err(format!("Outside the project: {}", real.display())) }
}

fn version_of(path: &Path) -> std::io::Result<String> {
    match fs::read(path) {
        Ok(content) => Ok(digest(&content)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(NEW.into()),
        Err(e) => Err(e),
    }
}

/// 記録した対象が、別の場所へのリンクなどに差し替わっていないときだけ版を読む。
pub(crate) fn recovery_version(target: &str) -> std::io::Result<String> {
    let path = Path::new(target);
    let bad_target = || std::io::Error::new(std::io::ErrorKind::InvalidInput, "The recorded write target changed location or type");
    let parent = path.parent().ok_or_else(bad_target)?;
    if parent.canonicalize()? != parent {
        return Err(bad_target());
    }
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => version_of(path),
        Ok(_) => Err(bad_target()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(NEW.into()),
        Err(e) => Err(e),
    }
}

/// 書き込みは、呼び出し側が Store で対象を確保してから実行し、結果の記録まで確保を保つ。
pub fn run(checked: &Checked) -> Result<String, String> {
    let path = &checked.target;
    let failed = |e: std::io::Error| format!("{}: {e}", path.display());
    match &checked.action {
        Action::Read => {
            if fs::metadata(path).map_err(failed)?.len() > MAX_BYTES {
                return Err(format!("File is larger than {MAX_BYTES} bytes"));
            }
            let content = fs::read(path).map_err(failed)?;
            let version = digest(&content);
            let text = String::from_utf8(content).map_err(|_| "Not a text file".to_string())?;
            Ok(format!("version: {version}\n{text}"))
        }
        Action::List => {
            let mut names = vec![];
            for entry in fs::read_dir(path).map_err(failed)? {
                let entry = entry.map_err(failed)?;
                names.push(entry.file_name().to_string_lossy().into_owned() + if entry.path().is_dir() { "/" } else { "" });
            }
            names.sort();
            Ok(names.join("\n"))
        }
        Action::Write(content) => {
            let now = version_of(path).map_err(failed)?;
            if now != checked.version {
                return Err(format!("The file changed (version is {now}). Read it again and decide"));
            }
            write_whole(path, content.as_bytes()).map_err(failed)?;
            Ok(format!("Written. version: {}", digest(content.as_bytes())))
        }
    }
}

/// 途中で落ちた操作の結果を、対象を見て確かめる。確かめられなければ None で、結果不明のまま残す。
pub fn settle(name: &str, input: &Value, target: &str) -> Option<Result<String, String>> {
    match name {
        "read_file" | "list_files" => Some(Err("Not finished: the run stopped. Reading changes nothing, so it can be done again".into())),
        "write_file" => {
            let wanted = digest(input["content"].as_str()?.as_bytes());
            // 前の版のままでも、書いた後に誰かが戻したのかもしれないので、書いていないとは決めない
            (recovery_version(target).ok()? == wanted).then(|| Ok(format!("Written. version: {wanted}")))
        }
        _ => None,
    }
}
