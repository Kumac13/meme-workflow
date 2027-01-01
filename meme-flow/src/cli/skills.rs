//! AI に渡す手順。入口2つと、必要なときに読む参照文書。

use serde_json::{Value, json};

use super::{caller, warn};
use crate::config::{Config, Paths};
use crate::types::{Error, Result};

/// 入口。(呼ぶ名前、skill の名前、本文)
pub const SKILLS: [(&str, &str, &str); 2] = [
    ("operations", "meme-flow", include_str!("../../skills/operations.md")),
    ("orchestration", "meme-flow-orchestration", include_str!("../../skills/orchestration.md")),
];

/// 参照文書。
pub const GUIDES: [(&str, &str); 7] = [
    ("operations", include_str!("../../skills/guides/operations.md")),
    ("delegation", include_str!("../../skills/guides/delegation.md")),
    ("exploration", include_str!("../../skills/guides/exploration.md")),
    ("verification", include_str!("../../skills/guides/verification.md")),
    ("feedback", include_str!("../../skills/guides/feedback.md")),
    ("context", include_str!("../../skills/guides/context.md")),
    ("task", include_str!("../../skills/guides/task.md")),
];

pub fn list() -> Value {
    let skills: serde_json::Map<String, Value> = SKILLS.iter().map(|(name, skill, _)| (name.to_string(), json!(skill))).collect();
    json!({"skills": skills, "references": GUIDES.map(|(name, _)| name)})
}

/// 手順の文。reference はその文書だけ、full は入口と全部の文書。current は、登録した Project の親にだけ出す。
pub fn get(paths: &Paths, name: &str, full: bool, reference: Option<&str>, current: bool) -> Result<String> {
    if current {
        if name != "orchestration" || reference.is_some() {
            return Err(Error::invalid("--current-project requires the orchestration entry"));
        }
        if caller::delegated() {
            return Ok(String::new());
        }
        let config = Config::load(paths);
        if config.projects.is_empty() && !config.warnings.is_empty() {
            return Err(Error::new("invalid_config", config.warnings.join(" ")));
        }
        warn(&config);
        let cwd = std::env::current_dir()?;
        if config.project_at(&cwd.canonicalize().unwrap_or(cwd)).is_none() {
            return Ok(String::new());
        }
    }
    let guides = GUIDES.iter().filter(|(guide, _)| reference.map_or(full, |r| r == *guide)).map(|(_, text)| *text);
    let entry = SKILLS.iter().filter(|(entry, ..)| reference.is_none() && *entry == name).map(|(.., text)| *text);
    Ok(entry.chain(guides).collect::<Vec<_>>().join("\n"))
}
