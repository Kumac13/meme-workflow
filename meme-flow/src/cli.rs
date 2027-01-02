//! コマンドと引数。

use std::num::NonZeroU16;
use std::path::PathBuf;

use clap::{Parser, Subcommand, ValueEnum};

use crate::error::Result;
use crate::state::{self, State};
use crate::{autostart, doctor, log, project, runner, server, slot, sub, supervise, tui};

#[derive(Parser)]
#[command(name = "mflw", version, about = "Run AI work in short sessions and keep long output out of them", after_help = "Without a command, mflw opens the screen that shows every slot and server.")]
pub struct Cli {
    /// Print JSON instead of text
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Run a command, save long output to a file and print only the key lines
    ///
    /// Exits with the exit code of the command, or 128 + the signal that ended it.
    #[command(override_usage = "mflw run [--project NAME] NAME [-- EXTRA_ARGS...]\n       mflw run -- COMMAND [ARGS...]")]
    Run {
        /// A name under [projects.PROJECT.run] in the config. Runs in the current folder
        name: Option<String>,
        /// Use this project instead of the one that contains the current folder
        #[arg(long, value_name = "NAME")]
        project: Option<String>,
        /// Extra arguments for NAME, or the command itself when NAME is omitted
        #[arg(last = true)]
        args: Vec<String>,
    },
    /// Register and show projects
    #[command(subcommand)]
    Project(ProjectCommand),
    /// Start short-lived AI sessions that do one request and report back
    #[command(subcommand)]
    Sub(SubCommand),
    /// Named places where you talk with an AI. The place stays, the conversations are replaced
    #[command(subcommand)]
    Slot(SlotCommand),
    /// Show what is needed to go on in a slot
    #[command(subcommand)]
    Context(ContextCommand),
    /// Search and read what past sessions did
    #[command(subcommand)]
    Log(LogCommand),
    /// Register, start, stop and read servers that run in the background
    ///
    /// Inside a project, write NAME instead of PROJECT/NAME.
    #[command(subcommand)]
    Server(ServerCommand),
    /// Check the config, the tools mflw calls and the size of its records
    Doctor,
    /// Draw the screen in its pane. Started by mflw itself
    #[command(hide = true)]
    Screen,
    /// Watch over one session until it ends. Started by mflw itself
    #[command(hide = true)]
    Supervise {
        id: String,
        /// Give the terminal to the product
        #[arg(long)]
        interactive: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Mode {
    /// Investigate without changing files
    Read,
    /// Change files. Needs a worktree, not the main checkout
    Edit,
}

#[derive(clap::Args)]
pub struct Start {
    /// The request
    #[arg(required_unless_present = "file", conflicts_with = "file")]
    pub request: Option<String>,
    /// Read the request from a file, or from standard input with -
    #[arg(long, value_name = "PATH")]
    pub file: Option<PathBuf>,
    /// One line that says what the sub does. Defaults to the first line of the request
    #[arg(long)]
    pub title: Option<String>,
    #[arg(long, default_value = "read")]
    pub mode: Mode,
    /// Where the sub works. Defaults to the current folder
    #[arg(long, value_name = "DIR")]
    pub cwd: Option<PathBuf>,
    /// Task ID in meme-gtd
    #[arg(long, value_name = "ID")]
    pub task: Option<u64>,
    /// Defaults to [sub] product in the config, then to claude
    #[arg(long)]
    pub product: Option<String>,
    /// Defaults to the model of the product under [sub.models] in the config
    #[arg(long)]
    pub model: Option<String>,
    /// Wait for the report and print it, like: mflw sub wait ID
    #[arg(long)]
    pub wait: bool,
}

#[derive(clap::Args)]
pub struct Scope {
    /// Only sessions of this meme-gtd Task
    #[arg(long, value_name = "ID")]
    pub task: Option<u64>,
    /// Only this slot and its subs. Inside a slot, that slot is the default
    #[arg(long, value_name = "NAME")]
    pub slot: Option<String>,
    /// Every slot, also when called inside one
    #[arg(long, conflicts_with = "slot")]
    pub all: bool,
}

#[derive(clap::Args)]
pub struct Page {
    #[arg(long, default_value_t = 20, value_parser = at_least_one)]
    pub limit: usize,
    #[arg(long, default_value_t = 0)]
    pub offset: usize,
}

fn at_least_one(text: &str) -> std::result::Result<usize, String> {
    text.parse().ok().filter(|n| *n > 0).ok_or_else(|| "must be 1 or more".into())
}

#[derive(clap::Args)]
pub struct Search {
    /// Every word must appear. Ignores case
    #[arg(required = true, value_name = "WORD")]
    pub words: Vec<String>,
    #[command(flatten)]
    pub scope: Scope,
    /// Only calls and results of this tool, for example Bash
    #[arg(long)]
    pub tool: Option<String>,
    /// Only failed tool results
    #[arg(long)]
    pub error: bool,
    /// Only on or after this local date
    #[arg(long, value_name = "YYYY-MM-DD")]
    pub since: Option<String>,
    #[command(flatten)]
    pub page: Page,
}

#[derive(Subcommand)]
enum LogCommand {
    /// Find requests, replies, tool calls and results, newest first
    ///
    /// Long texts are searched only in their first 1000 characters.
    Search(Search),
    /// Print one event in full, 200 lines at most unless --lines is given
    Show {
        /// SESSION:N, as printed by search
        id: String,
        #[arg(long, value_name = "A-B")]
        lines: Option<String>,
    },
    /// Print the events before and after one
    Around {
        /// SESSION:N, as printed by search
        id: String,
        /// How many on each side
        #[arg(short = 'n', default_value_t = 5)]
        count: usize,
    },
    /// List sessions, newest first
    Sessions {
        #[command(flatten)]
        scope: Scope,
        #[command(flatten)]
        page: Page,
    },
    /// Build the history again from the raw output, for one session or for all that ended
    Rebuild { id: Option<String> },
}

#[derive(Subcommand)]
enum SubCommand {
    /// Start a sub, print its ID and return at once. With --wait, print its report
    Start(Start),
    /// Wait until all of them end or the time is up, then print the reports of those that ended
    ///
    /// Exits with 0 in both cases, also when a sub failed. Read the state in the output.
    Wait {
        #[arg(required = true, value_name = "ID")]
        ids: Vec<String>,
        /// Seconds to wait
        #[arg(long, default_value_t = sub::WAIT)]
        timeout: u64,
    },
    /// Show the state, report, changed files, tokens and records of a sub
    Show {
        id: String,
        /// Print the original request instead
        #[arg(long)]
        request: bool,
    },
    /// List the running subs and the 20 most recent ones
    List {
        /// List every sub
        #[arg(long)]
        all: bool,
    },
    /// Stop a sub
    Stop { id: String },
}

#[derive(Subcommand)]
enum SlotCommand {
    /// Make a slot, start a conversation in it and enter it
    New {
        name: String,
        #[arg(long, value_name = "NAME")]
        project: String,
        /// Task ID in meme-gtd
        #[arg(long, value_name = "ID")]
        task: Option<u64>,
    },
    /// Enter the conversation. Starts one if none is running
    Open { name: String },
    /// End the conversation, record it and start a new one in the same pane
    Renew { name: String },
    /// Change the Task, and go to the worktree that Task used last. Renews a running conversation
    Task {
        name: String,
        /// Task ID in meme-gtd. 0 for none
        #[arg(value_name = "ID")]
        task: u64,
    },
    /// Give the slot a worktree for a branch. Called by the AI inside the conversation
    Worktree {
        #[arg(required_unless_present = "off", conflicts_with = "off")]
        branch: Option<String>,
        /// Go back to the main checkout. The worktree stays
        #[arg(long)]
        off: bool,
    },
    /// End the conversation. The slot stays
    Stop { name: String },
    /// Remove the slot and its pane. Its records and worktree stay
    Close { name: String },
    /// List slots with their state, Task, branch and running subs
    List,
    /// Show one slot in detail, with the last words of the conversation before
    Show { name: String },
}

#[derive(Subcommand)]
enum ContextCommand {
    /// Print the Task, the place and what happened before
    Show {
        /// Name of the slot. Not needed inside its conversation
        name: Option<String>,
        /// Task ID in meme-gtd. Defaults to that of the slot
        #[arg(long, value_name = "ID")]
        task: Option<u64>,
    },
}

#[derive(Subcommand)]
enum ServerCommand {
    /// Register a server. Does not start it
    #[command(override_usage = "mflw server add [--cwd DIR] [--port N] PROJECT/NAME -- COMMAND [ARGS...]")]
    Add {
        #[arg(value_name = "PROJECT/NAME")]
        server: String,
        /// Where it runs. Defaults to the main checkout of the project
        #[arg(long, value_name = "DIR")]
        cwd: Option<PathBuf>,
        /// Port to show in the list
        #[arg(long)]
        port: Option<NonZeroU16>,
        /// For pipes or "&&", write: -- sh -c "..."
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// List servers with their port, state and the time since then
    List {
        #[arg(long, value_name = "NAME")]
        project: Option<String>,
    },
    /// Start a server, or all that should be running
    Start {
        #[arg(value_name = "PROJECT/NAME", required_unless_present = "all", conflicts_with = "all")]
        server: Option<String>,
        /// Start every server that you started before and did not stop yourself
        #[arg(long)]
        all: bool,
        /// Write the result to autostart.log
        #[arg(long, hide = true, requires = "all")]
        login: bool,
    },
    /// Ask a server to end and wait up to 10 seconds. Never kills it
    Stop {
        #[arg(value_name = "PROJECT/NAME")]
        server: String,
    },
    /// Stop a server and start it again. Does not start it when it did not end
    Restart {
        #[arg(value_name = "PROJECT/NAME")]
        server: String,
    },
    /// Print the end of the output, also after the server ended
    Logs {
        #[arg(value_name = "PROJECT/NAME")]
        server: String,
        #[arg(long, default_value_t = 50, value_parser = at_least_one)]
        lines: usize,
        /// Only lines with this word. Ignores case
        #[arg(long, value_name = "WORD")]
        grep: Option<String>,
    },
    /// Remove a server that is not running from the config
    Remove {
        #[arg(value_name = "PROJECT/NAME")]
        server: String,
    },
    /// Start the servers that should be running when you log in to macOS
    #[command(subcommand)]
    Autostart(AutostartCommand),
}

#[derive(Subcommand)]
enum AutostartCommand {
    Install,
    Remove,
}

#[derive(Subcommand)]
enum ProjectCommand {
    /// Add a project to the config
    Add {
        /// The main checkout
        path: PathBuf,
        /// Defaults to the folder name
        #[arg(long)]
        name: Option<String>,
        /// Project ID in meme-gtd
        #[arg(long, value_name = "ID")]
        gtd_project: Option<u64>,
    },
    /// List projects
    List,
    /// Show the settings of a project and the names mflw run accepts
    Show { name: String },
}

pub fn dispatch(cli: Cli) -> Result<i32> {
    let json = cli.json;
    let Some(command) = cli.command else { return tui::open().map(|()| 0) };
    match command {
        Command::Screen => tui::run()?,
        Command::Run { name, project, args } => return runner::run(name.as_deref(), project.as_deref(), &args, json),
        Command::Doctor => return doctor::run(json),
        Command::Supervise { id, interactive } => supervise::run(&id, interactive)?,
        Command::Log(command) => print!("{}", history(command, json)?),
        Command::Sub(SubCommand::Start(start)) => sub::start(start, json)?,
        Command::Sub(SubCommand::Wait { ids, timeout }) => sub::wait(&ids, timeout, json)?,
        Command::Sub(SubCommand::Show { id, request }) => sub::show(&id, request, json)?,
        Command::Sub(SubCommand::List { all }) => sub::list(all, json)?,
        Command::Sub(SubCommand::Stop { id }) => sub::stop(&id, json)?,
        Command::Slot(SlotCommand::New { name, project, task }) => slot::new(&name, &project, task, json)?,
        Command::Slot(SlotCommand::Open { name }) => slot::open(&name, false, json)?,
        Command::Slot(SlotCommand::Renew { name }) => slot::open(&name, true, json)?,
        Command::Slot(SlotCommand::Task { name, task }) => slot::task(&name, task, json)?,
        Command::Slot(SlotCommand::Worktree { branch, .. }) => slot::worktree(branch.as_deref(), json)?,
        Command::Slot(SlotCommand::Stop { name }) => slot::stop(&name, json)?,
        Command::Slot(SlotCommand::Close { name }) => slot::close(&name, json)?,
        Command::Slot(SlotCommand::List) => slot::list(json)?,
        Command::Slot(SlotCommand::Show { name }) => slot::show(&name, json)?,
        Command::Context(ContextCommand::Show { name, task }) => slot::context(name.as_deref(), task, json)?,
        Command::Server(command) => serve(command, json)?,
        Command::Project(ProjectCommand::Add { path, name, gtd_project }) => project::add(&path, name, gtd_project, json)?,
        Command::Project(ProjectCommand::List) => project::list(json)?,
        Command::Project(ProjectCommand::Show { name }) => project::show(&name, json)?,
    }
    Ok(0)
}

fn serve(command: ServerCommand, json: bool) -> Result<()> {
    match command {
        ServerCommand::Add { server, cwd, port, command } => server::add(&server, cwd.as_deref(), port, command, json),
        ServerCommand::List { project } => server::list(project.as_deref(), json),
        ServerCommand::Start { server: Some(server), .. } => server::start(&server, json),
        ServerCommand::Start { login, .. } => server::start_all(login, json),
        ServerCommand::Stop { server } => server::stop(&server, json),
        ServerCommand::Restart { server } => server::restart(&server, json),
        ServerCommand::Logs { server, lines, grep } => server::logs(&server, lines, grep.as_deref(), json),
        ServerCommand::Remove { server } => server::remove(&server, json),
        ServerCommand::Autostart(AutostartCommand::Install) => autostart::install(json),
        ServerCommand::Autostart(AutostartCommand::Remove) => autostart::remove(json),
    }
}

fn history(command: LogCommand, json: bool) -> Result<String> {
    let state = State::locate()?;
    let inside = state::env("MEME_FLOW_SLOT");
    match command {
        LogCommand::Search(search) => log::search(&state, &search, inside.as_deref(), json),
        LogCommand::Show { id, lines } => log::show(&state, &id, lines.as_deref(), json),
        LogCommand::Around { id, count } => log::around(&state, &id, count, json),
        LogCommand::Sessions { scope, page } => log::sessions(&state, &scope, &page, inside.as_deref(), json),
        LogCommand::Rebuild { id } => log::rebuild(&state, id.as_deref(), json),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn arguments_are_consistent() {
        Cli::command().debug_assert();
        assert!(Cli::try_parse_from(["mflw", "run", "test", "--json", "--", "--json"]).is_ok_and(|cli| cli.json));
        assert!(Cli::try_parse_from(["mflw", "run", "test", "extra"]).is_err());
        let worktree = |args: &[&str]| Cli::try_parse_from([&["mflw", "slot", "worktree"], args].concat()).is_ok();
        assert!(worktree(&["fix"]) && worktree(&["--off"]) && !worktree(&[]) && !worktree(&["fix", "--off"]));
        // 依頼は、引数かファイルのどちらか1つ
        let start = |args: &[&str]| Cli::try_parse_from([&["mflw", "sub", "start"], args].concat()).is_ok();
        assert!(start(&["調べる"]) && start(&["--file", "-"]) && !start(&[]) && !start(&["調べる", "--file", "-"]));
    }
}
