//! 1つのセッションを、製品の起動から終わりまで見届ける。起動した端末からは切り離されている。

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::error::{At, Result, failed};
use crate::product::{Launch, Outcome, Product};
use crate::session::{Meta, Status};
use crate::state::{self, State};
use crate::{clock, git, process, signals};

/// 止める合図を送ってから、強制終了するまで。道具として動いている `mflw run` が、自分の子を止める時間(5秒)より長くする
const GRACE: Duration = Duration::from_secs(7);
/// 製品が終わった後、出力の残りを待つ時間。孫が出力を開いたまま残ることがある
const DRAIN: Duration = Duration::from_secs(5);

/// 見届けるプロセスを、切り離して起動する。
pub fn spawn(state: &State, id: &str) -> Result<()> {
    let program = std::env::current_exe().map_err(|e| failed(format!("Cannot find mflw itself: {e}")))?;
    let log = state.root.join("sessions").join(id).join("stderr.log");
    let mut command = Command::new(program);
    command.args(["supervise", id]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(state::create_private(&log).at(&log)?);
    // SAFETY: setsid は、fork の後に呼んでよい
    unsafe {
        command.pre_exec(|| if libc::setsid() < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) });
    }
    command.spawn().map_err(|e| failed(format!("Cannot start the supervisor: {e}")))?;
    Ok(())
}

pub fn run(id: &str) -> Result<()> {
    let state = State::locate()?;
    let mut meta = state.load(id)?;
    if meta.state != Status::Starting || meta.pid.is_some() {
        return Err(failed(format!("Session already started: {id}")));
    }
    signals::watch();
    let pid = std::process::id() as i32;
    (meta.pid, meta.pid_started, meta.state) = (Some(pid), process::started(pid), Status::Running);
    state.save(&meta)?;

    let result = follow(&state, &mut meta);
    if let Err(error) = &result {
        (meta.state, meta.error) = (Status::Failed, Some(error.message.clone()));
    }
    meta.head_after = git::head(&meta.cwd).1;
    meta.ended_at = Some(clock::rfc3339(clock::now()));
    // 終わりの状態は最後に書く。これを見た側は、ほかの記録が揃っていると考えてよい
    state.save(&meta)?;
    result
}

fn follow(state: &State, meta: &mut Meta) -> Result<()> {
    let dir = state.session(&meta.id)?;
    let (stderr, context, raw) = (dir.join("stderr.log"), dir.join("context.md"), dir.join("raw.jsonl"));
    let product = Product::parse(&meta.product)?;
    let mut command = product.command(&Launch { model: &meta.model, session: &meta.product_session, edit: meta.mode == "edit" });
    command.current_dir(&meta.cwd);
    command.env("MGTD_ACTOR", "ai").env("MEME_FLOW_SESSION", &meta.id);
    match &meta.parent {
        Some(parent) => command.env("MEME_FLOW_PARENT", parent),
        None => command.env_remove("MEME_FLOW_PARENT"),
    };
    // 呼んだ側の会話の印。代わりに、現行の meme-workflow の Note の hook が何もしなくなる印を渡す(乗り換えが済むまで)
    for mark in ["GUARD", "TOKEN", "PARENT_ID", "GUIDE", "CONTEXT_STATUS"] {
        command.env_remove(format!("MEME_WORKFLOW_{mark}"));
    }
    command.env("MEME_WORKFLOW_DISPATCH", "meme-flow");
    command.stdin(File::open(&context).at(&context)?).stdout(Stdio::piped());
    command.stderr(OpenOptions::new().append(true).open(&stderr).at(&stderr)?);

    let mut copy = state::create_private(&raw).at(&raw)?;
    let mut child = command.spawn().map_err(|e| failed(format!("Cannot start {}: {e}", product.program())))?;
    let reader = Arc::new(Mutex::new(product.reader()));
    let (send, drained) = channel();
    let (output, shared) = (child.stdout.take(), reader.clone());
    std::thread::spawn(move || {
        let mut output = BufReader::new(output.expect("stdout is piped"));
        let mut line = Vec::new();
        let result = loop {
            line.clear();
            match output.read_until(b'\n', &mut line) {
                Ok(0) => break Ok(()),
                Ok(_) => {}
                Err(e) => break Err(e),
            }
            if let Err(e) = copy.write_all(&line) {
                break Err(e);
            }
            shared.lock().expect("reader is not poisoned").line(&line);
        };
        let _ = send.send(result);
    });

    let (status, stopped) = wait(&mut child)?;
    let drained = drained.recv_timeout(DRAIN);
    let outcome = reader.lock().map_err(|_| failed("The output reader crashed."))?.outcome();
    if let Some(report) = &outcome.report {
        state::replace(&dir.join("report.md"), format!("{}\n", report.trim_end()).as_bytes())?;
    }
    meta.exit_code = Some(status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(0)));
    meta.usage = Some(outcome.usage);
    meta.peak_context = outcome.peak_context;
    (meta.state, meta.error) = match (stopped, problem(&outcome, meta.exit_code, &stderr)) {
        (true, _) => (Status::Stopped, None),
        (false, None) => (Status::Succeeded, None),
        (false, Some(error)) => (Status::Failed, Some(error)),
    };
    if let Ok(Err(e)) = drained {
        return Err(failed(format!("Cannot record the output: {e}")));
    }
    Ok(())
}

/// 終わるのを待つ。止める合図を受けたら、製品と、製品が動かしているものを止め、true を返す。
fn wait(child: &mut Child) -> Result<(ExitStatus, bool)> {
    let mut stopping: Option<(Instant, Vec<process::Process>)> = None;
    loop {
        if let Some(status) = child.try_wait().map_err(|e| failed(format!("Cannot wait for the product: {e}")))? {
            // 製品が先に終わって残ったものも止める
            if let Some((_, tree)) = &stopping {
                process::end(tree, GRACE);
            }
            return Ok((status, stopping.is_some()));
        }
        match &stopping {
            None if signals::received().is_some() => {
                // 道具は別のグループで動くことがあるので、親子の関係をたどって覚えておく
                stopping = Some((Instant::now(), process::tree(child.id() as i32)));
                process::signal(child.id() as i32, libc::SIGTERM);
            }
            Some((since, _)) if since.elapsed() > GRACE => {
                process::signal(child.id() as i32, libc::SIGKILL);
            }
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn problem(outcome: &Outcome, exit_code: Option<i32>, stderr: &Path) -> Option<String> {
    if outcome.finished {
        return outcome.error.clone();
    }
    let log = fs::read(stderr).unwrap_or_default();
    let log = String::from_utf8_lossy(&log);
    let last = log.lines().rev().find(|l| !l.trim().is_empty()).map(|l| format!(": {}", l.trim())).unwrap_or_default();
    Some(format!("Ended without a result (exit {}){last}", exit_code.unwrap_or(-1)))
}
