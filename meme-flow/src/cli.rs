//! コマンドと引数。

use std::path::PathBuf;

use clap::{Parser, Subcommand};

use crate::error::Result;
use crate::{doctor, project, runner};

#[derive(Parser)]
#[command(name = "mflw", version, about = "Run AI work in short sessions and keep long output out of them")]
pub struct Cli {
    /// Print JSON instead of text
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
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
    /// Check the config, the tools mflw calls and the size of its records
    Doctor,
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
    match cli.command {
        Command::Run { name, project, args } => return runner::run(name.as_deref(), project.as_deref(), &args, json),
        Command::Doctor => return doctor::run(json),
        Command::Project(ProjectCommand::Add { path, name, gtd_project }) => project::add(&path, name, gtd_project, json)?,
        Command::Project(ProjectCommand::List) => project::list(json)?,
        Command::Project(ProjectCommand::Show { name }) => project::show(&name, json)?,
    }
    Ok(0)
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
    }
}
