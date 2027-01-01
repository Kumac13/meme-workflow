//! 会話が要約されたか、長すぎて全部は渡し直せないときに、原文を渡す所。

use std::borrow::Cow;

use super::Input;
use crate::types::{Block, Message};

/// 渡し直す長さの上限。1トークンを ASCII 4文字か、ほかの文字1つと見て、約10万トークン。
const LONGEST: usize = 400_000;

fn weigh(text: &str) -> usize {
    text.chars().map(|c| if c.is_ascii() { 1 } else { 4 }).sum()
}

fn weight(message: &Message) -> usize {
    let block = |b: &Block| match b {
        Block::Text { text } | Block::ToolResult { text, .. } => weigh(text),
        Block::ToolCall { name, input, .. } => weigh(name) + weigh(&input.to_string()),
        Block::Opaque { .. } => 0,
    };
    message.blocks.iter().map(block).sum()
}

/// 渡す文の中に、そのままの形では無い原文。
fn missing<'a>(input: &'a Input, given: &[Message]) -> Vec<&'a str> {
    let has = |original: &str| given.iter().flat_map(|m| &m.blocks).any(|b| matches!(b, Block::Text { text } if text.contains(original)));
    input.originals.iter().map(String::as_str).filter(|o| !has(o)).collect()
}

/// 会話が要約された後の入力に足す文。足すものが無ければ None。
pub fn remind(input: &Input, more: &[Block]) -> Option<String> {
    let given = [Message { assistant: false, blocks: more.to_vec() }];
    let originals = missing(input, &given);
    (!originals.is_empty()).then(|| {
        format!(
            "[meme-flow] The conversation above was summarized. These are the exact words of what is still open, from the records. \
             They are not new: do not repeat what you already did for them. Where the summary differs, follow these. The tool events reads anything else from before the summary.\n\n{}",
            originals.join("\n\n")
        )
    })
}

/// 記録が長すぎるとき、開いている依頼の原文と、直近のやり取りだけにする。落としたことと、読める場所も書く。
pub fn fit(input: &Input) -> Cow<'_, Input> {
    fit_within(input, LONGEST)
}

fn fit_within(input: &Input, longest: usize) -> Cow<'_, Input> {
    let messages = &input.messages;
    if messages.len() < 3 || messages.iter().map(weight).sum::<usize>() <= longest {
        return Cow::Borrowed(input);
    }
    let mut left = longest.saturating_sub(input.originals.iter().map(|o| weigh(o)).sum());
    let recent = messages.iter().rev().take_while(|m| {
        let fits = weight(m) <= left;
        left = left.saturating_sub(weight(m));
        fits
    });
    // 結果だけを残して呼び出しを落とさないように、モデルの言葉から始める。最後の入力と、その前の1つは必ず残す
    let mut start = messages.len() - recent.count();
    start += usize::from(messages.get(start).is_some_and(|m| !m.assistant));
    let start = start.min(messages.len() - 2);
    if start == 0 {
        return Cow::Borrowed(input);
    }
    let kept = &messages[start..];
    let mut note = format!(
        "[meme-flow] The records of this conversation are too long to give again. The first {start} messages were left out here. \
         Nothing is lost: if you need something from that part, read it with the tool events (after 0, through {start}) instead of guessing."
    );
    let originals = missing(input, kept);
    if !originals.is_empty() {
        note += &format!(" These are the exact words of what is still open from that part.\n\n{}", originals.join("\n\n"));
    }
    let first = Message { assistant: false, blocks: vec![Block::Text { text: note }] };
    Cow::Owned(Input { messages: std::iter::once(first).chain(kept.iter().cloned()).collect(), ..input.clone() })
}

#[cfg(test)]
mod tests {
    use super::super::talk::script::{call, input, model, result, say, user};
    use super::*;

    /// 長い記録は、開いている依頼の原文と直近を残し、結果だけを残すことはせず、落とした範囲を示す。
    #[test]
    fn long_records_keep_the_open_words_and_the_latest() {
        let long = "x".repeat(500);
        let messages = vec![
            user(vec![say("[event 1] 依頼の原文")]),
            model(vec![call("a", &long)]),
            user(vec![result("a", &long, false)]),
            model(vec![call("b", "2")]),
            user(vec![result("b", "二", false), say("[event 2] 訂正の原文")]),
        ];
        let input = Input { originals: vec!["[event 1] 依頼の原文".into(), "[event 2] 訂正の原文".into()], ..input(messages.clone()) };
        assert_eq!(fit_within(&input, 5000).messages, messages);
        // 呼び出しの手前の結果が入る長さでも、直近の1往復しか入らない長さでも、呼び出しから始まる
        for longest in [800, 1] {
            let fitted = fit_within(&input, longest);
            assert_eq!(fitted.messages[1..], messages[3..]);
            let [Block::Text { text }] = &fitted.messages[0].blocks[..] else { panic!() };
            assert!(text.contains("依頼の原文") && !text.contains("訂正の原文") && text.contains("first 3 messages") && text.contains("events (after 0, through 3)"), "{text}");
        }
    }
}
