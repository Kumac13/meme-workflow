//! 製品が自分で書く記録から、会話の ID と状態を読む。形は製品の版で変わりうるので、読めなければ「分からない」にする。

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, params};
use serde_json::Value;

use super::{Provider, Status};
use super::process::Processes;
use crate::config::expand;

pub const CODEX_TITLE: &str = "tui.terminal_title=[\"thread-id\",\"run-state\",\"activity\"]";

/// 製品の記録の置き場。
pub struct Homes {
    pub claude: PathBuf,
    pub codex: PathBuf,
}

impl Homes {
    pub fn from_env() -> Homes {
        let place = |name: &str, default: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map_or_else(|| expand(default), PathBuf::from);
        Homes { claude: place("CLAUDE_CONFIG_DIR", "~/.claude"), codex: place("CODEX_HOME", "~/.codex") }
    }

    /// 続きから始められる会話か。一度も発言していないものは、製品の記録に無い。
    pub fn has(&self, provider: Provider, id: &str) -> bool {
        match provider {
            // 場所の名前の付け方は製品が決めるので、全部のフォルダから探す。読めなければ、あるものとして続きを頼む
            Provider::Claude => match fs::read_dir(self.claude.join("projects")) {
                Ok(folders) => folders.flatten().any(|f| f.path().join(format!("{id}.jsonl")).is_file()),
                Err(e) => e.kind() != std::io::ErrorKind::NotFound,
            },
            Provider::Codex => self.threads(id).is_ok_and(|found| !found.is_empty()),
        }
    }

    fn claude_sessions(&self) -> Option<impl Iterator<Item = Value>> {
        let files = fs::read_dir(self.claude.join("sessions")).ok()?;
        Some(files.flatten().filter_map(|f| serde_json::from_str::<Value>(&fs::read_to_string(f.path()).ok()?).ok()))
    }

    /// その Claude Code の会話を、いま開いているプロセス。meme-workflow の一覧や手で、続きを開いていることがある。
    pub fn claude_open(&self, processes: &Processes, id: &str) -> Option<u32> {
        let mut pids = self.claude_sessions()?.filter(|s| s["sessionId"] == id).filter_map(|s| u32::try_from(s["pid"].as_u64()?).ok());
        pids.find(|p| processes.get(*p).is_some())
    }

    /// 会話の記録のファイル。引き継ぐ相手に場所だけを伝えるためのもので、ここでは開かない。
    pub fn transcript(&self, provider: Provider, id: &str) -> Option<PathBuf> {
        let path = match provider {
            Provider::Claude => fs::read_dir(self.claude.join("projects")).ok()?.flatten().map(|f| f.path().join(format!("{id}.jsonl"))).find(|p| p.is_file())?,
            Provider::Codex => {
                let db = Connection::open_with_flags(self.codex.join("state_5.sqlite"), OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX).ok()?;
                PathBuf::from(db.query_row("SELECT rollout_path FROM threads WHERE id=?", [id], |r| r.get::<_, String>(0)).ok()?)
            }
        };
        path.is_file().then_some(path)
    }

    /// 新しい会話で選べる Codex のモデル。製品が保存している一覧の、系統(sol など)ごとに一番上のもの。読めなければ空。
    pub fn codex_models(&self) -> Vec<String> {
        let text = fs::read_to_string(self.codex.join("models_cache.json")).unwrap_or_default();
        let all: Value = serde_json::from_str(&text).unwrap_or_default();
        let listed = all["models"].as_array().into_iter().flatten().filter(|m| m["visibility"] == "list");
        let mut found: Vec<(i64, &str)> = listed.filter_map(|m| Some((m["priority"].as_i64()?, m["slug"].as_str()?))).collect();
        found.sort_by_key(|(priority, _)| *priority);
        let mut families = vec![];
        found.retain(|(_, slug)| {
            let new = !families.contains(&family(slug));
            families.push(family(slug));
            new
        });
        found.into_iter().take(8).map(|(_, slug)| slug.to_string()).collect()
    }

    /// root のプロセスの中で動いている Claude Code の会話。
    pub fn claude_in(&self, processes: &Processes, root: u32) -> Option<(String, Status)> {
        let inside = self.claude_sessions()?.filter(|s| {
            let pid = s["pid"].as_u64().and_then(|p| u32::try_from(p).ok());
            // 中から起動した、画面の無い claude は、この会話ではない
            s["kind"].as_str().is_none_or(|k| k == "interactive") && pid.is_some_and(|p| processes.get(p).is_some() && processes.inside(p, root))
        });
        let last = inside.max_by_key(|s| s["updatedAt"].as_i64().unwrap_or(0))?;
        let status = if last["status"] == "busy" { Status::Busy } else { Status::Idle };
        Some((last["sessionId"].as_str()?.to_string(), status))
    }

    /// ペインの題から、Codex の会話。題の ID は途中で切れるので、製品の記録から補う。
    pub fn codex_in(&self, title: &str) -> Option<(Option<String>, Status)> {
        let (id, status) = read_title(title)?;
        Some((self.full_id(&id), status))
    }

    fn full_id(&self, start: &str) -> Option<String> {
        if start.len() == 36 {
            return Some(start.to_string());
        }
        let mut found = self.threads(start).unwrap_or_default();
        if found.is_empty() {
            // 最初の発言の前は、会話ごとに作るロックの名前から分かる
            let locks = fs::read_dir(self.codex.join("thread-writer-locks")).ok()?;
            let names = locks.flatten().map(|f| f.file_name().to_string_lossy().into_owned());
            found = names.filter_map(|n| n.strip_suffix(".lock").map(String::from)).filter(|n| n.starts_with(start)).collect();
        }
        if found.len() == 1 { found.pop() } else { None }
    }

    /// 製品の DB にある、先頭の合う会話の ID。読むだけ。
    fn threads(&self, start: &str) -> rusqlite::Result<Vec<String>> {
        let path = self.codex.join("state_5.sqlite");
        let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        db.busy_timeout(Duration::from_millis(300))?;
        let mut query = db.prepare("SELECT id FROM threads WHERE id>=? AND id<?")?;
        // g は、ID に使われるどの文字よりも後ろ
        query.query_map(params![start, format!("{start}g")], |r| r.get(0))?.collect()
    }
}

/// モデルの系統。gpt-6.2-sol なら sol。系統の名前が無ければ、そのまま。
fn family(slug: &str) -> &str {
    let named = slug.strip_prefix("gpt-").and_then(|rest| rest.split_once('-'));
    named.and_then(|(_, rest)| rest.split('-').next()).filter(|n| !n.is_empty()).unwrap_or(slug)
}

fn read_title(title: &str) -> Option<(String, Status)> {
    let parts: Vec<&str> = title.split('|').map(str::trim).collect();
    let id = parts.iter().map(|p| p.trim_end_matches(['.', '…'])).find(|p| is_id_start(p))?;
    let status = parts.iter().find_map(|p| match *p {
        "Ready" => Some(Status::Idle),
        p if p.starts_with("[ ") && p.ends_with(" ] Action Required") => Some(Status::Approval),
        p if p.split_whitespace().next() == Some("Working") && p.split_whitespace().count() <= 2 => Some(Status::Busy),
        _ => None,
    });
    Some((id.to_string(), status.unwrap_or(Status::Unknown)))
}

/// UUID か、最後の組だけが途中で切れたもの。
fn is_id_start(text: &str) -> bool {
    (29..=36).contains(&text.len()) && text.bytes().enumerate().all(|(i, b)| if [8, 13, 18, 23].contains(&i) { b == b'-' } else { matches!(b, b'0'..=b'9' | b'a'..=b'f') })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ID: &str = "0199aaaa-bbbb-7ccc-8ddd-eeeeffff0001";

    #[test]
    fn codex_titles() {
        let temp = tempfile::tempdir().unwrap();
        let homes = Homes { claude: temp.path().into(), codex: temp.path().into() };
        let title = |state: &str| format!("{}... | {state}", &ID[..29]);
        assert_eq!(homes.codex_in(&title("Ready")), Some((None, Status::Idle)));
        fs::create_dir(temp.path().join("thread-writer-locks")).unwrap();
        fs::write(temp.path().join(format!("thread-writer-locks/{ID}.lock")), "").unwrap();
        for (state, status) in [("Ready", Status::Idle), ("Working ⠋", Status::Busy), ("[ ! ] Action Required", Status::Approval), ("?", Status::Unknown)] {
            assert_eq!(homes.codex_in(&title(state)), Some((Some(ID.into()), status)));
        }
        assert_eq!(homes.codex_in("my-host.local"), None);
        assert!(!homes.has(Provider::Codex, ID));
        Connection::open(temp.path().join("state_5.sqlite")).unwrap().execute_batch(&format!("CREATE TABLE threads(id TEXT); INSERT INTO threads VALUES('{ID}')")).unwrap();
        assert!(homes.has(Provider::Codex, ID));
    }

    #[test]
    fn codex_models_are_one_per_family() {
        let temp = tempfile::tempdir().unwrap();
        let homes = Homes { claude: temp.path().into(), codex: temp.path().into() };
        assert!(homes.codex_models().is_empty());
        let model = |slug: &str, priority: i64, visibility: &str| json!({"slug": slug, "priority": priority, "visibility": visibility});
        let all = json!({"models": [model("gpt-6.1-sol", 5, "list"), model("gpt-6.2-sol", 1, "list"), model("gpt-6.2-luna", 2, "list"), model("gpt-6.2-x", 0, "hide"), model("gpt-5.5", 9, "list")]});
        fs::write(temp.path().join("models_cache.json"), all.to_string()).unwrap();
        assert_eq!(homes.codex_models(), ["gpt-6.2-sol", "gpt-6.2-luna", "gpt-5.5"]);
    }

    #[test]
    fn claude_records() {
        let temp = tempfile::tempdir().unwrap();
        let homes = Homes { claude: temp.path().into(), codex: temp.path().into() };
        let (processes, me) = (Processes::read().unwrap(), std::process::id());
        assert_eq!(homes.claude_in(&processes, me), None);
        fs::create_dir_all(temp.path().join("sessions")).unwrap();
        fs::write(temp.path().join("sessions/1.json"), json!({"pid": me, "sessionId": "s", "status": "busy", "updatedAt": 2}).to_string()).unwrap();
        // ほかのプロセスの会話は、数えない
        fs::write(temp.path().join("sessions/2.json"), json!({"pid": 1, "sessionId": "other", "updatedAt": 9}).to_string()).unwrap();
        assert_eq!(homes.claude_in(&processes, me), Some(("s".into(), Status::Busy)));
        // 終わったプロセスの記録が残っていても、開いているとは数えない
        fs::write(temp.path().join("sessions/3.json"), json!({"pid": u32::MAX, "sessionId": "over"}).to_string()).unwrap();
        assert_eq!(["s", "over", "none"].map(|id| homes.claude_open(&processes, id)), [Some(me), None, None]);
        assert!(!homes.has(Provider::Claude, "s"));
        fs::create_dir_all(temp.path().join("projects/-x")).unwrap();
        fs::write(temp.path().join("projects/-x/s.jsonl"), "").unwrap();
        assert!(homes.has(Provider::Claude, "s"));
    }
}
