//! 画面に出すもの。CLI の一覧と同じ関数で読み、ここでは行に組み立てるだけにする。

use std::sync::Arc;
use std::time::Duration;

use super::borrow::{Layout, Target};
use crate::config::{self, Config};
use crate::error::Result;
use crate::server::{self, Condition, Seen};
use crate::slot::{self, Talk};
use crate::state::State;

/// ある時点の記録。
#[derive(Default)]
pub struct Snapshot {
    pub config: Arc<Config>,
    pub slots: Vec<slot::Row>,
    pub servers: Vec<Seen>,
    pub layout: Layout,
    /// 読めなかったもの
    pub errors: Vec<String>,
}

#[derive(Default)]
pub struct Collector {
    config: Arc<Config>,
    reader: slot::Reader,
}

impl Collector {
    pub fn collect(&mut self, state: &State) -> Result<Snapshot> {
        let layout = Layout::read()?;
        let mut errors = Vec::new();
        match config::load() {
            Ok(config) => self.config = Arc::new(config),
            // 直すまでは、前に読めた設定で続ける
            Err(error) => errors.push(error.message),
        }
        let config = self.config.clone();
        let mut note = |error: crate::error::Failure| errors.push(error.message);
        let servers = server::look(state, &config).map_err(&mut note).unwrap_or_default();
        let slots = slot::rows(&mut self.reader, state, &config).map_err(&mut note).unwrap_or_default();
        Ok(Snapshot { config, slots, servers, layout, errors })
    }
}

/// 一覧の1件が何か。
#[derive(Clone, Debug, PartialEq)]
pub enum Key {
    Project(String),
    Slot(String),
    Servers,
    Server(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tone {
    Heading,
    Quiet,
    /// 動いている
    Good,
    /// 人を待っている
    Yours,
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
    /// 2行目。無ければ1行だけ
    pub below: Option<String>,
    pub tone: Tone,
    /// 動いているか
    pub live: bool,
    pub task: Option<u64>,
    /// 右に出すもの
    pub target: Target,
}

fn row(key: Key, project: &str, name: &str) -> Row {
    Row { key, project: project.into(), mark: "", name: name.into(), status: String::new(), below: None, tone: Tone::Heading, live: false, task: None, target: Target::Nothing }
}

pub fn rows(snapshot: &Snapshot, now: i64) -> Vec<Row> {
    let mut projects: Vec<&String> = snapshot.config.projects.keys().collect();
    // 設定から消した Project の slot も、消したり止めたりできるように出す
    projects.extend(snapshot.slots.iter().map(|slot| &slot.project).filter(|name| !snapshot.config.projects.contains_key(*name)));
    projects.sort();
    projects.dedup();
    let mut all = Vec::new();
    for project in projects {
        let own = || snapshot.slots.iter().filter(|slot| slot.project == *project);
        let status = if own().any(|slot| slot.main_dirty) { "main dirty" } else { "" };
        all.push(Row { status: status.into(), ..row(Key::Project(project.clone()), project, project) });
        all.extend(own().map(|slot| slot_row(slot, &snapshot.layout)));
    }
    if !snapshot.servers.is_empty() {
        let stopped = snapshot.servers.iter().filter(|s| s.condition == Condition::Stopped).count();
        let status = if stopped > 0 { format!("{stopped} stopped") } else { String::new() };
        all.push(Row { status, ..row(Key::Servers, "", "(servers)") });
        all.extend(snapshot.servers.iter().map(|seen| server_row(seen, now)));
    }
    all
}

fn slot_row(slot: &slot::Row, layout: &Layout) -> Row {
    let (mark, tone) = match slot.state {
        Talk::Busy => ("* ", Tone::Good),
        Talk::Idle => ("> ", Tone::Yours),
        Talk::Open => ("~ ", Tone::Good),
        Talk::Stopped => ("o ", Tone::Quiet),
        Talk::Failed => ("! ", Tone::Bad),
    };
    let task = slot.task.map(|id| format!("  #{id}")).unwrap_or_default();
    let size = slot.context.map(|size| format!("  {}", count(size))).unwrap_or_default();
    let folder = || slot.worktree.as_ref().map(|path| path.file_name().unwrap_or_default().to_string_lossy().into_owned());
    let subs = (slot.subs > 0).then(|| format!("{} {}", slot.subs, if slot.subs == 1 { "sub" } else { "subs" }));
    let below: Vec<_> = subs.into_iter().chain(slot.branch.clone().or_else(folder)).collect();
    Row {
        mark,
        tone,
        name: format!("{}{task}", slot.name),
        status: format!("{}{size}", slot.state.name()),
        below: (!below.is_empty()).then(|| format!("    {}", below.join("  "))),
        live: matches!(slot.state, Talk::Busy | Talk::Idle | Talk::Open),
        task: slot.task,
        target: layout.of_slot(&slot.name).map_or(Target::Nothing, |pane| Target::Pane(pane.into())),
        ..row(Key::Slot(slot.name.clone()), &slot.project, "")
    }
}

fn server_row(seen: &Seen, now: i64) -> Row {
    let port = seen.settings.port.map(|port| format!(":{port}  ")).unwrap_or_default();
    let exit = seen.exit.map(|code| format!("exit {code}"));
    let since = seen.since.map(|at| format!("  {}", short(Duration::from_secs((now - at).max(0) as u64)))).unwrap_or_default();
    Row {
        mark: "  ",
        status: format!("{port}{}{since}", exit.as_deref().unwrap_or(seen.condition.name())),
        tone: match seen.condition {
            _ if seen.exit.is_some_and(|code| code != 0) => Tone::Bad,
            Condition::Running => Tone::Good,
            _ => Tone::Quiet,
        },
        live: seen.condition != Condition::Stopped,
        target: seen.pane.as_ref().map_or(Target::Nothing, |p| Target::Pane(p.id.clone())),
        ..row(Key::Server(seen.title.clone()), &seen.project, &seen.title)
    }
}

/// 隣の Project(server のまとまりを含む)の、最初に選ぶ行。端まで行ったら、反対の端へ回る。
pub fn neighbor(rows: &[Row], selected: usize, by: isize) -> Option<usize> {
    let starts: Vec<_> = rows.iter().enumerate().filter(|(_, r)| matches!(r.key, Key::Project(_) | Key::Servers)).map(|(at, _)| at).collect();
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

/// 読んだ Task。
#[derive(Clone, Debug, PartialEq)]
pub enum Work {
    Reading,
    Read { title: String, status: String, place: Option<String> },
    Failed(String),
}

/// 左の下段。
pub fn detail(snapshot: &Snapshot, row: &Row, work: Option<&Work>, now: i64) -> Vec<String> {
    match &row.key {
        Key::Slot(name) => {
            let mut lines = vec![name.clone()];
            let reason = snapshot.slots.iter().find(|slot| slot.name == *name).and_then(|slot| slot.reason.clone());
            lines.extend(reason.map(|reason| format!("Failed: {reason}")));
            let Some(id) = row.task else {
                lines.push("No Task".into());
                return lines;
            };
            match work {
                None | Some(Work::Reading) => lines.push(format!("Task {id}: reading...")),
                Some(Work::Failed(error)) => lines.push(format!("Task {id}: cannot read it. {error}")),
                Some(Work::Read { title, status, place }) => {
                    lines.push(format!("Task {id}: {title} ({status})"));
                    lines.push(place.as_ref().map_or_else(|| "現在地: not written yet".into(), |text| format!("現在地: {text}")));
                }
            }
            lines
        }
        Key::Server(title) => {
            let Some(seen) = snapshot.servers.iter().find(|s| s.title == *title) else { return Vec::new() };
            vec![title.clone(), seen.status(now), seen.settings.command.join(" "), seen.folder.display().to_string()]
        }
        Key::Project(name) => [name.clone()].into_iter().chain(snapshot.config.projects.get(name).map(|p| p.root.display().to_string())).collect(),
        Key::Servers => Vec::new(),
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::clock;

    pub const NOW: &str = "2027-01-02T08:30:00Z";

    fn slot(name: &str, state: Talk) -> slot::Row {
        slot::Row {
            name: name.into(),
            project: "app".into(),
            state,
            context: None,
            reason: None,
            task: None,
            worktree: None,
            branch: None,
            subs: 0,
            main_dirty: false,
            session: None,
            tmux: format!("mf-{name}"),
            pane: None,
        }
    }

    /// 並びは、実物の tmux から採ったもの。web のペインがあり、api のペインは無い。
    pub fn sample() -> Snapshot {
        let text = "[projects.app]\nroot = \"/app\"\n[projects.empty]\nroot = \"/empty\"\n[projects.app.servers.web]\ncommand = [\"pnpm\", \"dev\"]\nport = 3000\n";
        let config = config::parse(text, std::path::Path::new("config.toml")).unwrap();
        let seen = Seen {
            project: "app".into(),
            title: "app/web".into(),
            settings: config.projects["app"].servers["web"].clone(),
            folder: "/app".into(),
            condition: Condition::Stopped,
            exit: Some(1),
            since: clock::parse("2027-01-02T06:00:00Z"),
            keep: true,
            pane: None,
        };
        let api = slot::Row { reason: Some("No model".into()), ..slot("api", Talk::Failed) };
        let web = slot::Row {
            task: Some(2377),
            context: Some(81_234),
            worktree: Some("/app/.claude/worktrees/fix/集計".into()),
            branch: Some("fix/集計".into()),
            subs: 2,
            main_dirty: true,
            ..slot("web", Talk::Busy)
        };
        let old = slot::Row { project: "removed".into(), ..slot("old", Talk::Stopped) };
        Snapshot { config: Arc::new(config), slots: vec![api, old, web], servers: vec![seen], layout: Layout::sample(), errors: Vec::new() }
    }

    #[test]
    fn every_slot_and_server_has_a_row() {
        let rows = rows(&sample(), clock::parse(NOW).unwrap());
        let text: Vec<_> = rows.iter().map(|r| format!("{}{}|{}{}", r.mark, r.name, r.status, r.below.as_deref().unwrap_or_default())).collect();
        let expected = ["app|main dirty", "! api|failed", "* web  #2377|busy  81k    2 subs  fix/集計", "empty|", "removed|", "o old|stopped", "(servers)|1 stopped", "  app/web|:3000  exit 1  2h"];
        assert_eq!(text, expected);
        assert!(matches!(rows[2].target, Target::Pane(_)) && rows[1].target == Target::Nothing);
    }

    #[test]
    fn the_next_project_starts_at_its_first_row_and_goes_around() {
        let rows = rows(&sample(), clock::parse(NOW).unwrap());
        let go = |from: usize, by| rows[neighbor(&rows, from, by).unwrap()].name.as_str();
        assert_eq!([go(2, 1), go(3, 1), go(5, 1), go(7, 1)], ["empty", "old", "app/web", "api"]);
        assert_eq!([go(1, -1), go(7, -1)], ["app/web", "old"]);
        assert_eq!(neighbor(&[], 0, 1), None);
    }

    #[test]
    fn the_lower_part_tells_what_the_row_stands_for() {
        let (snapshot, now) = (sample(), clock::parse(NOW).unwrap());
        let all = rows(&snapshot, now);
        let of = |at: usize, work: Option<&Work>| detail(&snapshot, &all[at], work, now);
        let work = Work::Read { title: "集計".into(), status: "next".into(), place: Some("方針はB".into()) };
        assert_eq!(of(2, Some(&work)), ["web", "Task 2377: 集計 (next)", "現在地: 方針はB"]);
        assert_eq!(of(1, None), ["api", "Failed: No model", "No Task"]);
        assert_eq!(of(7, None), ["app/web", ":3000  stopped (exit 1)  2h30m", "pnpm dev", "/app"]);
    }
}
