//! worker start / send / list / result / wait / stop と、担当が使う report / ask。

use std::fs;
use std::io::{self, Read};

use clap::{ArgGroup, Args, Subcommand};
use serde_json::Value;

use super::caller;
use crate::config::Paths;
use crate::store::{Claim, Store};
use crate::types::{Error, Result};
use crate::worker::task::{FINISH_SHAPE, SHAPE};
use crate::worker::{Caller, DISPATCH_ENV, MODES, Order, TOKEN_ENV, Workers, say, task_finished, task_start};

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Start a new worker on one piece of work
    Start {
        #[command(flatten)]
        work: Work,
        /// Working directory. It also decides the project
        #[arg(long)]
        cwd: String,
        /// For --mode edit: work in a git worktree with this name, made from the repository of --cwd.
        /// The same --for request, or the same name without --for, uses the same one again
        #[arg(long, value_name = "NAME")]
        worktree: Option<String>,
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
    /// Workers of a project, of a parent, or of both (default: of the calling parent)
    List {
        #[arg(long, value_name = "NAME")]
        project: Option<String>,
        #[arg(long)]
        parent_session: Option<String>,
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
    /// Get a ticket in the current parent session before reading a Task for edit
    TaskStart {
        #[arg(long, value_name = "NUMBER")]
        task: i64,
    },
    /// Record a confirmed Task completion and invalidate earlier Task readings
    TaskFinished {
        /// A confirmed done observation from the Task service
        #[arg(long, value_name = "JSON", long_help = format!("A confirmed done observation from the Task service: {FINISH_SHAPE}"))]
        task_report: String,
    },
    /// Watch one attempt to its end. Started by worker start and worker send
    #[command(hide = true)]
    Supervise {
        dispatch_id: String,
    },
}

impl Command {
    /// 担当や Task の照合の記録を変えるか。
    pub fn writes(&self) -> bool {
        matches!(self, Command::Start { .. } | Command::Send { .. } | Command::Stop { .. } | Command::TaskStart { .. } | Command::TaskFinished { .. })
    }
}

#[derive(Debug, Args)]
#[command(group(ArgGroup::new("instructions").required(true).args(["prompt_file", "prompt"])))]
pub struct Work {
    #[arg(long)]
    request_id: String,
    /// Request or event of the parent that this work is for
    #[arg(long = "for", value_name = "ID")]
    for_id: Option<String>,
    /// Related Task. Can be repeated
    #[arg(long, value_name = "NUMBER", allow_negative_numbers = true)]
    task: Vec<i64>,
    /// Task that --mode edit works on. Can be repeated
    #[arg(long, value_name = "NUMBER", allow_negative_numbers = true)]
    task_next: Vec<i64>,
    /// What reading the --task-next Task showed before the work. One for each
    #[arg(long, value_name = "JSON", long_help = format!("What reading the --task-next Task showed before the work. One for each: {SHAPE}"))]
    task_report: Vec<String>,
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
    pub(crate) fn order(self, store: &Store, claim: Option<Claim>) -> Result<Order> {
        let parent_run = claim.map(|claim| store.product_worker_run(claim)).transpose()?;
        let prompt = match self.prompt {
            Some(text) => text,
            None => read_text(self.prompt_file.as_deref().unwrap_or("-"))?,
        };
        Ok(Order {
            request_id: self.request_id,
            prompt,
            title: self.title,
            for_id: self.for_id,
            tasks: self.task,
            task_next: self.task_next,
            task_report: self.task_report,
            parent_run,
            ..Order::default()
        })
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

/// 記録がまだ無ければ、置き場を作らずに、空のものとして使う。
fn existing(paths: &Paths) -> Result<Store> {
    if paths.db().try_exists()? { Store::open(paths) } else { Store::open_to_read(paths) }
}

/// worker の1つのコマンドを行う。supervise は、入口が直接動かす。
pub fn handle(paths: &Paths, identified: caller::Caller, command: Command) -> Result<Value> {
    let store = if matches!(command, Command::Start { .. } | Command::TaskStart { .. } | Command::TaskFinished { .. }) { Store::open(paths) } else { existing(paths) };
    let (workers, mut store) = (Workers::new(paths)?, store?);
    let store = &mut store;
    let caller = |store: &Store, session: Option<String>| Caller::from_env(store, identified.principal, session.as_deref());
    match command {
        Command::Start { work, cwd, worktree, model, provider, mode, parent_session } => {
            let caller = caller(store, parent_session)?;
            workers.start(store, &caller, &Order {
                cwd, worktree, model, provider, mode, task_conversation: identified.conversation,
                ..work.order(store, identified.claim)?
            })
        }
        Command::Send { work, worker_id, parent_session } => {
            let caller = caller(store, parent_session)?;
            workers.start(store, &caller, &Order {
                worker_id: Some(worker_id), task_conversation: identified.conversation,
                ..work.order(store, identified.claim)?
            })
        }
        // ここの --parent-session は、絞り込むだけ。だれの担当の一覧も見られる
        Command::List { project, parent_session } => {
            let caller = caller(store, None)?;
            workers.list(store, &caller, project.as_deref(), parent_session.as_deref())
        }
        Command::Result { dispatch_id, parent_session } => {
            let caller = caller(store, parent_session)?;
            workers.result(store, &caller, &dispatch_id)
        }
        Command::Wait { dispatch_id, timeout, parent_session, include_events } => {
            let caller = caller(store, parent_session)?;
            workers.wait(store, &caller, &dispatch_id, timeout, include_events)
        }
        Command::Stop { dispatch_id } => {
            let caller = caller(store, None)?;
            workers.stop(store, &caller, &dispatch_id)
        }
        Command::TaskStart { task } => {
            let caller = caller(store, None)?;
            task_start(store, &caller, task, identified.claim.as_ref(), identified.conversation.as_deref())
        }
        Command::TaskFinished { task_report } => {
            let caller = caller(store, None)?;
            task_finished(store, &caller, &task_report)
        }
        Command::Supervise { .. } => Ok(Value::Null),
    }
}

/// 担当からの報告(question なら質問)。
pub fn handle_say(paths: &Paths, question: bool, args: &Say) -> Result<Value> {
    let body = read_text(&args.file)?;
    let var = |name: &str| std::env::var(name).unwrap_or_default();
    say(&mut existing(paths)?, &var(DISPATCH_ENV), &var(TOKEN_ENV), question, &body)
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
    fn arguments_match_the_current_command_without_topics() {
        use clap::error::ErrorKind::*;
        let start = ["start", "--request-id", "r", "--cwd", "/"];
        let with = |more: &[&'static str]| parse(&[&start[..], more].concat());
        let Ok(Command::Start { mode, provider: None, .. }) = with(&["--prompt", "p"]) else { panic!() };
        assert_eq!(mode, "read-only");
        assert_eq!(with(&[]).unwrap_err(), MissingRequiredArgument);
        assert_eq!(with(&["--prompt", "p", "--prompt-file", "-"]).unwrap_err(), ArgumentConflict);
        assert_eq!(with(&["--prompt", "p", "--mode", "all"]).unwrap_err(), InvalidValue);
        assert_eq!(with(&["--prompt", "p", "--context", "c"]).unwrap_err(), UnknownArgument);
        let Ok(Command::Start { work, .. }) = with(&["--prompt", "p", "--task", "1", "--task", "2", "--task-next", "3", "--for", "e"]) else { panic!() };
        assert_eq!((work.task, work.task_next, work.for_id.as_deref()), (vec![1, 2], vec![3], Some("e")));
        let Ok(Command::Wait { dispatch_id, timeout, include_events: false, .. }) = parse(&["wait", "a", "b", "--timeout", "-1"]) else { panic!() };
        assert_eq!((dispatch_id.len(), timeout), (2, -1.0));
        assert_eq!(parse(&["wait", "a"]).unwrap_err(), MissingRequiredArgument);
    }

    #[test]
    fn task_start_and_finish_require_inputs() {
        use clap::error::ErrorKind::MissingRequiredArgument;
        assert_eq!(parse(&["task-start"]).unwrap_err(), MissingRequiredArgument);
        let start = parse(&["task-start", "--task", "7"]).unwrap();
        assert!(start.writes());
        assert!(matches!(start, Command::TaskStart { task: 7 }));
        assert_eq!(parse(&["task-finished"]).unwrap_err(), MissingRequiredArgument);
        let report = r#"{"id":7,"phase":"finish","before":"next","after":"done","confirmed":true,"read_at":"2027-01-01T00:00:00Z"}"#;
        let command = parse(&["task-finished", "--task-report", report]).unwrap();
        assert!(command.writes());
        assert!(matches!(command, Command::TaskFinished { task_report } if task_report == report));
    }
}
