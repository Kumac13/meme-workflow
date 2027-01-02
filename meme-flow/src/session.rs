//! セッションの記録(sessions/<ID>/meta.json)。

use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::error::{At, Result, failed, misuse};
use crate::product::Usage;
use crate::state::{self, State};
use crate::{clock, process};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Starting,
    Running,
    Succeeded,
    Failed,
    Stopped,
    /// 見届けるプロセスがいなくなった。読むときに決まり、記録には書かない
    Lost,
}

impl Status {
    pub fn name(self) -> &'static str {
        match self {
            Status::Starting => "starting",
            Status::Running => "running",
            Status::Succeeded => "succeeded",
            Status::Failed => "failed",
            Status::Stopped => "stopped",
            Status::Lost => "lost",
        }
    }

    /// まだ終わっていないか
    pub fn is_live(self) -> bool {
        matches!(self, Status::Starting | Status::Running)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct Meta {
    pub v: u32,
    pub id: String,
    pub kind: String,
    pub parent: Option<String>,
    pub parent_session: Option<String>,
    pub project: Option<String>,
    pub task: Option<u64>,
    pub title: String,
    pub product: String,
    pub model: String,
    pub mode: String,
    pub cwd: PathBuf,
    pub product_session: String,
    pub repo: Option<PathBuf>,
    pub branch: Option<String>,
    pub head_before: Option<String>,
    pub head_after: Option<String>,
    /// 見届けるプロセス
    pub pid: Option<i32>,
    pub pid_started: Option<String>,
    pub state: Status,
    pub exit_code: Option<i32>,
    pub error: Option<String>,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub usage: Option<Usage>,
    pub peak_context: u64,
    pub received_at: Option<String>,
    pub seen_at: Option<String>,
}

/// 対話のセッションの mode
pub const TALK: &str = "talk";

/// 見届けるプロセスが名乗るまでに許す時間(秒)
const STARTUP: i64 = 30;

impl Meta {
    /// 人が話す対話のセッションか。
    pub fn is_talk(&self) -> bool {
        self.mode == TALK
    }

    /// 終わっていなければ、見届けるプロセスの番号。
    fn watcher(&self) -> Option<i32> {
        self.pid.filter(|_| self.state.is_live())
    }

    /// 終わっていないはずなのに、見届けるプロセスがいないか。started は、その番号のプロセスの、今の開始時刻。
    fn is_lost(&self, started: Option<&str>, now: i64) -> bool {
        let gone = match self.pid {
            Some(_) => started.is_none() || started != self.pid_started.as_deref(),
            None => clock::parse(&self.started_at).is_none_or(|at| now - at > STARTUP),
        };
        self.state.is_live() && gone
    }

    /// 一覧の1行。
    pub fn row(&self) -> String {
        let task = self.task.map(|id| format!("  #{id}")).unwrap_or_default();
        let (state, took) = (self.state.name(), clock::span(self.took()));
        format!("{}  {state}  {took}  {}/{}{task}  {}", self.id, self.product, self.model, self.title)
    }

    /// 始まってからの時間。終わっていれば、終わるまで。
    pub fn took(&self) -> Duration {
        let end = self.ended_at.as_deref().and_then(clock::parse).unwrap_or_else(clock::now);
        let start = clock::parse(&self.started_at).unwrap_or(end);
        Duration::from_secs((end - start).max(0) as u64)
    }
}

pub fn new_id() -> String {
    format!("s-{}", state::stamp())
}

impl State {
    /// セッションの記録のフォルダ。無ければ、ID の誤りとして断る。
    pub fn session(&self, id: &str) -> Result<PathBuf> {
        if !state::is_plain_name(id) {
            return Err(misuse(format!("Not a session ID: {id:?}")));
        }
        let dir = self.root.join("sessions").join(id);
        if !dir.join("meta.json").exists() {
            return Err(failed(format!("Session not found: {id}. List: mflw sub list --all")));
        }
        Ok(dir)
    }

    /// 記録を読む。見届けるプロセスがいなければ、state を Lost にして返す。
    pub fn load(&self, id: &str) -> Result<Meta> {
        let meta = self.read(id)?;
        let started = meta.watcher().and_then(process::started);
        if !meta.is_lost(started.as_deref(), clock::now()) {
            return Ok(meta);
        }
        // 読んでから調べるまでの間に、普通に終わったのかもしれない
        let meta = self.read(id)?;
        let state = if meta.state.is_live() { Status::Lost } else { meta.state };
        Ok(Meta { state, ..meta })
    }

    fn read(&self, id: &str) -> Result<Meta> {
        let path = self.session(id)?.join("meta.json");
        let bytes = std::fs::read(&path).at(&path)?;
        serde_json::from_slice(&bytes).map_err(|e| failed(format!("{}: {e}", path.display())))
    }

    pub fn save(&self, meta: &Meta) -> Result<()> {
        let path = self.root.join("sessions").join(&meta.id).join("meta.json");
        let mut text = serde_json::to_string_pretty(meta).map_err(|e| failed(format!("Cannot write {}: {e}", path.display())))?;
        text.push('\n');
        state::replace(&path, text.as_bytes())
    }

    /// 報告を parent に届けた時刻を付ける。None なら、届いていないことに戻す。
    pub fn receive(&self, id: &str, at: Option<&str>) -> Result<()> {
        let meta = self.read(id)?;
        self.save(&Meta { received_at: at.map(str::to_string), ..meta })
    }

    /// すべてのセッション。新しい順。読めない記録は飛ばす。
    pub fn sessions(&self) -> Vec<Meta> {
        let entries = std::fs::read_dir(self.root.join("sessions")).into_iter().flatten().flatten();
        let mut all: Vec<Meta> = entries.filter_map(|e| self.load(e.file_name().to_str()?).ok()).collect();
        // ID はローカル時刻なので、時差が変わっても順番が狂わないよう、開始時刻で並べる
        all.sort_by_cached_key(|m| std::cmp::Reverse((clock::parse(&m.started_at), m.id.clone())));
        all
    }
}

/// テストで使う、終わったセッション。
#[cfg(test)]
pub fn sample(id: &str) -> Meta {
    serde_json::from_value(serde_json::json!({
        "v": 1, "id": id, "kind": "sub", "title": "題", "product": "claude", "model": "opus", "mode": "read", "cwd": "/work/app",
        "product_session": "u", "state": "succeeded", "peak_context": 0, "started_at": "2027-01-02T06:00:00Z", "ended_at": "2027-01-02T06:10:51Z",
    }))
    .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_without_its_supervisor_is_lost() {
        let now = clock::parse("2027-01-02T07:00:00Z").unwrap();
        let running = Meta { state: Status::Running, pid: Some(9), pid_started: Some("a".into()), ..sample("s-1") };
        assert!(!running.is_lost(Some("a"), now));
        assert!(running.is_lost(None, now) && running.is_lost(Some("b"), now));
        assert!(!sample("s-1").is_lost(None, now));
        // 名乗るまでは少し待つ
        let starting = Meta { state: Status::Starting, ..sample("s-1") };
        assert!(!starting.is_lost(None, clock::parse(&starting.started_at).unwrap() + 5) && starting.is_lost(None, now));
    }

    #[test]
    fn records_survive_and_are_listed_newest_first() {
        let dir = tempfile::tempdir().unwrap();
        let state = State { root: dir.path().into() };
        for (id, at) in [("s-old", "2027-01-02T15:00:00+09:00"), ("s-new", "2027-01-02T06:30:00Z")] {
            state.dir(format!("sessions/{id}")).unwrap();
            state.save(&Meta { started_at: at.into(), ..sample(id) }).unwrap();
        }
        state.dir("sessions/s-broken").unwrap();
        assert_eq!(state.sessions().iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["s-new", "s-old"]);
        assert!(state.load("s-old").unwrap().row().starts_with("s-old  succeeded  "));
        assert_eq!((state.load("../x").unwrap_err().code, state.load("s-none").unwrap_err().code), (2, 1));
    }
}
