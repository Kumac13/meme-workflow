//! 会話の前に置く指示とツール。
//!
//! モデルが返した思考は、その前にあった指示・ツール・会話の全部に結び付いていて、どれかを変えて送り返すと接続先に断られる。
//! そこで、会話の最初に送ったものを記録して、同じものを送り続ける。分岐した会話にも写す。

use rusqlite::{Connection, OptionalExtension, params};

use super::{Claim, Store, append, guard};
use crate::model::ToolSpec;
use crate::types::*;

/// モデルに送る、会話の前の部分。
#[derive(Debug, Clone, PartialEq)]
pub struct Prefix {
    pub system: String,
    pub tools: Vec<ToolSpec>,
}

impl Store {
    /// この実行で送る前置き。parts と tools は、いまの設定から作ったもの。会話の最後が入力のときに呼ぶ。
    /// 指示が変わっていれば、変わった部分を会話の後ろに足す。
    /// ツールが変わっていれば、前の思考を会話から除いて、いまのツールに替える。ツールの結果を返す途中では思考を除けないので、次の実行まで前のものを使う。
    pub fn prefix(&mut self, claim: &Claim, parts: &[String], tools: &[ToolSpec]) -> Result<Prefix> {
        let (now, me) = (now_ms(), claim.agent.id.as_str());
        let tx = self.tx()?;
        guard(&tx, claim)?;
        let sent: Option<(String, String, String)> =
            tx.query_row("SELECT system,tools,told FROM prefixes WHERE agent_id=?", [me], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
        let last: Option<String> =
            tx.query_row("SELECT blocks FROM messages WHERE agent_id=? AND role='assistant' ORDER BY seq DESC LIMIT 1", [me], |r| r.get(0)).optional()?;
        let current = serde_json::to_string(tools)?;
        let (Some((system, before, told)), Some(last)) = (sent, last) else {
            // まだ何も答えていないので、変えてよい
            let system = parts.join("\n\n");
            tx.execute(
                "INSERT OR REPLACE INTO prefixes(agent_id,system,tools,told) VALUES(?,?,?,?)",
                params![me, system, current, serde_json::to_string(parts)?],
            )?;
            tx.commit()?;
            return Ok(Prefix { system, tools: tools.to_vec() });
        };
        if let Some(text) = changes(&serde_json::from_str::<Vec<String>>(&told)?, parts) {
            append(&tx, claim, "user", &[Block::Text { text }], &[], now)?;
            tx.execute("UPDATE prefixes SET told=? WHERE agent_id=?", params![serde_json::to_string(parts)?, me])?;
        }
        let calling = serde_json::from_str::<Vec<Block>>(&last)?.iter().any(|b| matches!(b, Block::ToolCall { .. }));
        let replace = before != current && !calling;
        if replace {
            forget_thinking(&tx, me)?;
            tx.execute("UPDATE prefixes SET tools=? WHERE agent_id=?", params![current, me])?;
        }
        tx.commit()?;
        Ok(Prefix { system, tools: if replace { tools.to_vec() } else { serde_json::from_str(&before)? } })
    }
}

/// 伝えてある told から変わった部分を、モデルに伝える文。部分は、最初の行で見分ける。
fn changes(told: &[String], parts: &[String]) -> Option<String> {
    let first = |part: &String| part.lines().next().unwrap_or_default().to_string();
    let changed: Vec<&str> = parts.iter().filter(|p| !told.contains(p)).map(String::as_str).collect();
    let gone: Vec<String> = told.iter().map(first).filter(|line| !parts.iter().any(|p| first(p) == *line)).collect();
    if changed.is_empty() && gone.is_empty() {
        return None;
    }
    let mut out = String::from("[meme-flow] Your instructions have changed.");
    if !gone.is_empty() {
        out += &format!(" The parts that begin with these lines no longer apply: {}.", gone.join("; "));
    }
    if !changed.is_empty() {
        out += &format!(" Each part below replaces the earlier part that begins with the same line.\n\n{}", changed.join("\n\n"));
    }
    Some(out)
}

/// 会話から、モデルに返すための思考を全部除く。一部だけを除くと、残りも断られる。
fn forget_thinking(db: &Connection, agent: &str) -> Result<()> {
    let rows: Vec<(i64, String)> = db
        .prepare("SELECT seq,blocks FROM messages WHERE agent_id=? AND role='assistant'")?
        .query_map([agent], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    for (seq, blocks) in rows {
        let mut blocks: Vec<Block> = serde_json::from_str(&blocks)?;
        let all = blocks.len();
        blocks.retain(|b| !matches!(b, Block::Opaque { .. }));
        if blocks.len() < all {
            db.execute("UPDATE messages SET blocks=? WHERE seq=?", params![serde_json::to_string(&blocks)?, seq])?;
        }
    }
    Ok(())
}

/// 会話を写した先でも、同じ前置きを送る。
pub(super) fn copy_prefix(db: &Connection, from: &str, to: &str) -> Result<()> {
    db.execute("INSERT INTO prefixes(agent_id,system,tools,told) SELECT ?,system,tools,told FROM prefixes WHERE agent_id=?", [to, from])?;
    Ok(())
}
