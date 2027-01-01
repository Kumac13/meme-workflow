//! モデル接続の共通の型。native の親と Master は、ここを通してだけ推論する。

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
}

/// 受け取っている途中の知らせ。
#[derive(Debug, PartialEq)]
pub enum Signal<'a> {
    Text(&'a str),
    /// 文の無い、つながっている知らせ。取消を確かめる機会になる
    Alive,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Stop {
    /// 言い終えた
    End,
    /// ツールの結果を待っている
    Tools,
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
            Self::Invalid(m) => write!(f, "Model request failed: {m}"),
            Self::NoConnection(kind) => write!(f, "meme-flow has no model connection of kind \"{kind}\" yet (models in config.json)"),
        }
    }
}

/// 途中の知らせを受け取る。false を返すと取り消す。
pub type OnSignal<'a> = dyn FnMut(Signal) -> bool + 'a;

pub trait Model {
    /// 1回の推論。終わるか、失敗するか、取り消されるまで戻らない。
    fn infer(&mut self, input: &Input, on: &mut OnSignal) -> Result<Output, Failure>;
}

/// 設定からモデルを作る。試験では、決まった応答を返すものに替える。
pub type Connect = dyn Fn(&ModelConfig) -> Result<Box<dyn Model>, Failure> + Send + Sync;

/// 接続は、まだ1つも無い。足すときは、kind ごとにここで作る。
pub fn connect(config: &ModelConfig) -> Result<Box<dyn Model>, Failure> {
    Err(Failure::NoConnection(config.kind.clone()))
}
