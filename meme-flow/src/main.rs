//! CLI の本体(src/cli)が入るまでの、画面の入口だけのもの。

use meme_flow::config::Paths;
use meme_flow::tui;

fn main() {
    let word = std::env::args().nth(1).unwrap_or_default();
    let done = Paths::from_env().and_then(|paths| match word.as_str() {
        "" => tui::open(&paths),
        "ui" => tui::ui(&paths),
        "placeholder" => tui::placeholder(&paths),
        "reload" => tui::reload(&paths),
        other => Err(meme_flow::types::Error::invalid(format!("unknown command: {other}"))),
    });
    if let Err(e) = done {
        eprintln!("meme-flow: {e}");
        std::process::exit(e.exit_code());
    }
}
