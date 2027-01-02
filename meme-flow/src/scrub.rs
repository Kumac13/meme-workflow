//! 秘密の値を伏せる。範囲は HOUSHO の scrub_secrets に合わせる(形の分からない、乱雑な文字列の推定は含まない)。

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::bytes::{Captures, Regex};
use serde_json::Value;

const MASK: &[u8] = b"[redacted]";

fn pattern(text: &str) -> Regex {
    Regex::new(text).expect("valid pattern")
}

/// 秘密鍵の全体。途中で切れていて終わりの行が無ければ、鍵の中身に見える所まで
static KEY: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----(?:(?s:.*?)-----END [A-Z0-9 ]*PRIVATE KEY-----|[A-Za-z0-9+/=\s]*)")
});
static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    pattern(concat!(
        r"\b(?:sk-[A-Za-z0-9_\-]{12,}|gh[po]_[A-Za-z0-9]{16,}|AKIA[0-9A-Z]{16}|xox[a-z]-[A-Za-z0-9\-]{10,}",
        r"|AIza[0-9A-Za-z_\-]{20,})"
    ))
});
static BEARER: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i)(bearer\s+)[A-Za-z0-9._\-+/=]{12,}"));
/// 名前、区切り、値。値は、引用符の中(JSON の中の \" も)か、次の空白や区切りまで
static ASSIGNED: LazyLock<Regex> = LazyLock::new(|| {
    pattern(concat!(
        r#"(?i)((?:api[_-]?key|secret(?:[_-]?access)?(?:[_-]?key)?|password|passwd|token)(?:\\?["'])?\s*[:=]\s*)"#,
        r#"(?:(\\")[^"\\\n]{6,}|(")(?:[^"\\\n]|\\.){6,}|(')(?:[^'\\\n]|\\.){6,}|[^\s"',;]{6,})"#
    ))
});
static SECRET_NAME: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?i)(?:api[_-]?key|secret(?:[_-]?access)?(?:[_-]?key)?|password|passwd|token)$"));

pub fn bytes(text: &[u8]) -> Cow<'_, [u8]> {
    let text = KEY.replace_all(text, |found: &Captures| {
        // 行番号が変わらないよう、改行の数は保つ
        let lines = found[0].iter().filter(|b| **b == b'\n').count();
        [MASK, &b"\n".repeat(lines)].concat()
    });
    let text = chain(text, |t| TOKEN.replace_all(t, MASK));
    let text = chain(text, |t| BEARER.replace_all(t, |found: &Captures| [&found[1], MASK].concat()));
    chain(text, |t| {
        ASSIGNED.replace_all(t, |found: &Captures| {
            let quote = (2..=4).find_map(|n| found.get(n)).map_or(&b""[..], |q| q.as_bytes());
            [&found[1], quote, MASK].concat()
        })
    })
}

/// 変わらなければ、写さずに元のまま返す。
fn chain<'a>(text: Cow<'a, [u8]>, step: impl for<'b> Fn(&'b [u8]) -> Cow<'b, [u8]>) -> Cow<'a, [u8]> {
    match step(&text) {
        Cow::Borrowed(_) => text,
        Cow::Owned(changed) => Cow::Owned(changed),
    }
}

pub fn text(text: &str) -> String {
    String::from_utf8_lossy(&bytes(text.as_bytes())).into_owned()
}

/// JSON の中の文字列を伏せる。秘密の名前の項目は、値を丸ごと伏せる。
pub fn value(value: Value) -> Value {
    match value {
        Value::String(s) => Value::String(text(&s)),
        Value::Array(items) => items.into_iter().map(self::value).collect(),
        Value::Object(fields) => {
            let hide = |name: &str, v: &Value| v.is_string() && SECRET_NAME.is_match(name.as_bytes());
            let mask = || Value::String(String::from_utf8_lossy(MASK).into_owned());
            Value::Object(fields.into_iter().map(|(k, v)| if hide(&k, &v) { (k, mask()) } else { (k, self::value(v)) }).collect())
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_secrets_are_masked() {
        // 検査に当たらないよう、見本は組み立てて作る
        let cases = [
            (format!("key sk-{} end", "a1".repeat(10)), "key [redacted] end"),
            (format!("ghp_{0} gho_{0}", "a1".repeat(10)), "[redacted] [redacted]"),
            (format!("AKIA{}", "A1".repeat(8)), "[redacted]"),
            (format!("xoxb-{}", "1234567890a"), "[redacted]"),
            (format!("AIza{}", "x".repeat(35)), "[redacted]"),
            ("Authorization: Bearer abcdef.123456-xyz".into(), "Authorization: Bearer [redacted]"),
            ("API_KEY=abcdef123 next".into(), "API_KEY=[redacted] next"),
            ("AWS_SECRET_ACCESS_KEY=abc/def+123".into(), "AWS_SECRET_ACCESS_KEY=[redacted]"),
            ("password = \"my long \\\" pass\" # 注".into(), "password = \"[redacted]\" # 注"),
            (r#"{"token": "abcdef", "a": 1}"#.into(), r#"{"token": "[redacted]", "a": 1}"#),
            (r#"{\"secret\":\"abcdef\",\"a\":1}"#.into(), r#"{\"secret\":\"[redacted]\",\"a\":1}"#),
        ];
        for (raw, masked) in cases {
            assert_eq!(text(&raw), masked);
            assert_eq!(text(masked), masked, "masking twice changes nothing");
        }
    }

    #[test]
    fn a_private_key_is_masked_and_lines_are_kept() {
        let kind = "RSA PRIVATE KEY";
        let whole = format!("a\n-----BEGIN {kind}-----\nMIIE\nabc=\n-----END {kind}-----\nb");
        assert_eq!(text(&whole), "a\n[redacted]\n\n\n\nb");
        let cut = format!("-----BEGIN {kind}-----\nMIIE\nabc=");
        assert_eq!(text(&cut), "[redacted]\n\n");
    }

    #[test]
    fn ordinary_text_is_left_alone() {
        for plain in ["input_tokens: 123456", "the token is fine", "task-force-one-two-three", "パスワードは無い", "commit 5866c8d4ba29acd7d56a339a4cc8dd6947a1d9b3"] {
            assert_eq!(text(plain), plain);
        }
    }

    #[test]
    fn named_fields_are_masked_whole() {
        let masked = value(serde_json::json!({"password": "a b", "command": "echo token=abcdef", "token": 3}));
        assert_eq!(masked, serde_json::json!({"password": "[redacted]", "command": "echo token=[redacted]", "token": 3}));
    }
}
