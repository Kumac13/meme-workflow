//! コンテクスト(セッションの最初の発言)の組み立て。要約はせず、機械的に抜き出して、原文の場所を添える。
//! 変わりにくいものを前に置く。

use std::path::Path;

use crate::config::Project;
use crate::events::{Event, Kind};
use crate::gtd::{Premises, Work};
use crate::product::{Product, Touch};
use crate::session::{Meta, Status};

pub const COMMON: &str = include_str!("../prompts/common.md");
const SLOT: &str = include_str!("../prompts/slot.md");

/// これを超えたら警告する(文字数)
pub const LARGE: usize = 60_000;
const BODY: usize = 8_000;
const PLACE: usize = 4_000;
const SESSIONS: usize = 20;

/// 今の場所。
pub struct Spot<'a> {
    pub folder: &'a Path,
    /// worktree か。そうでなければ本体
    pub worktree: bool,
    pub branch: Option<&'a str>,
    /// commit されていないファイルの数。git の管理外なら None
    pub changed: Option<usize>,
}

/// slot のコンテクストの材料。
pub struct Parts<'a> {
    pub name: &'a str,
    /// 役割の文章
    pub role: Option<&'a str>,
    pub project: (&'a str, &'a Project),
    pub premises: &'a Premises,
    /// `2027-01-02`
    pub today: &'a str,
    pub work: Option<&'a Work>,
    pub spot: Spot<'a>,
    pub last: Option<(&'a Meta, &'a [Event])>,
    /// 起動したのに、結果を読んでいない sub。新しい順
    pub unread: &'a [&'a Meta],
    /// この slot の終わったセッション。新しい順
    pub past: &'a [&'a Meta],
}

pub fn slot(parts: &Parts) -> String {
    let mut sections = vec![COMMON.trim_end().to_string(), SLOT.trim_end().to_string()];
    sections.extend(parts.role.map(|role| role.trim().to_string()));
    sections.push(ground(parts.project, parts.premises));
    sections.push(format!("# あなた\n\n- slot の名前: {}\n- 今日の日付: {}", parts.name, parts.today));
    sections.push(parts.work.map_or_else(|| "# Task\n\nTask は付いていない。".into(), task));
    sections.push(spot(&parts.spot));
    sections.push(parts.last.map_or_else(|| "# 直前のセッション\n\n無い。".into(), |(meta, events)| last(meta, events)));
    if !parts.unread.is_empty() {
        let rows: Vec<_> = parts.unread.iter().map(|m| format!("- {}: {}({})", m.id, m.title, result(m.state))).collect();
        sections.push(format!("# 結果を読んでいない sub\n\n報告は `mflw sub wait ID` で読む。\n\n{}", rows.join("\n")));
    }
    sections.push(past(parts.past));
    sections.push("まだ何もせず、ユーザの発言を待つ。".into());
    sections.join("\n\n") + "\n"
}

fn spot(spot: &Spot) -> String {
    let what = match (spot.worktree, spot.changed) {
        (true, _) => format!("- worktree: {}", spot.folder.display()),
        (false, Some(_)) => format!("- 本体の checkout: {}\n- worktree は付いていない。相談と調査だけを行い、編集の前に `mflw slot worktree ブランチ名` で作る", spot.folder.display()),
        (false, None) => format!("- フォルダ: {}(git の管理外)", spot.folder.display()),
    };
    let branch = spot.branch.map(|branch| format!("\n- ブランチ: {branch}")).unwrap_or_default();
    let changed = spot.changed.map(|count| format!("\n- commit していないファイル: {count} 件")).unwrap_or_default();
    format!("# 今の場所\n\n{what}{branch}{changed}")
}

/// Project と前提。
fn ground((name, project): (&str, &Project), premises: &Premises) -> String {
    let names: Vec<_> = project.run.keys().map(|name| format!("`{name}`")).collect();
    let names = if names.is_empty() { "無い".into() } else { names.join("、") };
    let mut text = format!("# Project\n\n- 名前: {name}\n- 場所: {}\n- `mflw run` で使える名前: {names}\n\n# 前提(Article)", project.root.display());
    for article in &premises.full {
        text.push_str(&format!("\n\n## Article {}: {}\n\n{}", article.id, title(&article.title), article.body_md.trim()));
    }
    let listed: Vec<_> = premises.listed.data.iter().filter(|a| premises.full.iter().all(|f| f.id != a.id)).collect();
    if !listed.is_empty() {
        text.push_str("\n\n## ほかの Article(本文は `mgtd article view ID` で読む)\n");
        listed.iter().for_each(|a| text.push_str(&format!("\n- {}: {}", a.id, title(&a.title))));
        let (shown, total) = (premises.listed.data.len(), premises.listed.total);
        if shown < total {
            text.push_str(&format!("\n- ほかに {} 件。続きは `mgtd article list --project {} --offset {shown}`", total - shown, project.gtd_project.unwrap_or(0)));
        }
    }
    if premises.full.is_empty() && listed.is_empty() {
        text.push_str("\n\n無い。");
    }
    text
}

fn title(title: &Option<String>) -> String {
    title.as_deref().map_or_else(|| "(題なし)".into(), |title| head(title, 200))
}

fn task(work: &Work) -> String {
    let task = &work.task;
    let whole = format!("mgtd task view {}", task.id);
    let body = task.body_md.as_deref().map(str::trim).filter(|body| !body.is_empty()).unwrap_or("(本文なし)");
    let mut text = format!("# Task\n\n- 番号: {}\n- 題: {}\n- 状態: {}\n\n## 本文\n\n{}", task.id, task.title, task.status, limited(body, BODY, &whole));
    text.push_str("\n\n## 現在地\n\n");
    match &work.place {
        Some((id, place)) => text.push_str(&limited(place, PLACE, &format!("mgtd task comment view {id}"))),
        None => text.push_str("まだ無い。"),
    }
    if !work.others.is_empty() {
        text.push_str("\n\n## ほかの Comment(本文は `mgtd task comment view ID` で読む)\n");
        work.others.iter().for_each(|e| text.push_str(&format!("\n- {}: {}: {}", e.id, e.created_by, e.first_line)));
    }
    text
}

/// 終わったセッションの中身を切り出す。
fn last(meta: &Meta, events: &[Event]) -> String {
    let texts = |kind: Kind, count: usize| recent(events.iter().filter(|e| e.kind == kind).map(|e| head(&e.text, 160)), count);
    let product = Product::parse(&meta.product).ok();
    let touches = || events.iter().filter(|e| e.kind == Kind::ToolCall).filter_map(|e| product?.touch(e.tool.as_deref()?, &e.text));
    let files = distinct(touches().filter_map(|t| if let Touch::File(file) = t { Some(file) } else { None }), 20);
    let commands = recent(touches().filter_map(|t| if let Touch::Command(line) = t { Some(head(&line, 100)) } else { None }), 10);
    let mut text = format!("# 直前のセッション\n\n{}", row(meta));
    for (name, lines) in [("依頼", texts(Kind::User, 12)), ("答え", texts(Kind::Assistant, 8)), ("触れたファイル", files), ("実行したコマンド", commands)] {
        if !lines.is_empty() {
            text.push_str(&format!("\n\n{name}:\n"));
            lines.iter().for_each(|line| text.push_str(&format!("\n- {line}")));
        }
    }
    let n = events.last().map_or(1, |e| e.n);
    text + &format!("\n\n詳しくは `mflw log around {}:{n}`", meta.id)
}

/// 後ろの count 件。古い順のまま。
fn recent(lines: impl Iterator<Item = String>, count: usize) -> Vec<String> {
    let all: Vec<_> = lines.collect();
    all[all.len().saturating_sub(count)..].to_vec()
}

/// 同じものは、最後の1つだけを残す。
fn distinct(lines: impl Iterator<Item = String>, count: usize) -> Vec<String> {
    let mut all: Vec<String> = Vec::new();
    for line in lines {
        all.retain(|known| *known != line);
        all.push(line);
    }
    recent(all.into_iter(), count)
}

fn past(metas: &[&Meta]) -> String {
    let rows: Vec<_> = metas.iter().take(SESSIONS).map(|meta| row(meta)).collect();
    format!("# これまでのセッション\n\n{}", if rows.is_empty() { "無い。".into() } else { rows.join("\n") })
}

fn row(meta: &Meta) -> String {
    let task = meta.task.map_or_else(|| "Task なし".into(), |id| format!("Task {id}"));
    format!("- {}  {task}  {}  {}  {}", &meta.started_at[..10], meta.title, result(meta.state), meta.id)
}

fn result(state: Status) -> &'static str {
    match state {
        Status::Starting | Status::Running => "動いている",
        Status::Succeeded => "終わった",
        Status::Failed => "失敗",
        Status::Stopped => "止めた",
        Status::Lost => "途中でいなくなった",
    }
}

/// 長すぎれば切り、全文を読むコマンドを書く。
fn limited(text: &str, limit: usize, whole: &str) -> String {
    match text.char_indices().nth(limit) {
        None => text.to_string(),
        Some((at, _)) => format!("{}\n\n(長いので {limit} 文字で切った。全文は `{whole}`)", &text[..at]),
    }
}

/// 1行にして、先頭の limit 文字。
pub fn head(text: &str, limit: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(limit) {
        None => line,
        Some((at, _)) => format!("{}...", &line[..at]),
    }
}

/// 題にする行。見出しでない最初の行。見出ししか無ければ、その文章。
pub fn first_line(text: &str) -> String {
    let lines = || text.lines().map(str::trim).filter(|line| !line.is_empty());
    let line = lines().find(|line| !line.starts_with('#')).or_else(|| lines().next()).unwrap_or_default();
    head(line.trim_start_matches(['#', '-', ' ']), 60)
}

/// 長すぎるときの警告。
pub fn warning(context: &str) -> Option<String> {
    let chars = context.chars().count();
    (chars > LARGE).then(|| format!("Large context: {chars} characters. Shorten the articles or the role in the config."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gtd::{Article, Articles, tests::sample as gtd};
    use crate::session::sample;

    fn project() -> Project {
        Project { root: "/work/app".into(), gtd_project: Some(1), articles: vec![3], run: [("test".to_string(), "x".to_string())].into(), product: None, models: Default::default(), role: None, servers: Default::default() }
    }

    fn event(n: usize, kind: Kind, tool: Option<&str>, text: &str) -> Event {
        Event { n, at: "2027-01-02T06:00:00Z".into(), kind, origin: "agent".into(), tool: tool.map(Into::into), text: text.into(), chars: 0, full: None }
    }

    #[test]
    fn the_context_goes_from_stable_to_changing() {
        let (work, premises) = gtd();
        let project = project();
        let meta = Meta { task: Some(1), ..sample("s-1") };
        let left = Meta { title: "ログを読む".into(), ..sample("s-9") };
        let events = [event(1, Kind::User, None, "前の依頼"), event(2, Kind::Assistant, None, "前の答え")];
        let parts = Parts {
            name: "web",
            role: Some("画面の担当。\n"),
            project: ("app", &project),
            premises: &premises,
            today: "2027-01-03",
            work: Some(&work),
            last: Some((&meta, &events)),
            past: &[&meta],
            spot: Spot { folder: Path::new("/work/app/.claude/worktrees/fix"), worktree: true, branch: Some("fix"), changed: Some(2) },
            unread: &[&left],
        };
        let text = slot(&parts);
        let order = [
            COMMON.trim_end(),
            SLOT.trim_end(),
            "画面の担当。",
            "# Project\n\n- 名前: app",
            "## Article 3: 開発の原則\n\n- 変更は小さくする",
            "\n- 4: 別の記事",
            "# あなた\n\n- slot の名前: web\n- 今日の日付: 2027-01-03",
            "- 番号: 1\n- 題: 集計の合計がずれる\n- 状態: inbox\n\n## 本文\n\ncalc.py",
            "## 現在地\n\n方針はA\n残りは調査",
            "\n- 1: human: 通知は要らない",
            "# 今の場所\n\n- worktree: /work/app/.claude/worktrees/fix\n- ブランチ: fix\n- commit していないファイル: 2 件\n",
            "# 直前のセッション\n\n- 2027-01-02  Task 1  題  終わった  s-1\n\n依頼:\n\n- 前の依頼\n\n答え:\n\n- 前の答え",
            "`mflw log around s-1:2`",
            "# 結果を読んでいない sub\n\n報告は `mflw sub wait ID` で読む。\n\n- s-9: ログを読む(終わった)",
            "# これまでのセッション\n\n- 2027-01-02",
            "まだ何もせず、ユーザの発言を待つ。\n",
        ];
        let places: Vec<_> = order.iter().map(|part| text.find(part).unwrap_or_else(|| panic!("{part}\n---\n{text}"))).collect();
        assert!(places.is_sorted(), "{places:?}");
        assert!(text.ends_with(order[15]) && !text.contains("- 3: 開発の原則"));
    }

    #[test]
    fn the_main_checkout_is_not_a_place_to_edit() {
        let at = |changed| spot(&Spot { folder: Path::new("/work/app"), worktree: false, branch: None, changed });
        assert!(at(Some(0)).contains("編集の前に `mflw slot worktree") && at(Some(0)).ends_with("0 件"));
        assert!(at(None).ends_with("(git の管理外)"));
    }

    #[test]
    fn long_parts_are_cut_and_say_where_the_rest_is_but_articles_are_whole() {
        let (mut work, mut premises) = gtd();
        work.task.body_md = Some("あ".repeat(8001));
        work.place = Some((2, "ゐ".repeat(4001)));
        let text = task(&work);
        assert!(text.contains("8000 文字で切った。全文は `mgtd task view 1`") && text.contains("4000 文字で切った。全文は `mgtd task comment view 2`"));
        assert_eq!((text.matches('あ').count(), text.matches('ゐ').count()), (8000, 4000));

        premises.full[0].body_md = "ゑ".repeat(LARGE + 1);
        let text = ground(("app", &project()), &premises);
        assert!(text.matches('ゑ').count() == LARGE + 1 && warning(&text).is_some() && warning("短い").is_none());
    }

    #[test]
    fn the_last_session_is_picked_from_its_history() {
        let mut events: Vec<_> = (1..=10).map(|n| event(n, Kind::Assistant, None, &format!("答え{n}番"))).collect();
        events.push(event(11, Kind::ToolCall, Some("Read"), r#"{"file_path":"/a"}"#));
        events.push(event(12, Kind::ToolCall, Some("Read"), r#"{"file_path":"/b"}"#));
        events.push(event(13, Kind::ToolCall, Some("Read"), r#"{"file_path":"/a"}"#));
        events.push(event(14, Kind::ToolCall, Some("Bash"), &format!(r#"{{"command":"echo\n{}"}}"#, "x".repeat(200))));
        let text = last(&sample("s-1"), &events);
        assert!(!text.contains("答え2番") && text.contains("- 答え3番\n") && text.contains("触れたファイル:\n\n- /b\n- /a\n"));
        assert!(text.contains(&format!("- echo {}...\n", "x".repeat(95))) && !text.contains("依頼:"), "{text}");
    }

    #[test]
    fn a_title_is_taken_from_the_first_line_that_is_not_a_heading() {
        assert_eq!(first_line("# 目的\n\n- 集計を直す\n"), "集計を直す");
        assert_eq!(first_line("# 集計を直す\n"), "集計を直す");
    }

    #[test]
    fn a_long_list_of_articles_says_how_to_read_on() {
        let article = |id| Article { id, title: Some("題".into()), body_md: String::new() };
        let premises = Premises { full: Vec::new(), listed: Articles { data: vec![article(8), article(9)], total: 5 } };
        assert!(ground(("app", &project()), &premises).ends_with("- 9: 題\n- ほかに 3 件。続きは `mgtd article list --project 1 --offset 2`"));
        assert!(ground(("app", &project()), &Premises::default()).ends_with("# 前提(Article)\n\n無い。"));
    }
}
