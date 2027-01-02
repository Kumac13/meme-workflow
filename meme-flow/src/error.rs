//! 失敗の伝え方。終了コードは、1 が失敗、2 が引数か設定の誤り。

#[derive(Debug)]
pub struct Failure {
    pub code: i32,
    pub message: String,
}

pub type Result<T> = std::result::Result<T, Failure>;

/// 実行の失敗(終了コード 1)。
pub fn failed(message: impl Into<String>) -> Failure {
    Failure { code: 1, message: message.into() }
}

/// 引数か設定の誤り(終了コード 2)。
pub fn misuse(message: impl Into<String>) -> Failure {
    Failure { code: 2, message: message.into() }
}

/// 入出力の失敗に、対象の場所を添える。
pub trait At<T> {
    fn at(self, path: &std::path::Path) -> Result<T>;
}

impl<T> At<T> for std::io::Result<T> {
    fn at(self, path: &std::path::Path) -> Result<T> {
        self.map_err(|e| failed(format!("{}: {e}", path.display())))
    }
}
