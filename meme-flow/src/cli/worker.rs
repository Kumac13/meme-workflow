//! worker start / send / list / result / wait / stop と、担当が使う report / ask。

use std::fs;
use std::io::{self, Read};

use clap::{ArgGroup, Args, Subcommand};
use serde_json::Value;

use crate::config::Paths;
use crate::store::Store;
use crate::types::{Error, Principal, Result};
use crate::worker::{Caller, DISPATCH_ENV, MODES, Order, TOKEN_ENV, Workers, run, say};

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Start a new worker on one piece of work
    Start {
        #[command(flatten)]
        work: Work,
        #[arg(long)]
        context: String,
        #[arg(long)]
        cwd: String,
        #[arg(long)]
        model: Option<String>,
        #[arg(long, value_parser = ["claude", "codex"])]
        provider: Option<String>,
        /// task: read and update meme-gtd Tasks, with no other MCP server
        #[arg(long, value_parser = MODES, default_value = "read-only")]
        mode: String,
        /// Session to tell about the result (default: the calling session)
        #[arg(long)]
        parent_session: Option<String>,
    },
    /// Give the same worker its next piece of work
    Send {
        #[command(flatten)]
        work: Work,
        worker_id: String,
        /// Session to tell about the result (default: the calling session)
        #[arg(long)]
        parent_session: Option<String>,
    },
    List {
        #[arg(long)]
        context: String,
    },
    Result {
        dispatch_id: String,
        #[arg(long)]
        parent_session: Option<String>,
    },
    /// With several IDs, returns when any of them ends
    Wait {
        #[arg(required = true)]
        dispatch_id: Vec<String>,
        #[arg(long, allow_negative_numbers = true)]
        timeout: f64,
        #[arg(long)]
        parent_session: Option<String>,
        /// Also return when something new arrives for the parent
        #[arg(long)]
        include_events: bool,
    },
    Stop {
        dispatch_id: String,
    },
    /// Watch one attempt to its end. Started by worker start and worker send
    #[command(hide = true)]
    Supervise {
        dispatch_id: String,
    },
}

#[derive(Debug, Args)]
#[command(group(ArgGroup::new("instructions").required(true).args(["prompt_file", "prompt"])))]
pub struct Work {
    #[arg(long)]
    request_id: String,
    /// Task number for a linked edit
    #[arg(long, value_name = "NUMBER", allow_negative_numbers = true)]
    task_next: Option<i64>,
    /// Fresh verification entry of next for --task-next
    #[arg(long, value_name = "ENTRY_ID")]
    task_report: Option<String>,
    /// Instructions; - reads standard input
    #[arg(long)]
    prompt_file: Option<String>,
    /// Instructions, given directly
    #[arg(long, value_name = "TEXT")]
    prompt: Option<String>,
    /// Short name of this piece of work (default: first line of the prompt)
    #[arg(long)]
    title: Option<String>,
}

impl Work {
    fn order(self) -> Result<Order> {
        let prompt = match self.prompt {
            Some(text) => text,
            None => read_text(self.prompt_file.as_deref().unwrap_or("-"))?,
        };
        Ok(Order { request_id: self.request_id, prompt, title: self.title, task_next: self.task_next, task_report: self.task_report, ..Order::default() })
    }
}

/// report と ask の引数。
#[derive(Debug, Args)]
pub struct Say {
    #[arg(long)]
    pub file: String,
}

fn read_text(path: &str) -> Result<String> {
    let mut raw = vec![];
    let read = if path == "-" { io::stdin().read_to_end(&mut raw).map(drop) } else { fs::read(path).map(|b| raw = b) };
    read.ok().and_then(|()| String::from_utf8(raw).ok()).ok_or_else(|| Error::new("invalid", "Could not read UTF-8 input"))
}

/// worker の1つのコマンドを行う。principal は、入口が接続元から決めたもの。
pub fn handle(paths: &Paths, principal: Principal, command: Command) -> Result<Value> {
    if let Command::Supervise { dispatch_id } = &command {
        return run::main(paths, dispatch_id).map(|()| Value::Null);
    }
    let (workers, mut store) = (Workers::new(paths)?, Store::open(paths)?);
    let store = &mut store;
    let caller = |session: Option<String>| Caller::from_env(principal, session.as_deref());
    match command {
        Command::Start { work, context, cwd, model, provider, mode, parent_session } => {
            let caller = caller(parent_session)?;
            workers.start(store, &caller, &Order { context, cwd, model, provider, mode, ..work.order()? })
        }
        Command::Send { work, worker_id, parent_session } => {
            let caller = caller(parent_session)?;
            workers.start(store, &caller, &Order { worker_id: Some(worker_id), ..work.order()? })
        }
        Command::List { context } => workers.list(store, &context),
        Command::Result { dispatch_id, parent_session } => workers.result(store, &caller(parent_session)?, &dispatch_id),
        Command::Wait { dispatch_id, timeout, parent_session, include_events } => {
            workers.wait(store, &caller(parent_session)?, &dispatch_id, timeout, include_events)
        }
        Command::Stop { dispatch_id } => workers.stop(store, &caller(None)?, &dispatch_id),
        Command::Supervise { .. } => Ok(Value::Null),
    }
}

/// 担当からの報告(question なら質問)。
pub fn handle_say(paths: &Paths, question: bool, args: &Say) -> Result<Value> {
    let body = read_text(&args.file)?;
    let var = |name: &str| std::env::var(name).unwrap_or_default();
    say(&mut Store::open(paths)?, &var(DISPATCH_ENV), &var(TOKEN_ENV), question, &body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Line {
        #[command(subcommand)]
        command: Command,
    }

    fn parse(args: &[&str]) -> std::result::Result<Command, clap::error::ErrorKind> {
        Line::try_parse_from([&["worker"], args].concat()).map(|l| l.command).map_err(|e| e.kind())
    }

    #[test]
    fn arguments_match_the_current_command() {
        use clap::error::ErrorKind::*;
        let start = ["start", "--request-id", "r", "--context", "c", "--cwd", "/"];
        let with = |more: &[&'static str]| parse(&[&start[..], more].concat());
        let Ok(Command::Start { mode, provider: None, .. }) = with(&["--prompt", "p"]) else { panic!() };
        assert_eq!(mode, "read-only");
        assert_eq!(with(&[]).unwrap_err(), MissingRequiredArgument);
        assert_eq!(with(&["--prompt", "p", "--prompt-file", "-"]).unwrap_err(), ArgumentConflict);
        assert_eq!(with(&["--prompt", "p", "--mode", "all"]).unwrap_err(), InvalidValue);
        let Ok(Command::Wait { dispatch_id, timeout, include_events: false, .. }) = parse(&["wait", "a", "b", "--timeout", "-1"]) else { panic!() };
        assert_eq!((dispatch_id.len(), timeout), (2, -1.0));
        assert_eq!(parse(&["wait", "a"]).unwrap_err(), MissingRequiredArgument);
    }
}
