//! edit を始める前に、親が Task を読み直した結果(--task-report)。

use serde::Deserialize;
use serde_json::Value;

use crate::types::{Error, Result};

/// 渡す形。プロンプトの説明、エラー、ヘルプで同じものを見せる。
pub const SHAPE: &str = r#"{"id":NUMBER,"phase":"start","before":"STATE","after":"next","confirmed":true,"read_at":"2027-01-01T00:00:00Z"}"#;
const BEFORE: [&str; 6] = ["inbox", "open", "next", "waiting", "scheduled", "someday"];

/// 読み直した結果。誰が読んだかは本文からは取らず、予約のときに接続元から決める。
#[derive(Debug, Clone, PartialEq)]
pub struct Reading {
    pub task: i64,
    pub before: String,
    /// 読んだ時刻。時差の無い文は UTC とみなす
    pub read_at: String,
    /// Task の版。分かるときだけ
    pub version: Option<String>,
}

impl Reading {
    /// next になったことを確かめた記録だけを受け付ける。知らない項目(誰が読んだかの名乗りなど)は使わない。
    pub fn parse(text: &str) -> Result<Reading> {
        #[derive(Deserialize)]
        struct Given {
            id: i64,
            phase: String,
            before: String,
            after: String,
            confirmed: bool,
            read_at: String,
            version: Option<Value>,
        }
        let wrong = |why: &str| Error::new("invalid", format!("--task-report {why}. Expected {SHAPE}, with version if known"));
        let given: Given = serde_json::from_str(text).map_err(|e| wrong(&format!("could not be read ({e})")))?;
        if given.phase != "start" || given.after != "next" || !given.confirmed || !BEFORE.contains(&given.before.as_str()) {
            return Err(wrong("must confirm that the Task is next before the work starts"));
        }
        // SQLite の日付の関数は、数だけの文や now も日付として読む
        let date = given.read_at.as_bytes();
        if date.len() < 16 || !date[..4].iter().all(u8::is_ascii_digit) || date[4] != b'-' {
            return Err(wrong("needs the date and time of the reading in read_at"));
        }
        let version = match given.version {
            None | Some(Value::Null) => None,
            Some(Value::String(version)) => Some(version),
            Some(other) => Some(other.to_string()),
        };
        Ok(Reading { task: given.id, before: given.before, read_at: given.read_at, version })
    }
}
