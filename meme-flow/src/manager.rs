//! 管理プロセス。製品の親の状態を記録に写し、担当を見届け、循環待ちを見つける。モデルは動かさない。状態の置き場ごとに1つだけ。

use std::fs::{self, File, OpenOptions, TryLockError};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

use crate::cli::DEFAULT;
use crate::config::{Config, Paths, normalize};
use crate::external::{self, command::KEYS};
use crate::store::{Cycle, Limits, NewMaster, Store};
use crate::types::{Error, Result, new_id};
use crate::worker::Workers;

/// 止める要求を見に行く間隔。見るのは DB だけで、モデルは動かさない。
const TICK: Duration = Duration::from_millis(100);
/// 止めるとき、実行中の処理が区切りまで進むのを待つ時間。過ぎたら終わり、次の起動で続きを行う。
const GRACE: Duration = Duration::from_secs(10);
/// 循環待ちを確かめる間隔。記録だけで決めるので、モデルは動かさない。
const WATCH: Duration = Duration::from_secs(1);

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
pub(crate) fn acquire(paths: &Paths) -> Result<Option<File>> {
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
    command.envs(paths.env()?);
    for name in KEYS {
        command.env_remove(name);
    }
    // SAFETY: fork の後に呼んでよい setsid だけを使う。端末を閉じても止まらないようにする
    unsafe {
        command.pre_exec(|| if libc::setsid() < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) });
    }
    let mut child = command.spawn()?;
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        let now = status(paths, store)?;
        // 前の管理プロセスが落ちていると、その pid が残っている
        if now.running() && now.pid == Some(child.id().into()) {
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

/// 新着を知らせて同時に動かす親の数と、エージェントどうしの頼みごとの上限の設定。config.json の limits と、Project ごとの max_running を読む。
///
/// {"limits": {"running": 4, "per_project": 2, "depth": 8, "exchanges": 10}, "projects": [{"name": "demo", "max_running": 1}]}
pub fn limits(paths: &Paths) -> Limits {
    let raw: Value = fs::read_to_string(paths.config_file()).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let count = |v: &Value| v.as_u64().filter(|n| *n > 0).map(|n| n as usize);
    let mut out = Limits::default();
    out.running = count(&raw["limits"]["running"]).unwrap_or(out.running);
    out.per_project = count(&raw["limits"]["per_project"]).unwrap_or(out.per_project);
    out.depth = count(&raw["limits"]["depth"]).unwrap_or(out.depth);
    out.exchanges = count(&raw["limits"]["exchanges"]).unwrap_or(out.exchanges);
    let own: Vec<(&str, usize)> =
        raw["projects"].as_array().into_iter().flatten().filter_map(|e| Some((e["root"].as_str()?, count(&e["max_running"])?))).collect();
    if !own.is_empty() {
        // 名前を省いた Project もあるので、名前の決め方は設定の側に合わせる
        let projects = Config::load(paths).projects;
        for (root, n) in own {
            if let Some(project) = projects.iter().find(|p| p.root == normalize(root)) {
                out.projects.insert(project.name.clone(), n);
            }
        }
    }
    out
}

/// 管理プロセスの本体。止めるよう頼まれるか、quit が立つまで動く。
pub fn run(paths: &Paths, quit: &AtomicBool) -> Result<()> {
    let workers = Arc::new(Workers::new(paths)?);
    // 古い記録は、ロックが空いている間に直すので、先に開く
    let mut store = Store::open(paths)?;
    let Some(_lock) = acquire(paths)? else {
        return Err(Error::conflict("Another manager is running for this state directory"));
    };
    let id = new_id();
    for (call, ..) in store.start_manager(&id, std::process::id())? {
        store.lose_call(&call)?;
    }
    let stopping = Arc::new(AtomicBool::new(false));
    external::keep(paths.clone(), stopping.clone());
    let mut watched: Option<Instant> = None;
    let mut tending = tend(paths, &workers, &stopping);
    while !quit.load(Ordering::Relaxed) {
        if tending.is_finished() {
            tending = tend(paths, &workers, &stopping);
        }
        let watch = watched.is_none_or(|t| t.elapsed() >= WATCH);
        if watch {
            watched = Some(Instant::now());
        }
        match tick(paths, &mut store, &id, watch) {
            Ok(true) => {}
            Ok(false) => break,
            // 混雑で書けなかっただけなら、次の回でやり直す
            Err(e) if e.retryable => eprintln!("meme-flow: {e}"),
            Err(e) => return Err(e),
        }
        thread::sleep(TICK);
    }
    stopping.store(true, Ordering::Relaxed);
    let until = Instant::now() + GRACE;
    while !tending.is_finished() && Instant::now() < until {
        thread::sleep(Duration::from_millis(20));
    }
    store.stop_manager(&id)
}

/// 外部の CLI の担当を見る。終わりを拾い、届いたものがあれば続きを始め、使い終わった worktree を片付ける。モデルは呼ばない。
/// 製品の CLI を調べる間、循環待ちの確認を待たせないように、別のスレッドで動かす。失敗しても次の回でやり直す。
fn tend(paths: &Paths, workers: &Arc<Workers>, stopping: &Arc<AtomicBool>) -> JoinHandle<()> {
    let (paths, workers, stopping) = (paths.clone(), workers.clone(), stopping.clone());
    thread::spawn(move || {
        let (mut store, mut said) = (None, String::new());
        while !stopping.load(Ordering::Relaxed) {
            let result = match &mut store {
                Some(store) => workers.reconcile(store).and(workers.resume_pending(store)).and(workers.tidy(store)),
                empty => Store::open(&paths).map(|opened| *empty = Some(opened)),
            };
            let error = result.err().map(|e| e.message).unwrap_or_default();
            // 同じ失敗が続くときは、1回だけ書く
            if error != said && !error.is_empty() {
                eprintln!("meme-flow: workers: {error}");
            }
            said = error;
            let next = Instant::now() + WATCH;
            while Instant::now() < next && !stopping.load(Ordering::Relaxed) {
                thread::sleep(TICK);
            }
        }
    })
}

/// 循環待ちを確かめ、見つけたら Master 宛てに1回だけ残す。Master は開かない。止めるよう頼まれていれば false。
fn tick(paths: &Paths, store: &mut Store, id: &str, watch: bool) -> Result<bool> {
    if store.stop_requested(id)? {
        return Ok(false);
    }
    if watch {
        store.settle_cycles()?;
        for cycle in store.cycles()? {
            store.raise_cycle(&cycle, new_master(paths, store, &cycle)?.as_ref())?;
        }
    }
    Ok(true)
}

/// Master をまだ作っていないときの材料。循環の中の最初のエージェントの Project と、既定の製品を使う。
fn new_master(paths: &Paths, store: &Store, cycle: &Cycle) -> Result<Option<NewMaster>> {
    let agent = store.agent(&cycle.requests[0].1)?;
    let config = Config::load(paths);
    Ok(config.project(&agent.project).ok().map(|project| NewMaster { project: project.clone(), provider: DEFAULT, model: String::new() }))
}
