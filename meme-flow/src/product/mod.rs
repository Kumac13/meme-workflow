//! 製品ごとの口。製品の名前、引数、出力の形は、このフォルダの外に書かない。

mod claude;

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::{Result, misuse};
use crate::events::Kind;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Product {
    Claude,
}

pub const ALL: [Product; 1] = [Product::Claude];

/// 製品に許すこと。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Access {
    /// sub。調べるだけ
    Read,
    /// sub。ファイルを変える
    Edit,
}

/// 対話が、今していること。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Activity {
    Busy,
    /// 人の入力を待っている
    Idle,
}

/// 道具の入力から分かる、触れたもの。
#[derive(Clone, Debug, PartialEq)]
pub enum Touch {
    File(String),
    Command(String),
}

/// 1回の起動に要るもの。
pub struct Launch<'a> {
    pub model: &'a str,
    /// 製品の側の会話の ID(UUID)
    pub session: &'a str,
}

/// トークン。単価が違うので、合算しない。
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Usage {
    pub input: u64,
    pub cache_write: u64,
    pub cache_read: u64,
    pub output: u64,
}

impl Usage {
    /// モデルに渡した長さ
    pub fn context(&self) -> u64 {
        self.input + self.cache_write + self.cache_read
    }

    pub fn text(&self) -> String {
        format!("input {}, cache write {}, cache read {}, output {}", self.input, self.cache_write, self.cache_read, self.output)
    }
}

/// 出力を最後まで読んで分かったこと。
#[derive(Clone, Debug, Default)]
pub struct Outcome {
    /// 製品が、終わったことを伝えたか
    pub finished: bool,
    /// 製品が伝えた失敗
    pub error: Option<String>,
    /// 最後の発言
    pub report: Option<String>,
    pub usage: Usage,
    /// 1回のモデル呼び出しでの、入力の最大値
    pub peak_context: u64,
}

/// 製品の出力を1行ずつ読む。
pub trait Reader: Send {
    fn line(&mut self, line: &[u8]);
    fn outcome(&self) -> Outcome;
}

/// 会話の中の1つ。発言、道具の呼び出し、道具の結果。
pub struct Said {
    pub at: Option<String>,
    pub kind: Kind,
    pub tool: Option<String>,
    pub content: Content,
}

pub enum Content {
    Text(String),
    /// 道具の入力
    Input(Value),
}

/// 製品の出力を、会話の中身として1行ずつ読む。読めない行は飛ばす。
pub trait Narrator: Send {
    fn line(&mut self, line: &[u8]) -> Vec<Said>;
}

impl Product {
    /// 設定で選んでいないとき
    pub const DEFAULT: Product = Product::Claude;

    pub fn parse(name: &str) -> Result<Product> {
        ALL.into_iter().find(|p| p.name() == name).ok_or_else(|| {
            let names: Vec<_> = ALL.iter().map(Product::name).collect();
            misuse(format!("Unknown product: {name}. Available: {}", names.join(", ")))
        })
    }

    pub fn name(&self) -> &'static str {
        match self {
            Product::Claude => "claude",
        }
    }

    /// PATH から探すコマンドの名前
    pub fn program(&self) -> &'static str {
        match self {
            Product::Claude => claude::PROGRAM,
        }
    }

    /// 1回だけ動かすときの引数。依頼は標準入力で渡す。
    pub fn arguments(&self, launch: &Launch, access: Access) -> Vec<String> {
        match self {
            Product::Claude => claude::arguments(launch, access),
        }
    }

    /// 対話で始めるときの引数。最初の発言は渡さない。skills は、この対話だけで使える Skill のフォルダ。
    pub fn talk_arguments(&self, launch: &Launch, skills: Option<&Path>) -> Vec<OsString> {
        match self {
            Product::Claude => claude::talk_arguments(launch, skills),
        }
    }

    /// 動いている対話が、今していること。分からなければ None。
    pub fn activity(&self, session: &str) -> Option<Activity> {
        match self {
            Product::Claude => claude::activity(session),
        }
    }

    /// 製品が残した、対話の会話記録。
    pub fn record(&self, session: &str) -> Result<Option<PathBuf>> {
        match self {
            Product::Claude => claude::record(session),
        }
    }

    /// 会話記録から、最後にモデルに渡した長さ(トークン)を読む。分からなければ None。
    pub fn context(&self, record: &Path) -> Option<u64> {
        match self {
            Product::Claude => claude::context(record),
        }
    }

    /// 会話記録を読む。finished は、読める行があったか。
    pub fn record_reader(&self) -> Box<dyn Reader> {
        match self {
            Product::Claude => Box::new(claude::Record::default()),
        }
    }

    /// 会話記録を、会話の中身として読む。
    pub fn record_narrator(&self) -> Box<dyn Narrator> {
        match self {
            Product::Claude => Box::new(claude::Talk::of_people()),
        }
    }

    /// 呼んだ側の会話が、子のプロセスに付けた環境変数か。
    pub fn is_mark(&self, name: &str) -> bool {
        match self {
            Product::Claude => claude::is_mark(name),
        }
    }

    /// 道具の呼び出しが、どのファイルに触れ、何を実行したか。input は、道具の入力の JSON。
    pub fn touch(&self, tool: &str, input: &str) -> Option<Touch> {
        match self {
            Product::Claude => claude::touch(tool, input),
        }
    }

    pub fn reader(&self) -> Box<dyn Reader> {
        match self {
            Product::Claude => Box::new(claude::Stream::default()),
        }
    }

    pub fn narrator(&self) -> Box<dyn Narrator> {
        match self {
            Product::Claude => Box::new(claude::Talk::default()),
        }
    }
}
