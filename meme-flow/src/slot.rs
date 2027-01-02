//! slot。人と話す対話の居場所。tmux のペインを持って長く残り、中のセッションと、Task と worktree を入れ替える。

use std::collections::{BTreeMap, HashMap};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::{self, Config, Project};
use crate::context::{self, Parts, Spot, head};
use crate::error::{At, Result, failed, misuse};
use crate::git::{self, Tree};
use crate::product::{Activity, Product};
use crate::session::{self, Meta, Status};
use crate::state::{self, Fresh, State};
use crate::{clock, events, gtd, process, sub, supervise, tmux};

/// コンテクストに出す、結果を読んでいない sub の数
const UNREAD: usize = 20;
/// Task ごとの、最後に使った worktree
const TASKS: &str = "tasks.json";
/// 一覧を作り直すときに、git の答えを使い回す時間
const KEEP: Duration = Duration::from_secs(5);

/// slots/<名前>.json
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
struct Slot {
    project: String,
    task: Option<u64>,
    /// 無ければ、本体で動く
    worktree: Option<PathBuf>,
    pane: Option<String>,
    /// 最後に始めたセッション
    session: Option<String>,
    /// 始められなかった理由
    error: Option<String>,
}

/// 一覧に出す状態。
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Talk {
    Busy,
    /// 人の入力を待っている
    Idle,
    /// 動いているが、どちらか読み取れない
    Open,
    Stopped,
    /// 始められなかったか、途中で落ちた
    Failed,
}

impl Talk {
    pub fn name(self) -> &'static str {
        match self {
            Talk::Busy => "busy",
            Talk::Idle => "idle",
            Talk::Open => "open",
            Talk::Stopped => "stopped",
            Talk::Failed => "failed",
        }
    }
}

impl Slot {
    fn running<'a>(&self, sessions: &'a [Meta]) -> Option<&'a Meta> {
        sessions.iter().find(|m| Some(&m.id) == self.session.as_ref() && m.state.is_live())
    }

    /// 状態と、失敗の理由。sessions は新しい順。
    fn status(&self, sessions: &[Meta], activity: Option<Activity>) -> (Talk, Option<String>) {
        if self.running(sessions).is_some() {
            let talk = match activity {
                Some(Activity::Busy) => Talk::Busy,
                Some(Activity::Idle) => Talk::Idle,
                None => Talk::Open,
            };
            return (talk, None);
        }
        let last = sessions.iter().find(|m| Some(&m.id) == self.session.as_ref());
        let broken = last.filter(|m| matches!(m.state, Status::Failed | Status::Lost));
        let reason = broken.map(|m| m.error.clone().unwrap_or_else(|| "The conversation was cut off.".into()));
        match self.error.clone().or(reason) {
            Some(reason) => (Talk::Failed, Some(reason)),
            None => (Talk::Stopped, None),
        }
    }
}

/// slot の名前。記録のファイルと tmux のセッションの名前になる(tmux は `.` を使えない)。
fn check_name(name: &str) -> Result<()> {
    if !state::is_plain_name(name) || name.contains('.') || name.starts_with('-') {
        return Err(misuse(format!("Slot name must use only letters, digits, \"-\" and \"_\": {name:?}")));
    }
    Ok(())
}

fn file(state: &State, name: &str) -> Result<PathBuf> {
    check_name(name)?;
    Ok(state.dir("slots")?.join(format!("{name}.json")))
}

fn load(state: &State, name: &str) -> Result<Slot> {
    let path = file(state, name)?;
    match std::fs::read(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(failed(format!("Slot not found: {name}. List: mflw slot list"))),
        read => serde_json::from_slice(&read.at(&path)?).map_err(|e| failed(format!("{}: {e}", path.display()))),
    }
}

fn save(state: &State, name: &str, slot: &Slot) -> Result<()> {
    state::replace(&file(state, name)?, format!("{:#}\n", json!(slot)).as_bytes())
}

/// 記録は置き換えて書くので、鍵は別のファイルにかける。
fn lock(state: &State, name: &str) -> Result<std::fs::File> {
    check_name(name)?;
    state.dir("slots")?;
    state.lock(&format!("slots/{name}.lock"))
}

/// すべての slot。名前の順。
fn all(state: &State) -> Result<Vec<(String, Slot)>> {
    let files = std::fs::read_dir(state.dir("slots")?).into_iter().flatten().flatten().map(|entry| entry.path());
    let names = files.filter(|path| path.extension().is_some_and(|e| e == "json")).filter_map(|path| path.file_stem()?.to_str().map(str::to_string));
    let mut names: Vec<_> = names.filter(|name| check_name(name).is_ok()).collect();
    names.sort();
    names.into_iter().map(|name| load(state, &name).map(|slot| (name, slot))).collect()
}

/// この slot の対話と、そこから起動した sub。新しい順。
fn sessions_of(all: &[Meta], name: &str) -> Vec<Meta> {
    all.iter().filter(|m| m.slot.as_deref() == Some(name)).cloned().collect()
}

/// この slot のセッション。見届けるプロセスが落ちた対話は、記録を閉じる。
fn settled(state: &State, name: &str) -> Result<Vec<Meta>> {
    let mut sessions = sessions_of(&state.sessions(), name);
    for meta in sessions.iter_mut().filter(|m| m.is_talk() && m.state == Status::Lost) {
        // 同じ slot で2つ動かさないよう、残った製品も止める
        process::end(&process::left_behind(&process::table(), meta.pid.unwrap_or(0)), Duration::from_secs(7));
        supervise::salvage(state, meta);
        (meta.state, meta.error) = (Status::Failed, Some("The supervisor was gone before the conversation ended.".into()));
        meta.ended_at = Some(clock::rfc3339(clock::now()));
        state.save(meta)?;
    }
    Ok(sessions)
}

/// 対話が動いている slot と、その worktree。
pub fn talking(state: &State) -> Result<Vec<(String, PathBuf)>> {
    let sessions = state.sessions();
    Ok(all(state)?.into_iter().filter(|(_, slot)| slot.running(&sessions).is_some()).filter_map(|(name, slot)| Some((name, slot.worktree?))).collect())
}

/// worktree を使っている、ほかの slot。
fn holder<'a>(slots: &'a [(String, Slot)], name: &str, worktree: &Path) -> Option<&'a str> {
    slots.iter().find(|(other, slot)| other != name && slot.worktree.as_deref() == Some(worktree)).map(|(other, _)| other.as_str())
}

/// worktree を、この slot で使ってよいか。編集する AI は、1つの worktree に1つだけ。
fn check_free(state: &State, name: &str, worktree: Option<&Path>) -> Result<()> {
    let Some(worktree) = worktree else { return Ok(()) };
    if let Some(other) = holder(&all(state)?, name, worktree) {
        return Err(failed(format!("{} is used by the slot {other}. Move that slot to another Task, or close it: mflw slot close {other}", worktree.display())));
    }
    match sub::editing(state, worktree) {
        Some(id) => Err(failed(format!("{id} is editing {}. Wait: mflw sub wait {id}\nOr stop it: mflw sub stop {id}", worktree.display()))),
        None => Ok(()),
    }
}

/// slot は人が扱う。AI が自分の対話を終わらせたり、AI どうしで始め合ったりしないように。
fn by_a_person() -> Result<()> {
    match state::env("MEME_FLOW_SESSION") {
        Some(_) => Err(failed("Slots are started and ended by a person, not from inside a session.")),
        None => Ok(()),
    }
}

/// 本体の checkout。bare リポジトリや git の管理外では None。
fn main_of(project: &Project) -> Option<PathBuf> {
    git::place(&project.root)?.main
}

/// worktree の中の、Project の root と同じ場所。無ければ、worktree の一番上。
fn inside(worktree: &Path, main: Option<&Path>, root: &Path) -> PathBuf {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let same = main.and_then(|main| root.strip_prefix(main).ok()).map(|rest| worktree.join(rest));
    same.filter(|dir| dir.is_dir()).unwrap_or_else(|| worktree.to_path_buf())
}

type Tasks = BTreeMap<String, PathBuf>;

fn tasks(state: &State) -> Result<Tasks> {
    let path = state.root.join(TASKS);
    match std::fs::read(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Tasks::new()),
        read => serde_json::from_slice(&read.at(&path)?).map_err(|e| failed(format!("{}: {e}", path.display()))),
    }
}

/// Task で最後に使った worktree を覚える。check_free と同じ鍵の中で呼ぶ。
fn remember(state: &State, slot: &Slot) -> Result<()> {
    let (Some(task), Some(worktree)) = (slot.task, &slot.worktree) else { return Ok(()) };
    let mut tasks = tasks(state)?;
    tasks.insert(format!("{}/{task}", slot.project), worktree.clone());
    state::replace(&state.dir("")?.join(TASKS), format!("{:#}\n", json!(tasks)).as_bytes())
}

/// Task で最後に使った worktree。無くなっていれば None。
fn recall(state: &State, project: &str, task: Option<u64>) -> Result<Option<PathBuf>> {
    let Some(task) = task else { return Ok(None) };
    Ok(tasks(state)?.remove(&format!("{project}/{task}")).filter(|worktree| worktree.is_dir()))
}

/// worktree のフォルダが無くなっていれば、本体に戻す。
fn leave_missing(name: &str, slot: &mut Slot) {
    if let Some(worktree) = slot.worktree.take_if(|worktree| !worktree.is_dir()) {
        eprintln!("The worktree of {name} is gone: {}. It starts in the main checkout.", worktree.display());
    }
}

/// 続きから始めるための記録。sessions は新しい順。
fn build(state: &State, config: &Config, name: &str, slot: &Slot, sessions: &[Meta]) -> Result<String> {
    let project = (slot.project.as_str(), config.project(&slot.project)?);
    let premises = gtd::premises(project.1)?;
    let work = slot.task.map(gtd::work).transpose()?;
    let past: Vec<&Meta> = sessions.iter().filter(|m| was_talked(m)).collect();
    let last = latest(&past, slot.task);
    let history = last.map(|meta| history(state, meta)).transpose()?;
    let folder = slot.worktree.as_deref().unwrap_or(&project.1.root);
    let place = git::place(folder);
    let changed = place.as_ref().and_then(|place| git::changed(&place.top));
    let branch = git::head(folder).0;
    Ok(context::slot(&Parts {
        name,
        project,
        premises: &premises,
        work: work.as_ref(),
        spot: Spot { folder, worktree: slot.worktree.is_some(), branch: branch.as_deref(), changed: changed.map(|files| files.len()) },
        last: last.zip(history.as_deref()),
        unread: &unread(sessions),
        past: &past,
    }))
}

/// 終わった対話。何も話さずに終わったものは除く。
fn was_talked(meta: &Meta) -> bool {
    meta.is_talk() && !meta.state.is_live() && meta.usage.is_some()
}

/// 起動したのに、結果を読んでいない sub。自分で止めたものは除く。
fn unread(sessions: &[Meta]) -> Vec<&Meta> {
    sessions.iter().filter(|m| m.is_sub() && m.seen_at.is_none() && m.state != Status::Stopped).take(UNREAD).collect()
}

/// Task が同じ直近のもの。無ければ、直近のもの。past は新しい順。
fn latest<'a>(past: &[&'a Meta], task: Option<u64>) -> Option<&'a Meta> {
    past.iter().find(|m| m.task == task).or(past.first()).copied()
}

/// 実行履歴。切り出しに要る道具の入力は、ファイルに移した全文に戻す。
fn history(state: &State, meta: &Meta) -> Result<Vec<events::Event>> {
    let dir = state.session(&meta.id)?;
    let mut all = events::read(&dir).unwrap_or_default();
    for event in all.iter_mut().filter(|e| e.kind == events::Kind::ToolCall) {
        if let Some(text) = event.full.as_ref().and_then(|file| std::fs::read_to_string(dir.join(file)).ok()) {
            event.text = text;
        }
    }
    Ok(all)
}

/// 新しいセッションを始める。始められなければ、理由を記録に残す。slot の鍵をかけて呼ぶ。
fn start(state: &State, config: &Config, name: &str, slot: &mut Slot) -> Result<String> {
    begin(state, config, name, slot).inspect_err(|error| {
        slot.error = Some(error.message.clone());
        let _ = save(state, name, slot);
    })
}

fn begin(state: &State, config: &Config, name: &str, slot: &mut Slot) -> Result<String> {
    let project = config.project(&slot.project)?;
    if !project.root.is_dir() {
        return Err(misuse(format!("Not a folder: {}. Fix projects.{}.root in the config.", project.root.display(), slot.project)));
    }
    let product = project.product.as_deref().map_or(Ok(Product::DEFAULT), Product::parse)?;
    let model = project.models.get(product.name()).ok_or_else(|| {
        let (product, path) = (product.name(), config::path().map_or_else(|_| "the config".into(), |path| path.display().to_string()));
        misuse(format!("No model is set for {product}. Write {product} = \"MODEL\" under [projects.{}.models] in {path}", slot.project))
    })?;
    process::find(product.program()).ok_or_else(|| failed(format!("{} is not in PATH. Check: mflw doctor", product.program())))?;
    leave_missing(name, slot);
    let main = main_of(project);
    let cwd = slot.worktree.as_ref().map_or_else(|| project.root.clone(), |worktree| inside(worktree, main.as_deref(), &project.root));
    let pane = tmux::pane(name, slot.pane.as_deref(), &cwd)?;

    // sub start も同じ鍵を取るので、同時に始めても、片方だけが始まる
    let _place = state.lock(sub::PLACE)?;
    check_free(state, name, slot.worktree.as_deref())?;
    let (branch, head_before) = git::head(&cwd);
    let mut meta = Meta {
        v: 1,
        id: session::new_id(),
        kind: "slot".into(),
        slot: Some(name.into()),
        launched_by: None,
        project: Some(slot.project.clone()),
        task: slot.task,
        title: "対話".into(),
        product: product.name().into(),
        model: model.clone(),
        mode: session::TALK.into(),
        cwd: cwd.clone(),
        product_session: uuid::Uuid::new_v4().to_string(),
        repo: git::place(&cwd).map(|p| p.main.unwrap_or(p.common)),
        branch,
        head_before,
        head_after: None,
        pid: None,
        pid_started: None,
        state: Status::Starting,
        exit_code: None,
        error: None,
        started_at: clock::rfc3339(clock::now()),
        ended_at: None,
        usage: None,
        peak_context: 0,
        seen_at: None,
    };
    let dir = state.dir(Path::new("sessions").join(&meta.id))?;
    state::replace(&dir.join("stderr.log"), b"")?;
    if let Some((top, files)) = main.and_then(|main| git::changed(&main).map(|files| (main, files))) {
        state::replace(&dir.join(MAIN), json!(Main { top, files }).to_string().as_bytes())?;
    }
    state.save(&meta)?;

    let before = slot.clone();
    (slot.session, slot.pane, slot.error) = (Some(meta.id.clone()), Some(pane.clone()), None);
    save(state, name, slot)?;
    remember(state, slot)?;
    if let Err(error) = tmux::respawn(&pane, &cwd, &["supervise", &meta.id, "--interactive"]) {
        *slot = Slot { pane: Some(pane), ..before };
        (meta.state, meta.error, meta.ended_at) = (Status::Failed, Some(error.message.clone()), Some(meta.started_at.clone()));
        state.save(&meta)?;
        return Err(error);
    }
    Ok(meta.id)
}

/// 人の端末なら、ペインに入る。
fn arrive(name: &str, slot: &Slot, started: Option<&str>, enter: bool, json: bool) -> Result<()> {
    let pane = slot.pane.as_deref().ok_or_else(|| failed(format!("{name} has no pane. Start again: mflw slot renew {name}")))?;
    if json {
        println!("{}", json!({"name": name, "started": started, "session": slot.session, "tmux": tmux::session(name), "pane": pane, "task": slot.task, "worktree": slot.worktree}));
        return Ok(());
    }
    if let Some(id) = started {
        println!("Started {id}");
    }
    if enter && std::io::stdin().is_terminal() {
        return tmux::enter(pane);
    }
    println!("Enter it: mflw slot open {name}");
    Ok(())
}

pub fn new(name: &str, project: &str, task: Option<u64>, json: bool) -> Result<()> {
    by_a_person()?;
    process::find("tmux").ok_or_else(|| failed("tmux is not in PATH. Check: mflw doctor"))?;
    let config = config::load()?;
    config.project(project)?;
    task.map(gtd::work).transpose()?;
    let state = State::locate()?;
    let lock = lock(&state, name)?;
    if file(&state, name)?.exists() {
        return Err(misuse(format!("Slot already exists: {name}. Enter it: mflw slot open {name}")));
    }
    let worktree = recall(&state, project, task)?;
    check_free(&state, name, worktree.as_deref())?;
    let mut slot = Slot { project: project.into(), task, worktree, ..Slot::default() };
    // 前に同じ名前で使ったものがあれば、話は続きになる
    settled(&state, name)?;
    let started = begin(&state, &config, name, &mut slot).inspect_err(|_| {
        let _ = tmux::close_slot(name, None);
        let _ = file(&state, name).map(std::fs::remove_file);
    })?;
    drop(lock);
    arrive(name, &slot, Some(&started), true, json)
}

/// 対話に入る。無ければ始める。renew なら、動いている対話を終わらせて始め直し、入らない。
pub fn open(name: &str, renew: bool, json: bool) -> Result<()> {
    by_a_person()?;
    let config = config::load()?;
    let state = State::locate()?;
    let lock = lock(&state, name)?;
    let mut slot = load(&state, name)?;
    let sessions = settled(&state, name)?;
    let running = slot.running(&sessions).map(|m| m.id.clone());
    let started = match running {
        Some(_) if !renew => None,
        running => {
            // 始められないと分かっているときに、今の対話を終わらせない
            check_free(&state, name, slot.worktree.as_deref())?;
            if let Some(id) = running {
                sub::halt(&state, &id)?;
            }
            Some(start(&state, &config, name, &mut slot)?)
        }
    };
    drop(lock);
    arrive(name, &slot, started.as_deref(), !renew, json)
}

/// Task を替え、その Task で最後に使った worktree に移る。無ければ本体に戻る。
pub fn task(name: &str, task: u64, json: bool) -> Result<()> {
    by_a_person()?;
    let task = Some(task).filter(|id| *id != 0);
    let config = config::load()?;
    let state = State::locate()?;
    // 番号の誤りで、今の対話を終わらせない
    task.map(gtd::work).transpose()?;
    let lock = lock(&state, name)?;
    let mut slot = load(&state, name)?;
    let sessions = settled(&state, name)?;
    let worktree = if slot.task == task { slot.worktree.clone() } else { recall(&state, &slot.project, task)? };
    check_free(&state, name, worktree.as_deref())?;
    let running = slot.running(&sessions).map(|m| m.id.clone());
    if let Some(id) = &running {
        sub::halt(&state, id)?;
    }
    let place = state.lock(sub::PLACE)?;
    check_free(&state, name, worktree.as_deref())?;
    (slot.task, slot.worktree) = (task, worktree);
    save(&state, name, &slot)?;
    drop(place);
    let started = match running {
        Some(_) => Some(start(&state, &config, name, &mut slot)?),
        None => None,
    };
    drop(lock);
    if json {
        println!("{}", json!({"name": name, "task": slot.task, "worktree": slot.worktree, "started": started}));
        return Ok(());
    }
    let place = slot.worktree.as_ref().map_or_else(|| "the main checkout".into(), |path| path.display().to_string());
    println!("{name}: {} in {place}", slot.task.map_or_else(|| "no Task".into(), |id| format!("Task {id}")));
    if let Some(id) = started {
        println!("Started {id}");
    }
    println!("Enter it: mflw slot open {name}");
    Ok(())
}

/// worktree を用意する方法。
#[derive(Debug, PartialEq)]
enum Plan {
    /// もうある
    Use(PathBuf),
    /// git に渡す引数
    Add(PathBuf, Vec<String>),
}

/// base は、新しいブランチの元にするもの。
fn plan(main: &Path, branch: &str, trees: &[Tree], local: bool, remote: bool, base: &str) -> Result<Plan> {
    let path = main.join(git::TREES).join(branch);
    let same = trees.iter().find(|tree| tree.branch.as_deref() == Some(branch));
    match same {
        Some(tree) if tree.path == main => return Err(failed(format!("{branch} is checked out in the main checkout {}. Use another branch.", main.display()))),
        Some(tree) if !tree.gone => return Ok(Plan::Use(tree.path.clone())),
        _ => {}
    }
    let text = path.to_str().ok_or_else(|| misuse(format!("Path is not UTF-8: {}", path.display())))?;
    let origin = format!("origin/{branch}");
    let mut args = vec!["worktree", "add"];
    // フォルダだけが消えた worktree の記録が残っていると、-f が無ければ断られる
    args.extend(trees.iter().any(|tree| tree.gone && (tree.path == path || tree.branch.as_deref() == Some(branch))).then_some("-f"));
    match (local, remote) {
        (true, _) => args.extend([text, branch]),
        (false, true) => args.extend(["--track", "-b", branch, text, &origin]),
        (false, false) => args.extend(["--no-track", "-b", branch, text, base]),
    }
    let args = args.into_iter().map(str::to_string).collect();
    Ok(Plan::Add(path, args))
}

/// 今の slot に worktree を付ける。branch が None なら、外して本体に戻す。対話の中の AI が呼ぶ。
pub fn worktree(branch: Option<&str>, json: bool) -> Result<()> {
    let outside = || misuse("This works only inside the conversation of a slot. Ask the AI there to call it.");
    let (name, id) = state::env("MEME_FLOW_SLOT").zip(state::env("MEME_FLOW_SESSION")).ok_or_else(outside)?;
    let state = State::locate()?;
    let _lock = lock(&state, &name)?;
    let mut slot = load(&state, &name)?;
    // sub も同じ slot の名前を持つ
    if slot.session.as_ref() != Some(&id) {
        return Err(outside());
    }
    let config = config::load()?;
    let project = config.project(&slot.project)?;
    let main = main_of(project).ok_or_else(|| failed(format!("{} has no main checkout of git.", project.root.display())))?;
    let _place = state.lock(sub::PLACE)?;
    let Some(branch) = branch else {
        slot.worktree = None;
        save(&state, &name, &slot)?;
        if json {
            println!("{}", json!({"worktree": null, "main": main}));
        } else {
            println!("No worktree now. The next session starts in {}.", project.root.display());
        }
        return Ok(());
    };
    git::run(&main, &["check-ref-format", "--branch", branch]).map_err(|_| misuse(format!("Not a branch name: {branch:?}")))?;
    let base = git::ask(&main, &["symbolic-ref", "--short", "-q", "refs/remotes/origin/HEAD"]).map_or_else(|| "HEAD".into(), |base| base.trim_end().to_string());
    let (local, remote) = (git::has(&main, &format!("refs/heads/{branch}")), git::has(&main, &format!("refs/remotes/origin/{branch}")));
    let path = match plan(&main, branch, &git::trees(&main)?, local, remote, &base)? {
        Plan::Use(path) => {
            check_free(&state, &name, Some(&path))?;
            path
        }
        Plan::Add(path, args) => {
            git::run(&main, &args.iter().map(String::as_str).collect::<Vec<_>>())?;
            path
        }
    };
    slot.worktree = Some(path.clone());
    save(&state, &name, &slot)?;
    remember(&state, &slot)?;
    if json {
        println!("{}", json!({"worktree": path, "branch": branch, "main": main}));
    } else {
        println!("worktree: {}  (branch {branch})", path.display());
        println!("main checkout: {}", main.display());
        println!("The next session starts in the worktree.");
    }
    warn_about_main();
    Ok(())
}

/// 対話を始めたときの、本体の状態を書くファイル
const MAIN: &str = "main.json";

#[derive(Deserialize, Serialize)]
struct Main {
    top: PathBuf,
    /// commit されていないファイル
    files: Vec<String>,
}

/// 対話の中で本体のファイルが変わっていれば、標準エラーに1行で知らせる。調べられなければ、何もしない。
pub fn warn_about_main() {
    let warning = || {
        let id = state::env("MEME_FLOW_SESSION")?;
        // 対話のセッションにだけある
        let before: Main = serde_json::from_slice(&std::fs::read(State::locate().ok()?.session(&id).ok()?.join(MAIN)).ok()?).ok()?;
        appeared(&before.files, &git::changed(&before.top)?, &before.top)
    };
    if let Some(line) = warning() {
        eprintln!("{line}");
    }
}

fn appeared(before: &[String], now: &[String], top: &Path) -> Option<String> {
    const SHOWN: usize = 3;
    let new: Vec<_> = now.iter().filter(|file| !before.contains(file)).map(String::as_str).collect();
    let more = if new.len() > SHOWN { format!(" and {} more", new.len() - SHOWN) } else { String::new() };
    let names = new.iter().take(SHOWN).copied().collect::<Vec<_>>().join(", ");
    (!new.is_empty()).then(|| format!("Warning: files changed in the main checkout {} since this session began: {names}{more}. To make a worktree: mflw slot worktree BRANCH", top.display()))
}

pub fn stop(name: &str, json: bool) -> Result<()> {
    by_a_person()?;
    let state = State::locate()?;
    let _lock = lock(&state, name)?;
    let slot = load(&state, name)?;
    let running = slot.running(&settled(&state, name)?).map(|m| m.id.clone());
    let stopped = running.map(|id| sub::halt(&state, &id)).transpose()?;
    if json {
        println!("{}", json!({"name": name, "stopped": stopped}));
    } else {
        println!("{}", stopped.map_or_else(|| "Nothing is running.".into(), |meta| meta.row()));
    }
    Ok(())
}

pub fn close(name: &str, json: bool) -> Result<()> {
    by_a_person()?;
    let state = State::locate()?;
    let _lock = lock(&state, name)?;
    let slot = load(&state, name)?;
    if slot.running(&settled(&state, name)?).is_some() {
        return Err(failed(format!("The conversation of {name} is running. Stop it first: mflw slot stop {name}")));
    }
    tmux::close_slot(name, slot.pane.as_deref())?;
    let path = file(&state, name)?;
    std::fs::remove_file(&path).at(&path)?;
    if json {
        println!("{}", json!({"closed": name, "worktree": slot.worktree}));
        return Ok(());
    }
    println!("Closed {name}. Its records stay: mflw log sessions --slot {name}");
    if let Some(worktree) = &slot.worktree {
        println!("The worktree stays: {}", worktree.display());
    }
    Ok(())
}

/// 一覧の1件。CLI と画面が、同じものを使う。
#[derive(Debug, Serialize)]
pub struct Row {
    pub name: String,
    pub project: String,
    pub state: Talk,
    /// 動いている対話が、いまモデルに渡している長さ(トークン)。分からなければ None
    pub context: Option<u64>,
    /// 失敗の理由
    pub reason: Option<String>,
    pub task: Option<u64>,
    pub worktree: Option<PathBuf>,
    pub branch: Option<String>,
    /// 動いている sub の数
    pub subs: usize,
    /// 本体に、commit されていないファイルがあるか
    pub main_dirty: bool,
    pub session: Option<String>,
    pub tmux: String,
    pub pane: Option<String>,
}

impl Row {
    fn text(&self) -> String {
        let mut parts = vec![self.name.clone(), self.state.name().into()];
        parts.extend(self.task.map(|id| format!("#{id}")));
        let folder = || self.worktree.as_ref().map(|path| path.file_name().unwrap_or_default().to_string_lossy().into_owned());
        parts.extend(self.branch.clone().or_else(folder));
        parts.extend((self.subs > 0).then(|| format!("{} {} running", self.subs, if self.subs == 1 { "sub" } else { "subs" })));
        parts.extend(self.main_dirty.then(|| "main dirty".into()));
        parts.join("  ")
    }
}

/// 一覧を作るために読んだもの。作り直すときは、変わったものだけを読み直す。
#[derive(Default)]
pub struct Reader {
    metas: Fresh<Meta>,
    contexts: Fresh<u64>,
    /// 本体に、commit されていないファイルがあるか
    dirty: HashMap<PathBuf, (Instant, bool)>,
    /// worktree のブランチ
    branches: HashMap<PathBuf, (Instant, Option<String>)>,
}

/// 前に聞いてから KEEP が過ぎていなければ、前の答え。
fn kept<T: Clone>(known: &mut HashMap<PathBuf, (Instant, T)>, path: &Path, now: Instant, ask: impl FnOnce() -> T) -> T {
    match known.get(path) {
        Some((at, answer)) if now.duration_since(*at) < KEEP => answer.clone(),
        _ => {
            let answer = ask();
            known.insert(path.into(), (now, answer.clone()));
            answer
        }
    }
}

/// すべての slot の今の姿。CLI は1回だけ、画面は同じ reader で繰り返し呼ぶ。
pub fn rows(reader: &mut Reader, state: &State, config: &Config) -> Result<Vec<Row>> {
    let (every, now) = (state.refreshed(&mut reader.metas), Instant::now());
    let is_dirty = |root: &Path| {
        let main = git::place(root).and_then(|place| place.main);
        main.and_then(|main| git::changed(&main)).is_some_and(|files| !files.is_empty())
    };
    let row = |(name, slot): &(String, Slot)| {
        let sessions = sessions_of(&every, name);
        let running = slot.running(&sessions).and_then(|meta| Some((Product::parse(&meta.product).ok()?, &meta.product_session)));
        let activity = running.and_then(|(product, session)| product.activity(session));
        let record = running.and_then(|(product, session)| Some((product, product.record(session).ok()??)));
        let (talk, reason) = slot.status(&sessions, activity);
        Row {
            name: name.clone(),
            project: slot.project.clone(),
            state: talk,
            context: record.and_then(|(product, file)| reader.contexts.get(&file, |file| product.context(file)).copied()),
            reason,
            task: slot.task,
            worktree: slot.worktree.clone(),
            branch: slot.worktree.as_ref().and_then(|worktree| kept(&mut reader.branches, worktree, now, || git::head(worktree).0)),
            subs: sessions.iter().filter(|m| m.is_sub() && m.state.is_live()).count(),
            main_dirty: config.project(&slot.project).is_ok_and(|project| kept(&mut reader.dirty, &project.root, now, || is_dirty(&project.root))),
            session: slot.session.clone(),
            tmux: tmux::session(name),
            pane: slot.pane.clone(),
        }
    };
    Ok(all(state)?.iter().map(row).collect())
}

pub fn list(json: bool) -> Result<()> {
    let rows = rows(&mut Reader::default(), &State::locate()?, &config::load()?)?;
    if json {
        println!("{}", json!(rows));
        return Ok(());
    }
    for row in &rows {
        println!("{}", row.text());
        row.reason.iter().for_each(|reason| println!("  {}", head(reason, 200)));
    }
    if rows.is_empty() {
        println!("No slots. Make one: mflw slot new NAME --project PROJECT");
    }
    Ok(())
}

pub fn show(name: &str, json: bool) -> Result<()> {
    let state = State::locate()?;
    load(&state, name)?;
    let rows = rows(&mut Reader::default(), &state, &config::load()?)?;
    let row = rows.iter().find(|row| row.name == name).ok_or_else(|| failed(format!("Slot not found: {name}. List: mflw slot list")))?;
    let sessions = sessions_of(&state.sessions(), name);
    let (live, unread) = (sessions.iter().filter(|m| m.state.is_live()).collect::<Vec<_>>(), unread(&sessions));
    let last = sessions.iter().find(|m| was_talked(m));
    let report = last.and_then(|meta| sub::report(&state, meta));
    if json {
        let mut value: Value = json!(row);
        value["running"] = json!(live);
        value["unread"] = json!(unread);
        value["last"] = json!(last);
        value["last_report"] = json!(report);
        println!("{value}");
        return Ok(());
    }
    println!("{}", row.text());
    row.reason.iter().for_each(|reason| println!("  {reason}"));
    println!("project: {}", row.project);
    println!("place: {}", row.worktree.as_ref().map_or_else(|| "main checkout".into(), |path| path.display().to_string()));
    live.iter().for_each(|meta| println!("now: {}", meta.row()));
    unread.iter().filter(|m| !m.state.is_live()).for_each(|meta| println!("not read yet: {}", meta.row()));
    match last {
        None => println!("No conversation has ended yet."),
        Some(meta) => print!("--- last conversation\n{}\n{}", meta.row(), sub::outcome(meta, report.as_deref())),
    }
    Ok(())
}

/// 続きから始めるための記録を出す。対話の中では名前を省ける。task があれば、その Task のときのもの。
pub fn context(name: Option<&str>, task: Option<u64>, json: bool) -> Result<()> {
    let config = config::load()?;
    let state = State::locate()?;
    let here = state::env("MEME_FLOW_SLOT");
    let name = name.or(here.as_deref()).ok_or_else(|| misuse("Which slot? Write its name. List: mflw slot list"))?;
    let mut slot = load(&state, name)?;
    if let Some(task) = task {
        (slot.worktree, slot.task) = (recall(&state, &slot.project, Some(task))?, Some(task));
    }
    leave_missing(name, &mut slot);
    let context = build(&state, &config, name, &slot, &sessions_of(&state.sessions(), name))?;
    let warning = context::warning(&context);
    if json {
        println!("{}", json!({"context": context, "chars": context.chars().count(), "warning": warning}));
        return Ok(());
    }
    print!("{context}");
    if let Some(warning) = warning {
        eprintln!("{warning}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::sample;

    fn talk(id: &str, state: Status) -> Meta {
        Meta { kind: "slot".into(), mode: session::TALK.into(), slot: Some("web".into()), state, ..sample(id) }
    }

    fn slot(session: &str) -> Slot {
        Slot { project: "app".into(), session: Some(session.into()), ..Slot::default() }
    }

    #[test]
    fn the_state_comes_from_the_product_and_the_last_conversation() {
        let of = |state, activity| slot("s-1").status(&[talk("s-1", state)], activity).0;
        let live = [Some(Activity::Busy), Some(Activity::Idle), None].map(|activity| of(Status::Running, activity));
        assert_eq!(live, [Talk::Busy, Talk::Idle, Talk::Open]);
        assert_eq!([Status::Succeeded, Status::Stopped, Status::Failed, Status::Lost].map(|state| of(state, None)), [Talk::Stopped, Talk::Stopped, Talk::Failed, Talk::Failed]);
        let stuck = Slot { error: Some("mgtd failed".into()), ..slot("s-1") };
        assert_eq!(stuck.status(&[talk("s-1", Status::Stopped)], None), (Talk::Failed, Some("mgtd failed".into())));
        // 始め直せば、前の失敗は残らない
        assert_eq!(slot("s-2").status(&[talk("s-2", Status::Stopped), talk("s-1", Status::Failed)], None).0, Talk::Stopped);
    }

    #[test]
    fn a_worktree_is_held_by_one_slot() {
        let held = Slot { worktree: Some("/t/fix".into()), ..slot("s-1") };
        let slots = [("web".to_string(), held), ("api".to_string(), slot("s-2"))];
        assert_eq!(holder(&slots, "api", Path::new("/t/fix")), Some("web"));
        assert_eq!([holder(&slots, "web", Path::new("/t/fix")), holder(&slots, "api", Path::new("/t/other"))], [None, None]);
    }

    #[test]
    fn a_task_goes_back_to_the_worktree_it_used_last() {
        let dir = tempfile::tempdir().unwrap();
        let state = State { root: dir.path().join("state") };
        let tree = dir.path().join("fix");
        std::fs::create_dir(&tree).unwrap();
        remember(&state, &Slot { task: Some(7), worktree: Some(tree.clone()), ..slot("s-1") }).unwrap();
        remember(&state, &Slot { worktree: Some("/x".into()), ..slot("s-1") }).unwrap();
        let back = |project, task| recall(&state, project, task).unwrap();
        assert_eq!([back("app", Some(7)), back("app", Some(8)), back("other", Some(7)), back("app", None)], [Some(tree.clone()), None, None, None]);
        std::fs::remove_dir(&tree).unwrap();
        assert_eq!(back("app", Some(7)), None, "a folder that is gone is not used");
    }

    #[test]
    fn a_worktree_is_reused_or_made_from_what_exists() {
        let main = Path::new("/work/app");
        let tree = |path: &str, branch: &str, gone| Tree { path: path.into(), branch: Some(branch.into()), gone };
        let trees = [tree("/work/app", "main", false), tree("/else/fix", "fix", false), tree("/work/old", "old", true)];
        let make = |branch, local, remote| plan(main, branch, &trees, local, remote, "origin/main");
        assert!(make("main", true, true).unwrap_err().message.contains("main checkout"));
        assert_eq!(make("fix", true, false).unwrap(), Plan::Use("/else/fix".into()));
        let args = |branch, local, remote| match make(branch, local, remote).unwrap() {
            Plan::Add(_, args) => args.join(" "),
            Plan::Use(path) => panic!("{path:?}"),
        };
        assert_eq!(args("a/b", false, false), "worktree add --no-track -b a/b /work/app/.claude/worktrees/a/b origin/main");
        assert_eq!(args("new", false, true), "worktree add --track -b new /work/app/.claude/worktrees/new origin/new");
        assert_eq!(args("old", true, true), "worktree add -f /work/app/.claude/worktrees/old old");
    }

    #[test]
    fn a_session_starts_in_the_same_folder_of_the_worktree() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let (main, tree) = (base.join("app"), base.join("tree"));
        for folder in ["app/web", "app/ios", "tree/web"] {
            std::fs::create_dir_all(base.join(folder)).unwrap();
        }
        let of = |root: &str| inside(&tree, Some(&main), &main.join(root));
        assert_eq!([of(""), of("web"), of("ios")], [tree.clone(), tree.join("web"), tree.clone()]);
    }

    #[test]
    fn only_new_changes_in_the_main_checkout_are_pointed_out() {
        let files = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let warn = |now: &[&str]| appeared(&files(&["mine"]), &files(now), Path::new("/work/app"));
        assert_eq!([warn(&["mine"]), warn(&[])], [None, None]);
        assert!(warn(&["mine", "a"]).unwrap().contains("since this session began: a. To make a worktree"));
        assert!(warn(&["a", "b", "c", "d"]).unwrap().contains(": a, b, c and 1 more."));
    }

    #[test]
    fn unread_subs_are_those_nobody_looked_at() {
        let sub = |id: &str, state| Meta { slot: Some("web".into()), state, ..sample(id) };
        let read = Meta { seen_at: Some("now".into()), ..sub("s-1", Status::Succeeded) };
        let all = [talk("s-5", Status::Succeeded), sub("s-4", Status::Running), sub("s-3", Status::Failed), sub("s-2", Status::Stopped), read];
        assert_eq!(unread(&all).iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["s-4", "s-3"]);
    }

    #[test]
    fn the_last_session_of_the_same_task_comes_first() {
        let (a, b) = (Meta { task: Some(1), ..sample("s-2") }, Meta { task: Some(2), ..sample("s-1") });
        let past = [&a, &b];
        let id = |task| latest(&past, task).map(|m| m.id.as_str());
        assert_eq!([id(Some(2)), id(Some(3)), id(None)], [Some("s-1"), Some("s-2"), Some("s-2")]);
    }

    #[test]
    fn slots_are_saved_and_listed_by_name() {
        let dir = tempfile::tempdir().unwrap();
        let state = State { root: dir.path().into() };
        assert!(load(&state, "web").unwrap_err().message.contains("mflw slot list"));
        for name in ["web", "api"] {
            save(&state, name, &slot("s-1")).unwrap();
        }
        drop(lock(&state, "web").unwrap());
        assert_eq!(all(&state).unwrap().iter().map(|(name, _)| name.as_str()).collect::<Vec<_>>(), ["api", "web"]);
        assert_eq!(load(&state, "web").unwrap(), slot("s-1"));
        for wrong in ["a.b", "a/b", "-a", ""] {
            assert_eq!(check_name(wrong).unwrap_err().code, 2, "{wrong}");
        }
    }

    #[test]
    fn git_is_not_asked_again_for_a_while() {
        let (mut known, began) = (HashMap::new(), Instant::now());
        let mut get = |after, answer| kept(&mut known, Path::new("/a"), began + after, || answer);
        assert_eq!([get(Duration::ZERO, 1), get(KEEP / 2, 2), get(KEEP, 3)], [1, 1, 3]);
    }

    #[test]
    fn a_row_shows_only_what_there_is() {
        let row = |task, branch: Option<&str>, subs, main_dirty| Row {
            name: "web".into(),
            project: "app".into(),
            state: Talk::Idle,
            context: None,
            reason: None,
            task,
            worktree: branch.map(|_| "/t/fix".into()),
            branch: branch.map(str::to_string),
            subs,
            main_dirty,
            session: None,
            tmux: "mf-web".into(),
            pane: None,
        };
        assert_eq!(row(None, None, 0, false).text(), "web  idle");
        assert_eq!(row(None, None, 1, false).text(), "web  idle  1 sub running");
        assert_eq!(row(Some(7), Some("fix/agg"), 2, true).text(), "web  idle  #7  fix/agg  2 subs running  main dirty");
    }
}
