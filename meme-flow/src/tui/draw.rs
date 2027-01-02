//! 左の一覧の描画。会話は製品の画面がそのまま右に出るので、ここでは描かない。

use ratatui::Frame;
use ratatui::buffer::CellWidth;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph};

use super::keys::Prompt;
use super::model::{Row, Tone};

/// 描くもの。
pub struct Screen<'a> {
    pub rows: &'a [Row],
    pub selected: usize,
    pub detail: &'a [String],
    pub message: Option<&'a str>,
    pub prompt: Option<&'a Prompt>,
    pub help: &'a [&'static str],
    /// 人がこの一覧にいるか
    pub active: bool,
}

fn graphemes(text: &str) -> Vec<(String, usize)> {
    let span = Span::raw(text);
    span.styled_graphemes(Style::default()).map(|g| (g.symbol.to_string(), g.symbol.cell_width() as usize)).collect()
}

fn width(text: &str) -> usize {
    graphemes(text).iter().map(|(_, width)| width).sum()
}

/// 幅に収まるよう、後ろを切る。全角は2桁。
fn clip(text: &str, limit: usize) -> String {
    if width(text) <= limit {
        return text.into();
    }
    let mut used = 1;
    let fits = |(_, width): &(String, usize)| {
        used += width;
        used <= limit
    };
    graphemes(text).into_iter().take_while(fits).map(|(g, _)| g).collect::<String>() + if limit > 0 { "…" } else { "" }
}

/// 幅で折り返す。
fn wrap(text: &str, limit: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for line in text.lines() {
        let (mut now, mut used) = (String::new(), 0);
        for (g, width) in graphemes(line) {
            if used + width > limit && !now.is_empty() {
                lines.push(std::mem::take(&mut now));
                used = 0;
            }
            now.push_str(&g);
            used += width;
        }
        lines.push(now);
    }
    lines
}

/// 短い語を、幅に収まるだけ1行に並べる。
fn packed(words: &[&str], limit: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in words {
        match lines.last_mut() {
            Some(line) if width(line) + 2 + width(word) <= limit => *line += &format!("  {word}"),
            _ => lines.push(clip(word, limit)),
        }
    }
    lines
}

/// 選んだ行が見えるように、先頭に出す行を決める。
fn first(selected: usize, rows: usize, height: usize) -> usize {
    selected.saturating_sub(height / 2).min(rows.saturating_sub(height))
}

/// 入りきらなければ、途中で切れていることが分かるようにする。
fn cut(mut lines: Vec<String>, height: usize, size: usize) -> Vec<String> {
    if lines.len() > height {
        lines.truncate(height);
        if let Some(last) = lines.last_mut() {
            // 1桁多くして切るので、いつも … で終わる
            *last = if width(last) < size { format!("{last}…") } else { clip(&format!("{last} "), size) };
        }
    }
    lines
}

pub fn draw(frame: &mut Frame, screen: &Screen) {
    let (size, height) = (frame.area().width as usize, frame.area().height as usize);
    let asked = screen.prompt.map(|p| wrap(&format!("{}: {}", p.question, p.text), size.saturating_sub(1)));
    let foot = match (&asked, screen.message) {
        (Some(lines), _) => lines.clone(),
        (None, Some(message)) => cut(wrap(message, size), 8, size),
        (None, None) => packed(screen.help, size),
    };
    // 一覧に半分は残す
    let room = (height / 2).saturating_sub(foot.len() + 2).max(1);
    let detail = cut(screen.detail.iter().flat_map(|line| wrap(line, size)).collect(), room, size);
    let [top, middle, bottom] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(detail.len() as u16 + 1), Constraint::Length(foot.len() as u16 + 1)]).areas(frame.area());

    let lines: Vec<(usize, Line)> = screen.rows.iter().enumerate().flat_map(|(at, row)| lines(row, size, at == screen.selected, screen.active).into_iter().map(move |line| (at, line))).collect();
    let selected = lines.iter().rposition(|(at, _)| *at == screen.selected).unwrap_or(0);
    let from = first(selected, lines.len(), top.height as usize);
    let shown: Vec<Line> = lines.into_iter().skip(from).take(top.height as usize).map(|(_, line)| line).collect();
    frame.render_widget(Paragraph::new(shown), top);

    section(frame, middle, detail);
    let cursor = asked.and_then(|lines| Some((width(lines.last()?) as u16, lines.len() as u16)));
    section(frame, bottom, foot);
    if let Some((x, y)) = cursor {
        frame.set_cursor_position(Position { x: bottom.x + x, y: bottom.y + y });
    }
}

fn section(frame: &mut Frame, area: Rect, lines: Vec<String>) {
    let block = Block::new().borders(Borders::TOP).border_style(Style::new().fg(Color::DarkGray));
    frame.render_widget(Paragraph::new(lines.into_iter().map(Line::from).collect::<Vec<_>>()).block(block), area);
}

fn lines(row: &Row, size: usize, selected: bool, active: bool) -> Vec<Line<'static>> {
    let quiet = Style::new().fg(Color::DarkGray);
    let tone = match row.tone {
        Tone::Heading => Style::new().add_modifier(Modifier::BOLD),
        Tone::Quiet => quiet,
        Tone::Good => Style::new().fg(Color::Green),
        Tone::Yours => Style::new().fg(Color::Yellow),
        Tone::Bad => Style::new().fg(Color::Red),
    };
    // 名前に少なくとも半分は残す
    let status = clip(&row.status, size / 2);
    let gap = usize::from(!status.is_empty());
    let name = clip(&format!("{}{}", row.mark, row.name), size.saturating_sub(width(&status) + gap));
    let space = " ".repeat(size.saturating_sub(width(&name) + width(&status)));
    let named = if matches!(row.tone, Tone::Heading | Tone::Quiet) { tone } else { Style::new() };
    let mut lines = vec![Line::from(vec![Span::styled(name, named), Span::raw(space), Span::styled(status, tone)])];
    lines.extend(row.below.as_ref().map(|text| {
        let text = clip(text, size);
        let space = " ".repeat(size.saturating_sub(width(&text)));
        Line::from(Span::styled(text + &space, if selected { Style::new() } else { quiet }))
    }));
    let mark = match (selected, active) {
        (true, true) => Modifier::REVERSED,
        (true, false) => Modifier::UNDERLINED,
        _ => Modifier::empty(),
    };
    lines.into_iter().map(|line| line.style(Style::new().add_modifier(mark))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock;
    use crate::tui::keys;
    use crate::tui::model::{Key, Work, detail, rows, tests as model};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    /// 全角の右半分に置かれる空白を除いた、画面の文字。
    fn drawn(columns: u16, height: u16) -> Vec<String> {
        let (snapshot, now) = (model::sample(), clock::parse(model::NOW).unwrap());
        let rows = rows(&snapshot, now);
        let selected = rows.iter().position(|r| r.key == Key::Slot("web".into())).unwrap();
        let place = "方針はB。残りは、集計の画面と、長い説明の折り返しを確かめること".repeat(9);
        let work = Work::Read { title: "とても長い題の、集計の画面を直して一覧に出す仕事".into(), status: "next".into(), place: Some(place) };
        let detail = detail(&snapshot, &rows[selected], Some(&work), now);
        let screen = Screen { rows: &rows, selected, detail: &detail, message: None, prompt: None, help: &keys::help(Some(&rows[selected].key)), active: true };
        let mut terminal = Terminal::new(TestBackend::new(columns, height)).unwrap();
        terminal.draw(|frame| draw(frame, &screen)).unwrap();
        let buffer = terminal.backend().buffer().clone();
        let text = |y| {
            let (mut text, mut x) = (String::new(), 0);
            while x < columns {
                let symbol = buffer[(x, y)].symbol();
                text.push_str(symbol);
                x += width(symbol).max(1) as u16;
            }
            text
        };
        (0..height).map(text).collect()
    }

    #[test]
    fn a_narrow_screen_keeps_the_state_of_every_row() {
        let lines = drawn(50, 30);
        let has = |start: &str, end: &str| lines.iter().any(|line| line.starts_with(start) && line.trim_end().ends_with(end));
        assert!(lines.iter().all(|line| width(line) == 50), "{lines:#?}");
        assert!(has("* web  #2377", "  busy  81k") && has("    2 subs  fix/集計", "") && has("app ", "main dirty"), "{lines:#?}");
        // 入りきらない現在地は、切れていることが分かる
        assert!(has("現在地: 方針はB。", "") && has("", "…") && has("", "q: leave"), "{lines:#?}");
    }

    #[test]
    fn a_wide_screen_shows_everything() {
        let lines = drawn(200, 50);
        assert!(lines.iter().any(|line| line.contains("とても長い題の、集計の画面を直して一覧に出す仕事 (next)")));
        assert!(!lines.iter().any(|line| line.contains('…')), "{lines:#?}");
    }

    #[test]
    fn full_width_letters_count_as_two() {
        assert_eq!([clip("日本語", 6), clip("日本語", 5), clip("日本語", 4), clip("ab", 0)], ["日本語", "日本…", "日…", ""]);
        assert_eq!(wrap("あいう\n\nab", 4), ["あい", "う", "", "ab"]);
        assert_eq!(packed(&["a 入る", "b", "c 対話"], 9), ["a 入る  b", "c 対話"]);
        assert_eq!([first(0, 30, 10), first(20, 30, 10), first(29, 30, 10), first(3, 5, 10)], [0, 15, 20, 0]);
        let lines = || vec!["あいう".to_string(), "え".into(), "お".into()];
        assert_eq!([cut(lines(), 3, 6), cut(lines(), 2, 6), cut(lines(), 1, 6)], [lines(), vec!["あいう".into(), "え…".into()], vec!["あい…".into()]]);
    }
}
