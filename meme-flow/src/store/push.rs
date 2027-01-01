//! 製品の親に新着を渡した記録。見せたこと(提示)と、読んだと分かったこと(受領)を分ける。
//! 待っている親を動かすための知らせも、送る前にここへ残す。

use std::collections::HashMap;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, Row, params};

use super::external::{guard, settle};
use super::flow::{Draft, insert};
use super::{APPLICATION, Claim, EVENT, Event, Limits, Store, VERSION, event_row, render, strings};
use crate::config::Paths;
use crate::types::*;

/// hook が、ほかの書き込みを待つ時間。製品の仕事を止めないよう、短くする。
const BUSY: Duration = Duration::from_millis(300);
/// 終わる直前に、続けて引き止める回数の上限。Claude Code は、ほかの hook の分も合わせて8回で打ち切る。
const CONTINUES: i64 = 4;
/// 知らせが届くのを待つ時間。過ぎたら、届かなかったとみなす。
pub const ACCEPT_MS: i64 = 20_000;
/// まだ見せていないもの。前の起動に見せたきりで、読んだか分からないものも含む。?1 は親、?2 はいまの起動。
const PENDING: &str = "d.agent_id=?1 AND d.moved_at IS NULL AND d.handled_at IS NULL
    AND (d.presented_run IS NULL OR (d.presented_run<>?2 AND d.received_at IS NULL))";

/// external_unproven の whole の値。Codex のツールの後の hook が、全文を見せたもの。並んだツールの hook は、モデルが読む前に動く。
/// 次の発言か、ターンの終わりの hook が動けば、もう読んである。
const UNREAD_YET: i64 = 2;

/// hook が動いた時点。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moment {
    /// 会話が開いた。何も見せない
    Start,
    /// ツールの後で、次にモデルを呼ぶ前
    Working,
    /// 終わる直前
    Ending,
    /// 発言が送られた
    Prompt,
}

pub struct Hook<'a> {
    pub moment: Moment,
    /// 前に見せたものを、モデルがもう読んだと言えるか
    pub read_before: bool,
    /// 送られた発言。こちらの知らせなら、その ID が入っている
    pub prompt: &'a str,
    /// 1回に見せられる長さと、その数え方
    pub room: usize,
    pub size: fn(&str) -> usize,
}

/// 見せるもの。
#[derive(Debug, Default, PartialEq)]
pub struct Shown {
    pub texts: Vec<String>,
    /// 最後に見せたものの seq
    pub through: i64,
    /// 入りきらなかった数
    pub left: usize,
}

/// 新着のある親と、知らせの進み。
#[derive(Debug, Clone, Default)]
pub struct Waiting {
    pub agent: String,
    pub project: String,
    /// この起動で hook が動いたことがある
    pub hooked: bool,
    pub sent_at: Option<i64>,
    pub arrived_at: Option<i64>,
    pub attempts: i64,
    pub told: bool,
}

/// 表を、最初に使うときに作る。
pub(super) fn prepare(db: &Connection) -> Result<()> {
    if !has_push(db)? {
        db.execute_batch(include_str!("../external/push.sql"))?;
    }
    Ok(())
}

fn has_push(db: &Connection) -> Result<bool> {
    Ok(db.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='external_unproven')", [], |r| r.get(0))?)
}

/// まだ受け取っていないものを、`events` で全文出す。この起動の hook が全文を見せたものは、そのままにする(UNREAD_YET も、ターンが終われば読んだと言える)。
pub(super) fn shown_whole(db: &Connection, claim: &Claim) -> Result<()> {
    db.execute(
        "INSERT INTO external_unproven(event_id,agent_id,whole) SELECT d.event_id,d.agent_id,1 FROM deliveries d
         WHERE d.agent_id=?1 AND d.moved_at IS NULL AND d.received_at IS NULL
         AND (d.presented_run IS NOT ?2 OR EXISTS(SELECT 1 FROM external_unproven u WHERE u.event_id=d.event_id AND u.agent_id=?1))
         ON CONFLICT DO UPDATE SET whole=1 WHERE whole<>?3",
        params![claim.agent.id, claim.run, UNREAD_YET],
    )?;
    Ok(())
}

/// 依頼 request のもので、途中までしか見せていないものがあるか。
pub(super) fn cut_short(db: &Connection, me: &str, request: &str) -> Result<bool> {
    Ok(has_push(db)?
        && db.query_row(
            "SELECT EXISTS(SELECT 1 FROM external_unproven u JOIN events e ON e.id=u.event_id JOIN deliveries d ON d.event_id=u.event_id AND d.agent_id=u.agent_id
             WHERE u.agent_id=? AND u.whole=0 AND d.moved_at IS NULL AND d.received_at IS NULL AND e.request_id=?)",
            [me, request],
            |r| r.get(0),
        )?)
}

impl Store {
    /// hook のために開く。記録がまだ無ければ None で、何も作らない。混んでいれば、長く待たずに失敗にする。
    pub fn open_for_hook(paths: &Paths) -> Result<Option<Store>> {
        if !paths.db().try_exists()? {
            return Ok(None);
        }
        let db = Connection::open_with_flags(paths.db(), OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        db.busy_timeout(BUSY)?;
        db.pragma_update(None, "foreign_keys", true)?;
        let number = |name: &str| db.pragma_query_value(None, name, |r| r.get::<_, i64>(0));
        let known = number("user_version")? == VERSION && number("application_id")? == APPLICATION;
        Ok(known.then(|| Store { db, lock: Some(paths.lock()), caps: (&Limits::default()).into() }))
    }

    /// 会話の ID がまだ分からない起動(Codex の新しい会話)に、最初に hook を動かした会話を結ぶ。
    pub fn adopt(&mut self, claim: &Claim, conversation: &str) -> Result<bool> {
        let changed = self.db.execute(
            "UPDATE external_sessions SET conversation_id=?1 WHERE agent_id=?2 AND run_id=?3 AND conversation_id IS NULL
             AND NOT EXISTS(SELECT 1 FROM external_sessions o WHERE o.provider=external_sessions.provider AND o.conversation_id=?1)",
            params![conversation, claim.agent.id, claim.run],
        )?;
        Ok(changed == 1)
    }

    /// hook が動いた。前に見せたものの受領を残し、新着のうち入るだけを提示済みにして返す。判定と記録は1つのトランザクションで行う。
    pub fn hooked(&mut self, claim: &Claim, hook: &Hook) -> Result<Shown> {
        prepare(&self.db)?;
        let (now, me) = (now_ms(), claim.agent.id.as_str());
        if hook.moment == Moment::Working && self.quiet(claim)? {
            return Ok(Shown::default()); // 書き込みのロックを取らずに済ませる
        }
        let tx = self.tx()?;
        guard(&tx, claim)?;
        tx.execute(
            "INSERT INTO external_push(agent_id,run_id) VALUES(?1,?2) ON CONFLICT(agent_id) DO UPDATE SET
                run_id=?2,continued=0,wake_id=NULL,sent_at=NULL,arrived_at=NULL,attempts=0,told=0 WHERE run_id<>?2",
            params![me, claim.run],
        )?;
        if hook.read_before {
            tx.execute(
                "UPDATE deliveries SET received_at=?1 WHERE agent_id=?2 AND moved_at IS NULL AND received_at IS NULL AND presented_run=?3
                 AND event_id NOT IN (SELECT event_id FROM external_unproven WHERE agent_id=?2 AND whole<>?4)",
                params![now, me, claim.run, UNREAD_YET],
            )?;
            settle(&tx, me, now)?;
        }
        match hook.moment {
            Moment::Start => {
                tx.commit()?;
                return Ok(Shown::default());
            }
            Moment::Working => {
                tx.execute("UPDATE external_push SET continued=0 WHERE agent_id=?", [me])?;
            }
            Moment::Ending => {
                let continued: i64 = tx.query_row("SELECT continued FROM external_push WHERE agent_id=?", [me], |r| r.get(0))?;
                if continued >= CONTINUES || !waits(&tx, me, &claim.run)? {
                    // 残りは、待機中になってから渡す
                    tx.execute("UPDATE external_push SET continued=0,arrived_at=NULL,sent_at=CASE WHEN arrived_at IS NULL THEN sent_at END WHERE agent_id=?", [me])?;
                    tx.commit()?;
                    return Ok(Shown::default());
                }
                tx.execute("UPDATE external_push SET continued=continued+1 WHERE agent_id=?", [me])?;
            }
            Moment::Prompt => {
                let wake: Option<String> = tx.query_row("SELECT wake_id FROM external_push WHERE agent_id=?", [me], |r| r.get(0))?;
                let arrived = wake.filter(|id| hook.prompt.contains(id.as_str())).map(|_| now);
                tx.execute("UPDATE external_push SET continued=0,attempts=0,told=0,sent_at=NULL,arrived_at=? WHERE agent_id=?", params![arrived, me])?;
            }
        }
        let shown = present(&tx, claim, hook, now)?;
        tx.commit()?;
        Ok(shown)
    }

    /// 見せるものも、受領にするものも、数え直すものも無いか。
    fn quiet(&self, claim: &Claim) -> Result<bool> {
        let (me, run) = (&claim.agent.id, &claim.run);
        let counted: bool = self.db.query_row("SELECT EXISTS(SELECT 1 FROM external_push WHERE agent_id=? AND run_id=? AND continued=0)", [me, run], |r| r.get(0))?;
        let open: bool = self.db.query_row(
            &format!("SELECT EXISTS(SELECT 1 FROM deliveries d WHERE ({PENDING}) OR (d.agent_id=?1 AND d.moved_at IS NULL AND d.presented_run=?2 AND d.received_at IS NULL))"),
            [me, run],
            |r| r.get(0),
        )?;
        Ok(counted && !open)
    }

    /// 新着が届いている、開いている Claude Code の親。最後に知らせたのが古いものから並べる。Codex は動かさない。
    pub fn waiting_to_wake(&self) -> Result<Vec<Waiting>> {
        if !has_push(&self.db)? {
            return Ok(vec![]);
        }
        let pending = PENDING.replace("?1", "a.id").replace("?2", "x.run_id");
        let mut query = self.db.prepare_cached(&format!(
            "SELECT a.id,p.name,w.agent_id IS NOT NULL,w.sent_at,w.arrived_at,coalesce(w.attempts,0),coalesce(w.told,0)
             FROM external_sessions x JOIN agents a ON a.id=x.agent_id JOIN projects p ON p.id=a.project_id JOIN runs r ON r.id=x.run_id
             LEFT JOIN external_push w ON w.agent_id=a.id AND w.run_id=x.run_id
             WHERE x.provider='claude' AND x.launch IS NULL AND r.state='running' AND a.transferred_to IS NULL
             AND EXISTS(SELECT 1 FROM deliveries d JOIN events e ON e.id=d.event_id WHERE e.kind<>'progress' AND {pending})
             ORDER BY coalesce(w.sent_at,0),x.rowid"
        ))?;
        let row = |r: &Row| {
            Ok(Waiting { agent: r.get(0)?, project: r.get(1)?, hooked: r.get(2)?, sent_at: r.get(3)?, arrived_at: r.get(4)?, attempts: r.get(5)?, told: r.get(6)? })
        };
        Ok(query.query_map([], row)?.collect::<rusqlite::Result<_>>()?)
    }

    /// meme-flow が動かしている発言の、Project ごとの数。本人が始めたものと、開いているだけの会話は数えない。
    pub fn moving(&self) -> Result<HashMap<String, usize>> {
        let mut out = HashMap::new();
        if !has_push(&self.db)? {
            return Ok(out);
        }
        let names = strings(
            &self.db,
            "SELECT p.name FROM external_push w JOIN external_sessions x ON x.agent_id=w.agent_id AND x.run_id=w.run_id JOIN runs r ON r.id=w.run_id AND r.state='running'
             JOIN agents a ON a.id=w.agent_id JOIN projects p ON p.id=a.project_id WHERE w.arrived_at IS NOT NULL OR w.sent_at>?",
            [now_ms() - ACCEPT_MS],
        )?;
        for name in names {
            *out.entry(name).or_default() += 1;
        }
        Ok(out)
    }

    /// 知らせで始まった発言が、終わりの hook を通らずに終わっていた(本人の中断など)。before より前に始まったものだけ。
    pub fn turn_over(&mut self, agent: &str, before: i64) -> Result<()> {
        if has_push(&self.db)? {
            self.db.execute("UPDATE external_push SET arrived_at=NULL WHERE agent_id=? AND arrived_at<?", params![agent, before])?;
        }
        Ok(())
    }

    /// これから送る知らせを残す。返すのは、知らせの ID と、新着のイベント ID。もう新着が無いか、起動が替わっていれば None。
    /// 送る前に残すので、途中で落ちても、続けて送り直すことは無い。
    pub fn wake(&mut self, claim: &Claim) -> Result<Option<(String, Vec<String>)>> {
        let tx = self.tx()?;
        guard(&tx, claim)?;
        let sql = format!("SELECT e.id FROM deliveries d JOIN events e ON e.id=d.event_id WHERE e.kind<>'progress' AND {PENDING} ORDER BY e.seq");
        let events = strings(&tx, &sql, params![claim.agent.id, claim.run])?;
        let id = new_id();
        let marked = tx.execute(
            "UPDATE external_push SET wake_id=?,sent_at=?,attempts=attempts+1 WHERE agent_id=? AND run_id=? AND arrived_at IS NULL",
            params![id, now_ms(), claim.agent.id, claim.run],
        )?;
        if events.is_empty() || marked == 0 {
            return Ok(None);
        }
        tx.commit()?;
        Ok(Some((id, events)))
    }

    /// 知らせが届かないことを、本人に1回だけ知らせる。新着は保存されたままで、次の入力のときに渡る。
    pub fn wake_failed(&mut self, agent: &str) -> Result<()> {
        let tx = self.tx()?;
        if tx.execute("UPDATE external_push SET told=1 WHERE agent_id=? AND told=0", [agent])? == 1 {
            let text = "New events are waiting, but this Claude Code session did not take the notices about them. They stay stored, and it is given them at its next input. Check meme-flow doctor";
            insert(&tx, &Draft::new(&Principal::Program, Channel::Manager, EventKind::Monitor, agent, text), now_ms())?;
        }
        Ok(tx.commit()?)
    }

    /// 知らせを送っても届かず、やめている親。
    pub fn unreached(&self) -> Result<Vec<String>> {
        if has_push(&self.db)? { strings(&self.db, "SELECT agent_id FROM external_push WHERE told=1 ORDER BY rowid", []) } else { Ok(vec![]) }
    }

    /// いまの起動で、hook が動いたことがあるか。
    pub fn has_hooked(&self, agent: &str) -> Result<bool> {
        Ok(has_push(&self.db)?
            && self.db.query_row("SELECT EXISTS(SELECT 1 FROM external_push w JOIN external_sessions x ON x.agent_id=w.agent_id AND x.run_id=w.run_id WHERE w.agent_id=?)", [agent], |r| r.get(0))?)
    }
}

/// 引き止めるだけの新着があるか。担当の途中の様子だけでは、引き止めない。
fn waits(db: &Connection, me: &str, run: &str) -> Result<bool> {
    let sql = format!("SELECT EXISTS(SELECT 1 FROM deliveries d JOIN events e ON e.id=d.event_id WHERE e.kind<>'progress' AND {PENDING})");
    Ok(db.query_row(&sql, [me, run], |r| r.get(0))?)
}

/// 新着を、受け付けた順に、入るだけ見せる。最初の1つが長すぎれば、切って見せる。見せたものだけを提示済みにする。
fn present(db: &Connection, claim: &Claim, hook: &Hook, now: i64) -> Result<Shown> {
    let me = &claim.agent.id;
    let events: Vec<Event> = {
        let mut query = db.prepare(&format!("{EVENT} WHERE {PENDING} ORDER BY e.seq"))?;
        query.query_map([me, &claim.run], event_row)?.collect::<rusqlite::Result<_>>()?
    };
    let (mut shown, mut used) = (Shown::default(), 0);
    for e in &events {
        let mut text = render(e, me);
        let size = (hook.size)(&text);
        if used + size > hook.room {
            if !shown.texts.is_empty() {
                break;
            }
            text = cut(e, me, hook);
            db.execute("INSERT INTO external_unproven VALUES(?,?,0) ON CONFLICT DO UPDATE SET whole=0", params![e.id, me])?;
        } else if hook.moment == Moment::Working && !hook.read_before {
            db.execute("INSERT INTO external_unproven VALUES(?,?,?) ON CONFLICT DO UPDATE SET whole=excluded.whole", params![e.id, me, UNREAD_YET])?;
        } else {
            db.execute("DELETE FROM external_unproven WHERE event_id=? AND agent_id=?", params![e.id, me])?;
        }
        used += size;
        shown.texts.push(text);
        shown.through = e.seq;
        db.execute(
            "UPDATE deliveries SET presented_run=?1,presented_at=?2,scheduled_at=coalesce(scheduled_at,?2) WHERE event_id=?3 AND agent_id=?4 AND moved_at IS NULL",
            params![claim.run, now, e.id, me],
        )?;
        if let Some(request) = &e.request_id {
            db.execute("UPDATE requests SET state='working',updated_at=? WHERE id=? AND agent_id=? AND state='accepted'", params![now, request, me])?;
        }
    }
    shown.left = events.len() - shown.texts.len();
    Ok(shown)
}

/// 本文を入る所で切り、全文の読み方を、終わりの印の後に付ける。
fn cut(e: &Event, me: &str, hook: &Hook) -> String {
    let how = format!("\n(長いので、イベント {} は途中までしか見せていない。全文は `meme-flow events --agent {me} --after {} --json` にある同じ ID のイベントで読み、読んだら `meme-flow events ack --agent {me} --through {}` を行う)", e.id, e.seq - 1, e.seq);
    let mut short = e.clone();
    short.body = String::new();
    let mut left = hook.room.saturating_sub((hook.size)(&render(&short, me)) + (hook.size)(&how));
    let mut buffer = [0; 4];
    for c in e.body.chars() {
        let size = (hook.size)(c.encode_utf8(&mut buffer));
        if size > left {
            break;
        }
        left -= size;
        short.body.push(c);
    }
    render(&short, me) + &how
}
