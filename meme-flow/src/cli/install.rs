//! 製品に、skill の入口を入れる、外す。meme-workflow のものと、人が書いたものには触れない。
//! 先に全部を確かめ、1つでも入れられなければ、何も書かない。

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::skills::SKILLS;
use crate::config::expand;
use crate::external::Provider;
use crate::external::product::Homes;
use crate::store::write_whole;
use crate::types::{Error, Result, digest};

/// 入れたときの中身のハッシュ。手で直されたものを見分けて残す。
const STAMP: &str = ".meme-flow.sha256";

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
