//! 1つのセッションを、製品の起動から終わりまで見届ける。起動した端末からは切り離されている。

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::error::{At, Result, failed, misuse};
use crate::process::Ending;
use crate::product::{Access, Content, Launch, Narrator, Outcome, Product, Reader, Said};
use crate::session::{Meta, Status};
use crate::state::{self, State};
use crate::{clock, context, events, git, parent, process, signals};

/// 止める合図を送ってから、強制終了するまで。道具として動いている `mflw run` が、自分の子を止める時間(5秒)より長くする
const GRACE: Duration = Duration::from_secs(7);
/// 対話の製品を止めるとき
const TALK_GRACE: Duration = Duration::from_secs(5);
/// 製品が終わった後、出力の残りを待つ時間。孫が出力を開いたまま残ることがある
const DRAIN: Duration = Duration::from_secs(5);
const TICK: Duration = Duration::from_millis(100);

/// 見届けるプロセスを、切り離して起動する。
pub fn spawn(state: &State, id: &str) -> Result<()> {
    let program = std::env::current_exe().map_err(|e| failed(format!("Cannot find mflw itself: {e}")))?;
    let program = program.to_str().ok_or_else(|| failed("The path of mflw is not UTF-8."))?;
    let log = state.root.join("sessions").join(id).join("stderr.log");
    let mut command = process::command(program);
    command.args(["supervise", id]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(state::create_private(&log).at(&log)?);
    process::detach(&mut command);
    command.spawn().map_err(|e| failed(format!("Cannot start the supervisor: {e}")))?;
    Ok(())
}

pub fn run(id: &str, interactive: bool) -> Result<()> {
    let state = State::locate()?;
    let mut meta = state.load(id)?;
    if meta.state != Status::Starting || meta.pid.is_some() {
        return Err(failed(format!("Session already started: {id}")));
    }
    if meta.is_talk() != interactive {
        return Err(misuse("--interactive is for sessions made by: mflw parent open"));
    }
    signals::watch();
    let pid = std::process::id() as i32;
    (meta.pid, meta.pid_started, meta.state) = (Some(pid), process::started(pid), Status::Running);
    state.save(&meta)?;

    let result = if interactive { attend(&state, &mut meta) } else { follow(&state, &mut meta) };
    if let Err(error) = &result {
        (meta.state, meta.error) = (Status::Failed, Some(error.message.clone()));
    }
    // 履歴を作れなくても、セッションの結果は変えない。mflw log rebuild で作り直せる(理由は stderr.log に残る)
    if let Err(error) = events::build(&state, &meta) {
        eprintln!("No history: {}", error.message);
    }
    meta.head_after = git::head(&meta.cwd).1;
    meta.ended_at = Some(clock::rfc3339(clock::now()));
    // 終わりの状態は最後に書く。これを見た側は、ほかの記録が揃っていると考えてよい
    state.save(&meta)?;
    // 待っているものがあれば、次を始める。parent のときは、ここでこのペインごと入れ替わる
    let next = parent::after(&state, &meta);
    if let (true, Some(name), Ok(None)) = (meta.kind == "parent", &meta.parent, &next) {
        say(&closing(&meta, name, parent::has_running_subs(&state, name)));
    }
    next.and(result)
}

/// parent のペインの最初に出す、何の画面かの説明。
fn heading(meta: &Meta, name: &str) -> String {
    format!("== {name} is working on a request (not a conversation) ==\nRequest: {}\n", meta.title)
}

/// parent のペインの最後に出す、終わったことと、次にできること。
fn closing(meta: &Meta, name: &str, subs: bool) -> String {
    let what = if meta.is_talk() { "The conversation" } else { "The work" };
    let how = match meta.state {
        Status::Succeeded if meta.is_talk() => "ended",
        Status::Succeeded => "is done",
        Status::Stopped => "was stopped",
        _ => "failed",
    };
    let now = if subs { "Its subs are still running. It wakes up here when they end." } else { "Nothing is running here now." };
    let error = meta.error.as_ref().map(|error| format!("Reason: {error}\n")).unwrap_or_default();
    format!("\n== {what} {how}. {now} ==\n{error}Leave this screen:  Ctrl-b d\nTalk:               mflw parent open {name}\nRead this again:    mflw parent show {name}")
}

fn access(meta: &Meta) -> Access {
    match (meta.kind.as_str(), meta.mode.as_str()) {
        ("parent", _) => Access::Parent,
        (_, "edit") => Access::Edit,
        _ => Access::Read,
    }
}

/// 製品を起動する準備。引数と入出力のほか。
fn prepare(product: Product, meta: &Meta) -> Command {
    let mut command = process::command(product.program());
    command.current_dir(&meta.cwd);
    let names: Vec<_> = std::env::vars_os().filter_map(|(name, _)| name.into_string().ok()).collect();
    dropped(product, &names).for_each(|name| {
        command.env_remove(name);
    });
    command.envs(given(meta));
    command
}

/// 対話。端末をそのまま製品に渡し、終わったら会話記録を写す。
fn attend(state: &State, meta: &mut Meta) -> Result<()> {
    let product = Product::parse(&meta.product)?;
    let path = state.session(&meta.id)?.join("context.md");
    let context = fs::read_to_string(&path).at(&path)?;
    let launch = Launch { model: &meta.model, session: &meta.product_session, access: access(meta) };
    let mut command = prepare(product, meta);
    command.args(product.talk_arguments(&launch, &opening(context, &path)));
    let mut child = command.spawn().map_err(|e| failed(format!("Cannot start {}: {e}", product.program())))?;
    // Ctrl-C は製品への操作。見届ける側が止まる合図にしない
    let (status, stopped) = wait(&mut child, TALK_GRACE, |signal| signal != libc::SIGINT)?;
    let code = process::exit_code(status);
    meta.exit_code = Some(code);
    (meta.state, meta.error) = match (stopped, code) {
        (true, _) => (Status::Stopped, None),
        (false, 0) => (Status::Succeeded, None),
        (false, code) => (Status::Failed, Some(format!("The conversation ended with exit {code}"))),
    };
    // 記録を読めなくても、対話の終わり方は変えない
    if let Err(error) = transcribe(state, meta) {
        meta.error.get_or_insert(error.message);
    }
    Ok(())
}

/// 引数で渡せる長さ(バイト)を超えたら、場所だけを渡して読ませる。
fn opening(context: String, path: &Path) -> String {
    const ARGUMENT: usize = 100_000;
    if context.len() <= ARGUMENT {
        return context;
    }
    format!("{} を最初から最後まで読み、そこに書かれた役割と決まりに従う。読み終えたら、ユーザの発言を待つ。", path.display())
}

/// 対話の会話記録を raw.jsonl に写し、最後の発言とトークンを取り出す。
pub fn transcribe(state: &State, meta: &mut Meta) -> Result<()> {
    let dir = state.session(&meta.id)?;
    let product = Product::parse(&meta.product)?;
    let found = product.record(&meta.product_session)?;
    let record = found.ok_or_else(|| failed("No conversation record was found. The conversation may have ended before it began."))?;
    let bytes = fs::read(&record).at(&record)?;
    state::replace(&dir.join("raw.jsonl"), &bytes)?;
    let mut reader = product.record_reader();
    bytes.split(|b| *b == b'\n').for_each(|line| reader.line(line));
    let outcome = reader.outcome();
    if let Some(report) = &outcome.report {
        state::replace(&dir.join("report.md"), format!("{}\n", report.trim_end()).as_bytes())?;
    }
    if !outcome.finished {
        meta.error = Some(format!("Nothing could be read from the conversation record. The copy is {}", dir.join("raw.jsonl").display()));
    }
    (meta.usage, meta.peak_context) = (Some(outcome.usage), outcome.peak_context);
    Ok(())
}

/// 見届けるプロセスが落ちたセッションの履歴を、残っているものから作る。
pub fn salvage(state: &State, meta: &mut Meta) {
    let copied = if meta.is_talk() { transcribe(state, meta) } else { Ok(()) };
    if let Err(error) = copied.and_then(|()| events::build(state, meta)) {
        eprintln!("No history for {}: {}", meta.id, error.message);
    }
}

fn follow(state: &State, meta: &mut Meta) -> Result<()> {
    let dir = state.session(&meta.id)?;
    let (stderr, context, raw) = (dir.join("stderr.log"), dir.join("context.md"), dir.join("raw.jsonl"));
    let product = Product::parse(&meta.product)?;
    let launch = Launch { model: &meta.model, session: &meta.product_session, access: access(meta) };
    let mut command = prepare(product, meta);
    command.args(product.arguments(&launch));
    command.stdin(File::open(&context).at(&context)?).stdout(Stdio::piped());
    command.stderr(OpenOptions::new().append(true).open(&stderr).at(&stderr)?);

    let copy = state::create_private(&raw).at(&raw)?;
    let mut child = command.spawn().map_err(|e| failed(format!("Cannot start {}: {e}", product.program())))?;
    let output = child.stdout.take().ok_or_else(|| failed("The product has no output."))?;
    let reader = Arc::new(Mutex::new(product.reader()));
    let (send, drained) = channel();
    let shared = reader.clone();
    // parent のペインを開いた人に、進み具合を見せる
    let narrator = (meta.kind == "parent").then(|| product.narrator());
    if let (true, Some(name)) = (narrator.is_some(), &meta.parent) {
        say(&heading(meta, name));
    }
    std::thread::spawn(move || send.send(record(output, copy, &shared, narrator)));

    let (status, stopped) = wait(&mut child, GRACE, |_| true)?;
    let drained = drained.recv_timeout(DRAIN);
    let outcome = reader.lock().map_err(|_| failed("The output reader crashed."))?.outcome();
    if let Some(report) = &outcome.report {
        state::replace(&dir.join("report.md"), format!("{}\n", report.trim_end()).as_bytes())?;
    }
    let code = process::exit_code(status);
    let log = String::from_utf8_lossy(&fs::read(&stderr).unwrap_or_default()).into_owned();
    (meta.state, meta.error) = conclude(&outcome, stopped, code, &log);
    (meta.exit_code, meta.usage, meta.peak_context) = (Some(code), Some(outcome.usage), outcome.peak_context);
    // 時間までに読み終わらないのは、孫が出力を開いたまま残ったとき。そこまでの記録で終える
    drained.unwrap_or(Ok(())).map_err(|e| failed(format!("Cannot record the output: {e}")))
}

/// 製品の出力を、加工せずに写しながら読む。
fn record(output: impl Read, mut copy: impl Write, reader: &Mutex<Box<dyn Reader>>, mut narrator: Option<Box<dyn Narrator>>) -> std::io::Result<()> {
    let mut output = BufReader::new(output);
    let mut line = Vec::new();
    while output.read_until(b'\n', &mut line)? > 0 {
        copy.write_all(&line)?;
        reader.lock().map_err(|_| std::io::Error::other("the reader crashed"))?.line(&line);
        narrator.iter_mut().flat_map(|n| n.line(&line)).filter_map(told).for_each(|text| say(&text));
        line.clear();
    }
    Ok(())
}

/// ペインに出す。閉じられていても、セッションは続ける。
fn say(text: &str) {
    let _ = writeln!(std::io::stdout(), "{text}");
}

/// 進み具合の1件。うまくいった道具の結果は出さない。
pub fn told(said: Said) -> Option<String> {
    let text = match said.content {
        Content::Text(text) => text,
        Content::Input(value) => value.to_string(),
    };
    match said.kind {
        events::Kind::Assistant => Some(format!("\n{text}\n")),
        events::Kind::ToolCall => Some(format!("> {} {}", said.tool.unwrap_or_default(), context::head(&text, 160))),
        events::Kind::Error => Some(format!("! {}", context::head(&text, 160))),
        _ => None,
    }
}

/// 終わるのを待つ。止める合図を受けたら、製品と、製品が動かしているものを止め、true を返す。
fn wait(child: &mut Child, grace: Duration, stops: impl Fn(i32) -> bool) -> Result<(ExitStatus, bool)> {
    let fail = |e| failed(format!("Cannot wait for the product: {e}"));
    while !signals::received().is_some_and(&stops) {
        if let Some(status) = child.try_wait().map_err(fail)? {
            return Ok((status, false));
        }
        process::pause(TICK);
    }
    // 道具は別のグループで動くことがあるので、親子の関係をたどって覚えておく
    let pid = child.id() as i32;
    let tree = process::tree(&process::table(), pid);
    let since = Instant::now();
    process::signal(pid, libc::SIGTERM);
    while process::ending(child.try_wait().map_err(fail)?.is_none(), since.elapsed(), grace) == Ending::Wait {
        process::pause(TICK);
    }
    child.kill().map_err(fail)?;
    let status = child.wait().map_err(fail)?;
    // 製品が先に終わって残ったものも止める
    process::end(&tree, grace);
    Ok((status, true))
}

/// 製品に渡さない環境変数。呼んだ側の会話と、現行の meme-workflow の親の印。
fn dropped(product: Product, names: &[String]) -> impl Iterator<Item = &String> {
    const PARENT: [&str; 6] = ["MEME_FLOW_PARENT", "MEME_WORKFLOW_GUARD", "MEME_WORKFLOW_TOKEN", "MEME_WORKFLOW_PARENT_ID", "MEME_WORKFLOW_GUIDE", "MEME_WORKFLOW_CONTEXT_STATUS"];
    names.iter().filter(move |name| product.is_mark(name) || PARENT.contains(&name.as_str()))
}

/// 製品に渡す環境変数。
fn given(meta: &Meta) -> Vec<(&'static str, String)> {
    let mut vars = vec![
        ("MGTD_ACTOR", "ai".to_string()),
        ("MEME_FLOW_SESSION", meta.id.clone()),
        // 現行の meme-workflow の Note の hook が、これを見て何もしなくなる(乗り換えが済むまで)
        ("MEME_WORKFLOW_DISPATCH", "meme-flow".to_string()),
    ];
    vars.extend(meta.parent.clone().map(|parent| ("MEME_FLOW_PARENT", parent)));
    vars
}

/// 終わりの状態と、失敗の理由。succeeded は「報告が返った」という意味で、内容の正しさは示さない。
fn conclude(outcome: &Outcome, stopped: bool, code: i32, stderr: &str) -> (Status, Option<String>) {
    match (stopped, outcome.finished, &outcome.error) {
        (true, ..) => (Status::Stopped, None),
        (false, true, None) => (Status::Succeeded, None),
        (false, true, Some(error)) => (Status::Failed, Some(error.clone())),
        (false, false, _) => {
            let last = stderr.lines().rev().find(|line| !line.trim().is_empty());
            let last = last.map(|line| format!(": {}", line.trim())).unwrap_or_default();
            (Status::Failed, Some(format!("Ended without a result (exit {code}){last}")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::sample;

    #[test]
    fn the_end_is_judged_by_the_result_and_not_by_the_exit_code() {
        let outcome = |finished, error: Option<&str>| Outcome { finished, error: error.map(str::to_string), ..Outcome::default() };
        assert_eq!(conclude(&outcome(true, None), false, 1, ""), (Status::Succeeded, None));
        assert_eq!(conclude(&outcome(true, Some("API Error")), false, 1, ""), (Status::Failed, Some("API Error".into())));
        assert_eq!(conclude(&outcome(false, None), false, 137, "a\nbroke \n\n").1.unwrap(), "Ended without a result (exit 137): broke");
        assert_eq!(conclude(&outcome(true, Some("killed")), true, 143, ""), (Status::Stopped, None));
    }

    #[test]
    fn the_product_acts_as_ai_and_not_as_the_caller() {
        let names = ["PATH", "CLAUDECODE", "CLAUDE_CONFIG_DIR", "MEME_WORKFLOW_TOKEN", "MEME_FLOW_PARENT", "MEME_FLOW_STATE"].map(String::from);
        assert_eq!(dropped(Product::Claude, &names).collect::<Vec<_>>(), ["CLAUDECODE", "MEME_WORKFLOW_TOKEN", "MEME_FLOW_PARENT"]);

        let alone = given(&sample("s-1"));
        for pair in [("MGTD_ACTOR", "ai"), ("MEME_FLOW_SESSION", "s-1"), ("MEME_WORKFLOW_DISPATCH", "meme-flow")] {
            assert!(alone.iter().any(|(name, value)| (*name, value.as_str()) == pair), "{pair:?}");
        }
        assert!(!alone.iter().any(|(name, _)| *name == "MEME_FLOW_PARENT"));
        let child = given(&Meta { parent: Some("gtd".into()), ..sample("s-1") }).pop();
        assert_eq!(child, Some(("MEME_FLOW_PARENT", "gtd".to_string())));
    }

    #[test]
    fn the_end_of_the_screen_says_what_happened_and_what_is_still_running() {
        let meta = Meta { kind: "parent".into(), ..sample("s-1") };
        let done = closing(&meta, "web", false);
        assert!(done.contains("The work is done. Nothing is running here now.") && done.contains("mflw parent open web"));
        assert!(closing(&meta, "web", true).contains("Its subs are still running."));
        let failed = Meta { state: Status::Failed, error: Some("API Error".into()), ..meta.clone() };
        assert!(closing(&failed, "web", false).contains("The work failed. Nothing is running here now. ==\nReason: API Error\n"));
        assert!(closing(&Meta { mode: "talk".into(), ..meta }, "web", false).contains("The conversation ended."));
    }

    #[test]
    fn a_long_context_is_read_from_its_file() {
        let path = Path::new("/s/context.md");
        assert_eq!(opening("短い".into(), path), "短い");
        // 文字数ではなく、バイト数で決まる
        let long = opening("あ".repeat(33_334), path);
        assert!(long.starts_with("/s/context.md を") && long.ends_with("ユーザの発言を待つ。") && !long.contains('\n'));
    }

    #[test]
    fn the_output_is_copied_as_it_is() {
        let text = b"{broken\n\xff\nno newline";
        let mut copy = Vec::new();
        record(&text[..], &mut copy, &Mutex::new(Product::Claude.reader()), None).unwrap();
        assert_eq!(copy, text);
    }
}
