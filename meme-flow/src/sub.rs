//! sub コマンド。1つの依頼で起動し、報告して終わるセッション。

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::cli::{Mode, Start};
use crate::error::{At, Result, failed, misuse};
use crate::product::Product;
use crate::session::{self, Meta, Status};
use crate::state::{self, State};
use crate::{clock, config, git, process, supervise};

const COMMON: &str = include_str!("../prompts/common.md");
const ROLE: &str = include_str!("../prompts/sub.md");
const DONE: &str = "# 完了条件";
const RECENT: usize = 20;
const FILES: usize = 50;
/// これを超えたら、依頼を分けるよう出す(1回の呼び出しの入力トークン)
const LARGE_CONTEXT: u64 = 100_000;

pub fn start(args: Start, json: bool) -> Result<()> {
    let title = args.title.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() {
        return Err(misuse("--title is empty."));
    }
    let request = read_request(&args.file)?;
    if !request.lines().any(|line| line.starts_with(DONE)) {
        return Err(misuse(format!("The request has no line that starts with \"{DONE}\". Write what must be true for the work to be done.")));
    }
    let cwd = args.cwd.unwrap_or_else(|| PathBuf::from("."));
    let cwd = cwd.canonicalize().map_err(|e| misuse(format!("{}: {e}", cwd.display())))?;
    if !cwd.is_dir() {
        return Err(misuse(format!("Not a folder: {}", cwd.display())));
    }
    let config = config::load()?;
    let product = config.sub.product.as_deref().map_or(Ok(Product::DEFAULT), Product::parse)?;
    if process::find(product.program()).is_none() {
        return Err(failed(format!("{} is not in PATH. Check: mflw doctor", product.program())));
    }
    let place = git::place(&cwd);
    if let (Mode::Edit, Some(git::Place { linked: false, top, .. })) = (args.mode, &place) {
        let name = top.file_name().unwrap_or_default().to_string_lossy();
        return Err(misuse(format!(
            "{0} is the main checkout. Edit in a worktree: git -C {0} worktree add ../{name}-BRANCH -b BRANCH\nThen add: --cwd {1}-BRANCH",
            top.display(),
            top.display()
        )));
    }

    let state = State::locate()?;
    // 同じ場所での二重の起動を、調べてから記録するまでの間にも防ぐ
    let lock = state.lock("sub.lock")?;
    if matches!(args.mode, Mode::Edit)
        && let Some(other) = editing(&state, &workspace(&cwd))
    {
        return Err(failed(format!("{other} is already editing {}. Wait: mflw sub wait {other}", cwd.display())));
    }
    let (branch, head) = if place.is_some() { git::head(&cwd) } else { (None, None) };
    let env = |name| std::env::var(name).ok().filter(|v| !v.is_empty());
    let meta = Meta {
        v: 1,
        id: session::new_id(),
        kind: "sub".into(),
        parent: env("MEME_FLOW_PARENT"),
        parent_session: env("MEME_FLOW_SESSION"),
        project: config.project_at(&cwd).map(|(name, _)| name.to_string()),
        task: args.task,
        title,
        product: product.name().into(),
        model: args.model.or(config.sub.model).unwrap_or_else(|| product.default_model().into()),
        mode: if matches!(args.mode, Mode::Edit) { "edit" } else { "read" }.into(),
        cwd,
        product_session: uuid::Uuid::new_v4().to_string(),
        repo: place.map(|p| p.main.unwrap_or(p.common)),
        branch,
        head_before: head,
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
        received_at: None,
        seen_at: None,
    };
    let dir = state.dir(Path::new("sessions").join(&meta.id))?;
    state::replace(&dir.join("request.md"), request.as_bytes())?;
    state::replace(&dir.join("context.md"), context(&meta, &request).as_bytes())?;
    state.save(&meta)?;
    drop(lock);

    if let Err(error) = supervise::spawn(&state, &meta.id) {
        let ended_at = Some(clock::rfc3339(clock::now()));
        state.save(&Meta { state: Status::Failed, error: Some(error.message.clone()), ended_at, ..meta })?;
        return Err(error);
    }
    if json {
        println!("{}", json!({"id": meta.id}));
    } else {
        println!("{}", meta.id);
    }
    Ok(())
}

fn read_request(path: &Path) -> Result<String> {
    let mut bytes = Vec::new();
    if path == Path::new("-") {
        std::io::stdin().read_to_end(&mut bytes).map_err(|e| failed(format!("Cannot read standard input: {e}")))?;
    } else {
        bytes = std::fs::read(path).map_err(|e| misuse(format!("{}: {e}", path.display())))?;
    }
    String::from_utf8(bytes).map_err(|_| misuse("The request is not UTF-8."))
}

/// 変わりにくいものを前に、毎回変わる値を後ろに置く。
fn context(meta: &Meta, request: &str) -> String {
    let mut text = format!("{COMMON}\n{ROLE}\n# 依頼: {}\n\n{}\n\n# この実行\n\n", meta.title, request.trim_end());
    let mode = if meta.mode == "edit" { "edit(作業場所の中を変えてよい)" } else { "read(ファイルを変えない)" };
    text.push_str(&format!("- 作業の種類: {mode}\n- 作業場所: {}\n", meta.cwd.display()));
    if let Some(project) = &meta.project {
        text.push_str(&format!("- Project: {project}\n"));
    }
    if let Some(task) = meta.task {
        text.push_str(&format!("- Task: {task}(`mgtd task view {task}` で読む)\n"));
    }
    text.push_str(&format!("- 今日の日付: {}\n- セッション: {}\n", &meta.started_at[..10], meta.id));
    text
}

/// 変更がぶつかる範囲。git の作業場所ならその一番上、そうでなければそのフォルダ。
fn workspace(cwd: &Path) -> PathBuf {
    git::place(cwd).and_then(|p| p.top.canonicalize().ok()).unwrap_or_else(|| cwd.to_path_buf())
}

/// 同じ場所(または、その中か外)を変更しているセッション。見届けるプロセスが落ちても、製品が残っていれば数える。
fn editing(state: &State, place: &Path) -> Option<String> {
    let overlaps = |other: PathBuf| other.starts_with(place) || place.starts_with(other);
    let busy = |meta: &Meta| match meta.state {
        Status::Lost => meta.pid.is_some_and(|pid| !process::left_behind(pid).is_empty()),
        status => status.is_live(),
    };
    state.sessions().into_iter().find(|m| m.mode == "edit" && busy(m) && overlaps(workspace(&m.cwd))).map(|m| m.id)
}

pub fn wait(ids: &[String], timeout: u64, json: bool) -> Result<()> {
    let state = State::locate()?;
    for id in ids {
        state.session(id)?;
    }
    let since = Instant::now();
    let mut ended: Vec<Option<Meta>> = vec![None; ids.len()];
    loop {
        for (id, slot) in ids.iter().zip(&mut ended).filter(|(_, slot)| slot.is_none()) {
            *slot = Some(state.load(id)?).filter(|meta| !meta.state.is_live());
        }
        if ended.iter().all(Option::is_some) || since.elapsed() >= Duration::from_secs(timeout) {
            break;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let metas = ids.iter().zip(ended).map(|(id, meta)| meta.map_or_else(|| state.load(id), Ok)).collect::<Result<Vec<_>>>()?;
    if json {
        println!("{}", metas.iter().map(|meta| facts(&state, meta)).collect::<Value>());
        return Ok(());
    }
    for (at, meta) in metas.iter().enumerate() {
        if at > 0 {
            println!();
        }
        println!("{}", row(meta));
        if !meta.state.is_live() {
            print_result(&state, meta);
        }
    }
    let left = metas.iter().filter(|m| m.state.is_live()).count();
    if left > 0 {
        println!("\n{left} still running after {timeout}s. Wait again: mflw sub wait ID...");
    }
    Ok(())
}

pub fn show(id: &str, request: bool, json: bool) -> Result<()> {
    let state = State::locate()?;
    let meta = state.load(id)?;
    let dir = state.session(id)?;
    if request {
        let path = dir.join("request.md");
        let text = std::fs::read_to_string(&path).at(&path)?;
        if json {
            println!("{}", json!({"id": id, "request": text}));
        } else {
            println!("{}", text.trim_end());
        }
        return Ok(());
    }
    if json {
        println!("{}", facts(&state, &meta));
        return Ok(());
    }
    println!("{}", row(&meta));
    let project = meta.project.as_deref().unwrap_or("none");
    println!("mode: {} | project: {project} | branch: {}", meta.mode, meta.branch.as_deref().unwrap_or("none"));
    println!("cwd: {}", meta.cwd.display());
    if let Some(usage) = meta.usage {
        println!(
            "tokens: input {}, cache write {}, cache read {}, output {} | peak context {}",
            usage.input, usage.cache_write, usage.cache_read, usage.output, meta.peak_context
        );
    }
    if let (Some(before), Some(after)) = (&meta.head_before, &meta.head_after)
        && before != after
    {
        println!("HEAD moved: {before} -> {after}");
    }
    if let Some(files) = changed(&meta) {
        println!("--- uncommitted files now ({})", files.len());
        files.iter().take(FILES).for_each(|file| println!("{file}"));
        if files.len() > FILES {
            println!("{FILES} of {} shown. All: git -C {} status --porcelain", files.len(), meta.cwd.display());
        }
    }
    print_result(&state, &meta);
    println!("--- records\n{}", dir.display());
    Ok(())
}

pub fn list(all: bool, json: bool) -> Result<()> {
    let subs: Vec<_> = State::locate()?.sessions().into_iter().filter(|m| m.kind == "sub").collect();
    let total = subs.len();
    let mut ended = 0;
    let shown = subs.iter().filter(|meta| {
        let live = meta.state.is_live();
        ended += usize::from(!live);
        all || live || ended <= RECENT
    });
    let shown: Vec<_> = shown.collect();
    if json {
        println!("{}", shown.iter().map(|meta| json!(meta)).collect::<Value>());
        return Ok(());
    }
    shown.iter().for_each(|meta| println!("{}", row(meta)));
    if total == 0 {
        println!("No subs. Start one: mflw sub start --title TITLE --mode read --file PATH");
    } else if shown.len() < total {
        println!("{} of {total} shown. Next: --all", shown.len());
    }
    Ok(())
}

pub fn stop(id: &str, json: bool) -> Result<()> {
    let state = State::locate()?;
    let since = Instant::now();
    let mut asked = false;
    let (meta, changed_now) = loop {
        let mut meta = state.load(id)?;
        match (meta.state, meta.pid) {
            (Status::Lost, pid) => {
                // 見届けるプロセスが落ちて残った製品を止め、代わりに記録を閉じる
                process::end(&pid.map(process::left_behind).unwrap_or_default(), Duration::from_secs(7));
                (meta.state, meta.ended_at) = (Status::Stopped, Some(clock::rfc3339(clock::now())));
                state.save(&meta)?;
                break (meta, true);
            }
            (status, Some(pid)) if status.is_live() && !asked => asked = process::signal(pid, libc::SIGTERM),
            (status, _) if !status.is_live() => break (meta, asked),
            _ => {}
        }
        if since.elapsed() > Duration::from_secs(30) {
            return Err(failed(format!("{id} did not stop in 30s. Check: mflw sub show {id}")));
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    if json {
        println!("{}", json!(meta));
    } else if changed_now {
        println!("{}", row(&meta));
    } else {
        println!("Already ended.\n{}", row(&meta));
    }
    Ok(())
}

/// 1行に1つ。
fn row(meta: &Meta) -> String {
    let task = meta.task.map(|id| format!("  #{id}")).unwrap_or_default();
    format!("{}  {}  {}  {}/{}{task}  {}", meta.id, meta.state.name(), clock::span(meta.took()), meta.product, meta.model, meta.title)
}

fn print_result(state: &State, meta: &Meta) {
    if meta.peak_context > LARGE_CONTEXT {
        println!("Large context: {} tokens at the peak. Split the request into smaller ones.", meta.peak_context);
    }
    if meta.state == Status::Lost {
        println!("The supervisor is gone. Close the record: mflw sub stop {}", meta.id);
    }
    if let Some(error) = &meta.error {
        println!("error: {error}");
    }
    match report(state, meta) {
        Some(report) => println!("--- report\n{}", report.trim_end()),
        None if meta.state.is_live() => println!("No report yet."),
        None => println!("No report."),
    }
}

fn report(state: &State, meta: &Meta) -> Option<String> {
    std::fs::read_to_string(state.session(&meta.id).ok()?.join("report.md")).ok()
}

/// edit の作業場所で、commit されていないファイル。
fn changed(meta: &Meta) -> Option<Vec<String>> {
    let text = (meta.mode == "edit").then(|| git::ask(&meta.cwd, &["status", "--porcelain"]))??;
    Some(text.lines().map(str::to_string).collect())
}

fn facts(state: &State, meta: &Meta) -> Value {
    let mut value = json!(meta);
    value["report"] = json!(report(state, meta));
    value["changed_files"] = json!(changed(meta));
    value["large_context"] = json!(meta.peak_context > LARGE_CONTEXT);
    value["records"] = json!(state.session(&meta.id).ok());
    value
}
