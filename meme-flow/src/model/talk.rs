//! 開いたままの会話を使って推論する所。製品ごとの違いは Talk に、プロセスは Wire に任せる。
//!
//! 正しい会話は、いつも Runtime の記録(Input)にある。製品の会話が、記録のすぐ手前まで同じと言えるときだけ差分を送り、
//! 言えなければ捨てて、記録から新しい会話を作る。どこで捨てても、ツールは Runtime しか動かさないので、二重には動かない。

use std::time::{Duration, Instant};

use serde_json::Value;

use super::recall::{fit, remind};
use super::{Failure, Input, Model, OnSignal, Output, Signal, Stop, ToolSpec};
use crate::types::{Block, Message};

/// 取り消されていないかを確かめる間隔。
const TICK: Duration = Duration::from_millis(200);
/// 会話を始める準備の間、何も届かなければ諦める時間。
const OPENING: Duration = Duration::from_secs(60);
/// ツールの要求が届いた後、応答の完了が届かないときに諦める時間。両方が待ち続けるのを解く。製品が応答の途切れを見つける時間(5分)より長くする。
const HOLDING: Duration = Duration::from_secs(330);
/// 推論の間、何も届かなければ諦める時間。
const SILENT: Duration = Duration::from_secs(900);

pub enum Received {
    Line(Value),
    Nothing,
    Closed,
}

/// 1行ずつの JSON の受け渡し。捨てると、相手も終わる。
pub trait Wire: Send {
    fn send(&mut self, line: &Value);
    fn receive(&mut self, wait: Duration) -> Received;
}

/// 次にすること。
#[derive(Debug, PartialEq)]
pub enum Step {
    Send(Value),
    Text(String),
    /// 渡した入力の全部が取り込まれたと分かった。これより前に Done は出さない
    Taken,
    /// 製品が、会話を自分で要約した。本人の言葉が、そのままの形では残っていない
    Compacted,
    /// 最後に渡した入力の文が、いま会話に入った。要約の後なら、そのままの形で残っている
    Entered,
    Done(Output),
    /// 製品の会話が、記録と食い違った。捨てて組み直す
    Rebuild(&'static str),
}

pub type Steps = Result<Vec<Step>, Failure>;

/// 何を待っているか。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Waiting {
    Opening,
    Response,
    /// ツールの要求を、応答の完了まで預かっている
    Holding,
}

/// 製品の会話1つの状態。届いた行から次にすることを決めるだけで、入出力はしない。
pub trait Talk: Send {
    /// 会話を始め、記録の全部を渡す。
    fn open(&mut self, input: &Input) -> Vec<Step>;
    /// 前の答えの続き。None なら、この会話には続けられない。
    fn proceed(&mut self, more: &[Block]) -> Option<Vec<Step>>;
    fn read(&mut self, line: &Value) -> Steps;
    /// しばらく何も届いていない。
    fn quiet(&mut self, _: Duration) -> Steps {
        Ok(vec![])
    }
    fn waiting(&self) -> Waiting;
}

/// 始めたばかりの、プロセスと会話。
pub type Opened = (Box<dyn Wire>, Box<dyn Talk>);
pub type Start = dyn Fn(&Input) -> Result<Opened, Failure> + Send;

struct Live {
    wire: Box<dyn Wire>,
    talk: Box<dyn Talk>,
    /// この会話に入っているもの
    system: String,
    tools: Vec<ToolSpec>,
    sent: Vec<Message>,
    /// 最後に渡したもの
    given: Vec<Block>,
    /// 要約された後、まだ原文を渡し直していない
    compacted: bool,
}

impl Live {
    /// 記録と同じ会話なら、差分から続ける。待つ間に終わったか食い違っていれば None。
    fn proceed(&mut self, input: &Input) -> Option<Vec<Step>> {
        let more = self.unsent(input)?;
        self.catch_up(input)?;
        let reminder = if std::mem::take(&mut self.compacted) { remind(input, more) } else { None };
        self.given = reminder.map(|text| Block::Text { text }).into_iter().chain(more.iter().cloned()).collect();
        self.talk.proceed(&self.given)
    }

    /// もう届いている、要約や終わりの知らせを読む。会話を続けられなくなっていれば None。
    fn catch_up(&mut self, input: &Input) -> Option<()> {
        loop {
            match self.wire.receive(Duration::ZERO) {
                Received::Nothing => return Some(()),
                Received::Closed => return None,
                Received::Line(line) => {
                    for step in self.talk.read(&line).ok()? {
                        match step {
                            Step::Send(line) => self.wire.send(&line),
                            Step::Compacted => self.compacted = true,
                            Step::Entered => self.entered(input),
                            Step::Text(_) | Step::Taken => {}
                            Step::Done(_) | Step::Rebuild(_) => return None,
                        }
                    }
                }
            }
        }
    }

    /// 渡した文が会話に入った。要約の後で、原文が全部その中にあれば、渡し直さなくてよい。
    fn entered(&mut self, input: &Input) {
        self.compacted = self.compacted && remind(input, &self.given).is_some();
    }

    /// まだ送っていない分。会話が記録と食い違っていれば None。
    fn unsent<'a>(&self, input: &'a Input) -> Option<&'a [Block]> {
        let (last, before) = input.messages.split_last()?;
        (!last.assistant && before == self.sent && input.system == self.system && input.tools == self.tools).then_some(&last.blocks)
    }
}

/// 続きを、どう終えたか。
enum Turn {
    Done(Output),
    Rebuild(&'static str),
}

pub struct Connection {
    start: Box<Start>,
    live: Option<Live>,
}

impl Connection {
    pub fn new(start: Box<Start>) -> Connection {
        Connection { start, live: None }
    }

    fn turn(live: &mut Live, input: &Input, mut steps: Vec<Step>, continued: bool, on: &mut OnSignal) -> Result<Turn, Failure> {
        let mut heard = Instant::now();
        loop {
            for step in std::mem::take(&mut steps) {
                match step {
                    Step::Send(line) => live.wire.send(&line),
                    Step::Text(text) => {
                        if !on(Signal::Text(&text)) {
                            return Err(Failure::Cancelled);
                        }
                    }
                    Step::Taken => {
                        if !on(Signal::Taken) {
                            return Err(Failure::Cancelled);
                        }
                    }
                    Step::Compacted => live.compacted = true,
                    Step::Entered => live.entered(input),
                    Step::Done(output) => return Ok(Turn::Done(output)),
                    Step::Rebuild(reason) => return Ok(Turn::Rebuild(reason)),
                }
            }
            if !on(Signal::Alive) {
                return Err(Failure::Cancelled);
            }
            steps = match live.wire.receive(TICK) {
                Received::Line(line) => {
                    if line["type"] != "keep_alive" {
                        heard = Instant::now();
                    }
                    live.talk.read(&line)?
                }
                Received::Nothing => quiet(live.talk.as_mut(), heard.elapsed())?,
                // 前から開いていたものが落ちていただけなら、ここで組み直せる
                Received::Closed if continued => return Ok(Turn::Rebuild("the CLI had ended")),
                Received::Closed => return Err(Failure::Temporary("The CLI ended before it answered. See the log of the manager".into())),
            };
        }
    }
}

/// 何も届かないまま過ぎた時間から、諦めるかを決める。答えは分からないので、成功にはしない。
fn quiet(talk: &mut dyn Talk, passed: Duration) -> Steps {
    let (limit, what) = match talk.waiting() {
        Waiting::Opening => (OPENING, "The CLI did not get ready in time"),
        Waiting::Holding => (HOLDING, "The CLI asked for a tool but did not finish its answer"),
        Waiting::Response => (SILENT, "The CLI did not answer in time"),
    };
    if passed > limit { Err(Failure::Temporary(what.into())) } else { talk.quiet(passed) }
}

impl Model for Connection {
    fn infer(&mut self, input: &Input, on: &mut OnSignal) -> Result<Output, Failure> {
        let mut rebuilt = false;
        loop {
            // 失敗と取消では戻さずに捨てる。捨てると、プロセスも終わる
            let kept = self.live.take().and_then(|mut live| {
                let steps = live.proceed(input);
                if steps.is_none() {
                    eprintln!("meme-flow: model: started over from the records: the conversation differs or had ended");
                }
                steps.map(|steps| (live, steps))
            });
            let continued = kept.is_some();
            let (mut live, steps) = match kept {
                Some(kept) => kept,
                None => {
                    let (wire, mut talk) = (self.start)(input)?;
                    let steps = talk.open(&fit(input));
                    // 前の会話は、別の形で入ることがあるので、最後の入力だけを、そのまま渡したものとする
                    let given = input.messages.last().map(|m| m.blocks.clone()).unwrap_or_default();
                    (Live { wire, talk, system: input.system.clone(), tools: input.tools.clone(), sent: vec![], given, compacted: false }, steps)
                }
            };
            match Connection::turn(&mut live, input, steps, continued, on)? {
                Turn::Done(mut output) => {
                    let mut going = true;
                    if matches!(output.stop, Stop::End | Stop::Tools) {
                        // 要約の知らせが、答えの完了と並んで届いていることがある
                        going = live.catch_up(input).is_some();
                        if live.compacted && !input.originals.is_empty() {
                            output.stop = Stop::Summarized;
                        }
                    }
                    if going && matches!(output.stop, Stop::End | Stop::Tools | Stop::Summarized) && !output.blocks.is_empty() {
                        live.sent = input.messages.clone();
                        live.sent.push(Message { assistant: true, blocks: output.blocks.clone() });
                        self.live = Some(live);
                    }
                    return Ok(output);
                }
                Turn::Rebuild(reason) if rebuilt => return Err(Failure::Temporary(format!("The conversation could not be kept: {reason}"))),
                Turn::Rebuild(reason) => {
                    eprintln!("meme-flow: model: started over from the records: {reason}");
                    rebuilt = true;
                }
            }
        }
    }
}

/// 渡す分を、ツールの結果 (id, 文, 失敗か) と、新しい入力の文に分ける。
pub fn split(blocks: &[Block]) -> (Vec<(&str, &str, bool)>, Vec<&str>) {
    let (mut results, mut texts) = (vec![], vec![]);
    for block in blocks {
        match block {
            Block::ToolResult { id, text, error } => results.push((id.as_str(), text.as_str(), *error)),
            Block::Text { text } => texts.push(text.as_str()),
            Block::ToolCall { .. } | Block::Opaque { .. } => {}
        }
    }
    (results, texts)
}

/// 結果が、待っている要求のちょうど全部に対応しているか。
pub fn same_calls<'a>(results: &[(&str, &str, bool)], waiting: impl Iterator<Item = &'a str>) -> bool {
    let mut waiting: Vec<&str> = waiting.collect();
    let mut given: Vec<&str> = results.iter().map(|r| r.0).collect();
    waiting.sort_unstable();
    given.sort_unstable();
    waiting == given
}

/// 製品のエラーの文。長い本文は残さない。
pub fn brief(text: &str) -> String {
    text.chars().take(300).collect()
}

/// 製品に新しい入力が無いときに、続きを始めさせる文。
pub const GO_ON: &str = "[meme-flow] Go on from the last tool results.";

/// メモリの中の相手。送った行に react が返す行を、そのまま届ける。返すものが無くなれば、落ちたことにする。
#[cfg(test)]
pub mod script {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    type Log = Arc<Mutex<Vec<(usize, Value)>>>;

    struct Script {
        n: usize,
        log: Log,
        ready: VecDeque<Value>,
        react: fn(usize, &Value) -> Vec<Value>,
    }

    impl Wire for Script {
        fn send(&mut self, line: &Value) {
            self.log.lock().unwrap().push((self.n, line.clone()));
            self.ready.extend((self.react)(self.n, line));
        }
        fn receive(&mut self, wait: Duration) -> Received {
            let none = if wait.is_zero() { Received::Nothing } else { Received::Closed };
            self.ready.pop_front().map_or(none, Received::Line)
        }
    }

    /// react には、何本目の接続かと、送った行を渡す。log には、送った行が全部残る。
    pub fn connect(talk: fn(&Input) -> Box<dyn Talk>, react: fn(usize, &Value) -> Vec<Value>) -> (Connection, Log) {
        let (log, count) = (Log::default(), AtomicUsize::new(1));
        let kept = log.clone();
        let start = move |input: &Input| -> Result<Opened, Failure> {
            Ok((Box::new(Script { n: count.fetch_add(1, Ordering::Relaxed), log: log.clone(), ready: VecDeque::new(), react }), talk(input)))
        };
        (Connection::new(Box::new(start)), kept)
    }

    pub fn input(messages: Vec<Message>) -> Input {
        let tool = |name: &str| ToolSpec { name: name.into(), description: String::new(), schema: serde_json::json!({"type": "object"}) };
        Input { system: "rules".into(), messages, tools: vec![tool("read_file"), tool("write_file")], originals: vec![] }
    }

    pub fn say(text: &str) -> Block {
        Block::Text { text: text.into() }
    }
    pub fn call(id: &str, path: &str) -> Block {
        Block::ToolCall { id: id.into(), name: "read_file".into(), input: serde_json::json!({"path": path}) }
    }
    pub fn result(id: &str, text: &str, error: bool) -> Block {
        Block::ToolResult { id: id.into(), text: text.into(), error }
    }
    pub fn user(blocks: Vec<Block>) -> Message {
        Message { assistant: false, blocks }
    }
    pub fn model(blocks: Vec<Block>) -> Message {
        Message { assistant: true, blocks }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Still(Waiting);
    impl Talk for Still {
        fn open(&mut self, _: &Input) -> Vec<Step> {
            vec![]
        }
        fn proceed(&mut self, _: &[Block]) -> Option<Vec<Step>> {
            None
        }
        fn read(&mut self, _: &Value) -> Steps {
            Ok(vec![])
        }
        fn waiting(&self) -> Waiting {
            self.0
        }
    }

    /// 完了が届かないまま待ち合っても、期限で一時的な失敗になる。成功にはしない。
    #[test]
    fn waiting_has_a_limit_and_never_becomes_success() {
        for (waiting, limit) in [(Waiting::Opening, OPENING), (Waiting::Holding, HOLDING), (Waiting::Response, SILENT)] {
            assert_eq!(quiet(&mut Still(waiting), limit), Ok(vec![]));
            assert!(matches!(quiet(&mut Still(waiting), limit + TICK), Err(Failure::Temporary(_))));
        }
    }

    struct Silent;
    impl Wire for Silent {
        fn send(&mut self, _: &Value) {}
        fn receive(&mut self, _: Duration) -> Received {
            Received::Line(json!({}))
        }
    }

    #[test]
    fn cancelling_drops_the_connection() {
        let mut connection = Connection::new(Box::new(|_| Ok((Box::new(Silent), Box::new(Still(Waiting::Response))))));
        let input = script::input(vec![]);
        let mut left = 3;
        let end = connection.infer(&input, &mut |_| {
            left -= 1;
            left > 0
        });
        assert_eq!(end, Err(Failure::Cancelled));
        assert!(connection.live.is_none());
    }
}
