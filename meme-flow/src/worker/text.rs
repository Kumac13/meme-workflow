//! 担当に渡す文と、担当が返した文の扱い。

use serde_json::{Value, json};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::providers::GTD_TOOLS;
use crate::store::worker::Dispatch;

/// 制御文字とエスケープ列を取り除く。改行は残し、タブは空白にする。
fn clean(text: &str) -> String {
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                // 色やカーソルの移動
                Some('[') => while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {},
                // OSC などの文字列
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
            '\r' | '\n' | '\u{2028}' | '\u{2029}' => out.push('\n'),
            '\t' => out.push_str("    "),
            '\u{ad}' | '\u{200b}' | '\u{200c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' => {}
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn one_line(text: &str) -> String {
    clean(text).split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 表示の幅に収める。
fn clip(text: &str, width: usize) -> String {
    if text.width() <= width {
        return text.into();
    }
    let mut used = 0;
    let fits = text.chars().take_while(|c| {
        used += c.width().unwrap_or(0);
        used < width
    });
    fits.collect::<String>() + "…"
}

/// この回の作業を表す題。指定が無ければ、依頼の最初の意味のある行から作る。作れなければ None。
pub fn headline(title: Option<&str>, prompt: &str) -> Option<String> {
    let given = title.map(one_line).filter(|t| !t.is_empty());
    let text = clean(prompt);
    let line = || {
        text.lines().find_map(|line| {
            let line = line.replace("**", "");
            let mut line = line.trim();
            loop {
                let rest = line.trim_start_matches(['#', '>']);
                let rest = if rest.len() < line.len() {
                    rest
                } else {
                    line.strip_prefix(['-', '*', '・']).filter(|r| r.starts_with(char::is_whitespace)).unwrap_or(line)
                };
                if rest.len() == line.len() {
                    break;
                }
                line = rest.trim_start();
            }
            if let Some(rest) = line.strip_prefix("目的").map(str::trim_start) {
                line = if rest.is_empty() { rest } else { rest.strip_prefix([':', '：']).map_or(line, str::trim_start) };
            }
            (!line.starts_with("```") && line != "依頼" && line.chars().any(char::is_alphanumeric)).then(|| one_line(line))
        })
    };
    given.or_else(line).map(|t| clip(&t, 80))
}

/// 題を、1行の中に入れても操作にならない文字だけにする。
fn label(text: &str) -> String {
    let wide = |c| match c {
        '/' | '!' | '@' | '#' | '\\' | '`' | '$' | '<' | '>' => char::from_u32(c as u32 + 0xfee0).unwrap_or(' '),
        c => c,
    };
    let text: String = one_line(text).chars().map(wide).collect();
    if text.chars().count() <= 80 { text } else { text.chars().take(79).collect::<String>() + "…" }
}

/// 担当の最終応答。決めた形の JSON ならその中身、それ以外は全体を結果とみなす。
pub fn structured(text: Option<&str>) -> Value {
    let Some(text) = text else { return json!({}) };
    match serde_json::from_str::<Value>(text) {
        Ok(value) if value.get("result").is_some() || value.get("question").is_some() => value,
        _ => json!({"result": text}),
    }
}

/// シェルの1つの引数にする。
pub fn quote(text: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "@%+=:,./-_".contains(c);
    if !text.is_empty() && text.chars().all(plain) { text.into() } else { format!("'{}'", text.replace('\'', "'\"'\"'")) }
}

/// 届いたものだけで続けるときの依頼。届いたものの原文は、この前に入る。
pub const GO_ON: &str = "上に届いたもの(返事・訂正・新しい依頼)に従って、作業を続ける。";

/// 担当に渡す全文。担当としての約束、前の試行の後に届いていたもの、依頼の順。依頼の本文は変えない。
/// 仕事の進め方(テスト、commit、報告の項目など)は書かない。親が、手順の delegation から依頼に写す。
/// reports は、meme-flow report / ask を実行できるか。
pub fn prompt(d: &Dispatch, reports: bool, inputs: &[String]) -> String {
    let mode = d.worker.mode.as_str();
    let mut lines: Vec<String> = vec![
        "[meme-flow] あなたは、親のセッションから作業を任された担当。下の「依頼」を行う。".into(),
        format!("- dispatch_id: {} / 題: {}", d.id, label(d.title.as_deref().unwrap_or("なし"))),
        "- この依頼の作業だけを、自分で最後まで行う。別の担当は作らない。".into(),
    ];
    let mut add = |line: &str| lines.push(line.into());
    if !d.tasks.is_empty() {
        let numbers = d.tasks.iter().map(|n| format!("#{n}")).collect::<Vec<_>>().join("、");
        add(&format!("- 関連する meme-gtd Task: {numbers}"));
    }
    add(match mode {
        "edit" => "- ファイルを変更してよい。",
        "task" => "- ファイルは変更しない。Bash で動かせるのは `meme-flow report`、`meme-flow ask`、`gh pr view` だけ。",
        _ => "- ファイルは変更しない。",
    });
    if mode == "task" {
        add(&format!("- 使える MCP は meme-gtd の次のツールだけ: {}。拒否されたら、ほかの方法で代えずに親に返す。", GTD_TOOLS.join("、")));
    }
    if reports {
        add("- ユーザには直接聞けない。判断に必要な問いがあれば、`meme-flow ask --file -` の標準入力に渡して、作業を終える。");
        add("- 完了したら、報告を `meme-flow report --file -` の標準入力に渡すか、最終応答に書く。");
    } else {
        add("- ユーザには直接聞けない。判断に必要な問いがあれば、最終応答を `{\"question\":\"問い\"}` だけにして終える。");
        add("- 完了したら、最終応答を `{\"result\":\"報告\",\"artifacts\":[{\"ref\":\"相対パス\",\"version\":\"対象版\"}]}` だけにする。artifacts は無ければ省く。");
    }
    let mut out = lines.join("\n");
    if !inputs.is_empty() {
        out += &format!("\n\n# 前の作業の後に届いたもの\n\n{}", inputs.join("\n\n"));
    }
    out + "\n\n# 依頼\n\n" + &d.prompt
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headline_is_the_first_meaningful_line() {
        let of = |title, prompt| headline(title, prompt);
        assert_eq!(of(Some(" 続きを\n調べる "), "x").as_deref(), Some("続きを 調べる"));
        assert_eq!(of(None, "# 依頼\n\n## 目的: **一覧**を速くする\n").as_deref(), Some("一覧を速くする"));
        assert_eq!(of(None, "目的\n- \u{1b}[31m赤\u{1b}[0m い\n").as_deref(), Some("赤 い"));
        assert_eq!(of(None, "---\n"), None);
        assert_eq!(of(None, &"あ".repeat(50)).unwrap().width(), 79);
    }

    #[test]
    fn answer_is_a_result_unless_it_has_the_agreed_shape() {
        assert_eq!(structured(Some("{\"question\":\"which?\"}"))["question"], "which?");
        assert_eq!(structured(Some("{\"a\":1}"))["result"], "{\"a\":1}");
        assert_eq!(structured(Some("plain"))["result"], "plain");
        assert_eq!(structured(None), json!({}));
        assert_eq!((quote("/a/b").as_str(), quote("/a b'c").as_str()), ("/a/b", "'/a b'\"'\"'c'"));
    }
}
