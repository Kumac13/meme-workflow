//! 管理プロセス。実行できるエージェントを選んで動かし、落ちた後の続きを引き受ける。状態の置き場ごとに1つだけ。

use std::fs::{self, File, OpenOptions, TryLockError};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::config::{Config, Paths};
use crate::model::Connect;
use crate::store::Store;
use crate::types::{Error, Result, new_id};
use crate::{runtime, tools};

/// 記録を見に行く間隔。見るのは DB だけで、モデルは動かさない。
const TICK: Duration = Duration::from_millis(100);
/// 止めるとき、実行中の処理が区切りまで進むのを待つ時間。過ぎたら終わり、次の起動で続きを行う。
const GRACE: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub state: &'static str,
    pub pid: Option<i64>,
    pub started_at: Option<i64>,
}

impl Status {
    pub fn running(&self) -> bool {
        self.state == "running"
    }
}

fn lock_file(paths: &Paths) -> Result<File> {
    fs::create_dir_all(&paths.state)?;
    Ok(OpenOptions::new().create(true).truncate(false).write(true).open(paths.lock())?)
}

/// ロックを取る。別の管理プロセスが持っていれば None。
fn acquire(paths: &Paths) -> Result<Option<File>> {
    let file = lock_file(paths)?;
    let until = Instant::now() + Duration::from_secs(1);
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            // status が一瞬だけ共有ロックを取ることがあるので、少し待つ
            Err(TryLockError::WouldBlock) if Instant::now() < until => thread::sleep(Duration::from_millis(20)),
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(e)) => return Err(e.into()),
        }
    }
}

/// 動いているかを、pid ではなくロックで確かめる。
pub fn status(paths: &Paths, store: &Store) -> Result<Status> {
    match lock_file(paths)?.try_lock_shared() {
        Ok(()) => Ok(Status { state: "stopped", pid: None, started_at: None }),
        Err(TryLockError::WouldBlock) => {
            let (pid, started_at) = store.last_manager()?.unzip();
            Ok(Status { state: "running", pid, started_at })
        }
        Err(TryLockError::Error(e)) => Err(e.into()),
    }
}

/// 管理プロセスを、端末から切り離して起動する。動いていれば、そのまま。
pub fn start(paths: &Paths, store: &Store) -> Result<(Status, bool)> {
    let now = status(paths, store)?;
    if now.running() {
        return Ok((now, false));
    }
    let log = OpenOptions::new().create(true).append(true).open(paths.log())?;
    let mut command = Command::new(std::env::current_exe()?);
    command.args(["manager", "run"]).current_dir("/").stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log);
    command.env("MEME_FLOW_STATE_DIR", std::path::absolute(&paths.state)?).env("MEME_FLOW_CONFIG_DIR", std::path::absolute(&paths.config)?);
    // SAFETY: fork の後に呼んでよい setsid だけを使う。端末を閉じても止まらないようにする
    unsafe {
        command.pre_exec(|| if libc::setsid() < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) });
    }
    let mut child = command.spawn()?;
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        let now = status(paths, store)?;
        if now.running() && now.pid.is_some() {
            return Ok((now, true));
        }
        if child.try_wait()?.is_some() || Instant::now() > until {
            return Err(Error::unavailable(format!("The manager did not start. See {}", paths.log().display())));
        }
        thread::sleep(Duration::from_millis(30));
    }
}

/// 止めるよう頼み、終わるまで待つ。
pub fn stop(paths: &Paths, store: &mut Store) -> Result<(Status, bool)> {
    let now = status(paths, store)?;
    if !now.running() {
        return Ok((now, false));
    }
    store.request_stop()?;
    let until = Instant::now() + GRACE + Duration::from_secs(3);
    while Instant::now() < until {
        let now = status(paths, store)?;
        if !now.running() {
            return Ok((now, true));
        }
        thread::sleep(Duration::from_millis(30));
    }
    Err(Error { code: "busy", message: "The manager did not stop yet".into(), retryable: true })
}

/// 管理プロセスの本体。止めるよう頼まれるか、quit が立つまで動く。
pub fn run(paths: &Paths, connect: Arc<Connect>, quit: &AtomicBool) -> Result<()> {
    let Some(_lock) = acquire(paths)? else {
        return Err(Error::conflict("Another manager is running for this state directory"));
    };
    let mut store = Store::open(paths)?;
    let id = new_id();
    for (call, target, version) in store.start_manager(&id, std::process::id())? {
        if let Some(result) = tools::settle(&call.name, &call.input, &target, &version) {
            store.end_call(&call, result.as_deref().map_err(String::as_str))?;
        }
    }
    let stopping = Arc::new(AtomicBool::new(false));
    // 同時に動かすのは1つ。複数の親を並べて動かすのは、次の段階で行う
    let mut job: Option<JoinHandle<()>> = None;
    while !quit.load(Ordering::Relaxed) && !store.stop_requested(&id)? {
        if job.as_ref().is_some_and(JoinHandle::is_finished) {
            finished(job.take());
        }
        if job.is_none()
            && let Some(claim) = store.claim(&id)?
        {
            let (paths, connect, stopping) = (paths.clone(), connect.clone(), stopping.clone());
            job = Some(thread::spawn(move || {
                // 設定は実行のたびに読む。書き換えは、次の実行から効く
                let ended = Store::open(&paths).and_then(|mut s| runtime::run(&mut s, &Config::load(&paths), &*connect, &claim, &stopping));
                if let Err(e) = ended {
                    eprintln!("meme-flow: run {}: {e}", claim.run);
                }
            }));
        }
        thread::sleep(TICK);
    }
    stopping.store(true, Ordering::Relaxed);
    let until = Instant::now() + GRACE;
    while job.as_ref().is_some_and(|j| !j.is_finished()) && Instant::now() < until {
        thread::sleep(Duration::from_millis(20));
    }
    if job.as_ref().is_none_or(JoinHandle::is_finished) {
        finished(job);
    }
    store.stop_manager(&id)
}

fn finished(job: Option<JoinHandle<()>>) {
    if job.is_some_and(|j| j.join().is_err()) {
        eprintln!("meme-flow: a run ended unexpectedly");
    }
}
