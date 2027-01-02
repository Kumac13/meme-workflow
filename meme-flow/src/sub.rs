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
use crate::events::Kind;
use crate::product::{Content, Product};
use crate::session::{self, Meta, Status};
use crate::state::{self, State};
use crate::{clock, context, gtd, parent, supervise};

const ROLE: &str = include_str!("../prompts/sub.md");
const DONE: &str = "# 完了条件";
const RECENT: usize = 20;
const FILES: usize = 50;
/// これを超えたら、依頼を分けるよう出す(1回の呼び出しの入力トークン)
const LARGE_CONTEXT: u64 = 100_000;

pub fn start(args: Start, json: bool) -> Result<()> {
    let request = read_request(&args.file)?;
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
        parent: state::env("MEME_FLOW_PARENT"),
        parent_session: state::env("MEME_FLOW_SESSION"),
    };
    let meta = draft(&args, &request, &config, facts)?;
    let program = Product::parse(&meta.product)?.program();
    process::find(program).ok_or_else(|| failed(format!("{program} is not in PATH. Check: mflw doctor")))?;

    let project = meta.project.as_deref().map(|name| config.project(name).map(|project| (name, project))).transpose()?;
    let ground = project.map(|project| Ok(context::ground(project, &gtd::premises(project.1)?))).transpose()?;

    let state = State::locate()?;
    // 同じ場所での二重の起動を、調べてから記録するまでの間にも防ぐ
    let lock = state.lock("sub.lock")?;
    may_start(&meta, &workspace(&meta.cwd), &edits(&state))?;
    let dir = state.dir(Path::new("sessions").join(&meta.id))?;
    state::replace(&dir.join("request.md"), request.as_bytes())?;
    state::replace(&dir.join("context.md"), compose(&meta, &request, ground.as_deref()).as_bytes())?;
    state.save(&meta)?;
    drop(lock);

    if let Err(error) = supervise::spawn(&state, &meta.id) {
        let ended_at = Some(clock::rfc3339(clock::now()));
        // 呼んだ側には、今ここで伝わる
        state.save(&Meta { state: Status::Failed, error: Some(error.message.clone()), received_at: ended_at.clone(), ended_at, ..meta })?;
        return Err(error);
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
    parent: Option<String>,
    parent_session: Option<String>,
}

/// 引数と依頼を確かめ、始める前の記録を作る。
fn draft(args: &Start, request: &str, config: &Config, facts: Facts) -> Result<Meta> {
    let title = args.title.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() {
        return Err(misuse("--title is empty."));
    }
    if !request.lines().any(|line| line.starts_with(DONE)) {
        return Err(misuse(format!("The request has no line that starts with \"{DONE}\". Write what must be true for the work to be done.")));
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
    let product = config.sub.product.as_deref().map_or(Ok(Product::DEFAULT), Product::parse)?;
    let project = config.project_at(&facts.cwd, facts.place.as_ref()).map(|(name, _)| name.to_string());
    let (branch, head_before) = facts.head;
    Ok(Meta {
        v: 1,
        id: facts.id,
        kind: "sub".into(),
        parent: facts.parent,
        parent_session: facts.parent_session,
        project,
        task: args.task,
        title,
        product: product.name().into(),
        model: args.model.as_ref().or(config.sub.model.as_ref()).map_or(product.default_model(), String::as_str).into(),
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
        received_at: None,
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

/// 同じ場所(または、その中か外)を変更しているセッションがあれば断る。
fn may_start(meta: &Meta, place: &Path, edits: &[(String, PathBuf)]) -> Result<()> {
    let overlaps = |other: &Path| other.starts_with(place) || place.starts_with(other);
    match edits.iter().find(|(_, other)| meta.mode == "edit" && overlaps(other)) {
        Some((other, _)) => Err(failed(format!("{other} is already editing {}. Check: mflw sub show {other}", place.display()))),
        None => Ok(()),
    }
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

/// 変わりにくいものを前に、毎回変わる値を後ろに置く。
fn compose(meta: &Meta, request: &str, ground: Option<&str>) -> String {
    let ground = ground.map(|ground| format!("{ground}\n\n")).unwrap_or_default();
    let mut text = format!("{}\n{ROLE}\n{ground}# 依頼: {}\n\n{}\n\n# この実行\n\n", context::COMMON, meta.title, request.trim_end());
    let mode = if meta.mode == "edit" { "edit(作業場所の中を変えてよい)" } else { "read(ファイルを変えない)" };
    text.push_str(&format!("- 作業の種類: {mode}\n- 作業場所: {}\n", meta.cwd.display()));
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
    parent::received(&state, &metas)?;
    if json {
        println!("{}", metas.iter().map(|meta| facts(&state, meta, changed(meta))).collect::<Value>());
        return Ok(());
    }
    let parts = metas.iter().map(|meta| format!("{}\n{}", meta.row(), outcome(meta, report(&state, meta).as_deref())));
    print!("{}", parts.collect::<Vec<_>>().join("\n"));
    let left = metas.iter().filter(|m| m.state.is_live()).count();
    if left > 0 {
        println!("\n{left} still running after {timeout}s. Wait again: mflw sub wait ID...");
    }
    Ok(())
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
    parent::received(&state, std::slice::from_ref(&meta))?;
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
        println!("No subs. Start one: mflw sub start --title TITLE --mode read --file PATH");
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

/// 発言と道具の呼び出しを、起きた順に流す。終わったら報告を出す。終わったものにも使える。
pub fn watch(id: &str) -> Result<()> {
    let state = State::locate()?;
    let meta = state.load(id)?;
    let raw = state.session(id)?.join("raw.jsonl");
    let mut narrator = Product::parse(&meta.product)?.narrator();
    println!("{}", meta.row());
    let (mut file, mut rest, mut last) = (None, Vec::new(), None);
    loop {
        // 終わったかを先に調べる。後に調べると、その間に書かれた最後の行を読み落とす
        let meta = state.load(id)?;
        if file.is_none() {
            file = std::fs::File::open(&raw).ok();
        }
        if let Some(file) = &mut file {
            file.read_to_end(&mut rest).at(&raw)?;
        }
        for line in complete(&mut rest).split_inclusive(|b| *b == b'\n') {
            for said in narrator.line(line) {
                if let (Kind::Assistant, Content::Text(text)) = (said.kind, &said.content) {
                    last = Some(text.trim().to_string());
                }
                supervise::told(said).iter().for_each(|text| println!("{text}"));
            }
        }
        if !meta.state.is_live() {
            let report = report(&state, &meta);
            // 最後の発言が報告なので、今出したばかりなら繰り返さない
            let again = report.as_ref().is_some_and(|report| last.as_deref() == Some(report.trim()));
            println!("\n{}", meta.row());
            print!("{}", if again { "The report is the last message above.\n".into() } else { outcome(&meta, report.as_deref()) });
            return Ok(());
        }
        process::pause(Duration::from_millis(300));
    }
}

/// 改行まで届いた分を取り出す。書きかけの行は残す。
fn complete(rest: &mut Vec<u8>) -> Vec<u8> {
    let end = rest.iter().rposition(|b| *b == b'\n').map_or(0, |at| at + 1);
    rest.drain(..end).collect()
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
    // 自分で止めた parent には、止まったことを届けない
    parent::received(&state, std::slice::from_ref(&meta))?;
    if before.state == Status::Lost {
        // 見届けるプロセスの代わりに、待っている parent を起こす
        parent::after(&state, &meta)?;
    }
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

    const REQUEST: &str = "# 目的\n原因を調べる\n# 完了条件\n分かったら終わり\n";

    fn args(mode: Mode) -> Start {
        Start { title: "原因を\n 調べる".into(), mode, cwd: None, task: Some(2377), model: None, file: "-".into() }
    }

    fn facts_at(cwd: &Path, place: Option<Place>) -> Facts {
        let head = (Some("fix".into()), Some("abc".into()));
        Facts { cwd: cwd.into(), place, head, id: "s-1".into(), product_session: "u".into(), now: 0, parent: None, parent_session: None }
    }

    fn place(top: &Path, linked: bool) -> Option<Place> {
        Some(Place { top: top.into(), main: Some("/work/app".into()), common: "/work/app/.git".into(), linked })
    }

    #[test]
    fn a_line_is_read_only_after_it_is_complete() {
        let mut rest = b"{\"a\":1}\n{\"b\":".to_vec();
        assert_eq!((complete(&mut rest), rest.clone()), (b"{\"a\":1}\n".to_vec(), b"{\"b\":".to_vec()));
        assert_eq!((complete(&mut rest), rest.len()), (Vec::new(), 5));
        rest.extend(b"2}\n");
        assert_eq!((complete(&mut rest), rest.len()), (b"{\"b\":2}\n".to_vec(), 0));
    }

    #[test]
    fn a_request_must_say_when_it_is_done() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::default();
        let refused = draft(&args(Mode::Read), "# 目的\n完了条件は無い\n", &config, facts_at(dir.path(), None)).unwrap_err();
        assert!(refused.code == 2 && refused.message.contains(DONE));
        let meta = draft(&args(Mode::Read), REQUEST, &config, facts_at(dir.path(), None)).unwrap();
        assert_eq!((meta.title.as_str(), meta.model.as_str(), meta.repo), ("原因を 調べる", "opus", None));
    }

    #[test]
    fn edits_are_refused_in_the_main_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config::default();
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
        let edit = Meta { mode: "edit".into(), ..sample("s-1") };
        assert!(may_start(&edit, Path::new("/trees/fix"), &busy).unwrap_err().message.contains("s-0"));
        assert!(may_start(&edit, Path::new("/trees"), &busy).is_err());
        assert!(may_start(&edit, Path::new("/trees/fix-2"), &busy).is_ok());
        assert!(may_start(&sample("s-1"), Path::new("/trees/fix"), &busy).is_ok());
    }

    #[test]
    fn the_context_goes_from_stable_to_changing() {
        let meta = Meta { task: Some(2377), ..sample("s-20270102-153012-4f2a") };
        let text = compose(&meta, REQUEST, Some("# Project\n\n前提"));
        let at = |part: &str| text.find(part).unwrap_or_else(|| panic!("{part}"));
        assert!(at(context::COMMON) < at(ROLE) && at(ROLE) < at("# Project") && at("# Project") < at(REQUEST.trim_end()) && at(REQUEST.trim_end()) < at("mgtd task view 2377"));
        assert!(at("mgtd task view 2377") < at(&meta.id));
    }

    #[test]
    fn waiting_ends_at_the_limit_or_when_all_ended() {
        let running = Meta { state: Status::Running, ..sample("s-2") };
        let second = Duration::from_secs(1);
        assert!(keeps_waiting(&[sample("s-1"), running.clone()], second, 2 * second));
        assert!(!keeps_waiting(&[running], second, second));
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
