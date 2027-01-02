//! 実行履歴(events.jsonl)。セッションが終わったときに、製品の出力から作る。

use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::{At, Result, failed};
use crate::product::{Content, Product};
use crate::scrub;
use crate::session::Meta;
use crate::state::{self, State};

/// これより長い文は、先頭だけを入れ、全文をファイルに置く(文字数)
const WHOLE: usize = 4000;
const HEAD: usize = 1000;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    User,
    Assistant,
    ToolCall,
    ToolResult,
    Error,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::User => "user",
            Kind::Assistant => "assistant",
            Kind::ToolCall => "tool_call",
            Kind::ToolResult => "tool_result",
            Kind::Error => "error",
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Event {
    pub n: usize,
    pub at: String,
    pub kind: Kind,
    /// human、agent、program
    pub origin: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    pub text: String,
    /// 切る前の文字数
    pub chars: usize,
    /// 全文の場所。セッションのフォルダからの相対パス
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    pub full: Option<String>,
}

/// raw.jsonl から作る。前に作ったものがあれば作り直す。
pub fn build(state: &State, meta: &Meta) -> Result<()> {
    let dir = state.session(&meta.id)?;
    let outputs = state.dir(Path::new("sessions").join(&meta.id).join("outputs"))?;
    tidy(&outputs)?;

    let mut lines = String::new();
    let mut n = 0;
    let mut add = |at: &str, kind: Kind, origin: &str, tool: Option<String>, content: Content| -> Result<()> {
        n += 1;
        let text = match content {
            Content::Text(text) => scrub::text(&text),
            Content::Input(value) => scrub::value(value).to_string(),
        };
        let chars = text.chars().count();
        let (text, full) = if chars > WHOLE {
            let name = format!("e{n}.txt");
            state::replace(&outputs.join(&name), text.as_bytes())?;
            (text.chars().take(HEAD).collect(), Some(format!("outputs/{name}")))
        } else {
            (text, None)
        };
        let event = Event { n, at: at.into(), kind, origin: origin.into(), tool, text, chars, full };
        lines.push_str(&serde_json::to_string(&event).map_err(|e| failed(format!("Cannot write an event: {e}")))?);
        lines.push('\n');
        Ok(())
    };

    // コンテクストの全文は入れない。同じ前提が、検索に何度も当たるため
    let request = dir.join("request.md");
    let request = String::from_utf8_lossy(&fs::read(&request).at(&request)?).into_owned();
    let asked_by = if meta.parent_session.is_some() { "agent" } else { "human" };
    let mut at = meta.started_at.clone();
    // 対話の依頼は、人の発言として会話の中にある
    if !meta.is_talk() {
        add(&at, Kind::User, asked_by, None, Content::Text(request))?;
    }

    let raw = dir.join("raw.jsonl");
    // 製品を起動できなかったときは、出力が無い
    if raw.exists() {
        let mut reader = BufReader::new(File::open(&raw).at(&raw)?);
        let product = Product::parse(&meta.product)?;
        let mut narrator = if meta.is_talk() { product.record_narrator() } else { product.narrator() };
        let mut line = Vec::new();
        while reader.read_until(b'\n', &mut line).at(&raw)? > 0 {
            for said in narrator.line(&line) {
                // 時刻の無い行は、直前のものと同じとみなす
                at = said.at.unwrap_or(at);
                let origin = match said.kind {
                    Kind::ToolResult | Kind::Error => "program",
                    Kind::User => "human",
                    Kind::Assistant | Kind::ToolCall => "agent",
                };
                add(&at, said.kind, origin, said.tool, said.content)?;
            }
            line.clear();
        }
    }
    state::replace(&dir.join("events.jsonl"), lines.as_bytes())
}

/// 前に作った全文を消し、run が退避した出力の秘密の値を伏せる。
fn tidy(outputs: &Path) -> Result<()> {
    for entry in fs::read_dir(outputs).at(outputs)?.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let number = name.strip_prefix('e').and_then(|rest| rest.strip_suffix(".txt"));
        if number.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
            fs::remove_file(&path).at(&path)?;
        } else if path.is_file() {
            let text = fs::read(&path).at(&path)?;
            if let std::borrow::Cow::Owned(masked) = scrub::bytes(&text) {
                state::replace(&path, &masked)?;
            }
        }
    }
    Ok(())
}

/// 読めない行は飛ばす。まだ作られていなければ None。
pub fn read(dir: &Path) -> Option<Vec<Event>> {
    let text = fs::read(dir.join("events.jsonl")).ok()?;
    Some(text.split(|b| *b == b'\n').filter_map(|line| serde_json::from_slice(line).ok()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::sample;
    use serde_json::json;

    fn built(meta: &Meta, request: &str, raw: &str, run: &[u8]) -> (tempfile::TempDir, Vec<Event>) {
        let root = tempfile::tempdir().unwrap();
        let state = State { root: root.path().into() };
        let outputs = state.dir(format!("sessions/{}/outputs", meta.id)).unwrap();
        let dir = outputs.parent().unwrap();
        state.save(meta).unwrap();
        fs::write(dir.join("request.md"), request).unwrap();
        fs::write(dir.join("raw.jsonl"), raw).unwrap();
        fs::write(outputs.join("20270102-153012-4f2a.txt"), run).unwrap();
        // 2回作っても同じになる
        build(&state, meta).unwrap();
        fs::write(outputs.join("e99.txt"), "前に作ったもの").unwrap();
        build(&state, meta).unwrap();
        assert!(!outputs.join("e99.txt").exists());
        let events = read(dir).unwrap();
        (root, events)
    }

    fn result(text: &str) -> String {
        let call = json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "t", "name": "Bash", "input": {"command": "a"}}]}});
        let block = json!({"type": "tool_result", "tool_use_id": "t", "content": text});
        format!("{call}\n{{broken\n\u{0}\n{}\n", json!({"type": "user", "message": {"content": [block]}}))
    }

    #[test]
    fn a_real_session_becomes_a_numbered_history() {
        let meta = Meta { parent_session: Some("s-0".into()), ..sample("s-1") };
        let (_root, events) = built(&meta, "依頼の原文", include_str!("testdata/claude/read.jsonl"), b"ok\n");
        assert_eq!(events.iter().map(|e| e.n).collect::<Vec<_>>(), [1, 2, 3, 4, 5, 6]);
        let origins: Vec<_> = events.iter().map(|e| e.origin.as_str()).collect();
        assert_eq!(origins, ["agent", "agent", "program", "agent", "program", "agent"]);
        assert_eq!((events[0].kind, events[0].text.as_str()), (Kind::User, "依頼の原文"));
        assert!(events[5].text.starts_with("## 結論"));
    }

    #[test]
    fn a_talk_starts_with_what_was_said_in_it() {
        let meta = Meta { mode: "talk".into(), ..sample("s-1") };
        let (_root, events) = built(&meta, "対話", include_str!("testdata/claude/talk.jsonl"), b"");
        assert_eq!((events.len(), events[0].text.as_str()), (5, "待ちます"));
        assert_eq!((events[1].origin.as_str(), events[1].text.as_str()), ("human", "ファイルを読んで"));
    }

    #[test]
    fn long_text_moves_to_a_file_and_broken_lines_are_skipped() {
        let long = "あ".repeat(4001);
        let (root, events) = built(&sample("s-1"), "x", &result(&long), b"");
        let event = &events[2];
        assert_eq!((events.len(), event.text.chars().count(), event.chars), (3, 1000, 4001));
        let full = root.path().join("sessions/s-1").join(event.full.as_ref().unwrap());
        assert_eq!(fs::read_to_string(full).unwrap(), long);
        assert_eq!((events[0].origin.as_str(), event.at.as_str()), ("human", sample("s-1").started_at.as_str()));
        let (_root, events) = built(&sample("s-1"), "x", &result(&"あ".repeat(4000)), b"");
        assert_eq!((events[2].text.chars().count(), &events[2].full), (4000, &None));
    }

    #[test]
    fn secrets_reach_neither_the_history_nor_the_saved_outputs() {
        let token = format!("ghp_{}", "s3cr3t".repeat(4));
        let key = format!("-----BEGIN {0}-----\nMIIEs3cr3t\n-----END {0}-----", "PRIVATE KEY");
        let long = format!("{}\nAPI_KEY={token}\n{key}\n", "x\n".repeat(3000));
        let run = [b"\xff password: s3cr3tvalue\n", key.as_bytes()].concat();
        let (root, _) = built(&sample("s-1"), &format!("password=\"s3cr3t pass\"\n{key}"), &result(&long), &run);
        let dir = root.path().join("sessions/s-1");
        for name in ["events.jsonl", "outputs/e3.txt", "outputs/20270102-153012-4f2a.txt"] {
            let text = String::from_utf8_lossy(&fs::read(dir.join(name)).unwrap()).into_owned();
            assert!(!text.contains("s3cr3t") && text.contains("[redacted]"), "{name}");
        }
        // 元の出力は加工しない
        assert!(fs::read_to_string(dir.join("raw.jsonl")).unwrap().contains(&token));
    }
}
