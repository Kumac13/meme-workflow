//! log コマンド。過去のセッションの実行履歴を探して読む。返すのは、出す文章。

use regex::{Regex, RegexBuilder};
use serde_json::{Value, json};

use crate::cli::{Page, Scope, Search};
use crate::error::{At, Failure, Result, failed, misuse};
use crate::events::{self, Event, Kind};
use crate::session::Meta;
use crate::state::State;
use crate::clock;

/// 当たった所の前と後に、それぞれ出す文字数
const AROUND: usize = 120;
const LINES: usize = 200;
/// show で出す1行の長さ。改行の無い長い出力で、会話を埋めないため
const WIDTH: usize = 2000;

impl Scope {
    /// inside は、呼んだ側の親の名前。既定の範囲は、その親と、その親が起動した sub。
    fn holds(&self, meta: &Meta, inside: Option<&str>) -> bool {
        let parent = self.parent.as_deref().or(inside.filter(|_| !self.all));
        self.task.is_none_or(|task| meta.task == Some(task)) && parent.is_none_or(|parent| meta.parent.as_deref() == Some(parent))
    }
}

/// 一覧の続きがあるときだけ、最後に足す1行。
fn more(shown: usize, total: usize, page: &Page) -> Option<String> {
    let next = page.offset + shown;
    (next < total).then(|| format!("{shown} of {total} shown. Next: --offset {next}"))
}

fn text(lines: Vec<String>) -> String {
    lines.join("\n") + "\n"
}

fn minute(at: &str) -> String {
    clock::parse(at).map_or_else(|| at.to_string(), clock::minute)
}

/// `s-...:57  2027-01-02 15:33  error  Bash`
fn head(id: &str, event: &Event) -> String {
    let tool = event.tool.as_ref().map(|t| format!("  {t}")).unwrap_or_default();
    format!("{id}:{}  {}  {}{tool}", event.n, minute(&event.at), event.kind.name())
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// from から to の前後を、1行にして返す。
fn snippet(text: &str, from: usize, to: usize) -> String {
    let start = text[..from].char_indices().rev().nth(AROUND - 1).map_or(0, |(at, _)| at);
    let end = text[to..].char_indices().nth(AROUND).map_or(text.len(), |(at, _)| to + at);
    let (before, after) = (if start > 0 { "..." } else { "" }, if end < text.len() { "..." } else { "" });
    format!("{before}{}{after}", one_line(&text[start..end]))
}

/// 探す条件。
struct Query {
    words: Vec<Regex>,
    tool: Option<String>,
    error: bool,
    since: Option<i64>,
}

impl Query {
    fn new(args: &Search) -> Result<Query> {
        if args.words.iter().any(|w| w.trim().is_empty()) {
            return Err(misuse("A search word is empty."));
        }
        let compile = |word: &String| RegexBuilder::new(&regex::escape(word)).case_insensitive(true).build();
        let words = args.words.iter().map(compile).collect::<std::result::Result<_, _>>();
        let date = |text: &String| clock::date(text).ok_or_else(|| misuse(format!("Not a date: {text}. Use YYYY-MM-DD")));
        Ok(Query {
            words: words.map_err(|e| misuse(format!("Cannot search for that: {e}")))?,
            tool: args.tool.clone(),
            error: args.error,
            since: args.since.as_ref().map(date).transpose()?,
        })
    }

    fn fits(&self, event: &Event) -> bool {
        (!self.error || event.kind == Kind::Error)
            && self.tool.as_ref().is_none_or(|t| event.tool.as_ref().is_some_and(|tool| tool.eq_ignore_ascii_case(t)))
            && self.since.is_none_or(|since| clock::parse(&event.at).is_some_and(|at| at >= since))
            && self.words.iter().all(|w| w.is_match(&event.text))
    }

    /// 最初の語の前後。
    fn snippet(&self, event: &Event) -> String {
        let (from, to) = self.words.first().and_then(|w| w.find(&event.text)).map_or((0, 0), |m| (m.start(), m.end()));
        snippet(&event.text, from, to)
    }
}

pub fn search(state: &State, args: &Search, inside: Option<&str>, json: bool) -> Result<String> {
    let query = Query::new(args)?;
    let mut hits = Vec::new();
    let mut missing = 0;
    for meta in state.sessions().iter().filter(|m| args.scope.holds(m, inside)) {
        match events::read(&state.session(&meta.id)?) {
            Some(events) => hits.extend(events.into_iter().filter(|e| query.fits(e)).map(|e| (meta.id.clone(), e))),
            None => missing += usize::from(!meta.state.is_live()),
        }
    }
    hits.sort_by_cached_key(|(id, event)| std::cmp::Reverse((clock::parse(&event.at), id.clone(), event.n)));
    let total = hits.len();
    let shown: Vec<_> = hits.iter().skip(args.page.offset).take(args.page.limit).collect();
    if json {
        let hits = shown.iter().map(|(id, e)| {
            json!({"id": format!("{id}:{}", e.n), "at": e.at, "kind": e.kind, "origin": e.origin, "tool": e.tool, "chars": e.chars, "snippet": query.snippet(e)})
        });
        let value = json!({"total": total, "offset": args.page.offset, "hits": hits.collect::<Value>(), "sessions_without_history": missing});
        return Ok(format!("{value}\n"));
    }
    let mut lines: Vec<_> = shown.iter().map(|(id, event)| format!("{}  {}", head(id, event), query.snippet(event))).collect();
    lines.extend((total == 0).then(|| "No matches.".to_string()));
    lines.extend(more(shown.len(), total, &args.page));
    lines.extend((missing > 0).then(|| format!("{missing} ended sessions have no history yet. Build it: mflw log rebuild")));
    Ok(text(lines))
}

/// `セッションID:n` が指すもの。
fn locate(state: &State, id: &str) -> Result<(String, usize, Vec<Event>)> {
    let wrong = || misuse(format!("Not an event ID: {id}. Use SESSION:N, as printed by: mflw log search"));
    let (session, n) = id.rsplit_once(':').ok_or_else(wrong)?;
    let n: usize = n.parse().map_err(|_| wrong())?;
    let meta = state.load(session)?;
    let events = match events::read(&state.session(session)?) {
        Some(events) => events,
        None if meta.state.is_live() => return Err(unfinished(session)),
        None => return Err(failed(format!("{session} has no history yet. Build it: mflw log rebuild {session}"))),
    };
    let at = events.iter().position(|e| e.n == n);
    let at = at.ok_or_else(|| failed(format!("Event not found: {id}. {session} has {} events.", events.len())))?;
    Ok((session.to_string(), at, events))
}

fn unfinished(id: &str) -> Failure {
    failed(format!("{id} is still running. Its history is written when it ends."))
}

/// `A-B`。1から数える。
fn range(text: &str) -> Result<(usize, usize)> {
    let (from, to) = text.split_once('-').unwrap_or((text, text));
    let pair = from.parse().ok().zip(to.parse().ok()).filter(|(from, to)| 1 <= *from && from <= to);
    pair.ok_or_else(|| misuse(format!("Not a line range: {text}. Use A-B, for example 1-200")))
}

/// 会話を埋めない長さに切る。
fn cut(line: &str) -> String {
    match line.char_indices().nth(WIDTH) {
        None => line.to_string(),
        Some((at, _)) => format!("{}... ({} chars in this line)", &line[..at], line.chars().count()),
    }
}

pub fn show(state: &State, id: &str, lines: Option<&str>, json: bool) -> Result<String> {
    let (from, to) = lines.map_or(Ok((1, LINES)), range)?;
    let (session, at, events) = locate(state, id)?;
    let event = &events[at];
    let dir = state.session(&session)?;
    let path = event.full.as_ref().map(|inside| dir.join(inside));
    let full = match &path {
        Some(path) => String::from_utf8_lossy(&std::fs::read(path).at(path)?).into_owned(),
        None => event.text.clone(),
    };
    let total = full.lines().count();
    if from > total.max(1) {
        return Err(failed(format!("{id} has only {total} lines.")));
    }
    let shown: Vec<_> = full.lines().skip(from - 1).take(to - from + 1).map(cut).collect();
    if json {
        let value = json!({"id": id, "at": event.at, "kind": event.kind, "origin": event.origin, "tool": event.tool,
            "total_lines": total, "from": from, "lines": shown, "full_text": path});
        return Ok(format!("{value}\n"));
    }
    let last = from - 1 + shown.len();
    let mut out = vec![format!("{}  {total} lines, {} chars", head(&session, event), event.chars)];
    out.extend(shown);
    if last < total {
        out.push(format!("{} of {total} lines shown. Next: --lines {}-{}", last + 1 - from, last + 1, (last + LINES).min(total)));
    }
    out.extend(path.map(|path| format!("full text: {}", path.display())));
    Ok(text(out))
}

pub fn around(state: &State, id: &str, count: usize, json: bool) -> Result<String> {
    let (session, at, events) = locate(state, id)?;
    let near = &events[at.saturating_sub(count)..events.len().min(at.saturating_add(count).saturating_add(1))];
    if json {
        return Ok(format!("{}\n", json!(near)));
    }
    let line = |event: &Event| {
        let mark = if event.n == events[at].n { ">" } else { " " };
        // 検索の結果と同じくらいの長さを、先頭から出す
        let text = one_line(&event.text);
        let end = text.char_indices().nth(2 * AROUND).map_or(text.len(), |(at, _)| at);
        format!("{mark} {}  {}{}", head(&session, event), &text[..end], if end < text.len() { "..." } else { "" })
    };
    Ok(text(near.iter().map(line).collect()))
}

pub fn sessions(state: &State, scope: &Scope, page: &Page, inside: Option<&str>, json: bool) -> Result<String> {
    let all: Vec<_> = state.sessions().into_iter().filter(|m| scope.holds(m, inside)).collect();
    let shown: Vec<_> = all.iter().skip(page.offset).take(page.limit).collect();
    if json {
        return Ok(format!("{}\n", json!({"total": all.len(), "offset": page.offset, "sessions": shown})));
    }
    let mut lines: Vec<_> = shown.iter().map(|m| format!("{}  {}", m.row(), minute(&m.started_at))).collect();
    lines.extend(all.is_empty().then(|| "No sessions.".to_string()));
    lines.extend(more(shown.len(), all.len(), page));
    Ok(text(lines))
}

/// 終わったセッションの履歴を作り直す。1つ失敗しても、残りは続ける。
pub fn rebuild(state: &State, id: Option<&str>, json: bool) -> Result<String> {
    let targets = match id {
        Some(id) => vec![state.load(id)?],
        None => state.sessions().into_iter().filter(|m| !m.state.is_live()).collect(),
    };
    if let Some(live) = targets.iter().find(|m| m.state.is_live()) {
        return Err(unfinished(&live.id));
    }
    let errors: Vec<_> = targets
        .iter()
        .filter_map(|meta| events::build(state, meta).err().map(|error| format!("{}: {}", meta.id, error.message)))
        .collect();
    let built = targets.len() - errors.len();
    match (errors.is_empty(), json) {
        (true, true) => Ok(format!("{}\n", json!({"rebuilt": built}))),
        (true, false) => Ok(format!("Rebuilt {built} sessions.\n")),
        (false, _) => Err(failed(format!("Rebuilt {built} of {} sessions.\n{}", targets.len(), errors.join("\n")))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::sample;

    struct Past {
        dir: tempfile::TempDir,
    }

    fn event(n: usize, kind: Kind, tool: Option<&str>, text: &str) -> Event {
        let at = format!("2027-01-02T06:{:02}:00Z", n % 60);
        Event { n, at, kind, origin: "agent".into(), tool: tool.map(str::to_string), text: text.into(), chars: text.chars().count(), full: None }
    }

    impl Past {
        fn new() -> Past {
            Past { dir: tempfile::tempdir().unwrap() }
        }

        fn state(&self) -> State {
            State { root: self.dir.path().into() }
        }

        fn session(&self, meta: Meta, events: &[Event]) {
            let state = self.state();
            let dir = state.dir(format!("sessions/{}/outputs", meta.id)).unwrap();
            state.save(&meta).unwrap();
            let lines: String = events.iter().map(|e| json!(e).to_string() + "\n").collect();
            std::fs::write(dir.with_file_name("events.jsonl"), lines + "{broken\n").unwrap();
        }

        fn search(&self, inside: Option<&str>, change: impl FnOnce(&mut Search)) -> String {
            let scope = Scope { task: None, parent: None, all: false };
            let page = Page { limit: 20, offset: 0 };
            let mut args = Search { words: vec!["needle".into()], scope, tool: None, error: false, since: None, page };
            change(&mut args);
            search(&self.state(), &args, inside, false).unwrap()
        }
    }

    #[test]
    fn hits_are_newest_first_and_paged() {
        let past = Past::new();
        let many: Vec<_> = (1..=25).map(|n| event(n, Kind::Assistant, None, &format!("Needle 番号{n}"))).collect();
        past.session(sample("s-1"), &many);
        let first = past.search(None, |_| {});
        let lines: Vec<_> = first.lines().collect();
        let at = minute("2027-01-02T06:25:00Z");
        assert_eq!((lines.len(), lines[0]), (21, format!("s-1:25  {at}  assistant  Needle 番号25").as_str()));
        assert_eq!(lines[20], "20 of 25 shown. Next: --offset 20");
        assert_eq!(past.search(None, |a| a.page.offset = 20).lines().count(), 5);
        // すべての語を含むもの。日本語は部分一致
        assert_eq!(past.search(None, |a| a.words.push("号7".into())).lines().count(), 1);
        assert_eq!(past.search(None, |a| a.words.push("無い".into())), "No matches.\n");
    }

    #[test]
    fn hits_are_narrowed_by_kind_tool_and_date() {
        let past = Past::new();
        let events = [event(1, Kind::ToolCall, Some("Bash"), "needle"), event(2, Kind::Error, Some("Bash"), "needle"), event(3, Kind::Assistant, None, "needle")];
        past.session(sample("s-1"), &events);
        assert_eq!(past.search(None, |a| a.error = true).lines().count(), 1);
        assert_eq!(past.search(None, |a| a.tool = Some("bash".into())).lines().count(), 2);
        assert_eq!(past.search(None, |a| a.since = Some("2027-01-04".into())), "No matches.\n");
    }

    #[test]
    fn inside_a_parent_only_its_own_sessions_are_seen() {
        let scope = |parent: Option<&str>, all| Scope { task: None, parent: parent.map(str::to_string), all };
        let mine = Meta { parent: Some("a".into()), task: Some(1), ..sample("s-1") };
        let other = Meta { parent: Some("b".into()), ..sample("s-2") };
        assert!(scope(None, false).holds(&mine, Some("a")) && !scope(None, false).holds(&other, Some("a")));
        assert!(scope(Some("b"), false).holds(&other, Some("a")) && scope(None, true).holds(&other, Some("a")));
        assert!(!Scope { task: Some(1), ..scope(None, true) }.holds(&other, None));
    }

    #[test]
    fn a_long_result_is_read_from_its_file_in_parts() {
        let past = Past::new();
        let long: Vec<_> = (1..=900).map(|n| format!("行 {n}")).collect();
        let full = Event { full: Some("outputs/e2.txt".into()), ..event(2, Kind::Error, Some("Bash"), "行 1") };
        past.session(sample("s-1"), &[event(1, Kind::User, None, "依頼"), full, event(3, Kind::Assistant, None, &"x".repeat(5000))]);
        std::fs::write(past.dir.path().join("sessions/s-1/outputs/e2.txt"), long.join("\n")).unwrap();
        let shown = |id: &str, lines| show(&past.state(), id, lines, false);
        assert!(shown("s-1:2", None).unwrap().contains("\n行 200\n200 of 900 lines shown. Next: --lines 201-400\nfull text: "));
        assert!(shown("s-1:2", Some("899-950")).unwrap().contains("900 lines, 3 chars\n行 899\n行 900\nfull text: "));
        assert!(shown("s-1:3", None).unwrap().len() < 2200, "one huge line is cut");
        assert_eq!(shown("s-1:2", Some("901-902")).unwrap_err().code, 1);
        assert_eq!([shown("s-1", None), shown("s-1:2", Some("5-1"))].map(|r| r.unwrap_err().code), [2, 2]);

        let near = around(&past.state(), "s-1:1", 1, false).unwrap();
        assert!(near.starts_with("> s-1:1  ") && near.lines().nth(1).unwrap().starts_with("  s-1:2  ") && near.lines().count() == 2);
    }

    #[test]
    fn a_snippet_is_cut_on_both_sides() {
        let text = format!("{}\n目印{}", "前".repeat(300), "後".repeat(300));
        let at = text.find("目印").unwrap();
        // 改行も1文字に数える
        assert_eq!(snippet(&text, at, at + "目印".len()), format!("...{} 目印{}...", "前".repeat(119), "後".repeat(120)));
    }

    #[test]
    fn a_session_without_history_is_named_and_can_be_rebuilt() {
        let past = Past::new();
        let state = past.state();
        let dir = state.dir("sessions/s-1").unwrap();
        state.save(&sample("s-1")).unwrap();
        assert!(past.search(None, |_| {}).ends_with("1 ended sessions have no history yet. Build it: mflw log rebuild\n"));
        assert!(rebuild(&state, None, false).unwrap_err().message.starts_with("Rebuilt 0 of 1 sessions.\ns-1: "));
        std::fs::write(dir.join("request.md"), "needle").unwrap();
        assert_eq!(rebuild(&state, None, false).unwrap(), "Rebuilt 1 sessions.\n");
        assert!(past.search(None, |_| {}).starts_with("s-1:1  "));
    }
}
