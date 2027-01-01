//! 文字の格子と、端末への書き出し。

use std::io::{self, Write};

use ratatui::buffer::{Buffer, Cell};
use ratatui::crossterm::cursor::{Hide, MoveTo, MoveToColumn, Show};
use ratatui::crossterm::event::{DisableBracketedPaste, EnableBracketedPaste};
use ratatui::crossterm::style::{Attribute, Color as Ink, Print, SetAttribute, SetForegroundColor};
use ratatui::crossterm::terminal::{self, BeginSynchronizedUpdate, Clear, ClearType, EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::crossterm::{execute, queue};
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};

use super::text;

pub const PLAIN: Style = Style::new();
pub const BOLD: Style = Style::new().add_modifier(Modifier::BOLD);
pub const DIM: Style = Style::new().add_modifier(Modifier::DIM);
pub const REVERSE: Style = Style::new().add_modifier(Modifier::REVERSED);

pub fn canvas(width: u16, height: u16) -> Buffer {
    Buffer::empty(Rect::new(0, 0, width, height))
}

/// (x, y) から書く。右端の1桁は空けておく(端まで書くと、折り返しの扱いが端末ごとに違う)。
pub fn put(buf: &mut Buffer, y: usize, x: usize, value: &str, style: Style) {
    let (w, h) = (buf.area.width as usize, buf.area.height as usize);
    if y < h && x < w {
        buf.set_stringn(x as u16, y as u16, text::clip(value, w - x - 1), w - x - 1, style);
    }
}

/// 端末に出した内容を覚え、変わった行だけを、行の全体を消してから書き直す。
///
/// 変わった桁だけを書くと、全角の文字が端末と半分ずれたときに、消し残しが残り続ける。
#[derive(Default)]
pub struct Paper {
    shown: Option<Buffer>,
    cursor: Option<(u16, u16)>,
}

impl Paper {
    /// 次は全部の行を書き直す。大きさが変わると、tmux が行を動かしていることがある。
    pub fn forget(&mut self) {
        self.shown = None;
    }

    /// 書いた行の番号を返す。何も変わっていなければ、1文字も出さない(変換中の文字を消さないため)。
    pub fn show(&mut self, next: Buffer, cursor: Option<(u16, u16)>, out: &mut impl Write) -> io::Result<Vec<u16>> {
        let (w, h) = (next.area.width as usize, next.area.height);
        let same = self.shown.as_ref().filter(|b| b.area == next.area);
        let row = |b: &Buffer, y: u16| b.content[y as usize * w..(y as usize + 1) * w].to_vec();
        let changed: Vec<u16> = (0..h).filter(|y| same.is_none_or(|b| row(b, *y) != row(&next, *y))).collect();
        if changed.is_empty() && cursor == self.cursor {
            return Ok(changed);
        }
        queue!(out, BeginSynchronizedUpdate)?;
        if !changed.is_empty() {
            queue!(out, Hide)?;
        }
        for y in &changed {
            queue!(out, MoveTo(0, *y), SetAttribute(Attribute::Reset), Clear(ClearType::CurrentLine))?;
            write_row(&row(&next, *y), out)?;
        }
        queue!(out, SetAttribute(Attribute::Reset))?;
        match cursor {
            Some((x, y)) => queue!(out, MoveTo(x, y), Show)?,
            None => queue!(out, Hide)?,
        }
        queue!(out, EndSynchronizedUpdate)?;
        out.flush()?;
        (self.shown, self.cursor) = (Some(next), cursor);
        Ok(changed)
    }
}

fn write_row(cells: &[Cell], out: &mut impl Write) -> io::Result<()> {
    let blank = Cell::default();
    let end = cells.iter().rposition(|c| *c != blank).map_or(0, |i| i + 1);
    let (mut x, mut style) = (0, (Color::Reset, Modifier::empty()));
    while x < end {
        let cell = &cells[x];
        if (cell.fg, cell.modifier) != style {
            style = (cell.fg, cell.modifier);
            queue!(out, SetAttribute(Attribute::Reset))?;
            for (flag, attribute) in [(Modifier::BOLD, Attribute::Bold), (Modifier::DIM, Attribute::Dim), (Modifier::REVERSED, Attribute::Reverse)] {
                if style.1.contains(flag) {
                    queue!(out, SetAttribute(attribute))?;
                }
            }
            let ink = match style.0 {
                Color::Green => Some(Ink::DarkGreen),
                Color::Yellow => Some(Ink::DarkYellow),
                Color::Red => Some(Ink::DarkRed),
                Color::Cyan => Some(Ink::DarkCyan),
                _ => None,
            };
            if let Some(ink) = ink {
                queue!(out, SetForegroundColor(ink))?;
            }
        }
        queue!(out, Print(cell.symbol()))?;
        x += text::width(cell.symbol()).max(1);
        // 文字をつないだものの幅は、端末によって違う。次の桁を、文字の幅に頼らずに決める
        if cell.symbol().chars().nth(1).is_some() && x < cells.len() {
            queue!(out, MoveToColumn(x as u16))?;
        }
    }
    Ok(())
}

/// 格子の1行を、文字だけにする。
#[cfg(test)]
pub fn plain(buf: &Buffer, y: u16) -> String {
    let (mut x, mut out) = (0, String::new());
    while x < buf.area.width {
        let symbol = buf[(x, y)].symbol();
        out += symbol;
        x += text::width(symbol).max(1) as u16;
    }
    out.trim_end().to_string()
}

/// 端末を画面用に切り替え、終わるときに戻す。
pub struct Terminal;

impl Terminal {
    pub fn enter() -> io::Result<Terminal> {
        terminal::enable_raw_mode()?;
        execute!(io::stdout(), EnterAlternateScreen, EnableBracketedPaste)?;
        Ok(Terminal)
    }
}

impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = execute!(io::stdout(), DisableBracketedPaste, LeaveAlternateScreen, Show);
        let _ = terminal::disable_raw_mode();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_changed_row_is_written_whole() {
        let (mut paper, mut out) = (Paper::default(), vec![]);
        let draw = |second: &str| {
            let mut buf = canvas(20, 3);
            put(&mut buf, 0, 1, "架空の画面", PLAIN);
            put(&mut buf, 1, 1, second, PLAIN);
            buf
        };
        assert_eq!(paper.show(draw("半角abc"), None, &mut out).unwrap(), [0, 1, 2]);
        out.clear();
        // 1文字だけ変わっても、その行は先頭から書く。ほかの行には触らない
        assert_eq!(paper.show(draw("半角abd"), None, &mut out).unwrap(), [1]);
        let sent = String::from_utf8(out.clone()).unwrap();
        assert!(sent.contains("半角abd") && !sent.contains("架空"), "{sent:?}");
        out.clear();
        assert_eq!(paper.show(draw("半角abd"), None, &mut out).unwrap(), [] as [u16; 0]);
        assert!(out.is_empty());
        paper.forget();
        assert_eq!(paper.show(draw("半角abd"), None, &mut out).unwrap(), [0, 1, 2]);
    }
}
