//! doctor コマンド。設定、使う道具、記録の大きさを確かめる。

use serde_json::json;

use crate::config;
use crate::error::Result;
use crate::process::find;
use crate::product;
use crate::state::{self, State};

const TOOLS: [&str; 3] = ["git", "tmux", "mgtd"];

/// 直すことがあれば、終了コード 1。
pub fn run(json: bool) -> Result<i32> {
    let mut checks: Vec<(bool, String, String)> = Vec::new();
    let path = config::path()?;
    match config::load() {
        Ok(config) => {
            let note = if path.exists() { "" } else { " (not created yet)" };
            checks.push((true, "config".into(), format!("{}{note}", path.display())));
            for (name, project) in &config.projects {
                let found = project.root.is_dir();
                let note = if found { "" } else { " (no such folder)" };
                checks.push((found, format!("project {name}"), format!("{}{note}", project.root.display())));
            }
        }
        Err(error) => checks.push((false, "config".into(), error.message)),
    }
    let skills = config::skills()?;
    let note = if skills.is_dir() { "" } else { " (not created yet)" };
    checks.push((true, "skills".into(), format!("{}{note}", skills.display())));
    for tool in TOOLS.into_iter().chain(product::ALL.iter().map(|p| p.program())) {
        let found = find(tool);
        checks.push((found.is_some(), tool.into(), found.map_or("not found in PATH".into(), |p| p.display().to_string())));
    }
    let state = State::locate()?;
    // 会話記録は製品の内部の形式なので、版が変わると読めなくなることがある
    if let Some(talk) = state.sessions().iter().find(|m| m.is_talk() && !m.state.is_live()) {
        let detail = talk.error.as_ref().map_or_else(|| format!("read from {}", talk.id), |error| format!("{}: {error}", talk.id));
        checks.push((talk.error.is_none(), "last conversation".into(), detail));
    }
    let root = state.root;
    let (files, bytes) = state::usage(&root);
    let sound = checks.iter().all(|(ok, ..)| *ok);
    if json {
        let checks: Vec<_> = checks.iter().map(|(ok, name, detail)| json!({"ok": ok, "name": name, "detail": detail})).collect();
        println!("{}", json!({"ok": sound, "checks": checks, "state": {"path": root, "files": files, "bytes": bytes}}));
    } else {
        for (ok, name, detail) in &checks {
            println!("{}  {name}: {detail}", if *ok { "ok   " } else { "ERROR" });
        }
        println!("ok     records: {} ({files} files, {:.1} MB)", root.display(), bytes as f64 / 1e6);
    }
    Ok(if sound { 0 } else { 1 })
}
