//! doctor コマンド。設定、使う道具、記録の大きさを確かめる。

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use serde_json::json;

use crate::config;
use crate::error::Result;
use crate::state::{self, State};

const TOOLS: [&str; 4] = ["git", "tmux", "mgtd", "claude"];

pub fn find(tool: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(tool))
        .find(|file| file.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
}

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
    for tool in TOOLS {
        let found = find(tool);
        checks.push((found.is_some(), tool.into(), found.map_or("not found in PATH".into(), |p| p.display().to_string())));
    }
    let root = State::locate()?.root;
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
