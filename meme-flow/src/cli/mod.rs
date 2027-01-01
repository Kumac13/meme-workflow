//! コマンドの入口。引数・出力・終了値の形は、現行の meme-workflow に合わせる。違いは contract/differences.json に書く。

mod args;
mod caller;
mod control;
mod install;
mod screen;
mod skills;
mod view;
mod worker;

use std::ffi::OsString;
use std::fs;
use std::io::{Read, Write, stderr, stdin, stdout};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use clap::Parser;
use clap::error::ErrorKind;
use serde_json::{Value, json};

pub use args::command;
use args::{Agent, Cli, Command, Events, EventsAction, Manager, Master, Parent, Project, Runner, Session, Skills, USAGE, WriteRecovery};
pub(crate) use caller::{MARKS, tool};
pub(crate) use view::{Look, Sessions};
#[cfg(test)]
pub(crate) use worker::Command as WorkerCommand;

use crate::config::{self, Config, Paths};
use crate::external::command::{available, launch, which};
use crate::external::{self, Open, Opened, Provider, Which};
use crate::manager::{self, Status};
use crate::model;
use crate::store::external::Act;
use crate::store::{Agent as Found, Claim, NATIVE, NewMaster, Send, Sent, Store, WriteConfirmation};
use crate::types::*;

/// 製品を指定しないときに、親を開く製品。現行と同じ。Master は new_master で決める。
pub(crate) const DEFAULT: Provider = Provider::Claude;
/// 管理プロセスが動かす親(native)ができること。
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
    write_result(result, as_json, &mut stdout(), &mut stderr())
}

fn write_result(result: Result<Out>, as_json: bool, out: &mut impl Write, err: &mut impl Write) -> i32 {
    let code = result.as_ref().err().map_or(0, Error::exit_code);
    match result {
        Ok(Out::Silent) => {}
        Err(e) if !as_json => print(err, &format!("meme-flow: {e}\n")),
        Ok(Out::Text(text, _)) if !as_json => print(out, &text),
        Ok(Out::Data(data)) if !as_json => print(out, &format!("{data:#}\n")),
        result => {
            let data = result.map(|out| match out {
                Out::Data(data) | Out::Text(_, data) => data,
                Out::Silent => Value::Null,
            });
            print(out, &(view::one_line(&envelope(&data)) + "\n"));
        }
    }
    code
}

fn run(paths: &Paths, command: Command) -> Result<Out> {
    match command {
        Command::List => list(paths),
        Command::Project(action) => project(paths, action),
        Command::Manager(action) => manage(paths, action),
        Command::Master(Master::Open { .. }) if caller::delegated() => Err(Error::forbidden("Workers cannot open the Master")),
        Command::Master(Master::Open { provider }) => {
            let by = caller::writer(paths)?.principal;
            let mut store = Store::open(paths)?;
            let (agent, created, opened) = open_master(paths, &mut store, &by, provider)?;
            shown_open(paths, &store, &agent, created, opened.as_ref())
        }
        Command::Parent(Parent::Open { project, new, provider, model }) => open_parent(paths, &project, provider, new, model.as_deref()),
        Command::Agent(action) => agent(paths, action),
        Command::Events(action) => events(paths, &action),
        Command::Session(action) => session(paths, action),
        Command::Worker(worker::Command::Supervise { dispatch_id }) => crate::worker::run::main(paths, &dispatch_id).map(|()| Out::Silent),
        Command::Worker(action) => {
            // 古い起動と、交代した後の親には、担当を動かさせない
            let caller = if action.writes() { caller::writer(paths)? } else { caller::identify(paths) };
            worker::handle(paths, caller, action).map(Out::Data)
        }
        Command::Report(said) => worker::handle_say(paths, false, &said).map(Out::Data),
        Command::Ask(said) => worker::handle_say(paths, true, &said).map(Out::Data),
        Command::Skills(Skills::List) => Ok(Out::Data(skills::list())),
        Command::Skills(Skills::Get { name, full, reference, current_project }) => {
            let text = skills::get(paths, &name, full, reference.as_deref(), current_project)?;
            Ok(Out::Text(text.clone(), text.into()))
        }
        Command::Skills(Skills::Install { agent, dry_run, remove }) => {
            let agents = Provider::parse(&agent).map_or(vec![Provider::Claude, Provider::Codex], |one| vec![one]);
            Ok(Out::Data(install::install(&agents, remove, dry_run)?))
        }
        Command::Doctor => doctor(paths),
        Command::WriteRecovery(action) => write_recovery(paths, action),
        Command::Reload => screen::reload(paths).map(|()| Out::Silent),
        Command::Ui => screen::ui(paths).map(|()| Out::Silent),
        Command::Placeholder => screen::placeholder(paths).map(|()| Out::Silent),
    }
}

fn write_recovery(paths: &Paths, action: WriteRecovery) -> Result<Out> {
    let by = caller::writer(paths)?.principal;
    if by != Principal::Human {
        return Err(Error::forbidden("Only the user can reconcile an unknown write from a terminal"));
    }
    let result = match action {
        WriteRecovery::Show { seq } => Store::open_to_read(paths)?.show_unknown_write(&by, seq)?,
        WriteRecovery::Record { seq, run_id, target, version, outcome, evidence } => {
            let fact = WriteConfirmation { run_id: &run_id, target: &target, current_version: &version, outcome, evidence: &evidence };
            Store::open(paths)?.record_write_confirmation(&by, seq, fact)?
        }
    };
    Ok(Out::Data(result))
}

/// 管理プロセスの状態。まだ一度も動いていなければ、ロックのファイルも作らない。
fn status(paths: &Paths, store: &Store) -> Result<Status> {
    if paths.lock().try_exists()? { manager::status(paths, store) } else { Ok(Status { state: "stopped", pid: None, started_at: None }) }
}

fn look(paths: &Paths, store: &Store) -> Result<Look> {
    seen(paths, store, external::observe(store)?)
}

/// 送ったものが、いつ読まれるか。すぐ読まれるなら空。
pub(crate) fn sent_note(paths: &Paths, store: &Store, sent: &Sent) -> Result<String> {
    let value = view::sent(store, sent, &look(paths, store)?)?;
    Ok(value["note"].as_str().unwrap_or_default().to_string())
}

fn seen(paths: &Paths, store: &Store, sessions: Sessions) -> Result<Look> {
    let states = store.agents()?.iter().map(|a| Ok((a.id.clone(), store.shown_state(a)?))).collect::<Result<_>>()?;
    Ok(Look { manager: status(paths, store)?, sessions, states })
}

fn read(paths: &Paths) -> Result<(Store, Look)> {
    let store = Store::open_to_read(paths)?;
    let look = look(paths, &store)?;
    Ok((store, look))
}

fn show_detail(paths: &Paths, id: &str, unknown: &str) -> Result<Out> {
    let (store, look) = read(paths)?;
    let agent = store.agent(id).map_err(|e| if e.code == "not_found" { Error::not_found(unknown) } else { e })?;
    caller::identify(paths).check_conversation()?;
    Ok(Out::Data(view::agent_detail(&store, &agent, &look)?))
}

/// 記録を変えた後の姿。製品で動く親の状態も、記録に写す。
fn settled(paths: &Paths, store: &mut Store) -> Result<Look> {
    let sessions = external::sync(store)?;
    seen(paths, store, sessions)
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
    let (store, look) = read(paths)?;
    let (agents, moved) = (store.agents()?, store.shown_under()?);
    let (mut text, mut groups) = (String::new(), vec![]);
    for name in config.projects.iter().map(|p| Some(p.name.as_str())).chain([None]) {
        text += &format!(" {}\n", view::line(name.unwrap_or("(other)")));
        let mut inside = vec![];
        for top in agents.iter().filter(|a| a.owner_id.is_none() && shown(&config, &moved, a) == name) {
            for (agent, indent) in tree(&agents, top, 3) {
                let title = if agent.title.is_empty() { agent.id.chars().take(8).collect() } else { view::line(&agent.title) };
                text += &format!("{:indent$}{title}  {}  [{}]\n", "", look.state(agent), agent.id);
                inside.push(view::agent(agent, &look)?);
            }
        }
        groups.push(json!({"name": name, "agents": inside}));
    }
    Ok(Out::Text(text, json!({"projects": groups, "manager": look.manager.state, "warnings": config.warnings})))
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
        Project::Current => {
            let config = Config::load(paths);
            let Principal::Agent { id } = caller::identify(paths).principal else { return found(here(&config)?, "cwd") };
            let store = Store::open_to_read(paths)?;
            let mut value = project_view(&store, config.project(&store.agent(&id)?.project)?)?;
            value["reason"] = "parent".into();
            value["parent_id"] = id.into();
            Ok(Out::Data(value))
        }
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
    config.project_at(&cwd.canonicalize().unwrap_or(cwd)).ok_or_else(no_project)
}

fn no_project() -> Error {
    Error::not_found("No matching project. Choose one with project list")
}

fn assign(paths: &Paths, id: &str, name: Option<&str>) -> Result<Out> {
    let config = Config::load(paths);
    warn(&config);
    let (agent, needed) = show_under(paths, &config, || Ok(caller::writer(paths)?.principal), id, name)?;
    let text = match (needed, name) {
        (Some(name), _) => format!("Session {id} is now shown under \"{name}\"\n"),
        (None, Some(name)) => format!("Session {id} is already under \"{name}\" by its directory; no override is needed\n"),
        (None, None) => format!("Removed the project override of session {id}\n"),
    };
    Ok(Out::Text(text, json!({"id": id, "project": agent.project, "shown_under": needed})))
}

/// 一覧で name の下に出す。元の所属と同じなら、上書きは要らない。返すのは、そのエージェントと、書いた名前。
pub(crate) fn show_under<'a>(paths: &Paths, config: &Config, by: impl FnOnce() -> Result<Principal>, id: &str, name: Option<&'a str>) -> Result<(Found, Option<&'a str>)> {
    if let Some(name) = name.filter(|n| config.project(n).is_err()) {
        return Err(Error::not_found(format!("unknown project \"{name}\" (not in {})", paths.config_file().display())));
    }
    // 無い ID なら、何も作らずに終える
    let agent = Store::open_to_read(paths)?.agent(id)?;
    if agent.owner_id.is_some() {
        return Err(Error::invalid("Delegated work is shown under its parent. Assign the parent instead"));
    }
    let needed = name.filter(|n| *n != agent.project);
    Store::open(paths)?.show_under(&by()?, id, needed)?;
    Ok((agent, needed))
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
        Manager::Status => Ok(Out::Data(serde_json::to_value(status(paths, &Store::open_to_read(paths)?)?)?)),
        Manager::Start => {
            let (status, started) = manager::start(paths, &Store::open(paths)?)?;
            with(status, "started", started)
        }
        Manager::Stop => {
            let now = status(paths, &Store::open_to_read(paths)?)?;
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

fn open_parent(paths: &Paths, name: &str, runner: Option<Runner>, new: bool, asked: Option<&str>) -> Result<Out> {
    if caller::delegated() {
        return Err(Error::forbidden("Workers cannot open a parent"));
    }
    let config = Config::load(paths);
    let project = config.project(name)?;
    let by = caller::writer(paths)?.principal;
    let mut store = Store::open(paths)?;
    let Some(provider) = runner.map_or(Some(DEFAULT), Runner::provider) else {
        let (agent, created) = open_native(&config, &mut store, &by, project, new, asked)?;
        return shown_open(paths, &store, &agent, created, None);
    };
    let ask = Open { project, provider, which: if new { Which::New } else { Which::Last }, model: asked, cwd: None };
    let opened = open_session(paths, &mut store, &by, &ask)?;
    shown_open(paths, &store, &opened.agent, opened.created, Some(&opened))
}

/// 管理プロセスが動かす親(native)を開く。記録の上で開くだけで、モデルは動かさない。動くのは、依頼が届いたとき。
fn open_native(config: &Config, store: &mut Store, by: &Principal, project: &config::Project, new: bool, asked: Option<&str>) -> Result<(Found, bool)> {
    if matches!(by, Principal::Agent { .. }) {
        return Err(Error::forbidden("Agents cannot open a parent"));
    }
    let last = if new { None } else { store.last_parent_on(&project.root, NATIVE)? };
    if let Some(last) = last {
        if let Some(asked) = asked.filter(|m| *m != last.model) {
            return Err(Error::conflict(format!("The last parent uses the model \"{}\", not \"{asked}\". Use --new to open another", last.model)));
        }
        store.select(&last.id)?;
        return Ok((store.agent(&last.id)?, false));
    }
    if !project.root.is_dir() {
        return Err(Error::unavailable(format!("Project root is missing: {}", project.root.display())));
    }
    let model = config.choose_model(project, asked)?;
    Ok((store.create_parent(by, project, &model, &project.root, &PARENT_PERMISSIONS)?, true))
}

/// 開いた親か Master を、出力の形にする。製品で動くものには、起動したか(launched)も出す。
fn shown_open(paths: &Paths, store: &Store, agent: &Found, created: bool, opened: Option<&Opened>) -> Result<Out> {
    let look = look(paths, store)?;
    let mut value = view::agent(agent, &look)?;
    value["created"] = created.into();
    if let Some(opened) = opened {
        value["launched"] = opened.launched.into();
    }
    value["manager"] = look.manager.state.into();
    Ok(Out::Data(value))
}

/// 何も指定しないときの Master。models に使えるモデルがあれば native で、無ければ既定の製品で動かす。
pub(crate) fn new_master(config: &Config, project: &config::Project) -> NewMaster {
    match config.choose_model(project, None) {
        Ok(model) => NewMaster { project: project.clone(), provider: None, model },
        Err(_) => NewMaster { project: project.clone(), provider: Some(DEFAULT), model: String::new() },
    }
}

/// Master を開く。いまの Master があれば、それを続ける。runner を省けば、いまの Master のものか、new_master のもの。返すのは、Master と、作ったかと、製品なら開いた会話。
/// Master はどの Project の仕事もしない。Project は、置き場所とモデルの既定を決めるためだけに使う。
pub(crate) fn open_master(paths: &Paths, store: &mut Store, by: &Principal, runner: Option<Runner>) -> Result<(Found, bool, Option<Opened>)> {
    let (config, found) = (Config::load(paths), store.master()?);
    let project = match &found {
        Some(master) => config.project(&master.project)?,
        None => here(&config).ok().or(config.projects.first()).ok_or_else(|| Error::unavailable("No project is registered. Add one with project add"))?,
    };
    let still = |state: AgentState| matches!(state, AgentState::Stopped | AgentState::Failed);
    let on = |provider, model: &str| NewMaster { project: project.clone(), provider, model: model.into() };
    let new = match (runner.map(Runner::provider), &found) {
        (Some(None), _) => on(None, &config.choose_model(project, None)?),
        (Some(provider), _) => on(provider, ""),
        (None, Some(master)) if product(master).is_some() => on(product(master), ""),
        (None, Some(master)) if !still(master.state) => on(None, &master.model),
        (None, _) => new_master(&config, project),
    };
    if let Some(provider) = new.provider {
        available(provider)?;
    }
    let master = store.open_master(by, &new)?;
    let created = found.is_none();
    let Some(provider) = new.provider else {
        let master = if still(master.state) { store.resume(by, &master.id)? } else { master };
        return Ok((master, created, None));
    };
    let opened = open_session(paths, store, by, &Open { project, provider, which: Which::Agent(&master.id), model: None, cwd: None })?;
    Ok((opened.agent.clone(), created, Some(opened)))
}

/// 製品の CLI で動く親か Master なら、その製品。担当の runner も製品の名前になりうる。
pub(crate) fn product(agent: &Found) -> Option<Provider> {
    Provider::parse(&agent.runner).filter(|_| agent.role != Role::Sub)
}

/// 製品の CLI で開く。起動してすぐ終わったものは、開けたことにしない。
pub(crate) fn open_session(paths: &Paths, store: &mut Store, by: &Principal, ask: &Open) -> Result<Opened> {
    let opened = external::open(paths, store, by, ask, &|start| launch(paths, ask.project, start))?;
    if opened.seen.status.open() || opened.seen.status == external::Status::Unknown {
        return Ok(opened);
    }
    let exit = opened.seen.exit.map(|n| format!(" with status {n}")).unwrap_or_default();
    let output = opened.seen.place.map(|p| format!(". Its output is in tmux pane {} ({})", p.pane, p.socket)).unwrap_or_default();
    Err(Error::unavailable(format!("{} ended{exit} right after it started{output}. The parent is {}", ask.provider.as_str(), opened.agent.id)))
}

/// 止める。製品の CLI で動く親なら、その画面を閉じる。
pub(crate) fn stop(store: &mut Store, by: &Principal, id: &str) -> Result<()> {
    match store.external(id)? {
        Some(_) => external::stop(store, by, id),
        None => store.stop(by, id).map(drop),
    }
}

/// 終わったものか、止めたものを続ける。製品の CLI で動く親なら、同じ会話で開き直す。
pub(crate) fn resume(paths: &Paths, store: &mut Store, by: &Principal, id: &str) -> Result<Option<Opened>> {
    let found = store.agent(id)?;
    if found.role == Role::Sub {
        store.resume(by, id)?; // 届いているもので続けるのは、管理プロセスが行う。native も同じ
        return Ok(None);
    }
    if let Some(next) = &found.transferred_to {
        return Err(Error::conflict(format!("This agent was transferred to {next}")));
    }
    let native = product(&found).is_none();
    let opened = if found.role == Role::Master && (!native || matches!(found.state, AgentState::Stopped | AgentState::Failed)) {
        open_master(paths, store, by, None)?.2
    } else if let Some(provider) = product(&found) {
        let config = Config::load(paths);
        let ask = Open { project: config.project(&found.project)?, provider, which: Which::Agent(id), model: None, cwd: None };
        Some(open_session(paths, store, by, &ask)?)
    } else {
        store.resume(by, id)?;
        None
    };
    let Some(opened) = opened else { return Ok(None) };
    if !opened.launched {
        return Err(Error::conflict(format!("The {} session is {}. Only one that has ended can be resumed", opened.agent.runner, opened.seen.status.as_str())));
    }
    Ok(Some(opened))
}

fn agent(paths: &Paths, action: Agent) -> Result<Out> {
    let by = || caller::writer(paths).map(|c| c.principal);
    // 製品の中の親の操作。記録は、いまの起動のものとして残る
    let act = |store: &mut Store, claim: &Claim, key: &str, act: &Act| -> Result<Out> {
        let (sent, result) = store.act_external(claim, key, act)?;
        let look = settled(paths, store)?;
        let mut value = view::sent(store, &sent, &look)?;
        value["result"] = result.into();
        Ok(Out::Data(value))
    };
    // 無い ID を指定しても、記録の置き場は作らない
    let change = |id: &str| -> Result<Store> {
        Store::open_to_read(paths)?.agent(id)?;
        Store::open(paths)
    };
    match action {
        Agent::List => {
            let (store, look) = read(paths)?;
            let agents = store.agents()?.iter().map(|a| view::agent(a, &look)).collect::<Result<Vec<_>>>()?;
            Ok(Out::Data(json!({"agents": agents, "manager": look.manager.state})))
        }
        Agent::Show { id } => show_detail(paths, &id, "Unknown agent"),
        Agent::Stop { id } => {
            let mut store = change(&id)?;
            stop(&mut store, &by()?, &id)?;
            Ok(Out::Data(view::agent_detail(&store, &store.agent(&id)?, &look(paths, &store)?)?))
        }
        Agent::Resume { id } => {
            let mut store = change(&id)?;
            resume(paths, &mut store, &by()?, &id)?;
            Ok(Out::Data(view::agent_detail(&store, &store.agent(&id)?, &look(paths, &store)?)?))
        }
        Agent::Send { to, request_id, corrects, for_request, body } => {
            let text = read_body(body.file.as_deref(), body.text)?;
            let mut store = change(&to)?;
            let caller = caller::writer(paths)?;
            if let Some(claim) = &caller.claim {
                return act(&mut store, claim, &request_id, &Act::Send { to: &to, for_request: for_request.as_deref(), corrects: corrects.as_deref(), text: &text });
            }
            if for_request.is_some() {
                return Err(Error::forbidden("Only a parent can send for its own request"));
            }
            let sent = store.send(&caller.principal,Channel::Cli, &Send { to, key: request_id, text, corrects, tasks: vec![] })?;
            let look = settled(paths, &mut store)?;
            Ok(Out::Data(view::sent(&store, &sent, &look)?))
        }
        Agent::Reply { in_reply_to, request_id, failed, body } => {
            let text = read_body(body.file.as_deref(), body.text)?;
            Store::open_to_read(paths)?.event(&in_reply_to)?;
            let mut store = Store::open(paths)?;
            let caller = caller::writer(paths)?;
            if let Some(claim) = &caller.claim {
                return act(&mut store, claim, &request_id, &Act::Reply { to_event: &in_reply_to, done: !failed, text: &text });
            }
            if failed {
                return Err(Error::forbidden("Only a parent can answer that it could not do its own request"));
            }
            let sent = store.reply(&caller.principal, Channel::Cli, &in_reply_to, &request_id, &text)?;
            let look = settled(paths, &mut store)?;
            Ok(Out::Data(view::sent(&store, &sent, &look)?))
        }
        Agent::Cancel { request, request_id, body } => {
            let caller = caller::writer(paths)?;
            let Some(claim) = &caller.claim else { return control::cancel(paths, &caller.principal, &request, &request_id, body) };
            let text = read_body(body.file.as_deref(), body.text)?;
            act(&mut Store::open(paths)?, claim, &request_id, &Act::Cancel { request: &request, text: &text })
        }
        Agent::Withdraw { question, request_id } => {
            let caller = caller::writer(paths)?;
            let Some(claim) = &caller.claim else { return Err(Error::forbidden("Only the parent that asked a question can withdraw it")) };
            act(&mut Store::open(paths)?, claim, &request_id, &Act::Withdraw { question: &question })
        }
        Agent::Approve { in_reply_to, request_id, refuse } => control::approve(paths, &by()?, &in_reply_to, &request_id, !refuse),
    }
}

fn events(paths: &Paths, args: &Events) -> Result<Out> {
    let (action, id) = (args.action, args.agent.as_str());
    if let Some(EventsAction::Ack) = action {
        let Some(through) = args.through.filter(|n| *n >= 0 && args.after.is_none() && args.timeout.is_none()) else {
            return Err(Error::invalid("events ack requires --through N only"));
        };
        Store::open_to_read(paths)?.agent(id)?;
        let caller = caller::writer(paths)?;
        let mut store = Store::open(paths)?;
        let own = caller.claim.as_ref().filter(|c| c.agent.id == id);
        if let Some(claim) = own {
            store.external_read(claim, through)?;
        }
        let ack = store.ack(&caller.principal, id, through)?;
        if own.is_some() {
            external::sync(&mut store)?;
        }
        return Ok(Out::Data(json!({"ack": ack})));
    }
    let mut caller = caller::identify(paths);
    caller.check_conversation()?;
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
        // 製品の中の親が、自分に届いたものを読む。見せたことを残し、ack で受け取ったことにする
        let own = caller.claim.as_ref().filter(|c| c.agent.id == id);
        // 毎回開き直す。待っている間に、記録が初めて作られることがある
        let mut store = if own.is_some() { Store::open(paths)? } else { Store::open_to_read(paths)? };
        let ack = store.cursor(&caller.principal, id)?;
        let after = args.after.unwrap_or(ack);
        let found = match own {
            Some(claim) => store.external_show(claim, after)?,
            None => store.events(id, after)?,
        };
        let left = wait.map(|w| w.saturating_sub(began.elapsed()));
        if let Some(left) = left.filter(|l| found.is_empty() && !l.is_zero()) {
            std::thread::sleep(left.min(POLL));
            if caller.claim.is_some() {
                caller = caller::writer(paths)?; // 待っている間に、別の会話に切り替わりうる
            }
            continue;
        }
        let look = look(paths, &store)?;
        let events = found.iter().map(|e| view::event(&store, e, &look)).collect::<Result<Vec<_>>>()?;
        let agent = store.agent(id)?;
        let mut value = json!({
            "ack": ack, "events": events, "manager": look.manager.state, "transferred_to": agent.transferred_to,
            "requests": view::open_requests(&store, &agent, &look)?, "approvals": store.open_approvals(id)?,
        });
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
            let (store, look) = read(paths)?;
            let (agents, moved) = (store.agents()?, store.shown_under()?);
            let tops = agents.iter().filter(|a| a.owner_id.is_none() && shown(&config, &moved, a) == Some(&project));
            let sessions = tops.flat_map(|top| tree(&agents, top, 0)).map(|(a, _)| view::agent(a, &look)).collect::<Result<Vec<_>>>()?;
            Ok(Out::Data(json!({"sessions": sessions})))
        }
        Session::Show { id } => show_detail(paths, &id, "Unknown session"),
        Session::Handoff(_) if caller::delegated() => Err(Error::forbidden("Workers cannot hand work off to a new session")),
        Session::Handoff(args) => control::handoff(paths, caller::writer(paths)?.principal, args),
    }
}

// ---------- 確認 ----------

fn doctor(paths: &Paths) -> Result<Out> {
    let config = Config::load(paths);
    let (store, look) = read(paths)?;
    let caller = caller::identify(paths);
    let agents = store.agents()?;
    let stuck: Vec<Value> = agents
        .iter()
        .filter(|a| matches!(look.state(a), AgentState::Unknown | AgentState::Failed))
        .map(|a| json!({"id": a.id, "state": look.state(a), "failure": a.failure}))
        .collect();
    Ok(Out::Data(json!({
        "state_dir": paths.state, "config_file": paths.config_file(), "log": paths.log(), "manager": look.manager,
        "caller": {"origin": caller.principal.origin(), "reason": caller.reason},
        "default_model": config.default_model, "models": config.models, "warnings": config.warnings,
        "tmux": {"path": which("tmux")},
        "providers": {"claude": {"path": which("claude")}, "codex": {"path": which("codex")}},
        "agents": stuck, "unknown": store.unknown_calls()?,
    })))
}
