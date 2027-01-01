//! 親が使うツール。権限・作業場所・対象の版は、実行の直前にここで確かめる。

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::model::ToolSpec;
use crate::store::{Agent, write_whole};
use crate::types::digest;

pub const ASK: &str = "ask_user";
/// まだ無いファイルの版。
const NEW: &str = "new";
const MAX_BYTES: u64 = 256 * 1024;

pub fn specs(agent: &Agent) -> Vec<ToolSpec> {
    let path = json!({"type": "string", "description": "Absolute, or relative to the working directory"});
    let mut out = vec![ToolSpec {
        name: ASK,
        description: "Ask the user a question and keep working on everything that does not depend on the answer. Use it only when a step cannot go on without the answer. The answer arrives later as an event.",
        schema: json!({"type": "object", "required": ["question", "step"], "properties": {
            "question": {"type": "string"},
            "step": {"type": "string", "description": "The step that waits for the answer"},
            "request_id": {"type": "string", "description": "The request the step belongs to. Default: the latest open request"}}}),
    }];
    if allowed(agent, "read") {
        out.push(ToolSpec {
            name: "read_file",
            description: "Read a text file. Returns its version on the first line, then the content.",
            schema: json!({"type": "object", "required": ["path"], "properties": {"path": path}}),
        });
        out.push(ToolSpec {
            name: "list_files",
            description: "List the entries of one folder. Folders end with /.",
            schema: json!({"type": "object", "required": ["path"], "properties": {"path": path}}),
        });
    }
    if allowed(agent, "write") {
        out.push(ToolSpec {
            name: "write_file",
            description: "Replace a whole file, or create it. It is refused if the file changed since the given version.",
            schema: json!({"type": "object", "required": ["path", "content", "version"], "properties": {
                "path": path, "content": {"type": "string"},
                "version": {"type": "string", "description": "The version read_file returned, or new for a file that does not exist yet"}}}),
        });
    }
    out
}

fn allowed(agent: &Agent, permission: &str) -> bool {
    agent.permissions.iter().any(|p| p == permission)
}

/// 実行してよいと確かめた操作。
#[derive(Debug)]
pub struct Checked {
    pub target: PathBuf,
    /// 実行の前提にした対象の版
    pub version: String,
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
    if !allowed(agent, permission) {
        return Err(format!("This agent does not have the {permission} permission"));
    }
    let target = inside(scope, &Path::new(&agent.cwd).join(text("path")?))?;
    Ok(Checked { target, version, action })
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

/// 途中で落ちた操作の結果を、対象を見て確かめる。分からなければ None(結果不明のまま残す)。
pub fn settle(name: &str, input: &Value, target: &str, version: &str) -> Option<Result<String, String>> {
    if name != "write_file" {
        return Some(Err("Not finished: the run stopped. Reading changes nothing, so it can be done again".into()));
    }
    let now = version_of(Path::new(target)).ok()?;
    let wanted = digest(input["content"].as_str()?.as_bytes());
    if now == wanted {
        return Some(Ok(format!("Written. version: {now}")));
    }
    (now == version).then(|| Err("Not written: the run stopped before the file changed".into()))
}
