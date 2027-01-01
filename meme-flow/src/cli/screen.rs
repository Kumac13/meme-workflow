//! 画面の入口。中身は src/tui にあり、ここは呼ぶだけにする。

use crate::config::Paths;
use crate::types::{Error, Result};

// src/tui が入ったら、それぞれの中身を crate::tui の呼び出しに替える

/// 引数なし。画面を開く。
pub fn open(_paths: &Paths) -> Result<()> {
    missing()
}

/// この端末に画面を描く。
pub fn ui(_paths: &Paths) -> Result<()> {
    missing()
}

/// 何も選んでいないときの作業場所。
pub fn placeholder(_paths: &Paths) -> Result<()> {
    missing()
}

/// 開いている画面を、その場で起動し直す。
pub fn reload(_paths: &Paths) -> Result<()> {
    missing()
}

fn missing() -> Result<()> {
    Err(Error::new("unsupported", "The manager screen is not in this build yet"))
}
