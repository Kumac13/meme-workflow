//! モデル接続の共通の型。native の親と Master は、ここを通してだけ推論する。

mod claude;
mod codex;
mod link;
mod pool;
mod recall;
mod talk;

pub use pool::{Lease, Pool};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::ModelConfig;
use crate::types::{Block, Message};

/// モデルに見せるツール。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub schema: Value,
}

#[derive(Debug, Clone)]
pub struct Input {
    pub system: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
    /// まだ開いている依頼についての原文。messages にもあるが、要約されたか、長すぎて落としたときに渡し直す
    pub originals: Vec<String>,
}

/// 受け取っている途中の知らせ。
#[derive(Debug, PartialEq)]
pub enum Signal<'a> {
    Text(&'a str),
    /// 渡した入力の全部を、相手が取り込んだ証拠が届いた
    Taken,
    /// 文の無い、つながっている知らせ。取消を確かめる機会になる
    Alive,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Stop {
    /// 言い終えた
    End,
    /// ツールの結果を待っている
    Tools,
    /// ツールの結果を待っているが、会話が要約された後、開いている依頼の原文を読まずに決めた。動かさずに返すと、原文が一緒に渡る
    Summarized,
    /// 出力の上限で切れた
    Limit,
    Refused,
}

/// 1回の推論の答え。ツールは動かさずに返す。動かすかは runtime が決める。
#[derive(Debug, Clone, PartialEq)]
pub struct Output {
    pub blocks: Vec<Block>,
    pub stop: Stop,
    pub input_tokens: i64,
    pub output_tokens: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Failure {
    /// こちらから取り消した
    Cancelled,
    /// 認証されていないか、拒まれた
    Auth(String),
    /// 混雑や接続の問題。同じ入力で、後からやり直せる
    Temporary(String),
    /// 契約の上限に達した。すぐにやり直しても通らない
    Limit(String),
    /// 送った内容か、返ってきた内容の問題
    Invalid(String),
    /// この kind の接続が無い
    NoConnection(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cancelled => f.write_str("Cancelled"),
            Self::Auth(m) => write!(f, "Model authentication failed: {m}"),
            Self::Temporary(m) => write!(f, "Model is temporarily unavailable: {m}"),
            Self::Limit(m) => write!(f, "The usage limit of the model was reached: {m}"),
            Self::Invalid(m) => write!(f, "Model request failed: {m}"),
            Self::NoConnection(kind) => write!(f, "meme-flow has no model connection of kind \"{kind}\". Use claude or codex (models in config.json)"),
        }
    }
}

/// 途中の知らせを受け取る。false を返すと取り消す。
pub type OnSignal<'a> = dyn FnMut(Signal) -> bool + 'a;

pub trait Model: Send {
    /// 1回の推論。同じものを続けて呼べば、前の会話の続きとして送ってよい。終わるか、失敗するか、取り消されるまで戻らない。
    fn infer(&mut self, input: &Input, on: &mut OnSignal) -> Result<Output, Failure>;
}

/// 設定からモデルを作る。試験では、決まった応答を返すものに替える。
pub type Connect = dyn Fn(&ModelConfig) -> Result<Box<dyn Model>, Failure> + Send + Sync;

/// kind ごとの接続。プロセスは、最初の推論で始まり、捨てると終わる。
pub fn connect(config: &ModelConfig) -> Result<Box<dyn Model>, Failure> {
    let model = config.model.clone();
    let start: Box<talk::Start> = match config.kind.as_str() {
        "claude" => Box::new(move |input| claude::start(&model, input)),
        "codex" => Box::new(move |input| codex::start(&model, input)),
        _ => return Err(Failure::NoConnection(config.kind.clone())),
    };
    Ok(Box::new(talk::Connection::new(start)))
}
