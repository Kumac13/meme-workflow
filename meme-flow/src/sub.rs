//! sub コマンド。1つの依頼で起動し、報告して終わるセッション。

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::cli::{Mode, Start};
use crate::config::{self, Config};
use crate::error::{At, Result, failed, misuse};
use crate::git::{self, Place};
use crate::process::{self, Process};
use crate::product::Product;
use crate::session::{self, Meta, Status};
use crate::state::{self, State};
use crate::{clock, context, slot, supervise};

const ROLE: &str = include_str!("../prompts/sub.md");
/// 終わるのを待つ時間の既定(秒)
pub const WAIT: u64 = 100;
/// 1つの場所を編集する AI を1つにするための鍵。調べてから記録するまでの間、持つ
pub const PLACE: &str = "place.lock";
const RECENT: usize = 20;
const FILES: usize = 50;
/// これを超えたら、依頼を分けるよう出す(1回の呼び出しの入力トークン)
const LARGE_CONTEXT: u64 = 100_000;

pub fn start(args: Start, json: bool) -> Result<()> {
    let request = match (&args.request, &args.file) {
        (Some(text), _) => text.clone(),
        (None, Some(path)) => read_request(path)?,
        (None, None) => return Err(misuse("No request. Write it as an argument, or use --file PATH")),
    };
    let cwd = args.cwd.clone().unwrap_or_else(|| PathBuf::from("."));
    let cwd = cwd.canonicalize().map_err(|e| misuse(format!("{}: {e}", cwd.display())))?;
    let config = config::load()?;
    let facts = Facts {
        place: git::place(&cwd),
        head: git::head(&cwd),
        cwd,
        id: session::new_id(),
        product_session: uuid::Uuid::new_v4().to_string(),
        now: clock::now(),
        slot: state::env("MEME_FLOW_SLOT"),
        launched_by: state::env("MEME_FLOW_SESSION"),
    };
    let meta = draft(&args, &request, &config, facts)?;
    let program = Product::parse(&meta.product)?.program();
    process::find(program).ok_or_else(|| failed(format!("{program} is not in PATH. Check: mflw doctor")))?;

    let state = State::locate()?;
    let lock = state.lock(PLACE)?;
    if meta.mode == "edit" {
        may_edit(&workspace(&meta.cwd), &edits(&state), &slot::talking(&state)?)?;
    }
    let dir = state.dir(Path::new("sessions").join(&meta.id))?;
    state::replace(&dir.join("request.md"), request.as_bytes())?;
    state::replace(&dir.join("context.md"), compose(&meta, &request).as_bytes())?;
    state.save(&meta)?;
    drop(lock);

    if let Err(error) = supervise::spawn(&state, &meta.id) {
        let ended_at = Some(clock::rfc3339(clock::now()));
        state.save(&Meta { state: Status::Failed, error: Some(error.message.clone()), ended_at, ..meta })?;
        return Err(error);
    }
    if args.wait {
        return wait(&[meta.id], WAIT, json);
    }
    if json {
        println!("{}", json!({"id": meta.id}));
    } else {
        println!("{}", meta.id);
    }
    Ok(())
}

/// 引数のほかに、起動のときに調べておくこと。
struct Facts {
    cwd: PathBuf,
    place: Option<Place>,
    head: (Option<String>, Option<String>),
    id: String,
    product_session: String,
    now: i64,
    slot: Option<String>,
    launched_by: Option<String>,
}

/// 引数と依頼を確かめ、始める前の記録を作る。
fn draft(args: &Start, request: &str, config: &Config, facts: Facts) -> Result<Meta> {
    if request.trim().is_empty() {
        return Err(misuse("The request is empty."));
    }
    let title = args.title.as_ref().map_or_else(|| context::first_line(request), |title| title.split_whitespace().collect::<Vec<_>>().join(" "));
    if title.is_empty() {
        return Err(misuse("--title is empty."));
    }
    if !facts.cwd.is_dir() {
        return Err(misuse(format!("Not a folder: {}", facts.cwd.display())));
    }
    if let (Mode::Edit, Some(Place { linked: false, top, .. })) = (args.mode, &facts.place) {
        let (root, name) = (top.display(), top.file_name().unwrap_or_default().to_string_lossy());
        return Err(misuse(format!(
            "{root} is the main checkout. Edit in a worktree: git -C {root} worktree add ../{name}-BRANCH -b BRANCH\nThen add: --cwd {root}-BRANCH"
        )));
    }
    let product = args.product.as_ref().or(config.sub.product.as_ref()).map_or(Ok(Product::DEFAULT), |name| Product::parse(name))?;
    let model = args.model.as_ref().or_else(|| config.sub.models.get(product.name()));
    // 製品に任せると、気付かないうちに高いモデルで動くことがある
    let model = model.ok_or_else(|| {
        let (name, path) = (product.name(), config::path().map_or_else(|_| "the config".into(), |path| path.display().to_string()));
        misuse(format!("No model is set for {name}. Write {name} = \"MODEL\" under [sub.models] in {path}, or use --model MODEL"))
    })?;
    let project = config.project_at(&facts.cwd, facts.place.as_ref()).map(|(name, _)| name.to_string());
    let (branch, head_before) = facts.head;
    Ok(Meta {
        v: 1,
        id: facts.id,
        kind: "sub".into(),
        slot: facts.slot,
        launched_by: facts.launched_by,
        project,
        task: args.task,
        title,
        product: product.name().into(),
        model: model.clone(),
        mode: if matches!(args.mode, Mode::Edit) { "edit" } else { "read" }.into(),
        cwd: facts.cwd,
        product_session: facts.product_session,
        repo: facts.place.map(|p| p.main.unwrap_or(p.common)),
        branch,
        head_before,
        head_after: None,
        pid: None,
        pid_started: None,
        state: Status::Starting,
        exit_code: None,
        error: None,
        started_at: clock::rfc3339(facts.now),
        ended_at: None,
        usage: None,
        peak_context: 0,
        seen_at: None,
    })
}

/// 変更がぶつかる範囲。git の作業場所ならその一番上、そうでなければそのフォルダ。
fn workspace(cwd: &Path) -> PathBuf {
    git::place(cwd).map_or_else(|| cwd.to_path_buf(), |place| place.top)
}

/// 今、変更をしているセッションと、その範囲。
fn edits(state: &State) -> Vec<(String, PathBuf)> {
    let processes = process::table();
    let busy = state.sessions().into_iter().filter(|meta| is_editing(meta, &processes));
    busy.map(|meta| (meta.id, workspace(&meta.cwd))).collect()
}

/// 見届けるプロセスが落ちても、製品が残っていれば、変更をしているとみなす。
fn is_editing(meta: &Meta, processes: &[Process]) -> bool {
    let orphaned = || meta.pid.is_some_and(|pid| !process::left_behind(processes, pid).is_empty());
    meta.mode == "edit" && (meta.state.is_live() || (meta.state == Status::Lost && orphaned()))
}

/// place を変更している sub。
pub fn editing(state: &State, place: &Path) -> Option<String> {
    overlapping(place, &edits(state)).map(str::to_string)
}

/// 同じ場所か、その中か外にあるもの。
fn overlapping<'a>(place: &Path, others: &'a [(String, PathBuf)]) -> Option<&'a str> {
    others.iter().find(|(_, other)| other.starts_with(place) || place.starts_with(other)).map(|(name, _)| name.as_str())
}

/// 同じ場所で、変更している sub か、対話が動いていれば断る。talks は、対話が動いている slot と、その worktree。
fn may_edit(place: &Path, edits: &[(String, PathBuf)], talks: &[(String, PathBuf)]) -> Result<()> {
    if let Some(other) = overlapping(place, edits) {
        return Err(failed(format!("{other} is already editing {}. Check: mflw sub show {other}", place.display())));
    }
    match overlapping(place, talks) {
        Some(slot) => Err(failed(format!("The conversation of the slot {slot} is editing {}. Edit there, or use another worktree.", place.display()))),
        None => Ok(()),
    }
}

/// slot の対話が、その slot から起動した sub の結果を読んだら、次のコンテクストに出さない。
fn mark_seen(state: &State, metas: &[Meta]) -> Result<()> {
    let Some(reader) = state::env("MEME_FLOW_SESSION").and_then(|id| state.load(&id).ok()) else { return Ok(()) };
    let now = clock::rfc3339(clock::now());
    metas.iter().filter(|meta| is_news(meta, &reader)).try_for_each(|meta| state.save(&Meta { seen_at: Some(now.clone()), ..meta.clone() }))
}

fn is_news(meta: &Meta, reader: &Meta) -> bool {
    reader.is_talk() && reader.slot.is_some() && meta.slot == reader.slot && meta.is_sub() && !meta.state.is_live() && meta.state != Status::Lost && meta.seen_at.is_none()
}

pub fn read_request(path: &Path) -> Result<String> {
    let mut bytes = Vec::new();
    if path == Path::new("-") {
        std::io::stdin().read_to_end(&mut bytes).map_err(|e| failed(format!("Cannot read standard input: {e}")))?;
    } else {
        bytes = std::fs::read(path).map_err(|e| misuse(format!("{}: {e}", path.display())))?;
    }
    String::from_utf8(bytes).map_err(|_| misuse("The request is not UTF-8."))
}

/// 変わりにくいものを前に、毎回変わる値を後ろに置く。雑用なので、Article は渡さない。
fn compose(meta: &Meta, request: &str) -> String {
    let mut text = format!("{}\n{ROLE}\n# 依頼: {}\n\n{}\n\n# この実行\n\n", context::COMMON, meta.title, request.trim_end());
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

pub fn wait(ids: &[String], timeout: u64, json: bool) -> Result<()> {
    let state = State::locate()?;
    let limit = Duration::from_secs(timeout);
    let since = Instant::now();
    let load = || ids.iter().map(|id| state.load(id)).collect::<Result<Vec<_>>>();
    let mut metas = load()?;
    while keeps_waiting(&metas, since.elapsed(), limit) {
        process::pause(Duration::from_millis(250));
        metas = load()?;
    }
    mark_seen(&state, &metas)?;
    if json {
        println!("{}", metas.iter().map(|meta| facts(&state, meta, changed(meta))).collect::<Value>());
        return Ok(());
    }
    let parts = metas.iter().map(|meta| format!("{}\n{}", meta.row(), outcome(meta, report(&state, meta).as_deref())));
    print!("{}", parts.collect::<Vec<_>>().join("\n"));
    if let Some(line) = unfinished(&metas, timeout) {
        println!("\n{line}");
    }
    Ok(())
}

/// 時間までに終わらなかったものと、続けて待つコマンド。
fn unfinished(metas: &[Meta], timeout: u64) -> Option<String> {
    let ids: Vec<_> = metas.iter().filter(|m| m.state.is_live()).map(|m| m.id.as_str()).collect();
    (!ids.is_empty()).then(|| format!("{} still running after {timeout}s. Wait again: mflw sub wait {}", ids.len(), ids.join(" ")))
}

fn keeps_waiting(metas: &[Meta], waited: Duration, limit: Duration) -> bool {
    waited < limit && metas.iter().any(|m| m.state.is_live())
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
    mark_seen(&state, std::slice::from_ref(&meta))?;
    let files = changed(&meta);
    if json {
        println!("{}", facts(&state, &meta, files));
    } else {
        print!("{}", details(&meta, &files));
        print!("{}--- records\n{}\n", outcome(&meta, report(&state, &meta).as_deref()), dir.display());
    }
    Ok(())
}

/// 状態、場所、トークン、変更したファイル。
fn details(meta: &Meta, files: &Files) -> String {
    let (project, branch) = (meta.project.as_deref().unwrap_or("none"), meta.branch.as_deref().unwrap_or("none"));
    let mut lines = vec![
        meta.row(),
        format!("mode: {} | project: {project} | branch: {branch}", meta.mode),
        format!("cwd: {}", meta.cwd.display()),
    ];
    if let Some(u) = meta.usage {
        lines.push(format!("tokens: {} | peak context {}", u.text(), meta.peak_context));
    }
    if let (Some(before), Some(after)) = (&meta.head_before, &meta.head_after)
        && before != after
    {
        lines.push(format!("HEAD moved: {before} -> {after}"));
    }
    match files {
        _ if meta.mode != "edit" => {}
        Err(reason) => lines.push(format!("--- uncommitted files now: unknown ({reason})")),
        Ok(files) => {
            lines.push(format!("--- uncommitted files now ({})", files.len()));
            lines.extend(files.iter().take(FILES).cloned());
            if files.len() > FILES {
                lines.push(format!("{FILES} of {} shown. All: git -C {} status --porcelain", files.len(), meta.cwd.display()));
            }
        }
    }
    lines.join("\n") + "\n"
}

pub fn list(all: bool, json: bool) -> Result<()> {
    let subs: Vec<_> = State::locate()?.sessions().into_iter().filter(|m| m.kind == "sub").collect();
    let shown = recent(&subs, all);
    if json {
        println!("{}", json!(shown));
        return Ok(());
    }
    shown.iter().for_each(|meta| println!("{}", meta.row()));
    if subs.is_empty() {
        println!("No subs. Start one: mflw sub start REQUEST");
    } else if shown.len() < subs.len() {
        println!("{} of {} shown. Next: --all", shown.len(), subs.len());
    }
    Ok(())
}

/// 動いているものと、終わったもののうち新しい RECENT 件。subs は新しい順。
fn recent(subs: &[Meta], all: bool) -> Vec<&Meta> {
    let oldest = subs.iter().filter(|m| !m.state.is_live()).nth(RECENT).map(|m| &m.id);
    let cut = subs.iter().position(|m| Some(&m.id) == oldest).unwrap_or(subs.len());
    subs.iter().enumerate().filter(|(at, m)| all || *at < cut || m.state.is_live()).map(|(_, m)| m).collect()
}

/// sub stop が、次にすること。
#[derive(Debug, PartialEq)]
enum Stop {
    /// 見届けるプロセスに、止めるよう伝える
    Ask(i32),
    Wait,
    /// 見届けるプロセスがいないので、残った製品を止め、代わりに記録を閉じる
    Close,
    Done,
    GiveUp,
}

fn stopping(meta: &Meta, asked: bool, waited: Duration) -> Stop {
    match (meta.state, meta.pid) {
        (Status::Lost, _) => Stop::Close,
        (state, _) if !state.is_live() => Stop::Done,
        _ if waited > Duration::from_secs(30) => Stop::GiveUp,
        (_, Some(pid)) if !asked => Stop::Ask(pid),
        _ => Stop::Wait,
    }
}

pub fn stop(id: &str, json: bool) -> Result<()> {
    let state = State::locate()?;
    let before = state.load(id)?;
    let ended_before = !before.state.is_live() && before.state != Status::Lost;
    let meta = halt(&state, id)?;
    if json {
        println!("{}", json!(meta));
    } else {
        println!("{}{}", if ended_before { "Already ended.\n" } else { "" }, meta.row());
    }
    Ok(())
}

/// セッションを止めて、終わりの記録を返す。
pub fn halt(state: &State, id: &str) -> Result<Meta> {
    let since = Instant::now();
    let mut asked = false;
    let mut meta = state.load(id)?;
    loop {
        match stopping(&meta, asked, since.elapsed()) {
            Stop::Ask(pid) => {
                process::signal(pid, libc::SIGTERM);
                asked = true;
            }
            Stop::Wait => process::pause(Duration::from_millis(100)),
            Stop::Close => {
                let left = process::left_behind(&process::table(), meta.pid.unwrap_or(0));
                process::end(&left, Duration::from_secs(7));
                supervise::salvage(state, &mut meta);
                state.save(&Meta { state: Status::Stopped, ended_at: Some(clock::rfc3339(clock::now())), ..meta })?;
            }
            Stop::Done => return Ok(meta),
            Stop::GiveUp => return Err(failed(format!("{id} did not stop in 30s. Check: mflw sub show {id}"))),
        }
        meta = state.load(id)?;
    }
}

/// 注意、失敗の理由、報告。
pub fn outcome(meta: &Meta, report: Option<&str>) -> String {
    let mut lines = Vec::new();
    if meta.peak_context > LARGE_CONTEXT {
        lines.push(format!("Large context: {} tokens at the peak. Split the request into smaller ones.", meta.peak_context));
    }
    if meta.state == Status::Lost {
        lines.push(format!("The supervisor is gone. Close the record: mflw sub stop {}", meta.id));
    }
    lines.extend(meta.error.as_ref().map(|error| format!("error: {error}")));
    lines.push(match report {
        Some(report) => format!("--- report\n{}", report.trim_end()),
        None if meta.state.is_live() => "No report yet.".into(),
        None => "No report.".into(),
    });
    lines.join("\n") + "\n"
}

pub fn report(state: &State, meta: &Meta) -> Option<String> {
    std::fs::read_to_string(state.session(&meta.id).ok()?.join("report.md")).ok()
}

/// commit されていないファイル。調べられなければ、その理由。
type Files = std::result::Result<Vec<String>, &'static str>;

fn changed(meta: &Meta) -> Files {
    let status = (meta.mode == "edit").then(|| git::ask(&meta.cwd, &["status", "--porcelain"])).flatten();
    read_status(status.as_deref(), meta.cwd.is_dir())
}

/// 調べられなかったことを、0件と区別する。
fn read_status(status: Option<&str>, exists: bool) -> Files {
    match (status, exists) {
        (Some(text), _) => Ok(text.lines().map(str::to_string).collect()),
        (None, false) => Err("the folder is gone"),
        (None, true) => Err("git status is not available there"),
    }
}

fn facts(state: &State, meta: &Meta, files: Files) -> Value {
    let mut value = json!(meta);
    value["report"] = json!(report(state, meta));
    value["changed_files"] = json!(files.ok());
    value["large_context"] = json!(meta.peak_context > LARGE_CONTEXT);
    value["records"] = json!(state.session(&meta.id).ok());
    value
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::sample;

    const REQUEST: &str = "テストを流し、失敗だけ報告\n\n遅いものは飛ばす\n";

    fn args(mode: Mode) -> Start {
        Start { request: None, file: None, title: None, mode, cwd: None, task: Some(2377), product: None, model: None, wait: false }
    }

    fn with_model() -> Config {
        Config { sub: config::Sub { models: [("claude".to_string(), "haiku".to_string())].into(), ..Default::default() }, ..Config::default() }
    }

    fn facts_at(cwd: &Path, place: Option<Place>) -> Facts {
        let head = (Some("fix".into()), Some("abc".into()));
        Facts { cwd: cwd.into(), place, head, id: "s-1".into(), product_session: "u".into(), now: 0, slot: None, launched_by: None }
    }

    fn place(top: &Path, linked: bool) -> Option<Place> {
        Some(Place { top: top.into(), main: Some("/work/app".into()), common: "/work/app/.git".into(), linked })
    }

    #[test]
    fn a_request_alone_is_enough_when_the_product_has_a_model() {
        let dir = tempfile::tempdir().unwrap();
        let try_with = |args: Start, request: &str, config: &Config| draft(&args, request, config, facts_at(dir.path(), None));
        let config = with_model();
        let meta = try_with(args(Mode::Read), REQUEST, &config).unwrap();
        assert_eq!((meta.title.as_str(), meta.model.as_str(), meta.repo), ("テストを流し、失敗だけ報告", "haiku", None));

        // 引数を、設定より先に使う
        let chosen = Start { title: Some("原因を\n 調べる".into()), model: Some("opus".into()), ..args(Mode::Read) };
        let meta = try_with(chosen, REQUEST, &config).unwrap();
        assert_eq!((meta.title.as_str(), meta.model.as_str()), ("原因を 調べる", "opus"));

        // 設定に無い製品は、モデルを選ばずに断る
        let none = Config::default();
        let refused = try_with(args(Mode::Read), REQUEST, &none).unwrap_err();
        assert!(refused.code == 2 && refused.message.contains("claude = \"MODEL\" under [sub.models]"), "{}", refused.message);
        assert!(try_with(Start { model: Some("opus".into()), ..args(Mode::Read) }, REQUEST, &none).is_ok());
        assert!(try_with(Start { product: Some("claude".into()), ..args(Mode::Read) }, REQUEST, &config).is_ok());
        assert!(try_with(Start { product: Some("x".into()), ..args(Mode::Read) }, REQUEST, &config).unwrap_err().message.contains("Unknown product"));

        assert_eq!(try_with(args(Mode::Read), " \n", &config).unwrap_err().code, 2);
        assert_eq!(try_with(Start { title: Some(" ".into()), ..args(Mode::Read) }, REQUEST, &config).unwrap_err().code, 2);
    }

    #[test]
    fn edits_are_refused_in_the_main_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let config = with_model();
        let try_in = |mode, place| draft(&args(mode), REQUEST, &config, facts_at(dir.path(), place));
        assert!(try_in(Mode::Edit, place(dir.path(), false)).unwrap_err().message.contains("worktree add"));
        assert!(try_in(Mode::Read, place(dir.path(), false)).is_ok());
        assert!(try_in(Mode::Edit, None).is_ok());
        let meta = try_in(Mode::Edit, place(dir.path(), true)).unwrap();
        assert_eq!((meta.repo, meta.branch), (Some("/work/app".into()), Some("fix".into())));
    }

    #[test]
    fn only_one_edit_runs_in_a_place() {
        let busy = [("s-0".to_string(), PathBuf::from("/trees/fix"))];
        let try_in = |place: &str| may_edit(Path::new(place), &busy, &[]);
        assert!(try_in("/trees/fix").unwrap_err().message.contains("s-0"));
        assert!(try_in("/trees").is_err() && try_in("/trees/fix-2").is_ok());
        let talks = [("web".to_string(), PathBuf::from("/trees/talk"))];
        assert!(may_edit(Path::new("/trees/talk"), &busy, &talks).unwrap_err().message.contains("slot web"));
        assert!(may_edit(Path::new("/trees/other"), &busy, &talks).is_ok());
    }

    #[test]
    fn only_the_talk_that_started_a_sub_reads_its_news() {
        let of = |slot: &str| Meta { slot: Some(slot.into()), ..sample("s-1") };
        let reader = Meta { mode: "talk".into(), kind: "slot".into(), ..of("web") };
        assert!(is_news(&of("web"), &reader) && !is_news(&of("api"), &reader));
        assert!(!is_news(&of("web"), &of("web")), "another sub is not the talk");
        assert!(!is_news(&Meta { state: Status::Running, ..of("web") }, &reader) && !is_news(&Meta { seen_at: Some("now".into()), ..of("web") }, &reader));
    }

    #[test]
    fn the_context_goes_from_stable_to_changing() {
        let meta = Meta { task: Some(2377), project: Some("gtd".into()), ..sample("s-20270102-153012-4f2a") };
        let text = compose(&meta, REQUEST);
        let at = |part: &str| text.find(part).unwrap_or_else(|| panic!("{part}"));
        assert!(at(context::COMMON) < at(ROLE) && at(ROLE) < at(REQUEST.trim_end()) && at(REQUEST.trim_end()) < at("- Project: gtd\n"));
        assert!(at("- Project: gtd\n") < at("mgtd task view 2377") && at("mgtd task view 2377") < at(&meta.id));
    }

    #[test]
    fn waiting_ends_at_the_limit_or_when_all_ended() {
        let running = Meta { state: Status::Running, ..sample("s-2") };
        let second = Duration::from_secs(1);
        assert!(keeps_waiting(&[sample("s-1"), running.clone()], second, 2 * second));
        assert!(!keeps_waiting(std::slice::from_ref(&running), second, second));
        let line = unfinished(&[sample("s-1"), running.clone(), Meta { id: "s-3".into(), ..running }], 100).unwrap();
        assert_eq!(line, "2 still running after 100s. Wait again: mflw sub wait s-2 s-3");
        assert_eq!(unfinished(&[sample("s-1")], 100), None);
        assert!(!keeps_waiting(&[sample("s-1"), Meta { state: Status::Lost, ..sample("s-2") }], second, 2 * second));
    }

    #[test]
    fn stopping_asks_once_and_closes_lost_records() {
        let (now, late) = (Duration::ZERO, Duration::from_secs(31));
        let running = Meta { state: Status::Running, pid: Some(9), ..sample("s-1") };
        assert_eq!(stopping(&running, false, now), Stop::Ask(9));
        assert_eq!(stopping(&running, true, now), Stop::Wait);
        assert_eq!(stopping(&running, true, late), Stop::GiveUp);
        assert_eq!(stopping(&Meta { state: Status::Starting, pid: None, ..running.clone() }, false, now), Stop::Wait);
        assert_eq!(stopping(&Meta { state: Status::Lost, ..running }, false, now), Stop::Close);
        assert_eq!(stopping(&sample("s-1"), true, late), Stop::Done);
    }

    #[test]
    fn the_list_keeps_every_running_sub() {
        let mut subs: Vec<_> = (0..30).map(|n| sample(&format!("s-{n}"))).collect();
        subs[29].state = Status::Running;
        let shown = recent(&subs, false);
        assert_eq!((shown.len(), shown[20].id.as_str()), (21, "s-29"));
        assert_eq!(recent(&subs, true).len(), 30);
    }

    #[test]
    fn a_missing_folder_is_not_shown_as_no_changes() {
        let edit = Meta { mode: "edit".into(), ..sample("s-1") };
        assert!(details(&edit, &read_status(None, false)).ends_with("--- uncommitted files now: unknown (the folder is gone)\n"));
        assert!(details(&edit, &read_status(Some(""), true)).ends_with("--- uncommitted files now (0)\n"));
        assert!(details(&edit, &read_status(Some("?? b.txt\n"), true)).ends_with("now (1)\n?? b.txt\n"));
        assert!(!details(&sample("s-1"), &read_status(None, true)).contains("uncommitted"));
    }

    #[test]
    fn a_large_context_and_a_failure_are_pointed_out() {
        let meta = Meta { peak_context: 100_001, error: Some("API Error".into()), ..sample("s-1") };
        let text = outcome(&meta, Some("分かったこと\n\n"));
        assert!(text.contains("Split the request") && text.ends_with("error: API Error\n--- report\n分かったこと\n"), "{text}");
        assert_eq!(outcome(&sample("s-1"), None), "No report.\n");
    }
}
