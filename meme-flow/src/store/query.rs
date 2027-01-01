//! CLI と画面のための照会と、Project の表示上の所属。

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::Value;

use super::{APPLICATION, Limits, Store, VERSION, not_agent};
use crate::config::Paths;
use crate::types::*;

/// views に置く、表示上の所属の名前。後ろにエージェントの ID が付く。
const SHOWN: &str = "project:";

impl Store {
    /// 照会のために開く。何も作らず、何も書けない。まだ記録が無ければ、空のものとして読む。
    pub fn open_to_read(paths: &Paths) -> Result<Store> {
        let path = paths.db();
        if !path.try_exists()? {
            return Self::empty();
        }
        let db = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        db.busy_timeout(Duration::from_secs(10))?;
        let number = |name: &str| db.pragma_query_value(None, name, |r| r.get::<_, i64>(0));
        match number("user_version")? {
            // 別のプロセスが、いま作っている
            0 => Self::empty(),
            _ if number("application_id")? != APPLICATION => Err(Error::new("unsupported", "This is not a meme-flow database")),
            VERSION => Ok(Store { db, lock: Some(paths.lock()), caps: (&Limits::default()).into() }),
            n if n > VERSION => Err(Error::new("unsupported", "State was written by a newer meme-flow. Update meme-flow, or use another folder with MEME_FLOW_STATE_DIR")),
            _ => Err(Error::new("unsupported", "State was written by an older meme-flow. Run manager start to update it")),
        }
    }

    fn empty() -> Result<Store> {
        let db = Connection::open_in_memory()?;
        db.execute_batch(include_str!("../schema.sql"))?;
        db.execute_batch(include_str!("../worker/schema.sql"))?;
        Ok(Store { db, lock: None, caps: (&Limits::default()).into() })
    }

    /// 登録してある Project の ID。まだ使っていなければ None。
    pub fn known_project(&self, root: &Path) -> Result<Option<String>> {
        Ok(self.db.query_row("SELECT id FROM projects WHERE root=?", [root.to_string_lossy()], |r| r.get(0)).optional()?)
    }

    /// 一覧でどの Project の下に出すかだけを変える。エージェントの作業場所と権限は変わらない。None なら元に戻す。
    pub fn show_under(&mut self, by: &Principal, agent: &str, project: Option<&str>) -> Result<()> {
        not_agent(by)?;
        let name = format!("{SHOWN}{agent}");
        match project {
            Some(project) => self.save_view(&name, project),
            None => {
                self.db.execute("DELETE FROM views WHERE name=?", params![name])?;
                Ok(())
            }
        }
    }

    /// 表示上の所属を変えたエージェントの ID と、Project の名前。
    pub fn shown_under(&self) -> Result<BTreeMap<String, String>> {
        let mut query = self.db.prepare_cached("SELECT substr(name,length(?1)+1),value FROM views WHERE substr(name,1,length(?1))=?1")?;
        Ok(query.query_map([SHOWN], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?)
    }

    /// 始めた後に落ちて、結果が分からない操作。
    pub fn unknown_calls(&self) -> Result<Value> {
        self.rows("SELECT seq,agent_id,run_id,name,target,started_at FROM tool_calls WHERE state='unknown' ORDER BY seq", [])
    }
}
