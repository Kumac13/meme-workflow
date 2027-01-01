//! 1つの試行を見届けるプロセス。製品を1回だけ起動し、終わりまで見て、結果をファイル、記録の順に残す。

use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::path::Path;
use std::process::{Command, ExitStatus};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::process::{self, Seen};
use super::providers::{self, Connection, Provider, Response, failure};
use super::{DISPATCH_ENV, TOKEN_ENV, check_directory, ending, environment, folder, inspect, project, text};
use crate::config::Paths;
use crate::external::command::KEYS;
use crate::store::Store;
use crate::store::worker::{Dispatch, DispatchState, INPUTS_CHANGED};
use crate::types::*;

/// 終わった後に消すファイル。依頼、製品の出力、接続の設定には、秘密が混ざりうる。
const WORKING: [&str; 5] = ["prompt.txt", "output.jsonl", "errors.log", "mcp.json", "mcp.sh"];

static QUIT: AtomicBool = AtomicBool::new(false);

/// 記録に書く前に、ファイルに残す終わり。
#[derive(Serialize, Deserialize)]
struct Saved {
    response: Response,
    code: Option<i64>,
}

/// `meme-flow worker supervise ID` の本体。Workers::launch だけが起動する。
pub fn main(paths: &Paths, dispatch: &str) -> Result<()> {
    extern "C" fn quit(_: libc::c_int) {
        QUIT.store(true, Ordering::Relaxed);
    }
    for signal in [libc::SIGHUP, libc::SIGTERM, libc::SIGINT] {
        // SAFETY: ハンドラーは、アトミックな値に書くだけ
        unsafe { libc::signal(signal, quit as extern "C" fn(libc::c_int) as libc::sighandler_t) };
    }
    supervise(paths, dispatch, &QUIT)
}

/// 試行を引き受けて、終わりまで見届ける。ほかが引き受けた後なら、何も起動しない。
pub fn supervise(paths: &Paths, dispatch: &str, quit: &AtomicBool) -> Result<()> {
    let folder = folder(paths, dispatch);
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&folder)?;
    let Some(_lock) = process::hold(&folder.join("lock"), Duration::from_secs(2))? else { return Ok(()) };
    let mut store = Store::open(paths)?;
    // 資格は、この試行の担当だけに渡す。記録には、確かめるための値だけを残す
    let token = new_id() + &new_id();
    let Some(d) = take(&mut store, dispatch, &token)? else { return Ok(()) };
    let (response, code) = match providers::find(&d.worker.provider) {
        Some(provider) => work(paths, &mut store, &d, provider, &folder, &token, quit),
        None => (Response { error: Some("launch_failed".into()), ..Response::default() }, None),
    };
    conclude(&mut store, &d, &folder, &response, code)
}

/// 試行を引き受ける。None なら、起動してはいけない。始まる前に止められていれば、終わりを記録する。
pub(super) fn take(store: &mut Store, dispatch: &str, token: &str) -> Result<Option<Dispatch>> {
    let taken = match store.claim_dispatch(dispatch, std::process::id(), &digest(token.as_bytes())) {
        Err(e) if e.code == "task_evidence_expired" => {
            let d = store.dispatch(dispatch)?;
            let expired = Response { error: Some(e.code.into()), ..Response::default() };
            store.end_dispatch(dispatch, None, &ending(&d, &expired, None))?;
            return Ok(None);
        }
        other => other?,
    };
    if taken.is_none() {
        let d = store.dispatch(dispatch)?;
        if d.state == DispatchState::Stopping && d.pid.is_none() {
            store.end_dispatch(dispatch, None, &ending(&d, &Response::default(), None))?;
        }
    }
    Ok(taken)
}

/// 終わりを、ファイル、記録の順に残す。途中のファイルは、終わりをファイルに残せたら、記録より先に消す。
/// 記録の後では、その間に落ちたときに、もう誰も見に来ない。
pub(super) fn conclude(store: &mut Store, d: &Dispatch, folder: &Path, response: &Response, code: Option<i64>) -> Result<()> {
    keep(d, folder, response, code);
    record(store, d, response, code)?;
    clean(folder);
    Ok(())
}

/// 終わりをファイルに残して、途中のファイルを消す。残せなければ、記録に書けるまで消さない。
fn keep(d: &Dispatch, folder: &Path, response: &Response, code: Option<i64>) {
    match save(folder, response, code) {
        Ok(()) => clean(folder),
        Err(e) => eprintln!("meme-flow: could not write the result of {}: {e}", d.id),
    }
}

fn save(folder: &Path, response: &Response, code: Option<i64>) -> Result<()> {
    let draft = folder.join("result.json.new");
    let mut file = process::private(&draft)?;
    file.write_all(&serde_json::to_vec(&Saved { response: response.clone(), code })?)?;
    file.sync_all()?;
    fs::rename(&draft, folder.join("result.json"))?;
    Ok(File::open(folder)?.sync_all()?)
}

/// 記録に書く。混んでいれば待つ。それでも書けなければ、後で reconcile が result.json から書く。
fn record(store: &mut Store, d: &Dispatch, response: &Response, code: Option<i64>) -> Result<()> {
    patiently(|| store.dispatch(&d.id).and_then(|now| store.end_dispatch(&d.id, d.pid, &ending(&now, response, code)))).map(drop)
}

/// 記録が混んでいれば、間を空けてやり直す。
fn patiently<T>(mut write: impl FnMut() -> Result<T>) -> Result<T> {
    for _ in 0..4 {
        match write() {
            Err(e) if e.retryable => thread::sleep(Duration::from_secs(1)),
            other => return other,
        }
    }
    write()
}

pub fn clean(folder: &Path) {
    for name in WORKING {
        let _ = fs::remove_file(folder.join(name));
    }
}

/// 製品を起動して、終わりか停止まで待つ。
fn work(paths: &Paths, store: &mut Store, d: &Dispatch, provider: &Provider, folder: &Path, token: &str, quit: &AtomicBool) -> (Response, Option<i64>) {
    let failed = |error: &str| (Response { error: Some(error.into()), ..Response::default() }, None);
    let (mut tail, mut child) = loop {
        if quit.load(Ordering::Relaxed) {
            return failed("interrupted");
        }
        let (mut command, inputs) = match prepare(paths, store, d, provider, folder, token) {
            Ok(Some(ready)) => ready,
            Ok(None) => return failed("directory_changed"),
            Err(e) => {
                eprintln!("meme-flow: {e}");
                return failed("launch_failed");
            }
        };
        match begin(store, d, &inputs, || {
            let tail = Tail::open(folder)?;
            if quit.load(Ordering::Relaxed) {
                return Err(Error::new("interrupted", "The supervisor was stopped before launch"));
            }
            Ok((tail, process::spawn(&mut command, &folder.join("child"))?))
        }) {
            Ok(started) => break started,
            Err(e) if e.code == INPUTS_CHANGED => continue,
            Err(e) if matches!(e.code, "interrupted" | "task_evidence_expired") => return failed(e.code),
            Err(e) => {
                eprintln!("meme-flow: {e}");
                return failed("launch_failed");
            }
        }
    };
    let mut response = Response::default();
    let mut saved = d.worker.provider_id.is_some(); // 続きの依頼では、もう入っている
    let mut quitting = false;
    let (status, stopped) = process::watch(&mut child, || {
        tail.read(provider, &mut response, false);
        if let Some(conversation) = response.conversation.as_deref().filter(|_| !saved) {
            saved = store.save_conversation(d, conversation).is_ok(); // 混んでいれば、次の回か終わりに残す
        }
        quitting = quit.load(Ordering::Relaxed);
        // 記録を読めないときは、次の回に確かめる
        quitting || store.dispatch(&d.id).is_ok_and(|now| now.state == DispatchState::Stopping)
    });
    if stopped && quitting {
        response.error = Some("interrupted".into());
    }
    tail.read(provider, &mut response, true);
    let code = status.map(exit_code);
    diagnose(folder, &mut response, code);
    (response, code)
}

/// 依頼と inputs を提示済みにしてから、start で製品を起動する。起動した後に落ちても、同じ依頼では二度と動かない。
/// 提示の確定後に前提を照合し直す。照合と起動の間には、訂正や停止を書き込めない。
pub(super) fn begin<T>(store: &mut Store, d: &Dispatch, inputs: &[String], start: impl FnOnce() -> Result<T>) -> Result<T> {
    let presented = patiently(|| store.worker_presented(d, inputs))?;
    let started = store.lock_worker_launch(d).and_then(|_lock| start());
    if started.is_err() {
        patiently(|| store.worker_not_presented(d, &presented))?;
    }
    started
}

/// 起動するコマンドと、依頼と一緒に渡す届いていたものの ID。作業フォルダが頼まれたときと違えば None。起動はしない。
pub(super) fn prepare(paths: &Paths, store: &Store, d: &Dispatch, provider: &Provider, folder: &Path, token: &str) -> Result<Option<(Command, Vec<String>)>> {
    let (project, settings) = project(paths, &store.project_root(&d.worker.project_id)?)?;
    let same = |(cwd, checkout): (std::path::PathBuf, std::path::PathBuf)| cwd == Path::new(&d.worker.cwd) && checkout == Path::new(&d.checkout);
    if !check_directory(&project, &d.worker.cwd).is_ok_and(same) {
        return Ok(None);
    }
    let sandbox = inspect::Sandbox::for_worker(provider.name, &d.worker.mode, &project.root, Path::new(&d.checkout))?;
    let (events, texts): (Vec<String>, Vec<String>) = store.worker_inputs(d)?.into_iter().unzip();
    let reports = provider.reports.contains(&d.worker.mode.as_str()) && process::which("meme-flow").is_some();
    let prompt = folder.join("prompt.txt");
    process::private(&prompt)?.write_all(text::prompt(d, reports, &texts).as_bytes())?;
    let connection = provider.connection(&d.worker.mode, Path::new(&d.worker.cwd), folder)?;
    let args = arguments(d, provider, settings.command_prefix(provider.name)?, &connection);
    let mut command = match sandbox {
        Some(sandbox) => sandbox.command(&args[0]),
        None => Command::new(&args[0]),
    };
    command.args(&args[1..]).current_dir(&d.worker.cwd);
    command.env_clear().envs(environment::passed(provider.name, &connection.wanted, std::env::vars_os()));
    command.env(DISPATCH_ENV, &d.id).env(TOKEN_ENV, token).envs(paths.env()?).envs(&connection.env);
    // MCP の登録に書いた値からも入りうる
    for name in KEYS {
        command.env_remove(name);
    }
    // 依頼は引数に出さない。入出力をファイルにするので、見届けるプロセスが落ちても製品は止まらない
    command.stdin(File::open(&prompt)?).stdout(process::private(&folder.join("output.jsonl"))?).stderr(process::private(&folder.join("errors.log"))?);
    Ok(Some((command, events)))
}

fn arguments(d: &Dispatch, provider: &Provider, prefix: Vec<String>, connection: &Connection) -> Vec<String> {
    let w = &d.worker;
    prefix.into_iter().chain((provider.command)(&w.mode, &w.model, w.provider_id.as_deref(), &connection.args)).collect()
}

/// シグナルで終わったときは負の番号(現行と同じ)。
fn exit_code(status: ExitStatus) -> i64 {
    use std::os::unix::process::ExitStatusExt;
    status.code().map_or_else(|| -i64::from(status.signal().unwrap_or(1)), i64::from)
}

/// 失敗したとき、標準エラーから理由の種類を読む。原文は残さない。
fn diagnose(folder: &Path, response: &mut Response, code: Option<i64>) {
    if code.unwrap_or(0) == 0 && response.error.is_none() {
        return;
    }
    let errors = fs::read(folder.join("errors.log")).unwrap_or_default();
    let reason = String::from_utf8_lossy(&errors).lines().rev().map(failure).find(|r| *r != "provider_error");
    if let Some(reason) = reason {
        response.error = Some(reason.into());
    }
}

/// 書き足されていく出力を、行ごとに読む。
struct Tail {
    file: File,
    rest: Vec<u8>,
}

impl Tail {
    fn open(folder: &Path) -> std::io::Result<Tail> {
        Ok(Tail { file: File::open(folder.join("output.jsonl"))?, rest: vec![] })
    }

    /// last なら、改行で終わっていない最後の行も読む。
    fn read(&mut self, provider: &Provider, response: &mut Response, last: bool) {
        if let Err(e) = self.file.read_to_end(&mut self.rest) {
            eprintln!("meme-flow: {e}");
            if last {
                response.error = Some("incomplete_stream".into());
            }
        }
        let whole = if last { self.rest.len() } else { self.rest.iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1) };
        let lines: Vec<u8> = self.rest.drain(..whole).collect();
        for line in lines.split(|b| *b == b'\n').filter(|l| !l.trim_ascii().is_empty()) {
            provider.read_line(response, line);
        }
    }
}

/// 見届けるプロセスがいない試行の終わり。製品がまだ動いているか、確かめられなければ None。呼ぶ側が、試行のロックを持つ。
pub fn recover(folder: &Path, d: &Dispatch) -> Option<(Response, Option<i64>)> {
    if let Some(saved) = fs::read(folder.join("result.json")).ok().and_then(|b| serde_json::from_slice::<Saved>(&b).ok()) {
        clean(folder);
        return Some((saved.response, saved.code));
    }
    if process::spawned(&folder.join("child")) != Seen::Gone {
        return None;
    }
    let mut response = Response::default();
    if let (Some(provider), Ok(mut tail)) = (providers::find(&d.worker.provider), Tail::open(folder)) {
        tail.read(provider, &mut response, true);
    }
    diagnose(folder, &mut response, None);
    if !response.complete && response.error.is_none() {
        response.error = Some("runner_lost".into());
    }
    keep(d, folder, &response, None);
    Some((response, None))
}
