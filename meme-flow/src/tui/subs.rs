//! meme-workflow の依頼と、Claude Code・Codex に内蔵のサブエージェントを、親の会話ごとに読む。
//! どの記録も読むだけで、読めないときはその subs だけが出ない。

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, params};
use serde_json::Value;

use super::transcript::{TAIL, TAIL_MAX, tail_lines};
use crate::config::expand;
use crate::external::Provider;
use crate::external::product::{Homes, open_read_only};
use crate::types::now_ms;

/// 記録がこの時間進まなければ、終わったものとして扱う。
const SILENCE_MS: i64 = 6 * 3_600_000;
/// Codex のロックを調べる間隔の下限。
const LOOK_EVERY: Duration = Duration::from_secs(5);
/// 会話が起動した Codex の会話の source は、この後に親の ID が続く。
const SPAWNED: &str = r#"{"subagent":{"thread_spawn":{"parent_thread_id":""#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Sub {
    pub title: String,
    /// 元の記録の語のまま。
    pub state: String,
    pub finished: bool,
    /// 終わった順を比べるための時刻(ミリ秒)。
    pub at: i64,
}

/// ID の先頭8文字。題が無いときに出す。
fn short(id: &str) -> String {
    id.chars().take(8).collect()
}

/// 空白と改行を1つの空白にまとめた1行。空なら None。
fn one_line(text: &str) -> Option<String> {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (!line.is_empty()).then_some(line)
}

/// meme-workflow で動かした subs を、起動した順に返す。続きを頼んだ担当は、meme-workflow の一覧と同じく、最新の依頼の1行だけにする。
pub(super) fn workflow(path: &Path, parent: &str) -> Vec<Sub> {
    read_workflow(path, parent).unwrap_or_default()
}

fn read_workflow(path: &Path, parent: &str) -> Option<Vec<Sub>> {
    let db = open_read_only(path)?;
    let mut query = db
        .prepare(
            "SELECT id, title, state, CAST(strftime('%s', updated_at) AS INTEGER) * 1000 \
             FROM dispatches d WHERE parent_session = ?1 \
             AND rowid = (SELECT MAX(rowid) FROM dispatches WHERE worker_id = d.worker_id) ORDER BY created_at, rowid",
        )
        .ok()?;
    let rows = query
        .query_map([parent], |row| {
            let id: String = row.get(0)?;
            let title: Option<String> = row.get(1)?;
            let state: String = row.get(2)?;
            Ok(Sub {
                title: title
                    .as_deref()
                    .and_then(one_line)
                    .unwrap_or_else(|| short(&id)),
                finished: matches!(
                    state.as_str(),
                    "succeeded" | "failed" | "cancelled" | "interrupted"
                ),
                state,
                at: row.get::<_, Option<i64>>(3)?.unwrap_or(0),
            })
        })
        .ok()?;
    rows.collect::<Result<_, _>>().ok()
}

/// meme-workflow の DB の場所。決め方は meme-workflow の state_dir と同じ。
pub(super) fn workflow_db() -> PathBuf {
    let place = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    let folder = match (place("MEME_WORKFLOW_STATE_DIR"), place("MEME_WORKFLOW_CLAUDE_HOME")) {
        (Some(folder), _) => folder.to_str().map_or_else(|| PathBuf::from(&folder), expand),
        (None, Some(home)) => home.to_str().map_or_else(|| PathBuf::from(&home), expand).join("state"),
        (None, None) => expand("~/.local/state/meme-workflow"),
    };
    folder.join("workflow.db")
}

/// 更新時刻と大きさ。
type Stamp = (SystemTime, u64);

fn stamp(path: &Path) -> Option<Stamp> {
    let meta = path.metadata().ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

fn millis(at: SystemTime) -> i64 {
    at.duration_since(UNIX_EPOCH).map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Claude Code のサブエージェント1つの、記録だけで決まること。
#[derive(Clone)]
struct Spawned {
    title: String,
    ended: bool,
    /// 直接起動したもの。サブエージェントがさらに起動したものは出さない
    direct: bool,
}

/// subs を読む。変わっていない会話の記録は読み直さない。
pub(super) struct Reader {
    homes: Homes,
    workflow: PathBuf,
    spawned: HashMap<PathBuf, ((Stamp, Option<Stamp>), Spawned)>,
    /// 最後にロックを調べた時刻と、調べた会話と、開かれていた会話。調べられなければ None
    locks: Option<(Instant, Vec<String>, Option<HashSet<String>>)>,
}

impl Reader {
    pub fn new(homes: Homes, workflow: PathBuf) -> Reader {
        Reader { homes, workflow, spawned: HashMap::new(), locks: None }
    }

    /// 親のエージェントの ID、製品、会話の ID から、親ごとの subs。meme-workflow のもの、内蔵のものの順。
    pub fn read(&mut self, parents: &[(String, Provider, String)]) -> HashMap<String, Vec<Sub>> {
        let folders: Vec<PathBuf> = fs::read_dir(self.homes.claude.join("projects")).into_iter().flatten().flatten().map(|f| f.path()).collect();
        let threads: Vec<&str> = parents.iter().filter(|(_, p, _)| *p == Provider::Codex).map(|(_, _, id)| id.as_str()).collect();
        let mut codex = self.codex(&threads);
        let mut found = HashMap::new();
        for (agent, provider, id) in parents {
            let mut subs = workflow(&self.workflow, id);
            subs.extend(match provider {
                Provider::Claude => self.claude(&folders, id),
                Provider::Codex => codex.remove(id).unwrap_or_default(),
            });
            if !subs.is_empty() {
                found.insert(agent.clone(), subs);
            }
        }
        found
    }

    /// 終わりの印は、止められたときや会話ごと終わったときには付かないので、親と記録の進み方からも決める。
    fn claude(&mut self, folders: &[PathBuf], parent: &str) -> Vec<Sub> {
        let metas: Vec<PathBuf> = folders
            .iter()
            .filter_map(|f| fs::read_dir(f.join(parent).join("subagents")).ok())
            .flat_map(|files| files.flatten().map(|f| f.path()))
            .filter(|p| p.file_name().and_then(OsStr::to_str).is_some_and(|n| n.starts_with("agent-") && n.ends_with(".meta.json")))
            .collect();
        if metas.is_empty() {
            return vec![];
        }
        let started = self.homes.claude_started(parent);
        let mut subs: Vec<Sub> = metas
            .iter()
            .filter_map(|path| {
                let (spawned, at, moved) = self.spawned(path)?;
                let finished = spawned.ended || started.is_none_or(|s| moved < s) || now_ms() - moved > SILENCE_MS;
                spawned.direct.then(|| built_in(spawned.title, finished, at))
            })
            .collect();
        subs.sort_by_key(|s| s.at);
        subs
    }

    /// 記録から分かったこと、起動した時刻、最後に記録が進んだ時刻。
    fn spawned(&mut self, path: &Path) -> Option<(Spawned, i64, i64)> {
        let base = path.to_str()?.strip_suffix(".meta.json")?;
        let log = PathBuf::from(format!("{base}.jsonl"));
        let stamps = (stamp(path)?, stamp(&log));
        let at = millis(stamps.0.0);
        let moved = stamps.1.map_or(at, |(log, _)| at.max(millis(log)));
        if let Some((_, known)) = self.spawned.get(path).filter(|(before, _)| *before == stamps) {
            return Some((known.clone(), at, moved));
        }
        let meta: Value = serde_json::from_str(&fs::read_to_string(path).ok()?).ok()?;
        let text = |key: &str| meta[key].as_str().and_then(one_line);
        let id = path.file_name()?.to_str()?.strip_prefix("agent-")?.strip_suffix(".meta.json")?;
        let spawned = Spawned {
            title: text("description").or_else(|| text("name")).unwrap_or_else(|| short(id)),
            ended: meta["finished"] == true || stamps.1.is_some_and(|(_, size)| log_ended(&log, size)),
            direct: meta["spawnDepth"].as_i64().is_none_or(|depth| depth <= 1),
        };
        self.spawned.insert(path.to_path_buf(), (stamps, spawned.clone()));
        Some((spawned, at, moved))
    }

    /// Codex の親子の記録の状態は、終わっても開いたままなので、最新の発言とロックで決める。
    fn codex(&mut self, parents: &[&str]) -> HashMap<String, Vec<Sub>> {
        let mut found: HashMap<String, Vec<Sub>> = HashMap::new();
        if parents.is_empty() {
            return found;
        }
        let rows = open_read_only(&self.homes.codex.join("state_5.sqlite")).and_then(|db| spawned_threads(&db, parents).ok()).unwrap_or_default();
        if rows.is_empty() {
            return found;
        }
        let ids: Vec<&str> = rows.iter().map(|(_, id, ..)| id.as_str()).collect();
        // 発言の記録が読めなければ、どれも動作中として扱い、ロックと時間だけで決める
        let states = open_read_only(&self.homes.codex.join("thread_history_1.sqlite")).and_then(|db| last_turns(&db, &ids).ok()).unwrap_or_default();
        let open = |id: &str, at: i64| states.get(id).is_none_or(|s| s == "inProgress") && now_ms() - at <= SILENCE_MS;
        let mut asked: Vec<String> = rows.iter().filter(|(_, id, _, at)| open(id, *at)).map(|(_, id, ..)| id.clone()).collect();
        asked.sort();
        let held = self.held(asked);
        for (parent, id, title, at) in rows {
            // ロックを調べられなければ、発言の状態のままにする
            let finished = !open(&id, at) || held.as_ref().is_some_and(|held| !held.contains(&id));
            found.entry(parent).or_default().push(built_in(title, finished, at));
        }
        found
    }

    /// ロックが開かれている会話。デーモンが開いているものも動いている。
    fn held(&mut self, asked: Vec<String>) -> Option<HashSet<String>> {
        if asked.is_empty() {
            return Some(HashSet::new());
        }
        if let Some((_, _, held)) = self.locks.as_ref().filter(|(at, before, _)| at.elapsed() < LOOK_EVERY && *before == asked) {
            return held.clone();
        }
        let held = self.homes.codex_held(&asked);
        self.locks = Some((Instant::now(), asked, held.clone()));
        held
    }
}

fn built_in(title: String, finished: bool, at: i64) -> Sub {
    Sub { title, state: if finished { "done" } else { "running" }.into(), finished, at }
}

/// 会話記録が、最後の応答か中断で終わっているか。最後の発言だけで決める。
fn log_ended(path: &Path, size: u64) -> bool {
    let mut limit = TAIL;
    loop {
        let Ok(tail) = tail_lines(path, size, limit) else { return false };
        for raw in tail.rsplit(|b| *b == b'\n') {
            let line: Value = serde_json::from_slice(raw).unwrap_or_default();
            let message = &line["message"];
            if !message.is_object() {
                continue;
            }
            match line["type"].as_str() {
                Some("assistant") => return matches!(message["stop_reason"].as_str(), Some("end_turn" | "stop_sequence" | "refusal")),
                Some("user") => {
                    let stopped = |text: &Value| text.as_str().is_some_and(|t| t.starts_with("[Request interrupted by user"));
                    let parts = message["content"].as_array();
                    return stopped(&message["content"]) || parts.into_iter().flatten().any(|p| p["type"] == "text" && stopped(&p["text"]));
                }
                _ => {}
            }
        }
        if limit >= size || limit >= TAIL_MAX {
            return false;
        }
        limit = (limit * 4).min(TAIL_MAX);
    }
}

/// 親が直接起動した会話の、親の ID、ID、題、更新時刻。古い順。
fn spawned_threads(db: &Connection, parents: &[&str]) -> rusqlite::Result<Vec<(String, String, String, i64)>> {
    // g は、ID に使われるどの文字よりも後ろ
    let mut query = db.prepare("SELECT id,source,updated_at_ms FROM threads WHERE source>=?1 AND source<?2 ORDER BY id")?;
    let rows = query.query_map(params![SPAWNED, format!("{SPAWNED}g")], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<i64>>(2)?)))?;
    let mut found = vec![];
    for row in rows {
        let (id, source, at) = row?;
        let Some(parent) = source.strip_prefix(SPAWNED).and_then(|rest| rest.split('"').next()).filter(|p| parents.contains(p)) else { continue };
        let source: Value = serde_json::from_str(&source).unwrap_or_default();
        let path = source["subagent"]["thread_spawn"]["agent_path"].as_str().unwrap_or_default();
        let title = path.rsplit('/').next().and_then(one_line).unwrap_or_else(|| short(&id));
        found.push((parent.to_string(), id, title, at.unwrap_or(0)));
    }
    Ok(found)
}

/// 会話の ID → 最新の発言の状態。
fn last_turns(db: &Connection, ids: &[&str]) -> rusqlite::Result<HashMap<String, String>> {
    let mut query = db.prepare("SELECT status FROM thread_turns WHERE thread_id=? ORDER BY rollout_ordinal DESC LIMIT 1")?;
    let mut found = HashMap::new();
    for id in ids {
        if let Some(row) = query.query([id])?.next()? {
            found.insert(id.to_string(), row.get(0)?);
        }
    }
    Ok(found)
}
