//! 左の画面を、文字の格子に描く。上から一覧、区切り線、選んでいるものの情報、知らせ、居る場所、キーの案内。

use std::path::Path;

use ratatui::buffer::Buffer;
use ratatui::style::{Color, Style};

use super::app::{App, Ask, Detail, Level, MOVE_KEYS, STARTS, start_name};
use super::canvas::{BOLD, DIM, PLAIN, REVERSE, canvas, put};
use super::list::{Group, Key, Kind, Records, Row, Tone, join, project_lines, wait_name};
use super::text::{clean, clip, clock, elapsed, line, pack, pad, tail, width, wrap};
use super::transcript::format_tokens;
use crate::config::short_path;
use crate::store::Event;
use crate::store::view::{Said, Seen};
use crate::types::{AgentState, EventKind, Origin, RequestState, Role};

/// 管理プロセスが止まっていて、届いたものがまだ実行されていない。
pub const WAITING: &str = "保存済み・実行待ち";

pub fn ink(tone: Tone) -> Style {
    match tone {
        Tone::Plain => PLAIN,
        Tone::Busy => Style::new().fg(Color::Green),
        Tone::Idle => Style::new().fg(Color::Yellow),
        Tone::Waiting => Style::new().fg(Color::Cyan),
        Tone::Bad => BOLD.fg(Color::Red),
        Tone::Dim => DIM,
    }
}

/// 本体の行数を、一覧 45% と、区切り線の下 55% に分ける。
fn split_heights(body: usize) -> (usize, usize) {
    let room = body.saturating_sub(1).max(2);
    let list = (room * 45 / 100).max(3).min(room - 1);
    (list, (room - list).max(1))
}

fn help(app: &App) -> Vec<String> {
    let prefix = &app.prefix;
    let tools = format!("{prefix} then t: tig, e: vim, s/v: shell");
    let text = |parts: &[&str]| parts.iter().map(|p| p.to_string()).collect::<Vec<_>>();
    if app.level == Level::Input {
        let mut out = text(&["keys go to the session on the right", "C-q: back to list"]);
        out.extend([tools, format!("{prefix} then q: close tig/vim/shell"), format!("{prefix} then h/j/k/l: move, [: copy")]);
        out.push("C-j/C-k: next/prev project".into());
        return out;
    }
    let mut out = if app.level == Level::Projects {
        text(&["j/k: move", "Enter: sessions", "i: input", "n: new session", "e: edit project", "N: new project"])
    } else {
        let details = if app.full { "e: summary" } else { "e: details" };
        text(&["j/k: move", "Enter/i: input", "n: new session", "x: close", details, "r: resume", "f: fork", "R: rotate", "o: go there", "m: move project", "N: new project"])
    };
    out.extend([tools, format!("{prefix} then h/j/k/l: move")]);
    let ended = match (app.level == Level::Projects, app.subs_shown()) {
        (true, _) => if app.all_ended { "h: recent ended" } else { "h: all ended" },
        (_, (true, shown)) => if shown { "h: recent calls" } else { "h: all calls" },
        (_, (false, shown)) => if shown { "h: active subs" } else { "h: all subs" },
    };
    out.extend(text(&[ended, if app.plain { "a: hide other panes" } else { "a: other panes" }]));
    out.extend(text(&[if app.level == Level::Projects { "q: leave" } else { "q: back to projects" }, "J/K: scroll note", "C-j/C-k: next/prev project"]));
    out
}

/// 問いの選択肢。
fn choices(ask: &Ask) -> Option<Vec<String>> {
    let (head, names) = match ask {
        Ask::Start { .. } => ("Start:", STARTS.iter().map(|s| format!("{}{}", start_name(*s), if *s == STARTS[0] { " (default)" } else { "" })).collect::<Vec<_>>()),
        Ask::Model { models, .. } => ("Model:", models.iter().map(|m| m.0.clone()).take(9).collect()),
        Ask::Folder { dirs, .. } => ("Dir:", dirs.iter().map(|(label, _)| label.clone()).collect()),
        Ask::Move { projects, .. } => ("Move to:", projects.iter().take(MOVE_KEYS.len()).cloned().collect()),
        _ => return None,
    };
    let numbered = names.iter().zip(MOVE_KEYS.chars()).map(|(n, key)| format!("[{key}] {n}"));
    let clear = matches!(ask, Ask::Move { .. }).then(|| "[0] clear (use cwd)".to_string());
    Some(std::iter::once(head.to_string()).chain(numbered).chain(clear).chain(["Esc: cancel".to_string()]).collect())
}

pub fn draw(app: &mut App, columns: u16, rows: u16) -> Buffer {
    let mut buf = canvas(columns, rows);
    let (h, w) = (rows as usize, columns as usize);
    if h < 10 || w < 24 {
        put(&mut buf, 0, 0, "Window too small", PLAIN);
        return buf;
    }
    match &app.ask {
        Some(Ask::Form(form)) => {
            form.draw(&mut buf);
            return buf;
        }
        Some(Ask::File { top, files, at, .. }) => {
            draw_files(&mut buf, top, files, *at);
            return buf;
        }
        _ => {}
    }
    let w = w - 1;
    let asked = app.ask.as_ref().and_then(choices);
    let keys = pack(&asked.clone().unwrap_or_else(|| help(app)), w - 1);
    let foot = keys.len() + 2;
    let body = h.saturating_sub(foot).max(1);
    let (list, note) = split_heights(body);
    let note = note.min(body.saturating_sub(list + 1));
    draw_list(app, &mut buf, list, w);
    if app.records.is_some() && app.groups.is_empty() {
        put(&mut buf, 0, 1, "No projects", DIM);
    }
    if list < body {
        draw_note(app, &mut buf, list, w, note);
    }

    let y = h.saturating_sub(foot);
    put(&mut buf, y, 1, &app.message, BOLD);
    let label = format!(" {} ", app.level.name());
    put(&mut buf, y + 1, 0, &label, REVERSE.patch(BOLD));
    let mut place = match &app.ask {
        Some(Ask::Model { rotate, .. }) => format!("{}  >  {}", app.project.as_deref().unwrap_or_default(), if *rotate { "rotate" } else { "fork" }),
        Some(Ask::Start { project } | Ask::Folder { project, .. }) => project.name.clone(),
        _ if app.level == Level::Projects => String::new(),
        _ => app.project.clone().unwrap_or_default(),
    };
    if app.level == Level::Input
        && let Some(row) = app.current()
    {
        place += &format!("  >  {}", row.left);
    }
    put(&mut buf, y + 1, label.len(), &format!(" {place}"), PLAIN);
    for (i, text) in keys.iter().enumerate() {
        put(&mut buf, y + 2 + i, 1, text, if asked.is_some() { BOLD } else { DIM });
    }
    buf
}

fn draw_list(app: &mut App, buf: &mut Buffer, height: usize, w: usize) {
    enum Line<'a> {
        Project(&'a Group),
        Child(&'a Group, &'a Row),
    }
    let mut top = app.top;
    let chosen_key = app.current().map(|r| r.key.clone());
    let mut lines = vec![];
    // 選んだ行と、その下に付く subs の最後の行
    let (mut at, mut end) = (0, 0);
    for group in &app.groups {
        let mine = Some(&group.name) == app.project.as_ref();
        if mine && app.level == Level::Projects {
            (at, end) = (lines.len(), lines.len());
        }
        lines.push(Line::Project(group));
        let mut under = false;
        for row in &group.rows {
            if row.selectable() {
                under = mine && app.level != Level::Projects && Some(&row.key) == chosen_key.as_ref();
                if under {
                    at = lines.len();
                }
            }
            if under {
                end = lines.len();
            }
            lines.push(Line::Child(group, row));
        }
    }
    // 下に空きができたら詰める。行が減っても、上に隠れたままにしない
    top = top.min(at).min(lines.len().saturating_sub(height));
    // subs が入りきらなければ、選んだ行を一番上にする
    if end >= top + height {
        top = (end + 1 - height).min(at);
    }
    for (y, item) in lines.iter().skip(top).take(height).enumerate() {
        let (Line::Project(group) | Line::Child(group, _)) = item;
        let mine = Some(&group.name) == app.project.as_ref();
        let away = app.level != Level::Projects && !mine;
        let full = |buf: &mut Buffer| put(buf, y, 0, &" ".repeat(w), REVERSE);
        match item {
            Line::Project(group) => {
                let chosen = mine && app.level == Level::Projects;
                if chosen {
                    full(buf);
                }
                let style = if chosen { REVERSE.patch(BOLD) } else if away { DIM } else { BOLD };
                let rw = width(&group.right);
                put(buf, y, 1, &clip(&group.name, (w - 2).saturating_sub(if rw > 0 { rw + 2 } else { 0 }).max(1)), style);
                if rw > 0 {
                    put(buf, y, w.saturating_sub(rw), &group.right, if chosen { REVERSE } else { ink(group.tone) });
                }
            }
            Line::Child(_, row) => {
                let indent = 3;
                let sub = row.kind == Kind::Sub;
                // 題に 12 桁は残す。担当の行は、題を切ってでも状態を全部出す
                let room = w.saturating_sub(indent + if sub { width(row.tree) } else { 12 });
                let right = row.right.iter().find(|r| width(&join(r)) <= room).or(row.right.last()).cloned().unwrap_or_default();
                let here = mine && row.selectable() && Some(&row.key) == chosen_key.as_ref();
                let (chosen, held) = (here && app.level == Level::Sessions, here && app.level == Level::Input);
                if chosen {
                    full(buf);
                }
                let dim = if row.kind == Kind::Pane { away || app.level == Level::Input } else { row.ended };
                let style = if chosen { REVERSE } else if held { BOLD } else if dim { DIM } else { PLAIN };
                let shown = clip(&join(&right), room);
                let rw = width(&shown);
                let left = format!("{}{}", row.tree, row.left);
                put(buf, y, indent, &clip(&left, (w - indent).saturating_sub(if rw > 0 { rw + 2 } else { 0 }).max(1)), style);
                let start = w.saturating_sub(rw);
                let base = if sub && row.tone != Tone::Busy && row.tone != Tone::Bad && row.tone != Tone::Waiting { DIM } else { ink(row.tone) };
                put(buf, y, start, &shown, if chosen { REVERSE } else { base });
                if shown == join(&right) {
                    let mut x = start;
                    for (text, tone) in &right {
                        if *tone != Tone::Plain {
                            put(buf, y, x, text, if chosen { ink(*tone).patch(REVERSE) } else { ink(*tone) });
                        }
                        x += width(text) + 2;
                    }
                }
            }
        }
    }
    app.top = top;
}

/// 一覧と下段の間の区切り線。Task の番号・状態・行の位置をこの1行に入れる。コンテキスト量は、幅に余りがあるときだけ。
fn rule(w: usize, title: &str, tags: &[String], context: &str, position: &str) -> String {
    let mut head = format!("─ {title}");
    for tag in tags.iter().filter(|t| !t.is_empty()) {
        head += &format!("  {}", clip(tag, 13));
    }
    let end = if position.is_empty() { String::new() } else { format!(" {position} ─") };
    if !context.is_empty() && width(&head) + width(&end) + 4 + width(context) <= w {
        head += &format!("  {context}");
    }
    head.push(' ');
    let fill = w.saturating_sub(width(&head) + width(&end));
    clip(&(head + &"─".repeat(fill) + &end), w)
}

/// 下段に出すもの。
pub struct Note {
    pub title: &'static str,
    pub tags: Vec<String>,
    /// モデルとコンテキスト量(fable 214k)
    pub context: String,
    pub lines: Vec<String>,
    /// 記録ではなく、案内の文
    pub hint: bool,
}

fn draw_note(app: &mut App, buf: &mut Buffer, y: usize, w: usize, height: usize) {
    let of = if app.level == Level::Projects {
        (app.project.clone().unwrap_or_default(), None, false)
    } else {
        (app.project.clone().unwrap_or_default(), app.current().map(|r| r.key.clone()), app.full)
    };
    if app.note_of.as_ref() != Some(&of) {
        (app.note_of, app.note_top) = (Some(of), 0);
    }
    let room = (w - 2).max(4);
    let note = note_of(app, room);
    let lines: Vec<String> = note.lines.iter().flat_map(|l| wrap(l, room)).collect();
    app.note_height = height.max(1);
    app.note_top = app.note_top.min(lines.len().saturating_sub(height));
    let top = app.note_top;
    let position = if lines.len() > height && height > 0 { format!("{}-{}/{}", top + 1, (top + height).min(lines.len()), lines.len()) } else { String::new() };
    put(buf, y, 0, &rule(w, note.title, &note.tags, &note.context, &position), PLAIN);
    for (i, text) in lines.iter().skip(top).take(height).enumerate() {
        put(buf, y + 1 + i, 1, text, if note.hint { DIM } else if text.starts_with('#') { BOLD } else { PLAIN });
    }
}

/// Project が1つも無いときに、下段に出すこと。
fn first_steps(records: &Records) -> Vec<String> {
    let folder = records.from.as_deref().map(|f| short_path(Path::new(f))).filter(|f| f != "~");
    let mut out = vec!["# No projects".to_string(), "Press N to register a project.".into()];
    out.extend(folder.map(|f| format!("It is filled in with {f}")));
    out.extend([String::new(), "Then press n to start a session in it.".into()]);
    out
}

fn note_of(app: &App, room: usize) -> Note {
    let hint = |title, text: &str| Note { title, tags: vec![], context: String::new(), lines: if text.is_empty() { vec![] } else { vec![text.to_string()] }, hint: true };
    if app.level == Level::Projects {
        let lines = match app.records.as_ref().filter(|r| r.config.projects.is_empty()) {
            Some(records) => first_steps(records),
            None => app.group().map(|g| project_lines(g, room)).unwrap_or_default(),
        };
        return Note { title: "PROJECT", tags: vec![], context: String::new(), lines, hint: false };
    }
    let Some(row) = app.current() else {
        return hint("NOTE", if app.records.is_some() && app.project.is_some() { "No sessions here. Press n to start one." } else { "" });
    };
    let Some(agent) = row.agent() else {
        return hint("NOTE", if row.key == Key::Master { "Takes requests and passes them to parents. Enter: open" } else { "Not an agent session" });
    };
    // 読み終わるまでは空けておく。前の行のものは出さない
    let (Some(records), Some(detail)) = (&app.records, app.detail()) else { return hint("NOTE", "") };
    match records.seen(agent) {
        Some(seen) => session_note(seen, records, detail, app.full),
        None => hint("NOTE", ""),
    }
}

/// 誰が出したか。
pub fn sender(event: &Event, name: impl Fn(&str) -> String) -> String {
    match (event.origin, &event.from_agent) {
        (Origin::Human, _) => "human".into(),
        (_, Some(agent)) => name(agent),
        (origin, None) => origin.as_str().into(),
    }
}

/// 記録の中の文。見出しと見分けられるよう、字下げする。
fn body(text: &str) -> Vec<String> {
    clean(text).trim_end().lines().map(|l| format!("  {l}")).collect()
}

/// 交代で引き継いだものの、元の宛先。
fn taken(event: &Event, name: impl Fn(&str) -> String) -> String {
    match &event.delivery {
        Some(d) if d.original_agent != d.agent_id => format!("  (taken over from {})", name(&d.original_agent)),
        _ => String::new(),
    }
}

/// 下段。Task・依頼と発信者・未処理の承認と質問・待っている相手・担当・次の操作を、記録から出す。
pub fn session_note(seen: &Seen, records: &Records, detail: &Detail, full: bool) -> Note {
    let (a, now) = (&seen.agent, records.at);
    let Some(s) = &detail.situation else { return Note { title: "NOTE", tags: vec![], context: String::new(), lines: vec![], hint: true } };
    let name = |id: &str| records.title(id);
    let tasks = s.request.as_ref().map(|(_, e)| e.tasks.clone()).unwrap_or_default();
    let state = s.request.as_ref().map(|(r, _)| r.as_str().to_string()).unwrap_or_default();
    let tags = vec![tasks.first().map(|t| format!("#{t}")).unwrap_or_default(), state.clone()];
    let mut out: Vec<String> = vec![];

    out.push("# Next".into());
    let product = records.products.get(&a.id);
    let waiting = product.is_none() && (seen.unwatched || (!records.manager && (s.waiting > 0 || a.state == AgentState::Runnable)));
    if waiting {
        out.push(format!("  {WAITING} (manager not running)"));
    }
    // 製品の親は管理プロセスが動かさない。いつ読まれるかを、CLI と同じ文で出す
    if let Some(note) = product.map(|p| &p.note).filter(|n| s.waiting > 0 && !n.is_empty()) {
        out.push(format!("  {note}"));
    }
    match a.state {
        _ if product.is_some_and(|p| p.closed) => out.push("  r: resume".into()),
        AgentState::Unknown if product.is_some() => out.push(format!("  whether the {} session is open cannot be observed now", a.runner)),
        _ if product.is_some_and(|p| p.approval) => out.push("  Enter: answer on its screen".into()),
        AgentState::Running if product.is_some() => out.push("  Running".into()),
        AgentState::Idle | AgentState::Runnable if product.is_some() => out.push("  Enter: input".into()),
        AgentState::Failed | AgentState::Unknown if !seen.unwatched => {
            out.extend(body(if a.failure.is_empty() { a.state.as_str() } else { &a.failure }));
            out.push("  r: resume".into());
        }
        AgentState::Stopped if a.transferred_to.is_some() => out.push("  Rotated. Its work continues in the session below".into()),
        AgentState::Stopped => out.push("  r: resume".into()),
        _ if !s.approvals.is_empty() => out.push("  Enter: review the approval".into()),
        _ if !s.questions.is_empty() => out.push("  Enter: reply to the question".into()),
        _ if a.unread > 0 => out.push(format!("  Enter: read {} unread", a.unread)),
        AgentState::Running => out.push("  Running".into()),
        AgentState::Runnable if !waiting => out.push("  Starts soon".into()),
        AgentState::Runnable | AgentState::Failed | AgentState::Unknown => {}
        AgentState::Idle => out.push("  Enter: send a request".into()),
    }
    // 右には製品の画面が出るので、届いたものはここで読む
    if product.is_some() && a.unread > 0 && !full {
        out.push(format!("  e: read {} unread", a.unread));
    }
    let before = records.before(&a.id).map(|b| ("Rotated from", b.agent.id.as_str()));
    let links = [a.transferred_to.as_deref().map(|id| ("Rotated to", id)), before, a.forked_from.as_deref().map(|id| ("Forked from", id))];
    out.extend(links.iter().flatten().map(|(how, id)| format!("  {how} {}  ({})", name(id), id.chars().take(8).collect::<String>())));

    if !tasks.is_empty() {
        out.extend([String::new(), "# Task".into(), format!("  {}", tasks.iter().map(|t| format!("#{t}")).collect::<Vec<_>>().join(" "))]);
    }
    if !s.approvals.is_empty() {
        out.extend([String::new(), "# Approvals".into()]);
        for approval in &s.approvals {
            out.push(format!("  {}  {}", approval.action, line(&approval.target)));
        }
    }
    let waits: Vec<_> = records.waits.iter().filter(|w| w.agent_id == a.id).collect();
    if !waits.is_empty() {
        out.extend([String::new(), "# Waits".into()]);
        let text = |id: &str| records.holders.get(id).map(|(agent, text)| (name(agent), clip(&line(text), 40)));
        for wait in waits {
            let mine = text(&wait.request_id).map(|(_, t)| t).unwrap_or_default();
            out.push(format!("  {}  {}  {mine}", wait_name(wait.state), elapsed(wait.since, now)));
            out.extend(wait.on.iter().filter_map(|id| text(id)).map(|(agent, text)| format!("    for {agent}: {text}")));
        }
    }
    if !s.questions.is_empty() {
        out.extend([String::new(), "# Questions".into()]);
        for question in &s.questions {
            out.extend(body(&question.body));
            out.push(format!("  (waiting: {})", line(&question.step)));
        }
    }
    if let Some((_, event)) = &s.request {
        out.extend([String::new(), format!("# Request  {state}  from {}  {}{}", sender(event, name), clock(event.created_at, now), taken(event, name))]);
        out.extend(body(&event.body));
        for more in &s.more {
            out.push(format!("# {}  from {}  {}", more.kind, sender(more, name), clock(more.created_at, now)));
            out.extend(body(&more.body));
        }
    }
    if !s.open.is_empty() {
        out.extend([String::new(), "# Other requests".into()]);
        out.extend(s.open.iter().map(|r| format!("  {}  {}  {}", r.state, clock(r.created_at, now), clip(&line(&r.body), 80))));
    }
    if a.role == Role::Master && !s.called.is_empty() {
        out.extend([String::new(), "# Calls".into()]);
        for call in &s.called {
            let place = records.seen(&call.agent).map(|s| s.agent.project.clone()).unwrap_or_default();
            out.push(format!("  {}  {place} / {}  {}", call.state, name(&call.agent), elapsed(call.at, now)));
        }
    }
    let subs: Vec<&Seen> = records.seen.iter().filter(|x| x.agent.role == Role::Sub && x.agent.owner_id.as_deref() == Some(&a.id)).collect();
    if !subs.is_empty() {
        out.extend([String::new(), "# Subs".into()]);
        for sub in subs {
            let request = sub.request.map(RequestState::as_str).unwrap_or_default();
            out.push(format!("  {}  {}  {request}", name(&sub.agent.id), sub.agent.state));
        }
    }
    if full {
        out.extend([String::new(), "# Details".into()]);
        out.extend([("id", a.id.as_str()), ("role", a.role.as_str()), ("runner", &a.runner), ("model", &a.model), ("cwd", &a.cwd), ("state", a.state.as_str())].map(|(k, v)| format!("  {} {}", pad(k, 7), line(v))));
        out.extend([String::new(), "# Events".into()]);
        for (at, said) in detail.talk.iter().flat_map(|t| t.said.iter().rev()) {
            if let Said::Event(event) = said {
                out.push(format!("  {}  {} from {}{}", clock(*at, now), event.kind, sender(event, name), progress(event, now)));
                out.push(format!("    {}", clip(&line(&event.body), 120)));
            }
        }
    }
    // 止まった会話の量は、一覧と同じく出さない
    let context = match records.products.get(&a.id) {
        Some(product) if a.state != AgentState::Stopped => [product.info.model.clone(), format_tokens(product.info.tokens)].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" "),
        _ => String::new(),
    };
    Note { title: "NOTE", tags, context, lines: out, hint: false }
}

/// 届いたものが、どこまで進んだか。
fn progress(event: &Event, now: i64) -> String {
    let Some(d) = &event.delivery else { return String::new() };
    let steps = [("presented", d.presented_at), ("received", d.received_at), ("handled", d.handled_at)];
    let done: Vec<String> = steps.iter().filter_map(|(name, at)| at.map(|at| format!("{name} {}", clock(at, now)))).collect();
    format!("  [{}]", if done.is_empty() { "stored".into() } else { done.join(", ") })
}

/// 依頼・返信などの呼び名。会話の画面の見出しに使う。
pub fn kind_name(kind: EventKind) -> &'static str {
    match kind {
        EventKind::Request => "依頼",
        EventKind::Question => "質問",
        EventKind::Reply => "返信",
        EventKind::Correction => "訂正",
        EventKind::Progress => "経過",
        EventKind::Completed => "完了",
        EventKind::Failed => "失敗",
        EventKind::Cancel => "取消",
        EventKind::Approval => "承認",
        EventKind::Monitor => "知らせ",
    }
}

fn draw_files(buf: &mut Buffer, top: &str, files: &[String], at: usize) {
    let (height, w) = (buf.area.height as usize, buf.area.width as usize - 2);
    let base = top.rsplit('/').next().unwrap_or(top);
    put(buf, 0, 1, &pad(&format!("Open in vim   {base}   {}/{}", at + 1, files.len()), w), REVERSE.patch(BOLD));
    let room = height - 4;
    let first = (at + 1).saturating_sub(room);
    for (y, name) in files.iter().enumerate().skip(first).take(room) {
        let number = if y < 9 { format!("[{}] ", y + 1) } else { "    ".into() };
        let name: String = name.chars().map(|c| if c.is_control() { '?' } else { c }).collect();
        let shown = format!("{number}{}", tail(&name, w - number.len()));
        put(buf, 2 + y - first, 1, &pad(&shown, w), if y == at { REVERSE } else { PLAIN });
    }
    put(buf, height - 1, 1, "j/k: move  Enter/1-9: open  Esc: cancel", BOLD);
}
