//! 画面・CLI・管理プロセス・Runtime が共有する型。

use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// 利用者に返すエラー。code は JSON の error.code になる。
#[derive(Debug, Clone, PartialEq)]
pub struct Error {
    pub code: &'static str,
    pub message: String,
    pub retryable: bool,
}

pub type Result<T> = std::result::Result<T, Error>;

impl Error {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Error { code, message: message.into(), retryable: false }
    }
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new("invalid_input", message)
    }
    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new("not_found", message)
    }
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::new("conflict", message)
    }
    pub fn forbidden(message: impl Into<String>) -> Self {
        Self::new("forbidden", message)
    }
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new("unavailable", message)
    }
    /// 実行の世代が古い。その実行は、何も書かずに終わる。
    pub fn stale() -> Self {
        Self::new("stale", "This run is no longer the current run of the agent")
    }
    pub fn exit_code(&self) -> i32 {
        if matches!(self.code, "invalid_input" | "invalid") { 2 } else { 1 }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        let busy = matches!(e.sqlite_error_code(), Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked));
        Error { code: "unavailable", message: e.to_string(), retryable: busy }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::unavailable(e.to_string())
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Self::unavailable(format!("Unexpected JSON: {e}"))
    }
}

/// DB と JSON に同じ名前で出す列挙。
macro_rules! names {
    ($(#[$doc:meta])* $name:ident { $($(#[$vdoc:meta])* $variant:ident = $text:literal),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name { $($(#[$vdoc])* $variant),+ }

        impl $name {
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $text),+ }
            }
        }
        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(self.as_str()) }
        }
        impl serde::Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> { s.serialize_str(self.as_str()) }
        }
        impl rusqlite::types::ToSql for $name {
            fn to_sql(&self) -> rusqlite::Result<rusqlite::types::ToSqlOutput<'_>> { Ok(self.as_str().into()) }
        }
        impl rusqlite::types::FromSql for $name {
            fn column_result(value: rusqlite::types::ValueRef<'_>) -> rusqlite::types::FromSqlResult<Self> {
                match value.as_str()? {
                    $($text => Ok(Self::$variant),)+
                    _ => Err(rusqlite::types::FromSqlError::InvalidType),
                }
            }
        }
    };
}

names!(Role { Master = "master", Parent = "parent", Sub = "sub" });

names!(
    /// エージェントの実行状態。依頼の状態(RequestState)とは別に持つ。
    AgentState {
        /// 手動で止めた。届いたものは保存だけして、自動では再開しない
        Stopped = "stopped",
        Runnable = "runnable",
        Running = "running",
        /// 入力を待っている
        Idle = "idle",
        Failed = "failed",
        /// 観測できない
        Unknown = "unknown",
    }
);

names!(RequestState {
    Accepted = "accepted",
    Working = "working",
    WaitingReply = "waiting_reply",
    Done = "done",
    Failed = "failed",
    Cancelled = "cancelled",
});

impl RequestState {
    pub fn finished(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Cancelled)
    }
}

names!(EventKind {
    Request = "request",
    Question = "question",
    Reply = "reply",
    Correction = "correction",
    Progress = "progress",
    Completed = "completed",
    Failed = "failed",
    Cancel = "cancel",
    Approval = "approval",
    Monitor = "monitor",
});

names!(
    /// 誰が出したか。接続元から決め、本文の名乗りは使わない。
    Origin { Human = "human", Agent = "agent", Program = "program" }
);

names!(
    /// どこから入ったか。
    Channel { Tui = "tui", Cli = "cli", Runtime = "runtime", Manager = "manager", Email = "email" }
);

names!(RunState {
    Running = "running",
    Finished = "finished",
    Failed = "failed",
    Cancelled = "cancelled",
    /// 途中で終わった。記録から続きを行う
    Interrupted = "interrupted",
});

names!(CallState {
    Planned = "planned",
    Started = "started",
    Succeeded = "succeeded",
    Failed = "failed",
    /// 新しい入力が届いたので、実行せずに判断し直した
    Held = "held",
    /// 始めた後に落ちて、結果が分からない。自動では再実行しない
    Unknown = "unknown",
    /// 本人が確認した事実を記録した
    Reconciled = "reconciled",
});

names!(WriteOutcome {
    Applied = "applied",
    NotApplied = "not-applied",
});

names!(
    /// meme-flow が作った worktree の状態。
    TreeState {
        /// 作っている。途中で落ちたら、続きから作る
        Making = "making",
        Ready = "ready",
        /// 片付けている。途中で落ちたら、元の場所に戻す
        Saving = "saving",
        /// 片付けた。使っていた親が再開したら、元の場所に戻す
        Saved = "saved",
    }
);

names!(
    /// 届いたものが、いつ相手の入力になるか。
    Applies {
        CurrentRun = "current_run",
        NextInput = "next_input",
        WaitingResume = "waiting_resume",
    }
);

/// 操作の主体。
#[derive(Debug, Clone, PartialEq)]
pub enum Principal {
    /// 本人。端末を持つ接続だけ
    Human,
    /// 実行中のエージェント。Runtime だけが作る
    Agent { id: String },
    /// 端末の無いコマンドや、別の AI の道具からの呼び出し
    Program,
}

impl Principal {
    pub fn origin(&self) -> Origin {
        match self {
            Self::Human => Origin::Human,
            Self::Agent { .. } => Origin::Agent,
            Self::Program => Origin::Program,
        }
    }
    /// 依頼キーと既読位置を分ける単位。
    pub fn key(&self) -> String {
        match self {
            Self::Agent { id } => format!("agent:{id}"),
            other => other.origin().as_str().to_string(),
        }
    }
}

/// 会話の中身。モデルの製品に依らない形で保存する。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Block {
    Text { text: String },
    ToolCall { id: String, name: String, input: Value },
    ToolResult { id: String, text: String, error: bool },
    /// その製品に、次の入力でそのまま返すもの(署名付きの思考など)
    Opaque { provider: String, value: Value },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub assistant: bool,
    pub blocks: Vec<Block>,
}

pub fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

pub fn digest(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// 現行と同じ JSON の外側。
pub fn envelope(result: &Result<Value>) -> Value {
    match result {
        Ok(data) => json!({"v": 1, "ok": true, "data": data}),
        Err(e) => json!({"v": 1, "ok": false, "error": {"code": e.code, "message": e.message, "retryable": e.retryable}}),
    }
}
