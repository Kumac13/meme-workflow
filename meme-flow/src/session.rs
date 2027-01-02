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

#[derive(Clone, Debug, Deserialize, Serialize)]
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

/// 見届けるプロセスが名乗るまでに許す時間(秒)
const STARTUP: i64 = 30;

impl Meta {
    /// 終わっていないはずなのに、見届けるプロセスがいないか。
    fn is_lost(&self) -> bool {
        self.state.is_live()
            && match self.pid {
                Some(pid) => process::started(pid).is_none_or(|at| Some(at) != self.pid_started),
                None => clock::parse(&self.started_at).is_none_or(|at| clock::now() - at > STARTUP),
            }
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
        if !meta.is_lost() {
            return Ok(meta);
        }
        // 読んでから調べるまでの間に、普通に終わったのかもしれない
        let mut meta = self.read(id)?;
        if meta.state.is_live() {
            meta.state = Status::Lost;
        }
        Ok(meta)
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

    /// すべてのセッション。新しい順。読めない記録は飛ばす。
    pub fn sessions(&self) -> Vec<Meta> {
        let entries = std::fs::read_dir(self.root.join("sessions")).into_iter().flatten().flatten();
        let mut all: Vec<Meta> = entries.filter_map(|e| self.load(e.file_name().to_str()?).ok()).collect();
        // ID はローカル時刻なので、時差が変わっても順番が狂わないよう、開始時刻で並べる
        all.sort_by_cached_key(|m| std::cmp::Reverse((clock::parse(&m.started_at), m.id.clone())));
        all
    }
}
