mod autostart;
mod cli;
mod clock;
mod config;
mod context;
mod doctor;
mod error;
mod events;
mod git;
mod gtd;
mod log;
mod parent;
mod process;
mod product;
mod project;
mod runner;
mod scrub;
mod server;
mod session;
mod signals;
mod state;
mod sub;
mod supervise;
mod tmux;
mod tui;

use clap::Parser;

fn main() {
    // 出力の先が閉じたら(`| head` など)、panic ではなく普通のコマンドと同じに終わる
    // SAFETY: ほかのスレッドが無いうちに、既定の動きへ戻すだけ
    unsafe { libc::signal(libc::SIGPIPE, libc::SIG_DFL) };
    let code = match cli::dispatch(cli::Cli::parse()) {
        Ok(code) => code,
        Err(failure) => {
            eprintln!("{}", failure.message);
            failure.code
        }
    };
    std::process::exit(code);
}
