//! 時刻。表示と ID にはローカル時刻を使う。

use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64
}

fn local(epoch: i64) -> libc::tm {
    let time = epoch as libc::time_t;
    // SAFETY: tm は 0 で埋めてよい構造体で、localtime_r は渡した領域だけに書く
    unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&time, &mut tm);
        tm
    }
}

/// `20270102-153012`
pub fn compact(epoch: i64) -> String {
    let t = local(epoch);
    format!("{:04}{:02}{:02}-{:02}{:02}{:02}", t.tm_year + 1900, t.tm_mon + 1, t.tm_mday, t.tm_hour, t.tm_min, t.tm_sec)
}

/// `2027-01-02 15:30`
pub fn minute(epoch: i64) -> String {
    let t = local(epoch);
    format!("{:04}-{:02}-{:02} {:02}:{:02}", t.tm_year + 1900, t.tm_mon + 1, t.tm_mday, t.tm_hour, t.tm_min)
}

/// `2027-01-02` の、ローカル時刻の始まり。
pub fn date(text: &str) -> Option<i64> {
    let parts: Vec<i32> = text.split('-').map(|p| p.parse().ok()).collect::<Option<_>>()?;
    let [year, month, day] = parts[..] else { return None };
    // SAFETY: mktime は、渡した tm だけを読み書きする
    let epoch = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        (tm.tm_year, tm.tm_mon, tm.tm_mday, tm.tm_isdst) = (year.checked_sub(1900)?, month.checked_sub(1)?, day, -1);
        libc::mktime(&mut tm)
    };
    // 2月31日のような日付は別の日になるので、断る
    let t = local(epoch);
    ((t.tm_year, t.tm_mon, t.tm_mday) == (year - 1900, month - 1, day)).then_some(epoch)
}

/// `2027-01-02T15:30:12+09:00`
pub fn rfc3339(epoch: i64) -> String {
    let t = local(epoch);
    let offset = t.tm_gmtoff / 60;
    let sign = if offset < 0 { '-' } else { '+' };
    let (year, month, offset) = (t.tm_year + 1900, t.tm_mon + 1, offset.abs());
    format!("{year:04}-{month:02}-{:02}T{:02}:{:02}:{:02}{sign}{:02}:{:02}", t.tm_mday, t.tm_hour, t.tm_min, t.tm_sec, offset / 60, offset % 60)
}

/// RFC 3339 の時刻を読む。1秒より細かい所は捨てる。
pub fn parse(text: &str) -> Option<i64> {
    let number = |from: usize, to: usize| text.get(from..to)?.parse::<i64>().ok();
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    let (hour, minute, second) = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
    let zone = text.get(19..)?.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let offset = match zone.split_at_checked(1)? {
        ("Z" | "z", "") => 0,
        (sign @ ("+" | "-"), rest) => {
            let (hours, minutes) = rest.split_once(':')?;
            let minutes = hours.parse::<i64>().ok()? * 60 + minutes.parse::<i64>().ok()?;
            if sign == "-" { -minutes } else { minutes }
        }
        _ => return None,
    };
    // 3月から数えた日数(閏日が年の終わりに来る)
    let (y, m) = if month > 2 { (year, month - 3) } else { (year - 1, month + 9) };
    let days = 365 * y + y.div_euclid(4) - y.div_euclid(100) + y.div_euclid(400) + (153 * m + 2) / 5 + day - 719_469;
    Some(days * 86400 + hour * 3600 + minute * 60 + second - offset * 60)
}

/// `48s`、`10m51s`、`2h03m`、`1d02h`
pub fn span(duration: Duration) -> String {
    let s = duration.as_secs();
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m{:02}s", s / 60, s % 60),
        3600..86400 => format!("{}h{:02}m", s / 3600, s % 3600 / 60),
        _ => format!("{}d{:02}h", s / 86400, s % 86400 / 3600),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_read_and_written() {
        assert_eq!(parse("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse("2027-01-02T06:33:10.123Z"), Some(1_798_871_590));
        assert_eq!(parse("2027-01-02T15:33:10+09:00"), Some(1_798_871_590));
        assert_eq!(parse("2024-02-29T00:00:00-01:30"), Some(1_709_170_200));
        for epoch in [0, 951_782_400, 1_798_871_590] {
            assert_eq!(parse(&rfc3339(epoch)), Some(epoch));
        }
        assert_eq!(parse("2027-01-02"), None);
        assert_eq!(minute(date("2027-01-02").unwrap()), "2027-01-02 00:00");
        assert_eq!([date("2027-02-31"), date("2027-01"), date("today")], [None; 3]);
        assert_eq!(parse("2027-01-02T06:33:10"), None);
    }

    #[test]
    fn spans_are_short() {
        let text = |s| span(Duration::from_secs(s));
        assert_eq!([text(48), text(651), text(7380), text(93600)], ["48s", "10m51s", "2h03m", "1d02h"]);
    }
}
