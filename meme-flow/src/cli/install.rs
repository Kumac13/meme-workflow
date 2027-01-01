//! 製品に、hook と skill の入口を入れる、外す。meme-workflow のものと、人が書いたものには触れない。
//! 先に全部を確かめ、1つでも入れられなければ、何も書かない。

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::skills::SKILLS;
use crate::config::expand;
use crate::external::Provider;
use crate::external::command::quote;
use crate::external::product::Homes;
use crate::store::write_whole;
use crate::types::{Error, Result, digest};

/// 入れたときの中身のハッシュ。手で直されたものを見分けて残す。
const STAMP: &str = ".meme-flow.sha256";
/// 自分の hook の行の初め。meme-flow が開いた会話の外では、何も起動しない。
const MARK: &str = "[ -z \"$MEME_FLOW_AGENT\" ] || ";
const TRUST: &str = "Codex runs new or changed hooks only after you trust them: open Codex and use /hooks";

/// 1つのファイルにすること。
struct Change {
    item: Value,
    path: PathBuf,
    /// 確かめたときの中身
    before: Option<Vec<u8>>,
    /// None なら消す
    after: Option<Vec<u8>>,
}

pub fn install(agents: &[Provider], remove: bool, dry_run: bool) -> Result<Value> {
    let homes = Homes::from_env();
    let (mut changes, mut conflicts) = (vec![], vec![]);
    for agent in agents {
        for (_, name, text) in SKILLS {
            match skill(*agent, &homes, name, text, remove) {
                Ok(found) => changes.extend(found),
                Err(e) if e.code == "conflict" => conflicts.push(e.message),
                Err(e) => return Err(e),
            }
        }
        match hooks(*agent, &homes, remove) {
            Ok(change) => changes.push(change),
            Err(e) => conflicts.push(e.message),
        }
    }
    if !conflicts.is_empty() {
        return Err(Error::conflict(format!("Nothing was changed. {}", conflicts.join(". "))));
    }
    if !dry_run {
        for change in changes.iter().filter(|c| c.before != c.after) {
            apply(change)?;
        }
    }
    // 印のファイルは、結果に出さない
    let items: Vec<&Value> = changes.iter().map(|c| &c.item).filter(|i| !i.is_null()).collect();
    Ok(json!({"dry_run": dry_run, "skills": items}))
}

fn apply(change: &Change) -> Result<()> {
    if read(&change.path)? != change.before {
        return Err(Error::conflict(format!("{} changed during installation. Run it again", change.path.display())));
    }
    let folder = change.path.parent().unwrap_or(Path::new("/"));
    match &change.after {
        Some(content) => {
            fs::create_dir_all(folder)?;
            write_whole(&change.path, content)?;
        }
        None => {
            fs::remove_file(&change.path)?;
            // skill のフォルダだけ。ほかのファイルがあれば残る
            if folder.file_name().is_some_and(|n| SKILLS.iter().any(|(_, name, _)| n == *name)) {
                let _ = fs::remove_dir(folder);
            }
        }
    }
    Ok(())
}

fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(raw) => Ok(Some(raw)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::conflict(format!("Could not read {} ({e})", path.display()))),
    }
}

fn action(before: bool, after: bool, same: bool) -> &'static str {
    match (before, after) {
        _ if same => "unchanged",
        (false, _) => "create",
        (true, true) => "update",
        (true, false) => "remove",
    }
}

fn skill(agent: Provider, homes: &Homes, name: &str, text: &str, remove: bool) -> Result<[Change; 2]> {
    let top = match agent {
        Provider::Claude => homes.claude.clone(),
        Provider::Codex => expand("~/.agents"),
    };
    let folder = top.join("skills").join(name);
    let (path, stamp) = (folder.join("SKILL.md"), folder.join(STAMP));
    let kept = || Error::conflict(format!("Preserving an unmanaged or edited skill: {}", folder.display()));
    if [&folder, &path, &stamp].iter().any(|p| p.is_symlink()) {
        return Err(kept());
    }
    let (before, stamped) = (read(&path)?, read(&stamp)?);
    let ours = before.as_ref().is_some_and(|b| b == text.as_bytes() || stamped.as_deref() == Some(digest(b).as_bytes()));
    if !ours && (before.is_some() || (folder.exists() && !remove)) {
        return Err(kept());
    }
    let after = (!remove).then(|| text.as_bytes().to_vec());
    let item = json!({"agent": agent, "skill": name, "path": folder, "action": action(before.is_some(), after.is_some(), before == after)});
    let mark = (!remove).then(|| digest(text.as_bytes()).into_bytes());
    Ok([Change { item, path, before, after }, Change { item: Value::Null, path: stamp, before: stamped, after: mark }])
}

/// hook を書くファイルと、動く時点。
fn place(agent: Provider, homes: &Homes) -> (PathBuf, [&'static str; 4]) {
    match agent {
        Provider::Claude => (homes.claude.join("settings.json"), ["SessionStart", "UserPromptSubmit", "PostToolBatch", "Stop"]),
        Provider::Codex => (homes.codex.join("hooks.json"), ["SessionStart", "UserPromptSubmit", "PostToolUse", "Stop"]),
    }
}

/// 動かす行。実行ファイルが無くなっていても、製品の仕事を止めない。
fn line(agent: Provider) -> Result<String> {
    let program = quote(&std::env::current_exe()?.to_string_lossy());
    Ok(format!("{MARK}[ ! -x {program} ] || {program} hook {}", agent.as_str()))
}

fn ours(handler: &Value) -> bool {
    handler["command"].as_str().is_some_and(|c| c.starts_with(MARK))
}

/// 設定のファイルを読む。JSON として読めないか、hook の形が違えば、直さずにエラーにする。
fn settings(path: &Path) -> Result<(Option<Vec<u8>>, Value)> {
    let raw = read(path)?;
    let broken = |why: &str| Error::conflict(format!("{} {why}. Fix it first", path.display()));
    let value: Value = match &raw {
        Some(raw) => serde_json::from_slice(raw).map_err(|e| broken(&format!("is not valid JSON ({e})")))?,
        None => json!({}),
    };
    let listed = |v: &Value| v.as_array().is_some_and(|groups| groups.iter().all(|g| g["hooks"].is_array()));
    let fine = value.is_object() && value.get("hooks").is_none_or(|h| h.as_object().is_some_and(|all| all.values().all(listed)));
    if fine { Ok((raw, value)) } else { Err(broken("has hooks in an unknown form")) }
}

fn hooks(agent: Provider, homes: &Homes, remove: bool) -> Result<Change> {
    let (path, events) = place(agent, homes);
    // 設定をほかの場所に置いてリンクにしていれば、リンクを残して、その先に書く
    let path = if path.is_symlink() { path.canonicalize().map_err(|e| Error::conflict(format!("Could not follow {} ({e})", path.display())))? } else { path };
    let (before, mut value) = settings(&path)?;
    let whole = value.clone();
    edit(&mut value, &events, (!remove).then(|| line(agent)).transpose()?.as_deref());
    let same = value == whole;
    let after = if same { before.clone() } else { Some(format!("{value:#}\n").into_bytes()) };
    let mut item = json!({"agent": agent, "skill": "hooks", "path": path, "action": if same { "unchanged" } else if remove { "remove" } else { action(before.is_some(), true, false) }});
    if agent == Provider::Codex && !remove {
        item["next"] = TRUST.into();
    }
    Ok(Change { item, path, before, after })
}

/// 自分の hook を、command の1つずつにする。None なら外す。ほかの hook と、その順は変えない。
fn edit(value: &mut Value, events: &[&str], command: Option<&str>) {
    let mut left = command.map(|_| events.to_vec()).unwrap_or_default();
    if let Some(all) = value.get_mut("hooks").and_then(Value::as_object_mut) {
        for (event, groups) in all.iter_mut() {
            let Some(groups) = groups.as_array_mut() else { continue };
            let had = groups.len();
            groups.retain_mut(|group| {
                let Some(handlers) = group["hooks"].as_array_mut().filter(|h| h.iter().any(ours)) else { return true };
                handlers.retain_mut(|handler| {
                    let wanted = left.iter().position(|e| e == event);
                    match (ours(handler), wanted, command) {
                        (false, ..) => true,
                        (true, Some(at), Some(command)) => {
                            left.remove(at);
                            // 変わっていなければ書き直さない。Codex では、変わると信頼し直しになる
                            handler["command"] = command.into();
                            true
                        }
                        _ => false,
                    }
                });
                !handlers.is_empty()
            });
            if groups.is_empty() && had > 0 {
                *groups = vec![Value::Null];
            }
        }
        all.retain(|_, groups| groups != &json!([null]));
        if all.is_empty() && command.is_none() {
            value.as_object_mut().map(|v| v.shift_remove("hooks"));
        }
    }
    for event in left {
        let group = json!({"hooks": [{"type": "command", "command": command, "timeout": 15}]});
        match value["hooks"][event].as_array_mut() {
            Some(groups) => groups.push(group),
            None => value["hooks"][event] = json!([group]),
        }
    }
}

/// doctor に出す。hook が入っているか。
pub fn status() -> Value {
    let homes = Homes::from_env();
    let one = |agent| {
        let (path, events) = place(agent, &homes);
        let state = match settings(&path) {
            Err(e) => return json!({"path": path, "state": "broken", "next": e.message}),
            Ok((_, value)) => {
                let wanted = line(agent).unwrap_or_default();
                let found = |event: &&str| value["hooks"][*event].as_array().into_iter().flatten().filter_map(|g| g["hooks"].as_array()).flatten().find(|h| ours(h)).cloned();
                let all: Vec<Value> = events.iter().filter_map(found).collect();
                match all.len() {
                    0 => "missing",
                    _ if value["disableAllHooks"] == true => "disabled",
                    4 if all.iter().all(|h| h["command"] == wanted.as_str()) => "installed",
                    _ => "outdated",
                }
            }
        };
        let next = match (state, agent) {
            ("missing" | "outdated", _) => format!("meme-flow skills install --agent {}", agent.as_str()),
            ("installed", Provider::Codex) => TRUST.into(),
            _ => String::new(),
        };
        json!({"path": path, "state": state, "next": next})
    };
    json!({"claude": one(Provider::Claude), "codex": one(Provider::Codex)})
}
