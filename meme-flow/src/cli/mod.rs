//! コマンドの入口。引数・出力・終了値の形は、現行の meme-workflow に合わせる。違いは contract/differences.json に書く。

mod args;
mod caller;
mod screen;
mod view;

use std::ffi::OsString;
use std::fs;
use std::io::{Read, Write, stderr, stdin, stdout};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use clap::Parser;
use clap::error::ErrorKind;
use serde_json::{Value, json};

pub use args::command;
use args::{Agent, Cli, Command, Events, EventsAction, Handoff, Manager, Master, Parent, Project, Session, Skills, USAGE};

use crate::config::{self, Auth, Config, Paths};
use crate::manager::{self, Status};
use crate::store::{Agent as Found, Send, Store};
use crate::model;
use crate::types::*;

/// 新しい親ができること。作業場所は Project のフォルダに限られる(tools::check)。
pub const PARENT_PERMISSIONS: [&str; 2] = ["read", "write"];
const POLL: Duration = Duration::from_millis(100);

/// コマンドの結果。
enum Out {
    Data(Value),
    /// --json が無いときは、この文をそのまま出す
    Text(String, Value),
    /// 画面や管理プロセスの本体。終わっても何も出さない
    Silent,
}

/// コマンドを1つ動かし、終了値を返す。
pub fn main(args: impl Iterator<Item = OsString>) -> i32 {
    let mut given = vec![];
    for arg in args {
        match arg.into_string() {
            Ok(arg) => given.push(arg),
            Err(_) => return finish(Err(Error::invalid("Arguments must be UTF-8")), false),
        }
    }
    let as_json = given.iter().any(|a| a == "--json");
    let args: Vec<String> = given.into_iter().filter(|a| a != "--json").collect();
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    if matches!(words[..], ["--help" | "-h"] | ["project", "--help" | "-h"]) {
        print(&mut stderr(), USAGE);
        return 2;
    }
    if words.is_empty() && !as_json {
        return finish(Paths::from_env().and_then(|p| screen::open(&p)).map(|()| Out::Silent), false);
    }
    let parsed = match Cli::try_parse_from(std::iter::once("meme-flow").chain(words.iter().copied())) {
        Ok(parsed) => parsed,
        Err(e) if e.kind() == ErrorKind::DisplayHelp => {
            print(&mut stdout(), &e.to_string());
            return 0;
        }
        Err(e) => {
            // 現行が独自に読んでいたコマンドは、合わなければ使い方だけを出す
            let plain = matches!(words[..], ["project", "add" | "assign" | "clear", ..] | ["list" | "ui" | "placeholder", ..]);
            let unknown = e.kind() == ErrorKind::InvalidSubcommand && command().find_subcommand(words[0]).is_none();
            if !as_json && (plain || unknown) {
                print(&mut stderr(), USAGE);
                return 2;
            }
            return finish(Err(Error::invalid(args::explain(&e, &args))), as_json);
        }
    };
    finish(Paths::from_env().and_then(|paths| run(&paths, parsed.command)), as_json)
}

/// 読む側が先に閉じても、失敗にしない。
fn print(to: &mut impl Write, text: &str) {
    let _ = to.write_all(text.as_bytes()).and_then(|()| to.flush());
}

fn finish(result: Result<Out>, as_json: bool) -> i32 {
    let code = result.as_ref().err().map_or(0, Error::exit_code);
    match result {
        Ok(Out::Silent) => {}
        Err(e) if !as_json => print(&mut stderr(), &format!("meme-flow: {e}\n")),
        Ok(Out::Text(text, _)) if !as_json => print(&mut stdout(), &text),
        Ok(Out::Data(data)) if !as_json => print(&mut stdout(), &format!("{data:#}\n")),
        result => {
            let data = result.map(|out| match out {
                Out::Data(data) | Out::Text(_, data) => data,
                Out::Silent => Value::Null,
            });
            print(&mut stdout(), &(view::one_line(&envelope(&data)) + "\n"));
        }
    }
    code
}

fn run(paths: &Paths, command: Command) -> Result<Out> {
    match command {
        Command::List => list(paths),
        Command::Project(action) => project(paths, action),
        Command::Manager(action) => manage(paths, action),
        Command::Master(Master::Open) => Err(not_yet("master open")),
        Command::Parent(Parent::Open { project, new, model }) => open_parent(paths, &project, new, model.as_deref()),
        Command::Agent(action) => agent(paths, action),
        Command::Events(action) => events(paths, &action),
        Command::Session(action) => session(paths, action),
        // 担当の実行が src/cli/worker.rs に入ったら、引数をそのまま渡す
        Command::Worker(rest) | Command::Report(rest) | Command::Ask(rest) => {
            drop(rest);
            Err(not_yet("Delegated work"))
        }
        Command::Skills(Skills::List) => Ok(Out::Data(json!({"skills": {"operations": "meme-flow"}, "references": []}))),
        Command::Skills(Skills::Get { .. }) => {
            let text = include_str!("../../skills/operations.md");
            Ok(Out::Text(text.into(), text.into()))
        }
        Command::Doctor => doctor(paths),
        Command::Reload => screen::reload(paths).map(|()| Out::Silent),
        Command::Ui => screen::ui(paths).map(|()| Out::Silent),
        Command::Placeholder => screen::placeholder(paths).map(|()| Out::Silent),
    }
}

/// まだ無い操作。行ったようには見せない。
fn not_yet(what: &str) -> Error {
    Error::new("unsupported", format!("{what} is not supported in this build yet. Nothing was changed"))
}

/// 管理プロセスの状態。まだ一度も動いていなければ、ロックのファイルも作らない。
fn status(paths: &Paths, store: &Store) -> Result<Status> {
    if paths.lock().try_exists()? { manager::status(paths, store) } else { Ok(Status { state: "stopped", pid: None, started_at: None }) }
}

fn read(paths: &Paths) -> Result<(Store, Status)> {
    let store = Store::open_to_read(paths)?;
    let status = status(paths, &store)?;
    Ok((store, status))
}

/// 本文を、引数か UTF-8 のファイル(- は標準入力)から読む。
fn read_body(file: Option<&str>, text: Option<String>) -> Result<String> {
    let bad = |_| Error::invalid("Could not read UTF-8 input");
    let text = match (text, file) {
        (Some(text), _) => text,
        (None, Some("-")) => {
            let mut raw = vec![];
            stdin().read_to_end(&mut raw).map_err(bad)?;
            String::from_utf8(raw).map_err(|_| Error::invalid("Could not read UTF-8 input"))?
        }
        (None, file) => fs::read_to_string(config::expand(file.unwrap_or_default())).map_err(bad)?,
    };
    if text.trim().is_empty() { Err(Error::invalid("Empty input")) } else { Ok(text) }
}

fn warn(config: &Config) {
    for warning in &config.warnings {
        print(&mut stderr(), &format!("meme-flow: {warning}\n"));
    }
}

// ---------- Project ----------

/// 一覧に出す Project の名前。assign で変えたものを優先する。無くなった Project なら、どこにも入れない。
fn shown<'a>(config: &'a Config, shown: &std::collections::BTreeMap<String, String>, agent: &Found) -> Option<&'a str> {
    let by_name = |name: &str| config.projects.iter().find(|p| p.name == name).map(|p| p.name.as_str());
    shown.get(&agent.id).and_then(|n| by_name(n)).or_else(|| by_name(&agent.project))
}

fn list(paths: &Paths) -> Result<Out> {
    let config = Config::load(paths);
    warn(&config);
    let (store, status) = read(paths)?;
    let (agents, moved) = (store.agents()?, store.shown_under()?);
    let (mut text, mut groups) = (String::new(), vec![]);
    for name in config.projects.iter().map(|p| Some(p.name.as_str())).chain([None]) {
        text += &format!(" {}\n", view::line(name.unwrap_or("(other)")));
        let mut inside = vec![];
        for top in agents.iter().filter(|a| a.owner_id.is_none() && shown(&config, &moved, a) == name) {
            for (agent, indent) in tree(&agents, top, 3) {
                let title = if agent.title.is_empty() { agent.id.chars().take(8).collect() } else { view::line(&agent.title) };
                text += &format!("{:indent$}{title}  {}  [{}]\n", "", agent.state, agent.id);
                inside.push(view::agent(agent, &status)?);
            }
        }
        groups.push(json!({"name": name, "agents": inside}));
    }
    Ok(Out::Text(text, json!({"projects": groups, "manager": status.state, "warnings": config.warnings})))
}

/// 担当を、任せた親の下に置く。
fn tree<'a>(agents: &'a [Found], top: &'a Found, indent: usize) -> Vec<(&'a Found, usize)> {
    let inside = agents.iter().filter(|a| a.owner_id.as_ref() == Some(&top.id)).flat_map(|a| tree(agents, a, indent + 2));
    std::iter::once((top, indent)).chain(inside).collect()
}

fn project_view(store: &Store, project: &config::Project) -> Result<Value> {
    let mut value = serde_json::to_value(project)?;
    value["id"] = json!(store.known_project(&project.root)?);
    Ok(value)
}

fn project(paths: &Paths, action: Project) -> Result<Out> {
    let found = |project: &config::Project, reason: &str| {
        let mut value = project_view(&Store::open_to_read(paths)?, project)?;
        value["reason"] = reason.into();
        Ok(Out::Data(value))
    };
    match action {
        Project::List => {
            let (config, store) = (Config::load(paths), Store::open_to_read(paths)?);
            let projects = config.projects.iter().map(|p| project_view(&store, p)).collect::<Result<Vec<_>>>()?;
            Ok(Out::Data(json!({"projects": projects, "warnings": config.warnings})))
        }
        Project::Show { name } => found(Config::load(paths).project(&name)?, "name"),
        Project::Current => found(here(&Config::load(paths))?, "cwd"),
        Project::Add { path, name } => {
            if name.as_deref().is_some_and(|n| n.trim().is_empty()) {
                return Err(Error::invalid("Empty project name"));
            }
            let added = config::add_project(paths, &path, name.as_deref())?;
            // 登録は済んでいる。ID は、ここで付けられなくても、最初に使うときに付く
            if let Err(e) = Store::open(paths).and_then(|mut store| store.project_id(&added)) {
                print(&mut stderr(), &format!("meme-flow: The project has no ID yet ({e})\n"));
            }
            let text = format!("Added project \"{}\" ({}) to {}\n", added.name, config::short_path(&added.root), paths.config_file().display());
            Ok(Out::Text(text, project_view(&Store::open_to_read(paths)?, &added)?))
        }
        Project::Assign { id, project, .. } => assign(paths, &id, project.as_deref()),
        Project::Clear { id } => assign(paths, &id, None),
    }
}

fn here(config: &Config) -> Result<&config::Project> {
    let cwd = std::env::current_dir()?;
    config.project_at(&cwd.canonicalize().unwrap_or(cwd)).ok_or_else(|| Error::not_found("No matching project. Choose one with project list"))
}

fn assign(paths: &Paths, id: &str, name: Option<&str>) -> Result<Out> {
    let config = Config::load(paths);
    warn(&config);
    if let Some(name) = name.filter(|n| config.project(n).is_err()) {
        return Err(Error::not_found(format!("unknown project \"{name}\" (not in {})", paths.config_file().display())));
    }
    // 無い ID なら、何も作らずに終える
    let agent = Store::open_to_read(paths)?.agent(id)?;
    if agent.owner_id.is_some() {
        return Err(Error::invalid("Delegated work is shown under its parent. Assign the parent instead"));
    }
    let needed = name.filter(|n| *n != agent.project);
    Store::open(paths)?.show_under(&caller::identify().principal, id, needed)?;
    let text = match (needed, name) {
        (Some(name), _) => format!("Session {id} is now shown under \"{name}\"\n"),
        (None, Some(name)) => format!("Session {id} is already under \"{name}\" by its directory; no override is needed\n"),
        (None, None) => format!("Removed the project override of session {id}\n"),
    };
    Ok(Out::Text(text, json!({"id": id, "project": agent.project, "shown_under": needed})))
}

// ---------- 管理プロセス ----------

static QUIT: AtomicBool = AtomicBool::new(false);

extern "C" fn quit(_: libc::c_int) {
    QUIT.store(true, Ordering::Relaxed);
}

fn manage(paths: &Paths, action: Manager) -> Result<Out> {
    let with = |status: Status, key: &str, changed: bool| -> Result<Out> {
        let mut value = serde_json::to_value(status)?;
        value[key] = changed.into();
        Ok(Out::Data(value))
    };
    match action {
        Manager::Status => Ok(Out::Data(serde_json::to_value(read(paths)?.1)?)),
        Manager::Start => {
            let (status, started) = manager::start(paths, &Store::open(paths)?)?;
            with(status, "started", started)
        }
        Manager::Stop => {
            let now = read(paths)?.1;
            if !now.running() {
                return with(now, "stopped", false);
            }
            let (status, stopped) = manager::stop(paths, &mut Store::open(paths)?)?;
            with(status, "stopped", stopped)
        }
        Manager::Run => {
            let handler = quit as extern "C" fn(libc::c_int) as libc::sighandler_t;
            // SAFETY: quit は、シグナルの中で使ってよい atomic への書き込みだけをする
            unsafe {
                libc::signal(libc::SIGTERM, handler);
                libc::signal(libc::SIGINT, handler);
            }
            manager::run(paths, Arc::new(model::connect), &QUIT)?;
            Ok(Out::Silent)
        }
    }
}

// ---------- エージェント ----------

fn open_parent(paths: &Paths, name: &str, new: bool, asked: Option<&str>) -> Result<Out> {
    let config = Config::load(paths);
    let project = config.project(name)?;
    let by = caller::identify().principal;
    let mut store = Store::open(paths)?;
    let last = if new { None } else { store.last_parent(project)? };
    let (agent, created) = match last {
        Some(last) => {
            if let Some(asked) = asked.filter(|m| *m != last.model) {
                return Err(Error::conflict(format!("The last parent uses the model \"{}\", not \"{asked}\". Use --new to open another", last.model)));
            }
            store.select(&last.id)?;
            (store.agent(&last.id)?, false)
        }
        None => {
            if !project.root.is_dir() {
                return Err(Error::unavailable(format!("Project root is missing: {}", project.root.display())));
            }
            let model = config.choose_model(project, asked)?;
            (store.create_parent(&by, project, &model, &project.root, &PARENT_PERMISSIONS)?, true)
        }
    };
    let status = status(paths, &store)?;
    let mut value = view::agent(&agent, &status)?;
    value["created"] = created.into();
    value["manager"] = status.state.into();
    Ok(Out::Data(value))
}

fn agent(paths: &Paths, action: Agent) -> Result<Out> {
    let by = || caller::identify().principal;
    // 無い ID を指定しても、記録の置き場は作らない
    let change = |id: &str| -> Result<Store> {
        Store::open_to_read(paths)?.agent(id)?;
        Store::open(paths)
    };
    match action {
        Agent::List => {
            let (store, status) = read(paths)?;
            let agents = store.agents()?.iter().map(|a| view::agent(a, &status)).collect::<Result<Vec<_>>>()?;
            Ok(Out::Data(json!({"agents": agents, "manager": status.state})))
        }
        Agent::Show { id } => {
            let (store, status) = read(paths)?;
            Ok(Out::Data(view::agent_detail(&store, &store.agent(&id)?, &status)?))
        }
        Agent::Stop { id } => {
            let mut store = change(&id)?;
            let agent = store.stop(&by(), &id)?;
            Ok(Out::Data(view::agent_detail(&store, &agent, &status(paths, &store)?)?))
        }
        Agent::Resume { id } => {
            let mut store = change(&id)?;
            let agent = store.resume(&by(), &id)?;
            Ok(Out::Data(view::agent_detail(&store, &agent, &status(paths, &store)?)?))
        }
        Agent::Send { to, request_id, corrects, body } => {
            let text = read_body(body.file.as_deref(), body.text)?;
            let mut store = change(&to)?;
            let sent = store.send(&by(), Channel::Cli, &Send { to, key: request_id, text, corrects, tasks: vec![] })?;
            Ok(Out::Data(view::sent(&store, &sent, &status(paths, &store)?)?))
        }
        Agent::Reply { in_reply_to, request_id, body } => {
            let text = read_body(body.file.as_deref(), body.text)?;
            Store::open_to_read(paths)?.event(&in_reply_to)?;
            let mut store = Store::open(paths)?;
            let sent = store.reply(&by(), Channel::Cli, &in_reply_to, &request_id, &text)?;
            Ok(Out::Data(view::sent(&store, &sent, &status(paths, &store)?)?))
        }
    }
}

fn events(paths: &Paths, args: &Events) -> Result<Out> {
    let reader = caller::identify().principal;
    let (action, id) = (args.action, args.agent.as_str());
    if let Some(EventsAction::Ack) = action {
        let Some(through) = args.through.filter(|n| *n >= 0 && args.after.is_none() && args.timeout.is_none()) else {
            return Err(Error::invalid("events ack requires --through N only"));
        };
        Store::open_to_read(paths)?.agent(id)?;
        return Ok(Out::Data(json!({"ack": Store::open(paths)?.ack(&reader, id, through)?})));
    }
    if args.through.is_some() || args.after.is_some_and(|n| n < 0) {
        return Err(Error::invalid("Use --after N to read or events ack --through N to acknowledge"));
    }
    let wait = match (action, args.timeout) {
        (None, None) => None,
        (None, Some(_)) => return Err(Error::invalid("--timeout is for events wait")),
        // 大きすぎる値は、時刻の計算があふれる
        (Some(_), Some(s)) if s.is_finite() && (0.0..=1e9).contains(&s) => Some(Duration::from_secs_f64(s)),
        (Some(_), Some(_)) => return Err(Error::invalid("Expected finite non-negative timeout")),
        (Some(_), None) => return Err(Error::invalid("events wait requires --timeout SECONDS")),
    };
    let began = Instant::now();
    loop {
        // 毎回開き直す。待っている間に、記録が初めて作られることがある
        let (store, status) = read(paths)?;
        let ack = store.cursor(&reader, id)?;
        let found = store.events(id, args.after.unwrap_or(ack))?;
        let left = wait.map(|w| w.saturating_sub(began.elapsed()));
        if let Some(left) = left.filter(|l| found.is_empty() && !l.is_zero()) {
            std::thread::sleep(left.min(POLL));
            continue;
        }
        let events = found.iter().map(|e| view::event(&store, e, &status)).collect::<Result<Vec<_>>>()?;
        let mut value = json!({"ack": ack, "events": events, "manager": status.state});
        if wait.is_some() {
            value["timed_out"] = events.is_empty().into();
        }
        return Ok(Out::Data(value));
    }
}

fn session(paths: &Paths, action: Session) -> Result<Out> {
    match action {
        Session::List { project } => {
            let config = Config::load(paths);
            config.project(&project)?;
            let (store, status) = read(paths)?;
            let (agents, moved) = (store.agents()?, store.shown_under()?);
            let tops = agents.iter().filter(|a| a.owner_id.is_none() && shown(&config, &moved, a) == Some(&project));
            let sessions = tops.flat_map(|top| tree(&agents, top, 0)).map(|(a, _)| view::agent(a, &status)).collect::<Result<Vec<_>>>()?;
            Ok(Out::Data(json!({"sessions": sessions})))
        }
        Session::Show { id } => {
            let (store, status) = read(paths)?;
            let agent = store.agent(&id).map_err(|e| if e.code == "not_found" { Error::not_found("Unknown session") } else { e })?;
            Ok(Out::Data(view::agent_detail(&store, &agent, &status)?))
        }
        Session::Handoff(args) => handoff(paths, args),
    }
}

/// 引数だけを確かめる。引き継ぐ操作が記録の側に入るまでは、何も始めない。
fn handoff(paths: &Paths, args: Handoff) -> Result<Out> {
    if args.request_id.trim().is_empty() || args.title.trim().is_empty() {
        return Err(Error::invalid("Provide a title and a request ID"));
    }
    read_body(args.prompt.prompt_file.as_deref(), args.prompt.prompt)?;
    let config = Config::load(paths);
    let project = match &args.project {
        Some(name) => config.project(name)?,
        None => here(&config)?,
    };
    if let Some(cwd) = args.cwd.as_deref().map(config::normalize)
        && !cwd.is_dir()
    {
        return Err(Error::invalid(format!("Directory not found: {}", cwd.display())));
    }
    if let Some(model) = &args.model {
        config.choose_model(project, Some(model))?;
    }
    Err(not_yet("session handoff"))
}

// ---------- 確認 ----------

fn doctor(paths: &Paths) -> Result<Out> {
    let config = Config::load(paths);
    let (store, status) = read(paths)?;
    let caller = caller::identify();
    let models: serde_json::Map<String, Value> = config
        .models
        .iter()
        .map(|(name, m)| {
            // 値は読まない。コマンドは引数に秘密を含みうるので、名前だけを出す
            let auth = match &m.auth {
                Auth::Env(name) => format!("environment variable {name}"),
                Auth::Command(argv) => format!("output of {}", argv.first().map(String::as_str).unwrap_or("(empty)")),
            };
            (name.clone(), json!({"kind": m.kind, "model": m.model, "auth": auth}))
        })
        .collect();
    let agents = store.agents()?;
    let stuck: Vec<Value> = agents
        .iter()
        .filter(|a| matches!(a.state, AgentState::Unknown | AgentState::Failed))
        .map(|a| json!({"id": a.id, "state": a.state, "failure": a.failure}))
        .collect();
    Ok(Out::Data(json!({
        "state_dir": paths.state, "config_file": paths.config_file(), "log": paths.log(), "manager": status,
        "caller": {"origin": caller.principal.origin(), "reason": caller.reason},
        "default_model": config.default_model, "models": models, "warnings": config.warnings,
        "tmux": {"path": which("tmux")},
        "providers": {"claude": {"path": which("claude")}, "codex": {"path": which("codex")}},
        "agents": stuck, "unknown": store.unknown_calls()?,
    })))
}

/// PATH の中の場所。見つけるだけで、動かさない。
fn which(name: &str) -> Option<String> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|dir| dir.join(name)).find(|p| executable(p)).map(|p| p.display().to_string())
}

fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}
