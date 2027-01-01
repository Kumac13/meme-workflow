//! 引数の形と、合わなかったときの文。文は、現行(Python の argparse)に合わせる。

use clap::error::{ContextKind, ContextValue, ErrorKind};
use clap::builder::PossibleValue;
use clap::{ArgGroup, Args, CommandFactory, Parser, Subcommand, ValueEnum};

use super::skills::GUIDES;
use super::worker;
use crate::external::Provider;
use crate::types::WriteOutcome;

/// 現行に合わせて、--help と、知らないコマンドのときに標準エラーへ出す。
pub const USAGE: &str = "Usage:
  meme-flow                   open the manager screen
  meme-flow list              print projects and their agents as text
  meme-flow project add MAIN_FOLDER [--name NAME]
                              register one main folder for the project in config.json
  meme-flow project assign SESSION_ID PROJECT
                              show a session under a project (its work folder and permissions stay)
  meme-flow project clear SESSION_ID
                              remove that override
  meme-flow project list | show NAME | current

  meme-flow manager start | status | stop
                              the process that runs native agents, watches the others and continues workers
  meme-flow master open [--provider claude|codex|native]
                              opens the Master, which only settles agents that wait for each other
  meme-flow parent open --project NAME [--provider claude|codex|native] [--new] [--model MODEL]
                              opens Claude Code or Codex in tmux (claude by default). The manager runs a native one
  meme-flow agent list | show ID | stop ID | resume ID
  meme-flow agent send --to ID --request-id KEY --text TEXT [--corrects EVENT_ID]
  meme-flow agent reply --in-reply-to EVENT_ID --request-id KEY --text TEXT [--failed]
  meme-flow agent cancel --request REQUEST_ID --request-id KEY --text REASON
  meme-flow agent approve --in-reply-to EVENT_ID --request-id KEY [--refuse]
                              agent show lists what waits for an approval
  meme-flow events --agent ID [--after N]
  meme-flow events ack --agent ID --through N
  meme-flow events wait --agent ID --after N --timeout SECONDS
  meme-flow session list --project NAME | show ID
  meme-flow session handoff --title TITLE --prompt-file FILE --request-id KEY
  meme-flow worker start --cwd FOLDER --request-id KEY --prompt-file FILE [--mode MODE] [--worktree NAME]
  meme-flow worker send WORKER_ID --request-id KEY --prompt-file FILE
  meme-flow worker list | result ID | wait ID... --timeout SECONDS | stop ID
  meme-flow report --file FILE | ask --file FILE
                              used by delegated work to answer its parent
  meme-flow skills list | get NAME [--full | --reference GUIDE]
  meme-flow skills install --agent claude|codex|both [--dry-run] [--remove]
                              put the skill entries into the product, or take them out
  meme-flow doctor
  meme-flow write-recovery show SEQ
  meme-flow write-recovery record SEQ --run-id ID --target PATH --version VERSION --outcome applied|not-applied --evidence TEXT
  meme-flow reload            restart the manager screen in place

Use --json for machine-readable output, and --help after a command for its options.
";

#[derive(Parser)]
#[command(name = "meme-flow", args_override_self = true, disable_help_subcommand = true)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Print projects and their agents as text
    List,
    #[command(subcommand, about = "Projects in config.json")]
    Project(Project),
    #[command(subcommand, about = "The process that runs agents")]
    Manager(Manager),
    #[command(subcommand, about = "The agent that coordinates parents")]
    Master(Master),
    #[command(subcommand, about = "Parent agents")]
    Parent(Parent),
    #[command(subcommand, about = "Send to agents and control them")]
    Agent(Agent),
    /// Read events of an agent, mark them as read, or wait for new ones
    Events(Events),
    #[command(subcommand, about = "Agents seen as sessions of a project")]
    Session(Session),
    #[command(subcommand, about = "Run delegated work")]
    Worker(worker::Command),
    /// Report the result of delegated work
    Report(worker::Say),
    /// Ask the parent from delegated work
    Ask(worker::Say),
    #[command(subcommand, about = "Guides for agents that use this command")]
    Skills(Skills),
    /// Show places, settings and things that need attention
    Doctor,
    #[command(subcommand, about = "Inspect an unknown write and record the outcome verified by the user")]
    WriteRecovery(WriteRecovery),
    /// Restart the manager screen in place
    Reload,
    /// Draw the manager screen in this terminal
    Ui,
    /// Fill the work area while no agent is shown
    Placeholder,
}

#[derive(Subcommand)]
pub enum WriteRecovery {
    /// Show the recorded write and the current target version
    Show { seq: i64 },
    /// Record independent evidence that the original write took effect or never took effect
    Record {
        seq: i64,
        #[arg(long)]
        run_id: String,
        /// Exact target path reported by show
        #[arg(long)]
        target: String,
        /// Current version reported by show
        #[arg(long)]
        version: String,
        /// Use applied or not-applied for the original write
        #[arg(long, value_parser = parse_write_outcome)]
        outcome: WriteOutcome,
        /// Evidence verified by the user
        #[arg(long)]
        evidence: String,
    },
}

fn parse_write_outcome(text: &str) -> std::result::Result<WriteOutcome, &'static str> {
    [WriteOutcome::Applied, WriteOutcome::NotApplied].into_iter()
        .find(|outcome| outcome.as_str() == text).ok_or("expected applied or not-applied")
}

#[derive(Subcommand)]
pub enum Project {
    List,
    Show { name: String },
    /// The project of the current directory
    Current,
    /// Register a main folder
    Add {
        #[arg(value_name = "MAIN_FOLDER")]
        path: String,
        #[arg(long)]
        name: Option<String>,
    },
    /// Show a session under another project
    Assign {
        #[arg(value_name = "SESSION_ID")]
        id: String,
        #[arg(required_unless_present = "clear", conflicts_with = "clear")]
        project: Option<String>,
        /// Same as project clear
        #[arg(long)]
        clear: bool,
    },
    /// Remove the override made by assign
    Clear {
        #[arg(value_name = "SESSION_ID")]
        id: String,
    },
}

#[derive(Subcommand)]
pub enum Manager {
    /// Start it in the background
    Start,
    Status,
    /// Stop it. Unfinished work continues after the next start
    Stop,
    /// Run it in this process (used by start)
    #[command(hide = true)]
    Run,
}

#[derive(Subcommand)]
pub enum Master {
    /// Open the Master in Claude Code or Codex, or let the manager run it
    Open {
        /// What runs a Master that has never been opened. Default: native if models in config.json has one to use, else claude
        #[arg(long)]
        provider: Option<Runner>,
    },
}

#[derive(Subcommand)]
pub enum Parent {
    /// Open the last parent of the project, or make one
    Open {
        #[arg(long)]
        project: String,
        /// Always make a new parent
        #[arg(long)]
        new: bool,
        /// The product whose CLI runs it, in tmux, or native to let the manager run it. Default: claude
        #[arg(long)]
        provider: Option<Runner>,
        /// A model name of that product. Default: the one used before, else the setting of the product. For native, a name in models of config.json
        #[arg(long)]
        model: Option<String>,
    },
}

/// 親か Master を動かすもの。
#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Runner {
    Claude,
    Codex,
    Native,
}

impl Runner {
    /// 製品の CLI で動くなら、その製品。native なら None。
    pub fn provider(self) -> Option<Provider> {
        match self {
            Self::Claude => Some(Provider::Claude),
            Self::Codex => Some(Provider::Codex),
            Self::Native => None,
        }
    }
}

impl ValueEnum for Provider {
    fn value_variants<'a>() -> &'a [Self] {
        &[Self::Claude, Self::Codex]
    }

    fn to_possible_value(&self) -> Option<PossibleValue> {
        Some(PossibleValue::new(self.as_str()))
    }
}

#[derive(Subcommand)]
pub enum Agent {
    List,
    /// Show its state, requests, questions, runs and tool calls
    Show { id: String },
    /// Stop it. Events sent to it are stored until it is resumed
    Stop { id: String },
    /// Let a stopped, failed or unknown agent continue
    Resume { id: String },
    /// Send a request, or a correction of an earlier event
    Send {
        #[arg(long, value_name = "AGENT_ID")]
        to: String,
        /// The same key with the same content is accepted only once
        #[arg(long, value_name = "KEY")]
        request_id: String,
        /// The event this message corrects
        #[arg(long, value_name = "EVENT_ID")]
        corrects: Option<String>,
        /// For a parent in a product: which of its own open requests this is for. Needed when it has more than one
        #[arg(long = "for", value_name = "REQUEST_ID")]
        for_request: Option<String>,
        #[command(flatten)]
        body: Body,
    },
    /// Answer an event
    Reply {
        #[arg(long, value_name = "EVENT_ID")]
        in_reply_to: String,
        /// The same key with the same content is accepted only once
        #[arg(long, value_name = "KEY")]
        request_id: String,
        /// For a parent in a product: answer that it could not be done. The request ends as failed
        #[arg(long)]
        failed: bool,
        #[command(flatten)]
        body: Body,
    },
    /// Cancel a request and everything asked for it. What was already done stays done
    Cancel {
        /// The request to cancel (requests in agent show)
        #[arg(long, value_name = "REQUEST_ID")]
        request: String,
        /// The same key with the same content is accepted only once
        #[arg(long, value_name = "KEY")]
        request_id: String,
        #[command(flatten)]
        body: Body,
    },
    /// Take back a question this parent asked
    Withdraw {
        /// The event that asked it (questions in agent show)
        #[arg(long, value_name = "EVENT_ID")]
        question: String,
        /// The same key with the same content is accepted only once
        #[arg(long, value_name = "KEY")]
        request_id: String,
    },
    /// Approve one operation an agent asked for. Only the user can, from a terminal
    Approve {
        /// The event that asks (approvals in agent show, with the action, target, version and content)
        #[arg(long, value_name = "EVENT_ID")]
        in_reply_to: String,
        /// The same key with the same content is accepted only once
        #[arg(long, value_name = "KEY")]
        request_id: String,
        /// Refuse it instead
        #[arg(long)]
        refuse: bool,
    },
}

#[derive(Args)]
#[command(group = ArgGroup::new("body").required(true).args(["text", "file"]))]
pub struct Body {
    #[arg(long, allow_hyphen_values = true)]
    pub text: Option<String>,
    /// UTF-8 file; - reads standard input
    #[arg(long)]
    pub file: Option<String>,
}

#[derive(Args)]
#[command(group = ArgGroup::new("prompts").required(true).args(["prompt_file", "prompt"]))]
pub struct Prompt {
    /// Instructions; - reads standard input
    #[arg(long, value_name = "FILE")]
    pub prompt_file: Option<String>,
    /// Instructions, given directly
    #[arg(long, value_name = "TEXT", allow_hyphen_values = true)]
    pub prompt: Option<String>,
}

#[derive(Args)]
pub struct Events {
    pub action: Option<EventsAction>,
    #[arg(long, value_name = "AGENT_ID")]
    pub agent: String,
    /// Mark events up to this seq as read
    #[arg(long, value_name = "N", allow_negative_numbers = true)]
    pub through: Option<i64>,
    /// Only events after this seq (default: after the ones marked as read)
    #[arg(long, value_name = "N", allow_negative_numbers = true)]
    pub after: Option<i64>,
    /// Seconds to wait
    #[arg(long, value_name = "SECONDS", allow_negative_numbers = true)]
    pub timeout: Option<f64>,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum EventsAction {
    Ack,
    Wait,
}

#[derive(Subcommand)]
pub enum Session {
    List {
        #[arg(long)]
        project: String,
    },
    Show { id: String },
    /// Start a new session on the given instructions
    Handoff(Handoff),
}

#[derive(Args)]
pub struct Handoff {
    #[arg(long)]
    pub title: String,
    #[command(flatten)]
    pub prompt: Prompt,
    /// Default: the project of the current directory
    #[arg(long)]
    pub project: Option<String>,
    /// Default: the current directory if it is in the project, else the main folder
    #[arg(long)]
    pub cwd: Option<String>,
    /// The product whose CLI runs the new parent. Default: the product this runs in, else claude
    #[arg(long)]
    pub provider: Option<Provider>,
    /// A model name of that product. Default: the model registered for the project (Claude Code only), else the setting of the product
    #[arg(long)]
    pub model: Option<String>,
    /// The same ID never starts a second session
    #[arg(long)]
    pub request_id: String,
}

#[derive(Subcommand)]
pub enum Skills {
    List,
    Get {
        #[arg(value_parser = ["operations", "orchestration"])]
        name: String,
        /// Add every reference
        #[arg(long)]
        full: bool,
        /// Only this reference
        #[arg(long, value_parser = GUIDES.map(|(name, _)| name))]
        reference: Option<String>,
        /// Print nothing outside registered projects and in delegated work
        #[arg(long)]
        current_project: bool,
    },
    /// Put the skill entries into Claude Code or Codex
    Install {
        #[arg(long, value_parser = ["claude", "codex", "both"])]
        agent: String,
        /// Only show what would change
        #[arg(long)]
        dry_run: bool,
        /// Take them out again
        #[arg(long)]
        remove: bool,
    },
}

/// 引数の形。現行との比較にも使う。
pub fn command() -> clap::Command {
    Cli::command()
}

/// 合わなかった引数を、現行と同じ文にする。
pub fn explain(e: &clap::Error, args: &[String]) -> String {
    let strings = |kind| match e.get(kind) {
        Some(ContextValue::String(s)) => vec![s.clone()],
        Some(ContextValue::Strings(s)) => s.clone(),
        _ => vec![],
    };
    let one = |kind| strings(kind).into_iter().next().unwrap_or_default();
    let (argument, value) = (label(&one(ContextKind::InvalidArg)), one(ContextKind::InvalidValue));
    let choose = |from: Vec<String>| format!("(choose from {})", from.iter().map(|v| format!("'{v}'")).collect::<Vec<_>>().join(", "));
    match e.kind() {
        ErrorKind::MissingSubcommand | ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand => {
            format!("the following arguments are required: {}", if args.is_empty() { "command" } else { "action" })
        }
        ErrorKind::MissingRequiredArgument => {
            let (groups, single): (Vec<_>, Vec<_>) = strings(ContextKind::InvalidArg).into_iter().partition(|a| a.starts_with("<--"));
            match groups.first() {
                Some(group) if single.is_empty() => {
                    let options: Vec<&str> = group.split(['<', '>', '|', ' ']).filter(|w| w.starts_with("--")).collect();
                    format!("one of the arguments {} is required", options.join(" "))
                }
                _ => format!("the following arguments are required: {}", single.iter().map(|a| label(a)).collect::<Vec<_>>().join(", ")),
            }
        }
        ErrorKind::InvalidValue if value.is_empty() => format!("argument {argument}: expected one argument"),
        ErrorKind::InvalidValue => format!("argument {argument}: invalid choice: '{value}' {}", choose(strings(ContextKind::ValidValue))),
        ErrorKind::ValueValidation => format!("argument {argument}: invalid number: '{value}'"),
        ErrorKind::InvalidSubcommand => {
            let wrong = one(ContextKind::InvalidSubcommand);
            let (mut at, mut depth) = (command(), 0);
            while let Some(next) = args.get(depth).and_then(|a| at.find_subcommand(a)).cloned() {
                (at, depth) = (next, depth + 1);
            }
            let known = at.get_subcommands().filter(|c| !c.is_hide_set()).map(|c| c.get_name().to_string()).collect();
            format!("argument {}: invalid choice: '{wrong}' {}", if depth == 0 { "command" } else { "action" }, choose(known))
        }
        ErrorKind::ArgumentConflict => format!("argument {argument}: not allowed with argument {}", label(&one(ContextKind::PriorArg))),
        ErrorKind::UnknownArgument => format!("unrecognized arguments: {argument}"),
        _ => e.to_string().lines().next().unwrap_or_default().trim_start_matches("error: ").to_string(),
    }
}

/// `--project <PROJECT>` を `--project` に、`<NAME>` を `name` にする。
fn label(argument: &str) -> String {
    let word = argument.split(' ').next().unwrap_or_default();
    if word.starts_with('-') { word.to_string() } else { word.trim_matches(['<', '>', '[', ']', '.']).to_lowercase() }
}
