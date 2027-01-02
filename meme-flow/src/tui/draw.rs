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
    /// 下段を送った行数
    pub scroll: usize,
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

pub fn draw(frame: &mut Frame, screen: &Screen) -> usize {
    let size = frame.area().width as usize;
    let asked = screen.prompt.map(|p| wrap(&format!("{}: {}", p.question, p.text), size.saturating_sub(1)));
    let foot = match (&asked, screen.message) {
        (Some(lines), _) => lines.clone(),
        (None, Some(message)) => wrap(message, size).into_iter().take(6).collect(),
        (None, None) => packed(screen.help, size),
    };
    let height = frame.area().height as usize;
    let detail: Vec<String> = screen.detail.iter().flat_map(|line| wrap(line, size)).collect();
    // 一覧に半分は残す
    let room = (height / 2).saturating_sub(foot.len() + 2).max(1);
    let lower = detail.len().min(room);
    let [top, middle, bottom] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(lower as u16 + 1), Constraint::Length(foot.len() as u16 + 1)]).areas(frame.area());

    let from = first(screen.selected, screen.rows.len(), top.height as usize);
    let shown = screen.rows.iter().enumerate().skip(from).take(top.height as usize);
    let lines: Vec<Line> = shown.map(|(at, row)| line(row, size, at == screen.selected, screen.active)).collect();
    frame.render_widget(Paragraph::new(lines), top);

    let scroll = screen.scroll.min(detail.len() - lower);
    section(frame, middle, detail.into_iter().skip(scroll).take(lower).collect());
    let cursor = asked.and_then(|lines| Some((width(lines.last()?) as u16, lines.len() as u16)));
    section(frame, bottom, foot);
    if let Some((x, y)) = cursor {
        frame.set_cursor_position(Position { x: bottom.x + x, y: bottom.y + y });
    }
    scroll
}

fn section(frame: &mut Frame, area: Rect, lines: Vec<String>) {
    let block = Block::new().borders(Borders::TOP).border_style(Style::new().fg(Color::DarkGray));
    frame.render_widget(Paragraph::new(lines.into_iter().map(Line::from).collect::<Vec<_>>()).block(block), area);
}

fn line(row: &Row, size: usize, selected: bool, active: bool) -> Line<'static> {
    let tone = match row.tone {
        Tone::Heading => Style::new().add_modifier(Modifier::BOLD),
        Tone::Plain => Style::new(),
        Tone::Quiet => Style::new().fg(Color::DarkGray),
        Tone::Good => Style::new().fg(Color::Green),
        Tone::Bad => Style::new().fg(Color::Yellow),
    };
    // 名前に少なくとも半分は残す
    let status = clip(&row.status, size / 2);
    let gap = usize::from(!status.is_empty());
    let name = clip(&format!("{}{}", row.mark, row.name), size.saturating_sub(width(&status) + gap));
    let space = " ".repeat(size.saturating_sub(width(&name) + width(&status)));
    let line = Line::from(vec![Span::styled(name, if row.tone == Tone::Good { Style::new() } else { tone }), Span::raw(space), Span::styled(status, tone)]);
    match (selected, active) {
        (true, true) => line.style(Style::new().add_modifier(Modifier::REVERSED)),
        (true, false) => line.style(Style::new().add_modifier(Modifier::UNDERLINED)),
        _ => line,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock;
    use crate::tui::keys;
    use crate::tui::model::{Place, detail, rows, tests as model};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    /// 全角の右半分に置かれる空白を除いた、画面の文字。
    fn drawn(columns: u16, lines: u16) -> Vec<String> {
        let (snapshot, now) = (model::sample(), clock::parse(model::NOW).unwrap());
        let rows = rows(&snapshot, false, now);
        let selected = rows.iter().position(|r| r.name == "api").unwrap();
        let place = Place::Text("方針はB。残りは、集計の画面と、長い説明の折り返しを確かめること".into());
        let detail = detail(&snapshot, &rows[selected], Some(&place), now);
        let screen = Screen { rows: &rows, selected, detail: &detail, scroll: 0, message: None, prompt: None, help: &keys::help(Some(&rows[selected].key)), active: true };
        let mut terminal = Terminal::new(TestBackend::new(columns, lines)).unwrap();
        terminal.draw(|frame| _ = draw(frame, &screen)).unwrap();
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
        (0..lines).map(text).collect()
    }

    #[test]
    fn a_narrow_screen_keeps_the_state_of_every_row() {
        let lines = drawn(50, 40);
        assert!(lines.iter().all(|line| width(line) == 50), "{lines:#?}");
        assert!(lines.iter().any(|line| line.starts_with("    原因を調べる、") && line.ends_with("  ok")), "{lines:#?}");
        assert!(lines.iter().any(|line| line.starts_with("! web") && line.ends_with("needs you  2h")));
        assert!(lines.iter().any(|line| line.starts_with("Now: 方針はB。")) && lines.iter().any(|line| line.contains("cw 81k")));
        assert!(lines.iter().any(|line| line.contains("q: leave")));
    }

    #[test]
    fn a_wide_screen_shows_everything() {
        let lines = drawn(200, 40);
        assert!(lines.iter().any(|line| line.contains("原因を調べる、とても長い題の依頼 s-8")));
        assert!(lines.iter().any(|line| line.contains("折り返しを確かめること")));
    }

    #[test]
    fn full_width_letters_count_as_two() {
        assert_eq!([clip("日本語", 6), clip("日本語", 5), clip("日本語", 4), clip("ab", 0)], ["日本語", "日本…", "日…", ""]);
        assert_eq!(wrap("あいう\n\nab", 4), ["あい", "う", "", "ab"]);
        assert_eq!(packed(&["a 入る", "b", "c 対話"], 9), ["a 入る  b", "c 対話"]);
        assert_eq!([first(0, 30, 10), first(20, 30, 10), first(29, 30, 10), first(3, 5, 10)], [0, 15, 20, 0]);
    }
}
