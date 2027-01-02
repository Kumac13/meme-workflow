//! server コマンド。開発サーバーなど、裏で動かしておくもの。登録は config.toml、動かす場所は tmux のペイン。
//!
//! 状態、終了コード、止まった時刻は tmux から読む。「動かしておくもの」かどうかは、tmux が終わっても要るので servers.json に置く。
//! 1つの server の操作は、server ごとの鍵(hold)で1つずつにする。終わるのを待つ間は、鍵のファイルに印を書き、一覧はそれを読む。
//! 待つプロセスが途中でいなくなれば鍵も外れるので、stopping のまま残らない。

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::num::NonZeroU16;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::config::{self, Config, Server};
use crate::error::{At, Result, failed, misuse};
use crate::git::{self, Place};
use crate::process::{self, Process};
use crate::state::{self, State};
use crate::tmux::{self, ServerPane, Stopped};
use crate::{autostart, clock};

/// 終わるのを待つ時間。過ぎても動いていれば、失敗にする。強制終了はしない
const LIMIT: Duration = Duration::from_secs(10);
const TICK: Duration = Duration::from_millis(100);
const STOPPING: &[u8] = b"stopping";

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Condition {
    Running,
    /// 終わるのを待っている
    Stopping,
    Stopped,
}

impl Condition {
    pub fn name(self) -> &'static str {
        match self {
            Condition::Running => "running",
            Condition::Stopping => "stopping",
            Condition::Stopped => "stopped",
        }
    }
}

/// 登録した server の、今の姿。
#[derive(Clone, Debug, PartialEq)]
pub struct Seen {
    pub project: String,
    /// PROJECT/NAME
    pub title: String,
    pub settings: Server,
    pub folder: PathBuf,
    pub condition: Condition,
    /// 自分から終わったときの終了コード。止めたものには付けない
    pub exit: Option<i32>,
    /// その状態になった時刻
    pub since: Option<i64>,
    /// 「動かしておくもの」か
    pub keep: bool,
    pub pane: Option<ServerPane>,
}

impl Seen {
    /// `:3000  running  1d02h`
    pub fn status(&self, now: i64) -> String {
        let port = self.settings.port.map(|port| format!(":{port}  ")).unwrap_or_default();
        let exit = self.exit.map(|code| format!(" (exit {code})")).unwrap_or_default();
        let since = self.since.map(|at| format!("  {}", clock::span(Duration::from_secs((now - at).max(0) as u64)))).unwrap_or_default();
        format!("{port}{}{exit}{since}", self.condition.name())
    }

    fn row(&self) -> String {
        format!("{}  {}", self.title, self.status(clock::now()))
    }

    fn json(&self) -> Value {
        json!({"server": self.title, "project": self.project, "command": self.settings.command, "cwd": self.folder, "port": self.settings.port,
            "state": self.condition.name(), "exit_code": self.exit, "since": self.since.map(clock::rfc3339), "keep_running": self.keep,
            "pane": self.pane.as_ref().map(|p| &p.id)})
    }
}

// ---------- 状態 ----------

/// 登録と、tmux のペインと、覚えていることを合わせる。登録順。
fn joined(config: &Config, panes: &[ServerPane], keep: &BTreeMap<String, bool>, stopping: impl Fn(&str) -> bool) -> Vec<Seen> {
    let one = |(project, name): &(String, String)| {
        let owner = config.projects.get(project)?;
        let settings = owner.servers.get(name)?;
        let title = format!("{project}/{name}");
        let pane = panes.iter().find(|p| p.server == title);
        let (condition, exit, since) = condition(pane, || stopping(&title));
        Some(Seen {
            project: project.clone(),
            settings: settings.clone(),
            folder: owner.folder(settings),
            condition,
            exit,
            since,
            keep: keep.get(&title).copied().unwrap_or(false),
            pane: pane.cloned(),
            title,
        })
    };
    config.servers.iter().filter_map(one).collect()
}

fn condition(pane: Option<&ServerPane>, stopping: impl Fn() -> bool) -> (Condition, Option<i32>, Option<i64>) {
    let Some(pane) = pane else { return (Condition::Stopped, None, None) };
    match pane.ended {
        _ if stopping() => (Condition::Stopping, None, None),
        None => (Condition::Running, None, Some(pane.started).filter(|at| *at > 0)),
        Some((code, at)) => (Condition::Stopped, own_exit(code, pane.stop), Some(at).filter(|at| *at > 0)),
    }
}

/// 自分から終わったときの終了コード。
/// 止めようとして見届けられなかったものは、合図による終わり方(0 か 143)でなければ、自分から落ちたとみなす。
fn own_exit(code: i32, stop: Stopped) -> Option<i32> {
    match stop {
        Stopped::Yes => None,
        Stopped::Asked if code == 0 || code == 128 + libc::SIGTERM => None,
        _ => Some(code),
    }
}

/// 今の一覧。登録が無ければ、tmux も見ない。
pub fn look(state: &State, config: &Config) -> Result<Vec<Seen>> {
    if config.servers.is_empty() {
        return Ok(Vec::new());
    }
    Ok(joined(config, &tmux::servers()?, &remembered(state)?, |title| is_stopping(state, title)))
}

fn find(state: &State, title: &str) -> Result<Seen> {
    let found = look(state, &config::load()?)?.into_iter().find(|s| s.title == title);
    found.ok_or_else(|| misuse(format!("Server not found: {title}. List: mflw server list")))
}

/// `NAME` だけなら、今いる Project のもの。
fn titled(config: &Config, name: &str, here: impl FnOnce() -> Option<String>) -> Result<String> {
    if let Some((project, server)) = name.split_once('/') {
        config.project(project)?;
        return Ok(format!("{project}/{server}"));
    }
    here().map(|project| format!("{project}/{name}")).ok_or_else(|| misuse(format!("No project contains the current folder. Write PROJECT/{name}")))
}

fn resolve(config: &Config, name: &str) -> Result<String> {
    titled(config, name, || {
        let dir = std::env::current_dir().ok()?;
        config.project_at(&dir, git::place(&dir).as_ref()).map(|(name, _)| name.to_string())
    })
}

/// 登録してある server の PROJECT/NAME。
fn registered(name: &str) -> Result<String> {
    let config = config::load()?;
    let title = resolve(&config, name)?;
    let known = config.servers.iter().any(|(project, server)| title == format!("{project}/{server}"));
    known.then_some(title).ok_or_else(|| misuse(format!("Server not found: {name}. List: mflw server list")))
}

// ---------- 覚えておくこと ----------

fn remembered(state: &State) -> Result<BTreeMap<String, bool>> {
    let path = state.root.join("servers.json");
    match std::fs::read(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        read => serde_json::from_slice(&read.at(&path)?).map_err(|e| failed(format!("{}: {e}", path.display()))),
    }
}

/// true は「動かしておくもの」、false は「自分で止めたもの」。None なら忘れる。
fn remember(state: &State, title: &str, keep: Option<bool>) -> Result<()> {
    let _lock = state.lock("servers.lock")?;
    let mut all = remembered(state)?;
    let before = match keep {
        Some(keep) => all.insert(title.into(), keep),
        None => all.remove(title),
    };
    if before == keep { Ok(()) } else { state::replace(&state.dir("")?.join("servers.json"), format!("{:#}\n", json!(all)).as_bytes()) }
}

/// 鍵のファイルの名前。Project の名前には、ファイル名に使えない文字も入る。
fn lock_name(title: &str) -> String {
    let safe = |b: u8| if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' { (b as char).to_string() } else { format!("%{b:02X}") };
    format!("{}.lock", title.bytes().map(safe).collect::<String>())
}

fn is_stopping(state: &State, title: &str) -> bool {
    let Ok(file) = File::open(state.root.join("servers").join(lock_name(title))) else { return false };
    // 印だけが残っていて鍵が空いているのは、待っていたプロセスが途中でいなくなったとき
    file.metadata().is_ok_and(|m| m.len() > 0) && matches!(file.try_lock_shared(), Err(std::fs::TryLockError::WouldBlock))
}

/// 1つの server の操作を、1つずつにする鍵。
struct Hold(File);

impl Hold {
    fn new(state: &State, title: &str) -> Result<Hold> {
        let path = state.dir("servers")?.join(lock_name(title));
        let file = OpenOptions::new().create(true).append(true).mode(0o600).open(&path).at(&path)?;
        file.lock().at(&path)?;
        file.set_len(0).at(&path)?;
        Ok(Hold(file))
    }

    fn say_stopping(&mut self) -> Result<()> {
        self.0.write_all(STOPPING).map_err(|e| failed(format!("Cannot write the lock file: {e}")))
    }

    fn say_nothing(&self) {
        let _ = self.0.set_len(0);
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.say_nothing();
    }
}

// ---------- 起動 ----------

/// 普段の端末と同じく、利用者の設定を読んだシェルで command を動かす引数。
pub fn through_shell(shell: &str, command: &[String]) -> Vec<String> {
    let name = Path::new(shell).file_name().unwrap_or_default().to_string_lossy().into_owned();
    // fish の '…' の中では、\\ と \' だけが特別な意味を持つ
    let quote = |word: &String| match name.as_str() {
        "fish" => format!("'{}'", word.replace('\\', "\\\\").replace('\'', "\\'")),
        _ => format!("'{}'", word.replace('\'', "'\\''")),
    };
    let line = command.iter().map(quote).collect::<Vec<_>>().join(" ");
    let login = (!matches!(name.as_str(), "csh" | "tcsh")).then_some("-l");
    [shell].into_iter().chain(login).chain(["-i", "-c", &line]).map(str::to_string).collect()
}

/// worktree で動かさない。本体の checkout が無い構成(bare リポジトリと worktree だけ)では断らない。
fn refusal(folder: &Path, place: Option<&Place>) -> Option<String> {
    let Place { linked: true, main: Some(main), .. } = place? else { return None };
    Some(format!("Servers do not run in a worktree: {}. Use the main checkout: {}", folder.display(), main.display()))
}

fn check_folder(title: &str, folder: &Path) -> Result<()> {
    if !folder.is_dir() {
        return Err(failed(format!("The folder of {title} does not exist: {}", folder.display())));
    }
    refusal(folder, git::place(folder).as_ref()).map_or(Ok(()), |reason| Err(failed(reason)))
}

/// 前に止めたときに終わらなかったものが、まだ動いていれば断る。
fn check_left(seen: &Seen) -> Result<()> {
    let left = seen.pane.as_ref().map(|p| p.left.as_slice()).unwrap_or_default();
    if left.is_empty() {
        return Ok(());
    }
    let table = process::table();
    if table.is_empty() {
        return Err(failed("Cannot read the process list."));
    }
    match process::surviving(left, &table)[..] {
        [] => Ok(()),
        ref pids => Err(failed(format!("Processes of {} did not end when it was stopped: pid {}. End them first.", seen.title, numbers(pids)))),
    }
}

fn numbers(pids: &[i32]) -> String {
    pids.iter().map(i32::to_string).collect::<Vec<_>>().join(", ")
}

/// 止まっている server を起動する。鍵をかけて呼ぶ。
fn launch(state: &State, seen: &Seen) -> Result<()> {
    check_folder(&seen.title, &seen.folder)?;
    check_left(seen)?;
    let command = through_shell(&tmux::default_shell(), &seen.settings.command);
    // 最初のペインを作るときに、セッションが二重にならないようにする
    let lock = state.lock("servers.lock")?;
    let (pane, fresh) = match &seen.pane {
        Some(pane) => (pane.id.clone(), false),
        None => (tmux::add_server(&seen.title)?, true),
    };
    if let Err(error) = tmux::start_server(&pane, fresh, &seen.folder, &command, clock::now()) {
        if fresh {
            tmux::close(&pane);
        }
        return Err(error);
    }
    drop(lock);
    remember(state, &seen.title, Some(true))
}

/// 起動したか。動いていれば false。
fn start_one(state: &State, title: &str, wanted: impl Fn(&Seen) -> bool) -> Result<bool> {
    let _hold = Hold::new(state, title)?;
    let seen = find(state, title)?;
    if !wanted(&seen) {
        return Ok(false);
    }
    check_left(&seen)?;
    if seen.condition == Condition::Running {
        return remember(state, title, Some(true)).map(|()| false);
    }
    launch(state, &seen).map(|()| true)
}

pub fn start(name: &str, json: bool) -> Result<()> {
    let state = State::locate()?;
    let title = registered(name)?;
    let started = start_one(&state, &title, |_| true)?;
    tell(&state, &title, if started { "Started" } else { "Already running:" }, json)
}

fn tell(state: &State, title: &str, done: &str, json: bool) -> Result<()> {
    let seen = find(state, title)?;
    if json {
        println!("{}", seen.json());
    } else {
        println!("{done} {}", seen.row());
    }
    Ok(())
}

/// 「動かしておくもの」で止まっているか。
fn is_missing(seen: &Seen) -> bool {
    seen.keep && seen.condition != Condition::Running
}

/// 1つ失敗しても、残りは起動する。login なら、結果を autostart.log に足す。
pub fn start_all(login: bool, json: bool) -> Result<()> {
    let result = start_missing();
    if login {
        autostart::note(&match &result {
            Err(error) => format!("failed: {}", error.message),
            Ok((started, errors)) => summary(started, errors),
        })?;
    }
    let (started, errors) = result?;
    if json {
        println!("{}", json!({"started": started, "errors": errors}));
    } else if started.is_empty() && errors.is_empty() {
        println!("Nothing to start. Servers you stopped or never started stay as they are.");
    } else {
        started.iter().for_each(|title| println!("Started {title}"));
    }
    if errors.is_empty() { Ok(()) } else { Err(failed(errors.join("\n"))) }
}

fn start_missing() -> Result<(Vec<String>, Vec<String>)> {
    let state = State::locate()?;
    let (mut started, mut errors) = (Vec::new(), Vec::new());
    for seen in look(&state, &config::load()?)?.iter().filter(|s| is_missing(s)) {
        // 鍵を待っている間に、止めたか、起動し直したかもしれないので、もう一度確かめる
        match start_one(&state, &seen.title, is_missing) {
            Ok(true) => started.push(seen.title.clone()),
            Ok(false) => {}
            Err(error) => errors.push(format!("{}: {}", seen.title, error.message)),
        }
    }
    Ok((started, errors))
}

fn summary(started: &[String], errors: &[String]) -> String {
    let started = if started.is_empty() { "none".into() } else { started.join(", ") };
    let errors = if errors.is_empty() { String::new() } else { format!("; failed: {}", errors.join("; ")) };
    format!("started: {started}{errors}")
}

// ---------- 停止 ----------

/// 止めている途中で、覚えておくこと。
#[derive(Default)]
struct Ending {
    /// この server のものとして見たすべて
    seen: Vec<Process>,
    /// 終了の合図を送ったもの
    sent: Vec<(i32, String)>,
}

/// 次にすること。
#[derive(Debug, PartialEq)]
enum Step {
    /// この PID に合図を送り(空のこともある)、少し待つ
    Wait(Vec<i32>),
    Done,
    /// 時間が来た。残ったもの
    GiveUp(Vec<(i32, String)>),
    Unreadable,
}

impl Ending {
    /// table は今のプロセス。読めなければ空。shell はペインのプロセス、ended はそれが終わったか。
    fn step(&mut self, table: &[Process], shell: i32, ended: bool, late: bool) -> Step {
        let first = self.seen.is_empty();
        // 負荷が高いと、ps が返らないことがある。時間が来るまでは読み直す
        if table.is_empty() || (first && late) {
            return if late { Step::Unreadable } else { Step::Wait(Vec::new()) };
        }
        let now = process::terminal(table, shell);
        // 包んでいるシェルには、子がいる間は送らない。先に終わると端末が閉じて、後始末の出力が残らないため
        let wrapped = now.iter().any(|p| p.pid == shell && p.command.contains(" -i -c ")) && now.len() > 1;
        // 2回目からは、シェルが設定を読み終えてから始めたものにだけ送る。server が後始末のために始めたものは止めない
        let chosen = now.iter().filter(|p| if first { !(wrapped && p.pid == shell) } else { p.is_child_of(shell) });
        let fresh: Vec<_> = chosen.map(Process::identity).filter(|one| !self.sent.contains(one)).collect();
        let added: Vec<_> = now.iter().filter(|p| !self.seen.contains(p)).cloned().collect();
        self.seen.extend(added);
        let left: Vec<_> = process::remaining(&self.seen, table).iter().map(Process::identity).collect();
        if left.is_empty() && ended {
            return Step::Done;
        }
        if late {
            return Step::GiveUp(left);
        }
        self.sent.extend(fresh.iter().cloned());
        Step::Wait(fresh.into_iter().map(|(pid, _)| pid).collect())
    }
}

/// 終了の合図を送り、すべてのプロセスが終わるのを待つ。強制終了はしない。
fn terminate(title: &str, pane: &ServerPane) -> Result<()> {
    // 「止めた」と書くのは、終わるのを見届けた後。途中でいなくなっても、その後の終わり方を own_exit が見分けられる
    tmux::mark_stop(&pane.id, Stopped::Asked)?;
    let since = Instant::now();
    let mut ending = Ending::default();
    loop {
        // 終わったかを先に読む。後に読むと、その間に終わった分のプロセスを見落とす
        let ended = tmux::has_ended(&pane.id);
        match ending.step(&process::table(), pane.pid, ended, since.elapsed() >= LIMIT) {
            Step::Wait(pids) => {
                pids.iter().for_each(|pid| process::signal(*pid, libc::SIGTERM));
                process::pause(TICK);
            }
            Step::Done => return tmux::mark_stop(&pane.id, Stopped::Yes),
            Step::GiveUp(left) => {
                // シェルだけが先に終わると、止まって見える。次に起動するときに確かめられるよう、残ったものを書いておく
                tmux::mark_left(&pane.id, &left)?;
                let pids: Vec<_> = left.iter().map(|(pid, _)| *pid).collect();
                return Err(failed(format!("{title} did not end within {}s: pid {}. mflw does not kill it.", LIMIT.as_secs(), numbers(&pids))));
            }
            Step::Unreadable => return Err(failed("Cannot read the process list.")),
        }
    }
}

/// 止める。again なら、起動し直す。
fn end(state: &State, title: &str, again: bool) -> Result<()> {
    let mut hold = Hold::new(state, title)?;
    let mut seen = find(state, title)?;
    if again {
        // 止めた後で断ると、止まったままになる
        check_folder(title, &seen.folder)?;
    }
    let running = seen.pane.clone().filter(|_| seen.condition != Condition::Stopped);
    if running.is_some() || !again {
        // 途中でいなくなっても、頼まれたことが残るよう、先に覚える
        remember(state, title, Some(again))?;
    }
    match running {
        Some(pane) => {
            hold.say_stopping()?;
            terminate(title, &pane)?;
            hold.say_nothing();
            seen = find(state, title)?;
        }
        None => check_left(&seen)?,
    }
    if again { launch(state, &seen) } else { Ok(()) }
}

pub fn stop(name: &str, json: bool) -> Result<()> {
    let state = State::locate()?;
    let title = registered(name)?;
    end(&state, &title, false)?;
    tell(&state, &title, "Stopped:", json)
}

pub fn restart(name: &str, json: bool) -> Result<()> {
    let state = State::locate()?;
    let title = registered(name)?;
    end(&state, &title, true)?;
    tell(&state, &title, "Restarted", json)
}

// ---------- 登録、一覧、出力 ----------

pub fn add(name: &str, cwd: Option<&Path>, port: Option<NonZeroU16>, command: Vec<String>, json: bool) -> Result<()> {
    let config = config::load()?;
    let title = resolve(&config, name)?;
    let (project, name) = title.split_once('/').unwrap_or_default();
    let root = &config.project(project)?.root;
    let folder = cwd.map(|dir| dir.canonicalize().map_err(|e| misuse(format!("{}: {e}", dir.display())))).transpose()?;
    check_folder(&title, folder.as_deref().unwrap_or(root))?;
    let cwd = folder.and_then(|folder| inside(&folder, &root.canonicalize().unwrap_or_else(|_| root.clone())));
    config::add_server(project, name, &Server { command, port, cwd })?;
    if json {
        println!("{}", find(&State::locate()?, &title)?.json());
    } else {
        println!("Added server {title}. Start it: mflw server start {title}");
    }
    Ok(())
}

/// 設定に書く場所。root そのものなら書かない。root の外なら絶対パスのまま。
fn inside(folder: &Path, root: &Path) -> Option<PathBuf> {
    let rest = folder.strip_prefix(root).unwrap_or(folder);
    (!rest.as_os_str().is_empty()).then(|| rest.to_path_buf())
}

pub fn remove(name: &str, json: bool) -> Result<()> {
    let state = State::locate()?;
    let title = registered(name)?;
    let _hold = Hold::new(&state, &title)?;
    let seen = find(&state, &title)?;
    if seen.condition != Condition::Stopped {
        return Err(failed(format!("{title} is running. Stop it first: mflw server stop {title}")));
    }
    check_left(&seen)?;
    let (project, name) = title.split_once('/').unwrap_or_default();
    config::remove_server(project, name)?;
    remember(&state, &title, None)?;
    if let Some(pane) = &seen.pane {
        tmux::close(&pane.id);
    }
    if json {
        println!("{}", json!({"removed": title}));
    } else {
        println!("Removed server {title}");
    }
    Ok(())
}

pub fn list(project: Option<&str>, json: bool) -> Result<()> {
    let config = config::load()?;
    project.map(|name| config.project(name)).transpose()?;
    let all = look(&State::locate()?, &config)?;
    let shown: Vec<_> = all.iter().filter(|s| project.is_none_or(|name| s.project == name)).collect();
    if json {
        println!("{}", shown.iter().map(|s| s.json()).collect::<Value>());
        return Ok(());
    }
    shown.iter().for_each(|seen| println!("{}", seen.row()));
    if shown.is_empty() {
        println!("No servers. Add one: mflw server add PROJECT/NAME -- COMMAND ARGS...");
    }
    let strays = if project.is_none() { strays(&config, &tmux::servers()?) } else { Vec::new() };
    strays.iter().for_each(|title| println!("{title}  running but not in the config. Add it again to stop it."));
    Ok(())
}

/// 動いているのに、設定から消えたもの。手で消すか、Project の名前を変えると起きる。
fn strays(config: &Config, panes: &[ServerPane]) -> Vec<String> {
    let known = |title: &str| config.servers.iter().any(|(project, name)| title == format!("{project}/{name}"));
    panes.iter().filter(|p| p.ended.is_none() && !known(&p.server)).map(|p| p.server.clone()).collect()
}

pub fn logs(name: &str, lines: usize, grep: Option<&str>, json: bool) -> Result<()> {
    let title = registered(name)?;
    let seen = find(&State::locate()?, &title)?;
    let pane = seen.pane.ok_or_else(|| failed(format!("{title} has no output. It has not run since tmux started.")))?;
    let text = tmux::output(&pane.id)?;
    let (shown, total) = tail(&text, lines, grep);
    if json {
        println!("{}", json!({"server": title, "lines": shown, "total": total}));
        return Ok(());
    }
    shown.iter().for_each(|line| println!("{line}"));
    if total == 0 {
        println!("{}", grep.map_or("No output yet.".into(), |word| format!("No line has {word:?}.")));
    } else if shown.len() < total {
        println!("{} of {total} lines shown. More: --lines {total}", shown.len());
    }
    Ok(())
}

/// 語を含む行の、後ろの count 行と、全部の行数。大文字小文字は区別しない。画面の空いた所は数えない。
fn tail<'a>(text: &'a str, count: usize, grep: Option<&str>) -> (Vec<&'a str>, usize) {
    let word = grep.map(str::to_lowercase);
    let has = |line: &&str| word.as_ref().is_none_or(|word| line.to_lowercase().contains(word));
    let all: Vec<_> = text.trim_end().trim_start_matches('\n').lines().map(str::trim_end).filter(has).collect();
    (all[all.len().saturating_sub(count)..].to_vec(), all.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(text: &str) -> Config {
        config::parse(text, Path::new("config.toml")).unwrap()
    }

    fn two() -> Config {
        config("[projects.app]\nroot = \"/app\"\n[projects.app.servers.web]\ncommand = [\"a\"]\nport = 3000\n[projects.app.servers.api]\ncommand = [\"b\"]\ncwd = \"api\"\n")
    }

    fn pane(server: &str, ended: Option<(i32, i64)>, stop: Stopped) -> ServerPane {
        ServerPane { id: "%1".into(), pid: 7, ended, started: 1000, stop, left: Vec::new(), server: server.into() }
    }

    #[test]
    fn the_state_comes_from_the_pane_with_the_mark() {
        let seen = |panes: &[ServerPane], stopping| joined(&two(), panes, &[("app/web".to_string(), true)].into(), |_| stopping);
        let text = |panes: &[ServerPane], stopping| seen(panes, stopping).iter().map(|s| s.status(4600)).collect::<Vec<_>>();
        assert_eq!(text(&[], false), [":3000  stopped", "stopped"]);
        assert_eq!(text(&[pane("app/web", None, Stopped::No)], false), [":3000  running  1h00m", "stopped"]);
        assert_eq!(text(&[pane("app/web", None, Stopped::Asked)], true)[0], ":3000  stopping");
        assert_eq!(text(&[pane("app/api", Some((1, 4480)), Stopped::No)], false)[1], "stopped (exit 1)  2m00s");
        assert_eq!(text(&[pane("app/api", Some((143, 4480)), Stopped::Yes)], false)[1], "stopped  2m00s");
        assert_eq!(text(&[pane("other/web", None, Stopped::No)], false)[0], ":3000  stopped");
        let all = seen(&[], false);
        assert_eq!((all[0].keep, all[1].keep, all[1].folder.as_path()), (true, false, Path::new("/app/api")));
    }

    #[test]
    fn an_exit_after_an_unfinished_stop_is_its_own_only_when_it_crashed() {
        assert_eq!([0, 143, 1, 137].map(|code| own_exit(code, Stopped::Asked)), [None, None, Some(1), Some(137)]);
        assert_eq!(own_exit(0, Stopped::No), Some(0));
    }

    #[test]
    fn only_what_should_be_running_is_started_again() {
        let keep = [("app/web".to_string(), true), ("app/api".to_string(), false)].into();
        let missing = |panes: &[ServerPane]| joined(&two(), panes, &keep, |_| false).iter().filter(|s| is_missing(s)).map(|s| s.title.clone()).collect::<Vec<_>>();
        assert_eq!(missing(&[]), ["app/web"]);
        assert_eq!(missing(&[pane("app/web", Some((1, 1)), Stopped::No)]), ["app/web"]);
        assert!(missing(&[pane("app/web", None, Stopped::No)]).is_empty());
        assert_eq!(strays(&two(), &[pane("app/web", None, Stopped::No), pane("old/web", None, Stopped::No)]), ["old/web"]);
        assert_eq!(summary(&["app/web".into()], &["app/api: no".into()]), "started: app/web; failed: app/api: no");
    }

    #[test]
    fn a_name_alone_belongs_to_the_project_of_the_current_folder() {
        let here = || Some("app".to_string());
        assert_eq!(titled(&two(), "web", here).unwrap(), "app/web");
        assert_eq!(titled(&two(), "app/web", || None).unwrap(), "app/web");
        assert!(titled(&two(), "web", || None).unwrap_err().message.contains("PROJECT/web"));
        assert!(titled(&two(), "x/web", here).is_err());
    }

    #[test]
    fn a_worktree_is_refused_but_not_when_there_is_no_main_checkout() {
        let place = |linked, main: Option<&str>| Place { top: "/t".into(), main: main.map(Into::into), common: "/m/.git".into(), linked };
        let refused = |place: Option<&Place>| refusal(Path::new("/t/api"), place);
        assert!(refused(Some(&place(true, Some("/m")))).unwrap().ends_with("Use the main checkout: /m"));
        assert_eq!([refused(Some(&place(true, None))), refused(Some(&place(false, Some("/t")))), refused(None)], [None, None, None]);
    }

    #[test]
    fn the_shell_gets_every_argument_as_it_is() {
        let command = ["sh".to_string(), "-c".into(), "a && echo 'it''s' \\ $X".into()];
        assert_eq!(through_shell("/bin/zsh", &command), ["/bin/zsh", "-l", "-i", "-c", r"'sh' '-c' 'a && echo '\''it'\'''\''s'\'' \ $X'"]);
        assert_eq!(through_shell("/usr/bin/fish", &command)[4], r"'sh' '-c' 'a && echo \'it\'\'s\' \\ $X'");
        assert_eq!(through_shell("/bin/tcsh", &command[..1]), ["/bin/tcsh", "-i", "-c", "'sh'"]);
    }

    /// 実物の ps から採った、シェルに包まれた server と、その子と孫、親を失って同じ端末に残ったもの、関係の無いもの。
    fn sample() -> (Vec<Process>, i32) {
        let all = process::read_table(include_str!("testdata/ps-server.txt"), |_| None);
        let shell = all.iter().find(|p| p.command.contains(" -i -c ")).unwrap().pid;
        (all, shell)
    }

    fn named(all: &[Process], words: &[&str]) -> Vec<i32> {
        all.iter().filter(|p| words.iter().any(|word| p.command == *word)).map(|p| p.pid).collect()
    }

    fn sorted(step: Step) -> Vec<i32> {
        let Step::Wait(mut pids) = step else { panic!("{step:?}") };
        pids.sort();
        pids
    }

    #[test]
    fn the_whole_family_is_told_to_end_but_not_the_shell_around_it() {
        let (all, shell) = sample();
        let mut ending = Ending::default();
        assert_eq!(sorted(ending.step(&all, shell, false, false)), named(&all, &["sleep 301", "sleep 302", "sleep 303", "sh -c sleep 302 & (sleep 303 &) ; sleep 301"]));
        // もう一度は送らない
        assert_eq!(ending.step(&all, shell, false, false), Step::Wait(Vec::new()));
        // シェルだけなら、シェルに送る
        let alone: Vec<_> = all.iter().filter(|p| p.pid == shell).cloned().collect();
        assert_eq!(Ending::default().step(&alone, shell, false, false), Step::Wait(vec![shell]));
        // シェルが設定を読んでいる間に止めた。後から始まったものにも送るが、孫には送らない
        let mut early = Ending::default();
        early.step(&alone, shell, false, false);
        assert_eq!(sorted(early.step(&all, shell, false, false)), named(&all, &["sh -c sleep 302 & (sleep 303 &) ; sleep 301"]));
    }

    #[test]
    fn it_is_over_only_when_nothing_is_left() {
        let (all, shell) = sample();
        let orphan = named(&all, &["sleep 303"]);
        let after: Vec<_> = all.iter().filter(|p| !p.command.contains("sleep 30") || orphan.contains(&p.pid)).cloned().collect();
        let gone: Vec<_> = after.iter().filter(|p| !orphan.contains(&p.pid)).cloned().collect();
        let begun = || {
            let mut ending = Ending::default();
            ending.step(&all, shell, false, false);
            ending
        };
        // シェルは終わったが、残ったものがいる
        assert_eq!(begun().step(&after, shell, true, false), Step::Wait(Vec::new()));
        let Step::GiveUp(left) = begun().step(&after, shell, true, true) else { panic!() };
        assert_eq!(process::surviving(&left, &after), orphan);
        assert_eq!(begun().step(&gone, shell, true, true), Step::Done);
        assert_eq!(begun().step(&gone, shell, false, false), Step::Wait(Vec::new()));
        // プロセスの一覧を読めない
        assert_eq!(begun().step(&[], shell, true, false), Step::Wait(Vec::new()));
        assert_eq!(begun().step(&[], shell, true, true), Step::Unreadable);
    }

    #[test]
    fn what_was_asked_is_remembered_and_a_dead_waiter_leaves_no_trace() {
        let dir = tempfile::tempdir().unwrap();
        let state = State { root: dir.path().into() };
        remember(&state, "app/web", Some(true)).unwrap();
        remember(&state, "app/api", Some(false)).unwrap();
        remember(&state, "app/web", None).unwrap();
        assert_eq!(remembered(&state).unwrap(), [("app/api".to_string(), false)].into());

        assert!(!is_stopping(&state, "日本 /web"));
        let mut hold = Hold::new(&state, "app/web").unwrap();
        assert!(!is_stopping(&state, "app/web"));
        hold.say_stopping().unwrap();
        assert!(is_stopping(&state, "app/web") && !is_stopping(&state, "app/api"));
        drop(hold);
        std::fs::write(dir.path().join("servers").join(lock_name("app/web")), STOPPING).unwrap();
        assert!(!is_stopping(&state, "app/web"));
        assert_ne!(lock_name("a/b"), lock_name("a_b"));
    }

    #[test]
    fn the_end_of_the_output_is_shown() {
        let text = "\none\nTwo  \nthree\n\n\n";
        assert_eq!(tail(text, 2, None), (vec!["Two", "three"], 3));
        assert_eq!(tail(text, 9, Some("TWO")), (vec!["Two"], 1));
        assert_eq!(tail("\n\n", 9, None).1, 0);
        assert_eq!(inside(Path::new("/app/api"), Path::new("/app")), Some("api".into()));
        assert_eq!([inside(Path::new("/app"), Path::new("/app")), inside(Path::new("/else"), Path::new("/app"))], [None, Some("/else".into())]);
    }
}
