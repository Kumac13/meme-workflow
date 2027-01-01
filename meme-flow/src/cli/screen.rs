//! 画面の入口。中身は src/tui にあり、ここは呼ぶだけにする。エラーの出し方と終了値は、ほかのコマンドと同じ。

pub use crate::tui::{open, placeholder, reload, ui};
