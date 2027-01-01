//! meme-flow が作った git の worktree の記録。git とファイルは worker::worktree が扱う。

use rusqlite::{Connection, OptionalExtension, Row, named_params, params};

use super::{LINE, Store};
use crate::types::*;

/// やり直す間隔(ミリ秒)。続けて失敗すると、倍にしていく。
const RETRY: i64 = 60_000;
const RETRY_MAX: i64 = 3_600_000;

#[derive(Debug, Clone)]
pub struct Tree {
    pub id: String,
    /// 依頼の無い仕事のために作ったものでは None
    pub request_id: Option<String>,
    pub path: String,
    pub main: String,
    /// refs/heads/…。無ければ空
    pub branch: String,
    pub head: String,
    pub state: TreeState,
}

pub struct NewTree<'a> {
    pub agent: &'a str,
    pub request: Option<&'a str>,
    pub path: &'a str,
    pub main: &'a str,
    pub branch: &'a str,
    pub head: &'a str,
}

/// worktree を、いま誰かが使っているか。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Use {
    /// 止めていない親が使う
    Open,
    /// 使った親がすべて止まっていて、動いている担当もいない
    Over,
    /// 止めたばかりか、担当が動いているか、meme-flow の外の会話が使った。終わったとは決めない
    Unclear,
}

fn tree_row(r: &Row) -> rusqlite::Result<Tree> {
    Ok(Tree {
        id: r.get("id")?,
        request_id: r.get("request_id")?,
        path: r.get("path")?,
        main: r.get("main")?,
        branch: r.get("branch")?,
        head: r.get("head")?,
        state: r.get("state")?,
    })
}

/// 使っている親。作った親、依頼をいま受け持つ親、中で担当を動かした親、中を作業場所にする親と、それぞれの交代先と引き継ぎ先。
const USERS: &str = "WITH RECURSIVE users(id) AS (
    SELECT agent_id FROM worktrees WHERE id=:id
    UNION SELECT r.agent_id FROM requests r JOIN worktrees t ON t.request_id=r.id WHERE t.id=:id
    UNION SELECT a.owner_id FROM dispatches d JOIN agents a ON a.id=d.worker_id
        WHERE a.owner_id IS NOT NULL AND substr(d.checkout||'/',1,length(:path)+1)=:path||'/'
    UNION SELECT id FROM agents WHERE role<>'sub' AND substr(cwd||'/',1,length(:path)+1)=:path||'/'
    UNION SELECT a.transferred_to FROM users u JOIN agents a ON a.id=u.id WHERE a.transferred_to IS NOT NULL
    UNION SELECT h.agent_id FROM users u JOIN handoffs h ON h.source_agent=u.id)";

fn usage(db: &Connection, t: &Tree, grace: i64) -> Result<Use> {
    let sql = format!(
        "{USERS} SELECT EXISTS(SELECT 1 FROM users u JOIN agents a ON a.id=u.id WHERE a.state<>'stopped'),
            EXISTS(SELECT 1 FROM users u JOIN agents a ON a.id=u.id WHERE a.state_since>:settled)
            OR EXISTS(SELECT 1 FROM dispatches d LEFT JOIN agents a ON a.id=d.worker_id
                WHERE substr(d.checkout||'/',1,length(:path)+1)=:path||'/' AND (a.id IS NULL OR d.state IN ('starting','running','stopping','unknown')))"
    );
    let given = named_params! {":id": t.id, ":path": t.path, ":settled": now_ms() - grace * 1000};
    Ok(match db.query_row(&sql, given, |r| Ok((r.get(0)?, r.get(1)?)))? {
        (true, _) => Use::Open,
        (false, true) => Use::Unclear,
        (false, false) => Use::Over,
    })
}

impl Store {
    /// worktree を作る予約。作るのはこの後。
    pub fn reserve_tree(&mut self, new: &NewTree) -> Result<Tree> {
        let id = new_id();
        let made = self.db.execute(
            "INSERT OR IGNORE INTO worktrees(id,agent_id,request_id,path,main,branch,head,state) VALUES(?,?,?,?,?,?,?,'making')",
            params![id, new.agent, new.request, new.path, new.main, new.branch, new.head],
        )?;
        if made == 0 {
            return Err(Error::conflict(format!("{} is the worktree of other work. Choose another name", new.path)));
        }
        self.tree(&id)
    }

    pub fn tree(&self, id: &str) -> Result<Tree> {
        self.find_tree("id=?", [id])?.ok_or_else(|| Error::not_found("This worktree is no longer recorded"))
    }

    pub fn tree_of_request(&self, request: &str, main: &str) -> Result<Option<Tree>> {
        self.find_tree("request_id=? AND main=?", [request, main])
    }

    /// 親が、依頼の無い仕事のために path に作ったもの。交代する前の担い手のものも含む。
    pub fn tree_of_parent(&self, parent: &str, path: &str) -> Result<Option<Tree>> {
        self.find_tree(&format!("agent_id IN {LINE} AND path=?2 AND request_id IS NULL"), [parent, path])
    }

    /// path が入っている worktree。
    pub fn tree_at(&self, path: &str) -> Result<Option<Tree>> {
        self.find_tree("substr(?||'/',1,length(path)+1)=path||'/'", [path])
    }

    fn find_tree(&self, condition: &str, given: impl rusqlite::Params) -> Result<Option<Tree>> {
        Ok(self.db.query_row(&format!("SELECT * FROM worktrees WHERE {condition}"), given, tree_row).optional()?)
    }

    /// 片付けか復元を調べる番の worktree。失敗したものは、間を空ける。
    pub fn trees_due(&self) -> Result<Vec<Tree>> {
        let mut query = self.db.prepare_cached("SELECT * FROM worktrees WHERE retry_at<=? ORDER BY rowid")?;
        Ok(query.query_map([now_ms()], tree_row)?.collect::<rusqlite::Result<_>>()?)
    }

    /// grace は、親が止まってから、終わったとみなすまでの秒数。
    pub fn tree_use(&self, t: &Tree, grace: i64) -> Result<Use> {
        usage(&self.db, t, grace)
    }

    /// 片付けを始める。調べている間に使われ始めていれば false。
    pub fn save_tree(&mut self, t: &Tree, grace: i64) -> Result<bool> {
        let tx = self.tx()?;
        if usage(&tx, t, grace)? != Use::Over {
            return Ok(false);
        }
        let changed = tx.execute("UPDATE worktrees SET state='saving',branch=?,head=? WHERE id=? AND state='ready'", params![t.branch, t.head, t.id])?;
        tx.commit()?;
        Ok(changed > 0)
    }

    pub fn tree_saved(&mut self, id: &str) -> Result<()> {
        self.db.execute("UPDATE worktrees SET state='saved',tries=0,retry_at=0,note='' WHERE id=?", [id])?;
        Ok(())
    }

    pub fn tree_ready(&mut self, id: &str) -> Result<()> {
        self.db.execute("UPDATE worktrees SET state='ready' WHERE id=?", [id])?;
        Ok(())
    }

    pub fn tree_failed(&mut self, id: &str, why: &str) -> Result<()> {
        self.db.execute(
            "UPDATE worktrees SET tries=tries+1,retry_at=?1+min(?2,?3*(1<<min(tries,10))),note=?4 WHERE id=?5",
            params![now_ms(), RETRY_MAX, RETRY, why, id],
        )?;
        Ok(())
    }

    /// 作れなかったか、人が消した worktree を、記録から外す。
    pub fn forget_tree(&mut self, id: &str) -> Result<()> {
        self.db.execute("DELETE FROM worktrees WHERE id=?", [id])?;
        Ok(())
    }
}
