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
    fn spans_are_short() {
        let text = |s| span(Duration::from_secs(s));
        assert_eq!([text(48), text(651), text(7380), text(93600)], ["48s", "10m51s", "2h03m", "1d02h"]);
    }
}
