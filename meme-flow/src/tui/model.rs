//! 画面に出すもの。記録のファイルから組み立てる。画面だけが知っている状態は作らない。

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use super::borrow::{Layout, Target};
use crate::clock;
use crate::config::{self, Config};
use crate::error::{Result, misuse};
use crate::parent::{self, Glance, NEEDS_YOU, Parent};
use crate::product::Usage;
use crate::server::{self, Condition, Seen};
use crate::session::{Meta, Status};
use crate::state::{Fresh, State};

/// parent ごとに出す、終わった sub の数
const ENDED: usize = 5;

/// ある時点の記録。
#[derive(Clone, Default)]
pub struct Snapshot {
    pub config: Arc<Config>,
    pub parents: BTreeMap<String, Glance>,
    /// 人が直接起動した sub
    pub alone: Vec<Meta>,
    pub servers: Vec<Seen>,
    pub layout: Layout,
    /// 読めなかったもの
    pub errors: Vec<String>,
}

/// 変わったファイルだけを読み直しながら、記録を集める。
#[derive(Default)]
pub struct Collector {
    config: Fresh<std::result::Result<Arc<Config>, String>>,
    last: Arc<Config>,
    metas: Fresh<Meta>,
    parents: Fresh<Parent>,
}

impl Collector {
    pub fn collect(&mut self, state: &State) -> Result<Snapshot> {
        let layout = Layout::read()?;
        let path = config::path()?;
        let mut errors = Vec::new();
        let read = |bytes: &[u8]| {
            let text = std::str::from_utf8(bytes).map_err(|_| misuse(format!("{}: not UTF-8", path.display())));
            Some(text.and_then(|text| config::parse(text, &path)).map(Arc::new).map_err(|e| e.message))
        };
        match self.config.get(&path, read) {
            Some(Ok(config)) => self.last = config.clone(),
            // 直すまでは、前に読めた設定で続ける
            Some(Err(error)) => errors.push(error.clone()),
            None => {}
        }
        let config = self.last.clone();
        let servers = server::look(state, &config).unwrap_or_else(|error| {
            errors.push(error.message);
            Vec::new()
        });
        let mut own: BTreeMap<String, Vec<Meta>> = BTreeMap::new();
        let mut alone = Vec::new();
        for meta in state.refreshed(&mut self.metas) {
            match &meta.parent {
                Some(name) => own.entry(name.clone()).or_default().push(meta),
                None => alone.push(meta),
            }
        }
        let parents = config.parents.keys().map(|name| {
            let parent = self.parents.get(&parent::record(state, name), |bytes| serde_json::from_slice(bytes).ok());
            let sessions = own.get(name).map(Vec::as_slice).unwrap_or_default();
            let glance = parent::glance(parent.unwrap_or(&Parent::default()), sessions);
            (name.clone(), Glance { pane: layout.of_parent(name).map(str::to_string), ..glance })
        });
        Ok(Snapshot { parents: parents.collect(), config, alone, servers, layout, errors })
    }
}

/// 一覧の1行が何か。
#[derive(Clone, Debug, PartialEq)]
pub enum Key {
    Project(String),
    Parent(String),
    Sub(String),
    Servers,
    Server(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tone {
    Heading,
    Plain,
    Quiet,
    Good,
    Bad,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub key: Key,
    pub project: String,
    /// 名前の前に置く印と字下げ
    pub mark: &'static str,
    pub name: String,
    pub status: String,
    pub tone: Tone,
    /// 動いているか
    pub live: bool,
    /// 最後に使った Task
    pub task: Option<u64>,
    /// 右に出すもの
    pub target: Target,
}

fn row(key: Key, project: &str, name: &str) -> Row {
    Row { key, project: project.into(), mark: "", name: name.into(), status: String::new(), tone: Tone::Heading, live: false, task: None, target: Target::Nothing }
}

pub fn rows(snapshot: &Snapshot, hide: bool, now: i64) -> Vec<Row> {
    let mut all = Vec::new();
    for project in snapshot.config.projects.keys() {
        all.push(row(Key::Project(project.clone()), project, project));
        let mut parents: Vec<_> = snapshot.parents.iter().filter(|(name, _)| snapshot.config.parents.get(*name).is_some_and(|p| p.project == *project)).collect();
        parents.sort_by_key(|(_, glance)| glance.status != NEEDS_YOU);
        for (name, glance) in parents {
            all.push(parent_row(name, project, glance, now));
            all.extend(subs(&glance.subs, project, hide));
        }
        let alone: Vec<_> = snapshot.alone.iter().filter(|m| m.project.as_ref() == Some(project)).cloned().collect();
        let alone = subs(&alone, project, hide);
        if !alone.is_empty() {
            all.push(Row { name: "(subs without a parent)".into(), tone: Tone::Quiet, mark: "  ", ..row(Key::Project(format!("{project}/")), project, "") });
            all.extend(alone);
        }
    }
    if !snapshot.servers.is_empty() {
        let stopped = snapshot.servers.iter().filter(|s| s.condition == Condition::Stopped).count();
        let status = if stopped > 0 { format!("{stopped} stopped") } else { String::new() };
        all.push(Row { status, ..row(Key::Servers, "", "(servers)") });
        all.extend(snapshot.servers.iter().map(|seen| server_row(seen, now)));
    }
    all
}

fn parent_row(name: &str, project: &str, glance: &Glance, now: i64) -> Row {
    let (mark, tone) = match glance.status {
        NEEDS_YOU => ("! ", Tone::Bad),
        "running" => ("* ", Tone::Good),
        "waiting" => ("~ ", Tone::Good),
        "talking" => ("> ", Tone::Good),
        _ => ("o ", Tone::Plain),
    };
    Row {
        mark,
        tone,
        status: format!("{}{}", glance.status, since(glance.since, now)),
        live: matches!(glance.status, "running" | "talking"),
        task: glance.task,
        target: glance.pane.clone().map_or(Target::Nothing, Target::Pane),
        ..row(Key::Parent(name.into()), project, name)
    }
}

/// 動いているものと、終わったもののうち新しいもの。
fn subs(metas: &[Meta], project: &str, hide: bool) -> Vec<Row> {
    let mut count = 0;
    let chosen = metas.iter().filter(|meta| {
        let ended = !meta.state.is_live();
        count += usize::from(ended);
        !ended || (!hide && count <= ENDED)
    });
    chosen.map(|meta| sub_row(meta, project)).collect()
}

fn sub_row(meta: &Meta, project: &str) -> Row {
    let (status, tone) = match meta.state {
        Status::Starting | Status::Running => (short(meta.took()), Tone::Good),
        Status::Succeeded => ("ok".into(), Tone::Quiet),
        state => (state.name().to_string(), Tone::Bad),
    };
    Row { mark: "    ", status, tone, live: meta.state.is_live(), task: meta.task, target: Target::Watch(meta.id.clone()), ..row(Key::Sub(meta.id.clone()), project, &meta.title) }
}

fn server_row(seen: &Seen, now: i64) -> Row {
    let port = seen.settings.port.map(|port| format!(":{port}  ")).unwrap_or_default();
    let exit = seen.exit.map(|code| format!("exit {code}"));
    Row {
        mark: "  ",
        status: format!("{port}{}{}", exit.as_deref().unwrap_or(seen.condition.name()), since(seen.since, now)),
        tone: match seen.condition {
            _ if seen.exit.is_some_and(|code| code != 0) => Tone::Bad,
            Condition::Running => Tone::Good,
            _ => Tone::Plain,
        },
        live: seen.condition != Condition::Stopped,
        target: seen.pane.as_ref().map_or(Target::Nothing, |p| Target::Pane(p.id.clone())),
        ..row(Key::Server(seen.title.clone()), &seen.project, &seen.title)
    }
}

fn since(at: Option<i64>, now: i64) -> String {
    at.map(|at| format!("  {}", short(Duration::from_secs((now - at).max(0) as u64)))).unwrap_or_default()
}

/// 隣の Project(server のまとまりを含む)の、最初に選ぶ行。端まで行ったら、反対の端へ回る。
pub fn neighbor(rows: &[Row], selected: usize, by: isize) -> Option<usize> {
    let starts: Vec<_> = rows.iter().enumerate().filter(|(_, r)| r.mark.is_empty() && matches!(r.key, Key::Project(_) | Key::Servers)).map(|(at, _)| at).collect();
    let now = starts.iter().rposition(|at| *at <= selected)? as isize;
    let next = (now + by).rem_euclid(starts.len() as isize) as usize;
    let (from, to) = (starts[next], starts.get(next + 1).copied().unwrap_or(rows.len()));
    // 中に何も無ければ、見出しを選ぶ
    Some(if to - from > 1 { from + 1 } else { from })
}

/// 一番大きい単位だけの時間。`4m`、`2h`、`1d`
fn short(time: Duration) -> String {
    match time.as_secs() {
        s @ 0..60 => format!("{s}s"),
        s @ 60..3600 => format!("{}m", s / 60),
        s @ 3600..86400 => format!("{}h", s / 3600),
        s => format!("{}d", s / 86400),
    }
}

/// `900`、`81k`、`1.2M`
fn count(n: u64) -> String {
    match n {
        0..1000 => n.to_string(),
        1000..1_000_000 => format!("{}k", n / 1000),
        _ => format!("{}.{}M", n / 1_000_000, n % 1_000_000 / 100_000),
    }
}

/// トークン。単価が違うので、足さずに出す。
fn tokens(usage: Option<Usage>) -> Vec<String> {
    let Some(u) = usage else { return Vec::new() };
    vec![format!("last in {}  cw {}", count(u.input), count(u.cache_write)), format!("     cr {}  out {}", count(u.cache_read), count(u.output))]
}

/// 現在地の読み取りの結果。
#[derive(Clone, Debug, PartialEq)]
pub enum Place {
    Reading,
    None,
    Text(String),
    Failed(String),
}

/// 左の下段。
pub fn detail(snapshot: &Snapshot, row: &Row, place: Option<&Place>, now: i64) -> Vec<String> {
    let task = row.task.map(|id| format!("  Task {id}")).unwrap_or_default();
    let mut lines = vec![format!("{}{task}", row.name)];
    match &row.key {
        Key::Parent(name) => {
            let Some(glance) = snapshot.parents.get(name) else { return lines };
            lines.extend(glance.reasons.iter().cloned());
            lines.extend(place.map(|place| match place {
                Place::Reading => "Now: reading...".into(),
                Place::None => "Now: nothing written yet".into(),
                Place::Text(text) => format!("Now: {text}"),
                Place::Failed(error) => format!("Now: cannot read it. {error}"),
            }));
            lines.extend((glance.waiting > 0).then(|| format!("Queued: {}", glance.waiting)));
            lines.extend(tokens(glance.usage));
        }
        Key::Sub(id) => {
            let metas = || snapshot.parents.values().flat_map(|g| &g.subs).chain(&snapshot.alone);
            let Some(meta) = metas().find(|m| m.id == *id) else { return lines };
            lines.push(format!("{}  {}  {}  {}", meta.state.name(), clock::span(meta.took()), meta.mode, meta.model));
            lines.extend(meta.branch.as_ref().map(|branch| format!("branch: {branch}")));
            lines.extend(meta.error.clone());
            lines.extend(tokens(meta.usage));
            lines.push(id.clone());
        }
        Key::Server(title) => {
            let Some(seen) = snapshot.servers.iter().find(|s| s.title == *title) else { return lines };
            lines.push(seen.status(now));
            lines.push(seen.settings.command.join(" "));
            lines.push(seen.folder.display().to_string());
        }
        Key::Project(name) => lines.extend(snapshot.config.projects.get(name).map(|p| p.root.display().to_string())),
        Key::Servers => {}
    }
    lines
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::session::sample as meta;
    use serde_json::json;

    /// 記録のファイルを置いて、読んだもの。tmux から読むものは入らない。
    pub fn sample() -> Snapshot {
        let dir = tempfile::tempdir().unwrap();
        let state = State { root: dir.path().into() };
        let save = |meta: Meta| {
            state.dir(format!("sessions/{}", meta.id)).unwrap();
            state.save(&meta).unwrap();
        };
        let at = |minute: u32| format!("2027-01-02T06:{minute:02}:00Z");
        let own = |id: &str, parent: &str, minute| Meta {
            kind: "parent".into(),
            parent: Some(parent.into()),
            task: Some(2377),
            usage: Some(Usage { input: 4, cache_write: 81_000, cache_read: 1_250_000, output: 9_100 }),
            started_at: at(minute),
            ended_at: Some(at(minute + 1)),
            seen_at: Some(at(50)),
            ..meta(id)
        };
        let sub = |id: &str, parent: &str, minute| Meta { kind: "sub".into(), title: format!("原因を調べる、とても長い題の依頼 {id}"), ..own(id, parent, minute) };
        save(own("s-a", "api", 0));
        save(Meta { seen_at: None, ..own("s-w", "web", 1) });
        (2..9).for_each(|n| save(sub(&format!("s-{n}"), "api", n)));
        save(Meta { parent: None, project: Some("app".into()), ..sub("s-z", "", 9) });
        let queue = json!([{"id": "q-1", "kind": "request", "task": null, "file": null, "subs": [], "hops": 0, "created_at": at(0), "from": null}]);
        state.dir("parents").unwrap();
        std::fs::write(parent::record(&state, "api"), json!({"session": null, "queue": queue, "tmux": "mf-api", "pane": "%12"}).to_string()).unwrap();

        let text = "[projects.app]\nroot = \"/app\"\n[projects.empty]\nroot = \"/empty\"\n[parents.api]\nproject = \"app\"\n[parents.web]\nproject = \"app\"\n[projects.app.servers.web]\ncommand = [\"pnpm\", \"dev\"]\nport = 3000\n";
        let config = config::parse(text, std::path::Path::new("config.toml")).unwrap();
        let mut groups: BTreeMap<String, Vec<Meta>> = BTreeMap::new();
        let mut alone = Vec::new();
        for meta in state.sessions() {
            match &meta.parent {
                Some(name) => groups.entry(name.clone()).or_default().push(meta),
                None => alone.push(meta),
            }
        }
        let read = |name: &str| std::fs::read(parent::record(&state, name)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let parents = groups.iter().map(|(name, metas)| (name.clone(), parent::glance(&read(name), metas))).collect();
        let seen = Seen {
            project: "app".into(),
            title: "app/web".into(),
            settings: config.projects["app"].servers["web"].clone(),
            folder: "/app".into(),
            condition: Condition::Stopped,
            exit: Some(1),
            since: clock::parse(&at(0)),
            keep: true,
            pane: None,
        };
        Snapshot { config: Arc::new(config), parents, alone, servers: vec![seen], ..Snapshot::default() }
    }

    pub const NOW: &str = "2027-01-02T08:30:00Z";

    #[test]
    fn who_waits_for_a_person_comes_first() {
        let snapshot = sample();
        let now = clock::parse(NOW).unwrap();
        let text = |hide| rows(&snapshot, hide, now).iter().map(|r| format!("{}{}|{}", r.mark, r.name, r.status)).collect::<Vec<_>>();
        assert_eq!(text(true), ["app|", "! web|needs you  2h", "o api|idle  2h", "empty|", "(servers)|1 stopped", "  app/web|:3000  exit 1  2h"]);
        let all = rows(&snapshot, false, now);
        let under_api: Vec<_> = all.iter().filter(|r| matches!(&r.key, Key::Sub(_)) && !r.name.contains("s-z")).map(|r| r.key.clone()).collect();
        assert_eq!(under_api, ["s-8", "s-7", "s-6", "s-5", "s-4"].map(|id| Key::Sub(id.into())));
        assert!(all.iter().any(|r| r.key == Key::Sub("s-z".into())));
        assert_eq!(all.iter().find(|r| r.name == "api").unwrap().target, Target::Pane("%12".into()));
    }

    #[test]
    fn the_next_project_starts_at_its_first_row_and_goes_around() {
        let rows = rows(&sample(), true, clock::parse(NOW).unwrap());
        let go = |from: &str, by| {
            let at = rows.iter().position(|r| r.name == from).unwrap();
            rows[neighbor(&rows, at, by).unwrap()].name.as_str()
        };
        assert_eq!([go("api", 1), go("empty", 1), go("app/web", 1)], ["empty", "app/web", "web"]);
        assert_eq!([go("web", -1), go("app/web", -1), go("empty", -1)], ["app/web", "empty", "web"]);
        assert_eq!(neighbor(&[], 0, 1), None);
    }

    #[test]
    fn the_lower_part_tells_what_the_row_stands_for() {
        let snapshot = sample();
        let now = clock::parse(NOW).unwrap();
        let all = rows(&snapshot, false, now);
        let of = |name: &str, place: Option<&Place>| detail(&snapshot, all.iter().find(|r| r.name == name).unwrap(), place, now);
        let text = Place::Text("方針はB".into());
        assert_eq!(of("api", Some(&text)), ["api  Task 2377", "Now: 方針はB", "Queued: 1", "last in 4  cw 81k", "     cr 1.2M  out 9k"]);
        assert_eq!(of("web", None)[1], "1 unread: 題");
        assert_eq!(of("app/web", None), ["app/web", ":3000  stopped (exit 1)  2h30m", "pnpm dev", "/app"]);
    }
}
