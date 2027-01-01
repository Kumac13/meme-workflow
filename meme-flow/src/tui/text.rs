//! 桁数で数える文の扱い。全角は2桁。幅の数え方は、ratatui が画面に置くときと同じにする。

use ratatui::buffer::CellWidth;
use unicode_segmentation::UnicodeSegmentation;

pub fn graphemes(text: &str) -> impl DoubleEndedIterator<Item = (&str, usize)> {
    text.graphemes(true).map(|g| (g, if g.chars().any(char::is_control) { 0 } else { g.cell_width() as usize }))
}

pub fn width(text: &str) -> usize {
    graphemes(text).map(|(_, w)| w).sum()
}

/// 表示幅に収まるよう、末尾を切る。
pub fn clip(text: &str, limit: usize) -> String {
    if limit == 0 {
        return String::new();
    }
    if width(text) <= limit {
        return text.to_string();
    }
    let (mut out, mut used) = (String::new(), 0);
    for (g, w) in graphemes(text) {
        if used + w > limit - 1 {
            break;
        }
        out.push_str(g);
        used += w;
    }
    out + "…"
}

/// 表示幅に収まるよう、先頭を切って末尾を残す。
pub fn tail(text: &str, limit: usize) -> String {
    if limit == 0 {
        return String::new();
    }
    if width(text) <= limit {
        return text.to_string();
    }
    let (mut kept, mut used) = (vec![], 0);
    for (g, w) in graphemes(text).rev() {
        if used + w > limit - 1 {
            break;
        }
        kept.push(g);
        used += w;
    }
    kept.reverse();
    format!("…{}", kept.concat())
}

pub fn pad(text: &str, size: usize) -> String {
    let text = clip(text, size);
    let rest = size.saturating_sub(width(&text));
    text + &" ".repeat(rest)
}

/// 表示幅で折り返す。
pub fn wrap(text: &str, limit: usize) -> Vec<String> {
    let mut out = vec![];
    for line in text.split('\n') {
        let (mut cur, mut used) = (String::new(), 0);
        for (g, w) in graphemes(line) {
            if used + w > limit && !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
                used = 0;
            }
            cur.push_str(g);
            used += w;
        }
        out.push(cur);
    }
    out
}

/// 短い文の並びを、幅に収まるだけ1行に詰める。
pub fn pack<S: AsRef<str>>(parts: &[S], limit: usize) -> Vec<String> {
    let mut lines: Vec<String> = vec![];
    for part in parts.iter().map(AsRef::as_ref) {
        match lines.last_mut() {
            Some(cur) if width(cur) + 3 + width(part) <= limit => {
                cur.push_str("   ");
                cur.push_str(part);
            }
            _ => lines.push(part.to_string()),
        }
    }
    lines
}

/// 制御文字とエスケープ列を取り除く。改行は残し、タブは空白にする。記録の中の文で端末を操作させないため。
pub fn clean(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                Some('[') => while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {},
                Some(']' | 'P' | 'X' | '^' | '_') => {
                    while let Some(c) = chars.next_if(|c| *c != '\n') {
                        if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\r' if chars.peek() == Some(&'\n') => {}
            '\r' | '\u{2028}' | '\u{2029}' => out.push('\n'),
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            // 並びの向きを変える文字と、幅の無い文字。絵文字をつなぐ ZWJ は残す
            '\u{200b}' | '\u{200c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}' => {}
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// 見えない文字を、番号にして見せる。本人が中身を確かめて承認するものには、取り除かずにこれを使う。
pub fn reveal(text: &str) -> String {
    let hidden = |c: char| {
        c.is_control() || matches!(c, '\u{ad}' | '\u{200b}' | '\u{200c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}')
    };
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\n' => out.push('\n'),
            '\t' => out.push_str("    "),
            c if hidden(c) => out.push_str(&format!("<U+{:04X}>", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// 1行にする。
pub fn line(text: &str) -> String {
    clean(text).split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn elapsed(since: i64, now: i64) -> String {
    let sec = ((now - since) / 1000).max(0);
    match sec {
        _ if since == 0 => String::new(),
        0..60 => format!("{sec}s"),
        60..3600 => format!("{}m", sec / 60),
        3600..86400 => format!("{}h", sec / 3600),
        _ => format!("{}d", sec / 86400),
    }
}

/// 本人の時計での時刻。今日でなければ日付も付ける。
pub fn clock(at: i64, now: i64) -> String {
    let local = |ms: i64| {
        let seconds = (ms / 1000) as libc::time_t;
        // SAFETY: tm は数だけの構造体で、localtime_r は渡した tm にだけ書く
        unsafe {
            let mut tm: libc::tm = std::mem::zeroed();
            libc::localtime_r(&seconds, &mut tm);
            tm
        }
    };
    let (then, today) = (local(at), local(now));
    let time = format!("{:02}:{:02}", then.tm_hour, then.tm_min);
    if (then.tm_year, then.tm_yday) == (today.tm_year, today.tm_yday) { time } else { format!("{:02}-{:02} {time}", then.tm_mon + 1, then.tm_mday) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widths() {
        assert_eq!((width("架空a"), clip("架空の画面", 6).as_str(), tail("架空の画面", 6).as_str()), (5, "架空…", "…画面"));
        assert_eq!(pad("架空", 7), "架空   ");
        assert_eq!(wrap("架空の画面\n\nab", 5), ["架空", "の画", "面", "", "ab"]);
        // 濁点が別の文字になっている文(NFD)と、つないだ絵文字を、途中で切らない
        assert_eq!((width("か\u{3099}"), width("👨‍👩‍👧")), (2, 2));
        assert_eq!(wrap("か\u{3099}か\u{3099}", 2), ["か\u{3099}", "か\u{3099}"]);
    }

    #[test]
    fn records_cannot_drive_the_terminal() {
        assert_eq!(clean("a\u{1b}[31mb\u{1b}]0;title\u{7}c\u{1b}]52;c;x\u{1b}\\d\r\ne\tf\u{9b}2J\u{202e}"), "abcd\ne    f2J");
    }
}
