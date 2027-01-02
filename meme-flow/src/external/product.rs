//! 製品が自分で書く記録から、会話の ID と状態を読む。形は製品の版で変わりうるので、読めなければ「分からない」にする。

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, params};
use serde_json::Value;

use super::command::which;
use super::process::{Processes, output};
use super::{Provider, Status};
use crate::config::expand;
use crate::types::{Error, Result};

pub const CODEX_TITLE: &str = "tui.terminal_title=[\"thread-id\",\"run-state\",\"activity\"]";

/// 製品の記録の置き場。
#[derive(Clone)]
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
    /// 読めなければ、無いとは決めずに失敗にする。無いとみなすと、黙って新しい会話になる。
    pub fn has(&self, provider: Provider, id: &str) -> Result<bool> {
        let found = match provider {
            Provider::Claude => self.claude_has(id).map_err(|e| e.to_string()),
            Provider::Codex => self.threads(id).map(|found| !found.is_empty()).map_err(|e| e.to_string()),
        };
        found.map_err(|why| {
            let text = format!("Whether the {} conversation {id} can be continued could not be read ({why}). Nothing was started, and the conversation is kept. Try again, or use --new", provider.as_str());
            Error { retryable: true, ..Error::unavailable(text) }
        })
    }

    /// 場所の名前の付け方は製品が決めるので、全部のフォルダから探す。
    fn claude_has(&self, id: &str) -> std::io::Result<bool> {
        let folders = match fs::read_dir(self.claude.join("projects")) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
            folders => folders?,
        };
        for folder in folders {
            let folder = folder?.path();
            if folder.is_dir() && folder.join(format!("{id}.jsonl")).try_exists()? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// 動いている Claude Code が書く、いまの会話の記録。
    fn claude_sessions(&self) -> std::io::Result<Vec<Value>> {
        match fs::read_dir(self.claude.join("sessions")) {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(vec![]),
            files => Ok(files?.flatten().filter_map(|f| serde_json::from_str(&fs::read_to_string(f.path()).ok()?).ok()).collect()),
        }
    }

    /// その会話を、いま開いているプロセス。meme-workflow の一覧や手で、続きを開いていることがある。調べられなければ失敗にする。
    pub fn opened_by(&self, provider: Provider, processes: Option<&Processes>, id: &str) -> Result<Option<u32>> {
        let found = match provider {
            Provider::Claude => match (processes, self.claude_sessions()) {
                (None, _) => Err("the running processes could not be read".to_string()),
                (_, Err(e)) => Err(e.to_string()),
                (Some(processes), Ok(sessions)) => {
                    let mut pids = sessions.iter().filter(|s| s["sessionId"] == id).filter_map(|s| u32::try_from(s["pid"].as_u64()?).ok());
                    Ok(pids.find(|p| processes.get(*p).is_some()))
                }
            },
            Provider::Codex => self.codex_lock(id),
        };
        found.map_err(|why| {
            let text = format!("Whether the {} conversation {id} is open somewhere else could not be checked ({why}), so nothing was started. Try again, or use --new", provider.as_str());
            Error { retryable: true, ..Error::unavailable(text) }
        })
    }

    /// Codex は、開いている会話のロックのファイルを開いたままにする。共有のデーモンは、画面を閉じた後も開いているので数えない。
    fn codex_lock(&self, id: &str) -> std::result::Result<Option<u32>, String> {
        let lock = self.codex.join("thread-writer-locks").join(format!("{id}.lock"));
        if !lock.try_exists().map_err(|e| e.to_string())? {
            return Ok(None);
        }
        let mut lsof = Command::new(which("lsof").unwrap_or_else(|| "/usr/sbin/lsof".into()));
        lsof.args(["-nP", "-w", "-t", "--"]).arg(&lock);
        // 開いているものが無いときも、失敗と同じ値を返す。本当の失敗なら、理由だけが出る
        let (_, out, error) = output(lsof).ok_or("lsof could not be run, or did not answer")?;
        let mut pids = out.split_whitespace().filter_map(|p| p.parse::<u32>().ok()).peekable();
        if pids.peek().is_none() && !error.trim().is_empty() {
            return Err(error.trim().to_string());
        }
        let daemon = fs::read_to_string(self.codex.join("app-server-daemon/daemon.pid")).ok();
        let daemon = daemon.and_then(|text| serde_json::from_str::<Value>(&text).ok()?["pid"].as_u64());
        Ok(pids.find(|p| Some(u64::from(*p)) != daemon))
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

    /// 動いている Claude Code が付けた、会話の名前。
    pub fn claude_name(&self, id: &str) -> Option<String> {
        let last = self.claude_sessions().ok()?.into_iter().filter(|s| s["sessionId"] == id).max_by_key(|s| s["updatedAt"].as_i64().unwrap_or(0))?;
        Some(last["name"].as_str()?.to_string())
    }

    /// その会話を動かしている Claude Code が起動した時刻。動いていなければ None。
    pub fn claude_started(&self, id: &str) -> Option<i64> {
        let alive = |s: &Value| {
            let Some(pid) = s["pid"].as_i64().and_then(|p| i32::try_from(p).ok()).filter(|p| *p > 0) else { return false };
            // 信号 0 は、居るかを調べるだけで何も送らない
            let found = unsafe { libc::kill(pid, 0) };
            found == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
        };
        let last = self.claude_sessions().ok()?.into_iter().filter(|s| s["sessionId"] == id && alive(s)).max_by_key(|s| s["updatedAt"].as_i64().unwrap_or(0))?;
        Some(last["startedAt"].as_i64().unwrap_or(0))
    }

    /// ids のうち、ロックのファイルが開かれている会話。共有のデーモンが開いているものも数える。調べられなければ None。
    pub fn codex_held(&self, ids: &[String]) -> Option<HashSet<String>> {
        let folder = self.codex.join("thread-writer-locks");
        let locks: Vec<PathBuf> = ids.iter().map(|id| folder.join(format!("{id}.lock"))).filter(|p| p.is_file()).collect();
        if locks.is_empty() {
            return Some(HashSet::new());
        }
        let mut lsof = Command::new(which("lsof").unwrap_or_else(|| "/usr/sbin/lsof".into()));
        lsof.args(["-nP", "-w", "-Fn", "--"]).args(&locks);
        let (_, out, error) = output(lsof)?;
        if out.trim().is_empty() && !error.trim().is_empty() {
            return None;
        }
        let names = out.lines().filter_map(|l| l.strip_prefix('n')?.strip_suffix(".lock")?.rsplit('/').next());
        Some(names.map(String::from).collect())
    }

    /// Codex の会話の名前、モデル、記録のファイル。名前が無ければ、title(最初の発言の全文)の先頭だけを使う。
    pub fn codex_thread(&self, id: &str) -> Option<(String, String, Option<PathBuf>)> {
        let db = open_read_only(&self.codex.join("state_5.sqlite"))?;
        let text = |r: &rusqlite::Row, at| r.get::<_, Option<String>>(at).map(Option::unwrap_or_default);
        let (name, model, path) = db.query_row("SELECT coalesce(nullif(trim(name),''),substr(title,1,200)),model,rollout_path FROM threads WHERE id=?", [id], |r| Ok((text(r, 0)?, text(r, 1)?, text(r, 2)?))).ok()?;
        Some((name, model, Some(path).filter(|p| !p.is_empty()).map(PathBuf::from)))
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

    /// root のプロセスの中で動いている Claude Code の会話。状態の書き方を知らなければ、「分からない」にする。
    pub fn claude_in(&self, processes: &Processes, root: u32) -> Option<(String, Status)> {
        let inside = self.claude_sessions().ok()?.into_iter().filter(|s| {
            let pid = s["pid"].as_u64().and_then(|p| u32::try_from(p).ok());
            // 中から起動した、画面の無い claude は、この会話ではない
            s["kind"].as_str().is_none_or(|k| k == "interactive") && pid.is_some_and(|p| processes.get(p).is_some() && processes.inside(p, root))
        });
        let last = inside.max_by_key(|s| s["updatedAt"].as_i64().unwrap_or(0))?;
        let status = match last["status"].as_str() {
            Some("busy") => Status::Busy,
            // shell は、裏の Bash だけが残っているとき
            Some("idle" | "shell") => Status::Idle,
            Some("waiting") => Status::Approval,
            _ => Status::Unknown,
        };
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

/// 読むだけで開く。無いファイルは作らず、ロック中は長く待たない。
/// 誰も開いていない WAL の DB は、読み取り専用でも普通に開くと -wal と -shm ができる。中身は全部このファイルにあるので、そのまま読む。
pub fn open_read_only(path: &Path) -> Option<Connection> {
    let mut head = [0; 20];
    File::open(path).ok()?.read_exact(&mut head).ok()?;
    let closed = head[18] == 2 && !PathBuf::from(format!("{}-wal", path.display())).exists();
    let name = path.to_str()?.replace('%', "%25").replace('?', "%3f").replace('#', "%23");
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_URI;
    let db = Connection::open_with_flags(format!("file:{name}?mode=ro{}", if closed { "&immutable=1" } else { "" }), flags).ok()?;
    db.busy_timeout(Duration::from_millis(50)).ok()?;
    Some(db)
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
        // 読めないことを、無いことにしない
        let has = |id: &str| homes.has(Provider::Codex, id).map_err(|e| (e.code, e.retryable));
        assert_eq!(has(ID), Err(("unavailable", true)));
        let db = Connection::open(temp.path().join("state_5.sqlite")).unwrap();
        assert_eq!(has(ID), Err(("unavailable", true)), "no such table");
        db.execute_batch(&format!("CREATE TABLE threads(id TEXT); INSERT INTO threads VALUES('{ID}')")).unwrap();
        assert_eq!((has(ID), has("none")), (Ok(true), Ok(false)));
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
        let me = 12;
        let processes = Processes::listed("12 1 Thu Dec 31 10:18:54 2026 test-process");
        assert_eq!(homes.claude_in(&processes, me), None);
        fs::create_dir_all(temp.path().join("sessions")).unwrap();
        // ほかのプロセスの会話は、数えない
        fs::write(temp.path().join("sessions/2.json"), json!({"pid": 1, "sessionId": "other", "updatedAt": 9}).to_string()).unwrap();
        // 知らない書き方と、項目が無いものは、発言を待っていることにしない
        for (said, status) in [
            (json!("idle"), Status::Idle), (json!("shell"), Status::Idle), (json!("waiting"), Status::Approval), (json!("new"), Status::Unknown), (json!(null), Status::Unknown),
            (json!("busy"), Status::Busy),
        ] {
            fs::write(temp.path().join("sessions/1.json"), json!({"pid": me, "sessionId": "s", "status": said, "updatedAt": 2}).to_string()).unwrap();
            assert_eq!(homes.claude_in(&processes, me), Some(("s".into(), status)), "{said}");
        }
        // 終わったプロセスの記録が残っていても、開いているとは数えない
        fs::write(temp.path().join("sessions/3.json"), json!({"pid": u32::MAX, "sessionId": "over"}).to_string()).unwrap();
        assert_eq!(["s", "over", "none"].map(|id| homes.opened_by(Provider::Claude, Some(&processes), id).unwrap()), [Some(me), None, None]);
        assert_eq!(homes.opened_by(Provider::Claude, None, "s").unwrap_err().code, "unavailable", "the processes could not be read");
        let has = || homes.has(Provider::Claude, "s").map_err(|e| e.code);
        assert_eq!(has(), Ok(false));
        fs::write(temp.path().join("projects"), "").unwrap();
        assert_eq!(has(), Err("unavailable"), "not readable as a folder");
        fs::remove_file(temp.path().join("projects")).unwrap();
        fs::create_dir_all(temp.path().join("projects/-x")).unwrap();
        fs::write(temp.path().join("projects/-x/s.jsonl"), "").unwrap();
        assert_eq!(has(), Ok(true));
    }
}
