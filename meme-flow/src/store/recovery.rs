//! 自動で結果を確かめられない書き込みに、本人が確認した事実を残す。

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};

use super::Store;
use crate::tools::recovery_version;
use crate::types::{Error, Principal, Result, WriteOutcome, digest, now_ms};

pub struct WriteConfirmation<'a> {
    pub run_id: &'a str,
    pub target: &'a str,
    pub current_version: &'a str,
    pub outcome: WriteOutcome,
    pub evidence: &'a str,
}

#[derive(Serialize)]
struct UnknownWrite {
    seq: i64,
    run_id: String,
    agent_id: String,
    call_id: String,
    target: String,
    target_version: String,
    intended_version: Option<String>,
}

impl Store {
    pub fn show_unknown_write(&self, by: &Principal, seq: i64) -> Result<Value> {
        only_user(by)?;
        let write = unknown_write(&self.db, seq)?;
        let current = recovery_version(&write.target)?;
        Ok(json!({"write": write, "state": "unknown", "current_version": current}))
    }

    pub fn record_write_confirmation(&mut self, by: &Principal, seq: i64, fact: WriteConfirmation<'_>) -> Result<Value> {
        only_user(by)?;
        if fact.evidence.trim().is_empty() {
            return Err(Error::invalid("Describe the evidence you checked for the write outcome"));
        }
        let tx = self.tx()?;
        let write = unknown_write(&tx, seq)?;
        if write.run_id != fact.run_id {
            return Err(Error::conflict("The write does not belong to that run"));
        }
        if write.target != fact.target {
            return Err(Error::conflict("The write does not belong to that target. Use the exact path reported by show"));
        }
        let current = recovery_version(&write.target)?;
        if current != fact.current_version {
            return Err(Error::conflict(format!("The target is now at version {current}. Inspect the write again")));
        }
        // 保留を解く根拠を残す。操作の結果を自動で成功にしたり、保留済みの呼び出しを動かしたりしない。
        let confirmation = json!({
            "origin": "human", "outcome": fact.outcome, "evidence": fact.evidence,
            "current_version": current, "recorded_at": now_ms(),
        });
        tx.execute("UPDATE tool_calls SET state='reconciled',result=? WHERE seq=?", params![confirmation.to_string(), seq])?;
        tx.commit()?;
        Ok(json!({"write": write, "state": "reconciled", "confirmation": confirmation}))
    }
}

fn only_user(by: &Principal) -> Result<()> {
    if *by == Principal::Human { Ok(()) } else { Err(Error::forbidden("Only the user can reconcile an unknown write from a terminal")) }
}

fn unknown_write(db: &Connection, seq: i64) -> Result<UnknownWrite> {
    db.query_row(
        "SELECT run_id,agent_id,call_id,target,target_version,input FROM tool_calls WHERE seq=? AND name='write_file' AND state='unknown'",
        [seq],
        |row| {
            let input: String = row.get(5)?;
            let intended_version = serde_json::from_str::<Value>(&input).ok()
                .and_then(|input| input["content"].as_str().map(|content| digest(content.as_bytes())));
            Ok(UnknownWrite {
                seq, run_id: row.get(0)?, agent_id: row.get(1)?, call_id: row.get(2)?, target: row.get(3)?,
                target_version: row.get(4)?, intended_version,
            })
        },
    ).optional()?.ok_or_else(|| Error::not_found(format!("No unknown write with sequence {seq}")))
}
