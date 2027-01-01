//! プロセスの起動・識別・停止。pid は使い回されるので、番号だけでは同じものと決めない。

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, UNIX_EPOCH};

use crate::external::command::KEYS;

/// 終わりと停止の要求を見に行く間隔。
const TICK: Duration = Duration::from_millis(150);

/// プロセスを見た結果。確かめられないことは、消えたことと区別する。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Seen {
    Alive,
    Gone,
    Unclear,
}

/// 利用者だけが読めるファイルを作る。
pub fn private(path: &Path) -> io::Result<File> {
    OpenOptions::new().create(true).truncate(true).write(true).mode(0o600).open(path)
}

/// プロセスが動いている間、持ち続けるロック。プロセスが消えると、OS が外す。wait を過ぎても取れなければ None。
pub fn hold(path: &Path, wait: Duration) -> io::Result<Option<File>> {
    let file = OpenOptions::new().create(true).truncate(false).write(true).mode(0o600).open(path)?;
    let until = Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            // holder が一瞬だけ共有ロックを取ることがあるので、少し待つ
            Err(TryLockError::WouldBlock) if Instant::now() < until => thread::sleep(Duration::from_millis(20)),
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Error(e)) => return Err(e),
        }
    }
}

/// hold のロックを持つプロセスがいるか。
pub fn holder(path: &Path) -> Seen {
    match File::open(path).map(|f| f.try_lock_shared()) {
        Ok(Ok(())) => Seen::Gone,
        Ok(Err(TryLockError::WouldBlock)) => Seen::Alive,
        _ => Seen::Unclear,
    }
}

/// command を新しいプロセスのまとまりで始める。子は、プログラムに替わる前に自分の pid を mark に書く。
/// 起動した側がその直後に落ちても、起動したことが分かる。
pub fn spawn(command: &mut Command, mark: &Path) -> io::Result<Child> {
    let file = private(mark)?;
    // SAFETY: fork の後に呼んでよい setsid・getpid・write だけを使う。file は、この関数が終わるまで開いている
    let fd = file.as_raw_fd();
    unsafe {
        command.pre_exec(move || {
            if libc::setsid() < 0 {
                return Err(io::Error::last_os_error());
            }
            let pid = libc::getpid().to_le_bytes();
            if libc::write(fd, pid.as_ptr().cast(), pid.len()) != pid.len() as isize { Err(io::Error::last_os_error()) } else { Ok(()) }
        });
    }
    let child = command.spawn();
    if child.is_err() {
        let _ = fs::remove_file(mark);
    }
    child
}

/// spawn で始めたまとまりが動いているか。書いた時刻と始まった時刻が違えば、番号を使い回した別のプロセス。
/// 先頭が終わっていても、残した子が1つでも動いていれば、終わりとはしない。まとまりがある間、その番号は使い回されない。
pub fn spawned(mark: &Path) -> Seen {
    let (pid, written) = match fs::read(mark).and_then(|b| Ok((b, fs::metadata(mark)?.modified()?))) {
        Ok((bytes, written)) => match bytes.try_into() {
            Ok(bytes) => (i32::from_le_bytes(bytes), written),
            Err(_) => return Seen::Gone,
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Seen::Gone,
        Err(_) => return Seen::Unclear,
    };
    match started(pid) {
        Ok(Some(started)) => {
            let written = written.duration_since(UNIX_EPOCH).unwrap_or_default();
            if started.abs_diff(written) <= Duration::from_secs(2) { Seen::Alive } else { Seen::Gone }
        }
        Ok(None) => if signal(pid, 0) { Seen::Alive } else { Seen::Gone },
        Err(_) => Seen::Unclear,
    }
}

/// まとまりにシグナルを送る。0 なら、何も送らずに有無だけを確かめる。macOS では、終わって回収を待つだけのものは数えない。
fn signal(group: i32, signal: i32) -> bool {
    // SAFETY: 整数だけを渡す
    unsafe { libc::killpg(group, signal) == 0 }
}

/// 子が終わったか。回収はしないので、その番号はまだ使い回されない。
fn ended(child: &Child) -> io::Result<bool> {
    // SAFETY: siginfo_t は整数とポインターの並びだけなので、0 で埋めた値は正しい
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    // SAFETY: info は書き込める場所
    if unsafe { libc::waitid(libc::P_PID, child.id(), &mut info, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: waitid が書いたか、0 のまま
    Ok(unsafe { info.si_pid() } != 0)
}

/// pid のプロセスが始まった時刻。いなければ None、読めなければエラー。
#[cfg(target_os = "macos")]
fn started(pid: i32) -> io::Result<Option<Duration>> {
    // SAFETY: proc_bsdinfo は整数と文字の並びだけなので、0 で埋めた値は正しい
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = size_of::<libc::proc_bsdinfo>() as i32;
    // SAFETY: info は size バイトの書き込める場所
    let read = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
    if read == size {
        let zombie = info.pbi_status == libc::SZOMB;
        return Ok((!zombie).then(|| Duration::new(info.pbi_start_tvsec, info.pbi_start_tvusec as u32 * 1000)));
    }
    match io::Error::last_os_error() {
        e if e.raw_os_error() == Some(libc::ESRCH) => Ok(None),
        e => Err(e),
    }
}

/// 始まった時刻を読めない OS では、いないことだけを確かめる。
#[cfg(not(target_os = "macos"))]
fn started(pid: i32) -> io::Result<Option<Duration>> {
    // SAFETY: シグナル 0 は、何も送らずに有無だけを確かめる
    if unsafe { libc::kill(pid, 0) } == 0 {
        return Err(io::Error::other("Cannot read the start time of a process on this system"));
    }
    match io::Error::last_os_error() {
        e if e.raw_os_error() == Some(libc::ESRCH) => Ok(None),
        e => Err(e),
    }
}

/// spawn で始めた子を、終わるまで見る。間隔ごとに stop を呼び、真なら止める。返すのは、終わり方と、こちらが止めたか。
/// 子が自分で終わったときも、残した子がファイルを変え続けないように、まとまり全体が終わってから返る。
pub fn watch(child: &mut Child, mut stop: impl FnMut() -> bool) -> (Option<ExitStatus>, bool) {
    loop {
        thread::sleep(TICK);
        let unwanted = stop();
        let over = ended(child).unwrap_or_else(|e| {
            eprintln!("meme-flow: {e}");
            false
        });
        if over || unwanted {
            return (terminate(child), !over);
        }
    }
}

/// 自分が始めた、まだ回収していないプロセスのまとまりを止め、全部の終わりを確かめてから、先頭を回収する。記録から読んだ pid には使わない。
pub fn terminate(child: &mut Child) -> Option<ExitStatus> {
    let group = child.id() as i32;
    // 先頭が回収済みなら、番号はもう別のものかもしれない
    let left = |child: &Child| ended(child).is_ok_and(|over| !over || signal(group, 0));
    let brief = Duration::from_secs(2);
    if left(child) {
        signal(group, libc::SIGTERM);
    }
    let asked = Instant::now();
    while left(child) && asked.elapsed() < brief {
        thread::sleep(Duration::from_millis(20));
    }
    // macOS の外では、回収を待つだけの先頭も数えられるので、いつまでも待たない
    while left(child) && (cfg!(target_os = "macos") || asked.elapsed() < 2 * brief) {
        signal(group, libc::SIGKILL);
        thread::sleep(Duration::from_millis(20));
    }
    child.wait().ok()
}

/// このプロセスの親から順に、先祖の pid。読めなければ空。
pub fn ancestors() -> Vec<i64> {
    let text = output(Path::new("/bin/ps"), &["-axo", "pid=,ppid="], None);
    let parents: HashMap<i64, i64> = text.lines().filter_map(|l| l.trim().split_once(' ')).filter_map(|(pid, parent)| Some((pid.parse().ok()?, parent.trim().parse().ok()?))).collect();
    let (mut found, mut pid) = (vec![], i64::from(std::process::id()));
    while let Some(parent) = parents.get(&pid).filter(|p| **p > 1 && !found.contains(*p)) {
        found.push(*parent);
        pid = *parent;
    }
    found
}

pub fn which(name: &str) -> Option<PathBuf> {
    let runs = |path: &PathBuf| {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if name.contains('/') {
        return Some(PathBuf::from(name)).filter(runs);
    }
    std::env::split_paths(&std::env::var_os("PATH")?).filter(|d| !d.as_os_str().as_bytes().is_empty()).map(|d| d.join(name)).find(runs)
}

/// 短く終わるコマンドの標準出力。失敗か時間切れなら空。
pub fn output(program: &Path, args: &[&str], cwd: Option<&Path>) -> String {
    let mut command = Command::new(program);
    command.args(args);
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    command_output(&mut command)
}

pub(super) fn command_output(command: &mut Command) -> String {
    command.stdin(Stdio::null());
    // 製品の確かめにも使う
    for name in KEYS {
        command.env_remove(name);
    }
    match finish(command, Duration::from_secs(8)) {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout).trim().to_string(),
        _ => String::new(),
    }
}

/// 出力を別のスレッドで読む。
struct Reader {
    /// 終わりまで読めたか
    thread: JoinHandle<bool>,
    bytes: Arc<Mutex<Vec<u8>>>,
}

impl Reader {
    fn new(pipe: Option<impl Read + Send + 'static>) -> Reader {
        let bytes = Arc::new(Mutex::new(vec![]));
        let to = bytes.clone();
        let thread = thread::spawn(move || {
            let (Some(mut pipe), mut block) = (pipe, [0; 1 << 16]) else { return true };
            loop {
                match pipe.read(&mut block) {
                    Ok(0) => return true,
                    Ok(n) => to.lock().unwrap_or_else(PoisonError::into_inner).extend_from_slice(&block[..n]),
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => return false,
                }
            }
        });
        Reader { thread, bytes }
    }

    /// 読めた分と、それが全部か。コマンドが残した裏のプロセスが出力を開いたままなら、少し待って、そこまでにする。
    fn take(self) -> (Vec<u8>, bool) {
        let until = Instant::now() + Duration::from_secs(2);
        while !self.thread.is_finished() && Instant::now() < until {
            thread::sleep(Duration::from_millis(1));
        }
        let whole = self.thread.is_finished() && self.thread.join().unwrap_or(false);
        (std::mem::take(&mut self.bytes.lock().unwrap_or_else(PoisonError::into_inner)), whole)
    }
}

/// command を終わりまで動かす。limit を過ぎたら止めて、エラーにする。標準入力は、呼ぶ側が決める。
/// 標準出力を終わりまで読めなければ、途中までのものを結果とせず、エラーにする。標準エラーは説明に使うだけなので、読めた分でよい。
pub fn finish(command: &mut Command, limit: Duration) -> io::Result<Output> {
    let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0).spawn()?;
    let (out, err) = (Reader::new(child.stdout.take()), Reader::new(child.stderr.take()));
    let until = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let (stdout, whole) = out.take();
                if !whole {
                    return Err(io::Error::other("Its output could not be read to the end"));
                }
                return Ok(Output { status, stdout, stderr: err.take().0 });
            }
            Ok(None) if Instant::now() < until => thread::sleep(Duration::from_millis(5)),
            Ok(None) => {
                terminate(&mut child);
                return Err(io::Error::new(io::ErrorKind::TimedOut, "It did not end in time"));
            }
            Err(e) => {
                terminate(&mut child);
                return Err(e);
            }
        }
    }
}

/// 子プロセスの管理だけを、ふつうのコマンドで確かめる。製品の名前・引数・設定は通さない。
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_is_watched_to_its_end_or_stopped_with_its_group() {
        let temp = tempfile::tempdir().unwrap();
        let mark = temp.path().join("child");
        let mut child = spawn(&mut Command::new("false"), &mark).unwrap();
        let (status, stopped) = watch(&mut child, || false);
        assert_eq!((status.unwrap().code(), stopped, spawned(&mark)), (Some(1), false, Seen::Gone));

        // 止まらない孫が残れば、先頭が終わっていても、まだ終わりではない。返ったときには、まとまり全体がいない
        let stubborn = "(trap '' TERM; while :; do sleep 0.1; done) & ";
        let ready = temp.path().join("ready");
        let script = format!("{stubborn} sleep 0.3; : > '{}'; exit 7", ready.display());
        let mut child = spawn(Command::new("sh").args(["-c", &script]), &mark).unwrap();
        while !ready.exists() || !ended(&child).unwrap() {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(spawned(&mark), Seen::Alive);
        let (status, stopped) = watch(&mut child, || false);
        assert_eq!((status.unwrap().code(), stopped, signal(child.id() as i32, 0), spawned(&mark)), (Some(7), false, false, Seen::Gone));

        let mut child = spawn(Command::new("sh").args(["-c", &format!("{stubborn} sleep 60")]), &mark).unwrap();
        let mut ticks = 0;
        let (status, stopped) = watch(&mut child, || {
            ticks += 1;
            assert_eq!(spawned(&mark), Seen::Alive);
            ticks == 2
        });
        assert!(stopped && !status.unwrap().success());
        assert!(!signal(child.id() as i32, 0), "the group is still there");
        assert!(spawn(&mut Command::new("/none/program"), &mark).is_err() && !mark.exists());
    }

    #[test]
    fn same_number_is_not_the_same_process() {
        let temp = tempfile::tempdir().unwrap();
        let mark = temp.path().join("child");
        let mut child = spawn(Command::new("sleep").arg("60"), &mark).unwrap();
        // SAFETY: 読むだけ
        assert_eq!(unsafe { libc::getsid(child.id() as i32) }, child.id() as i32); // 起動した側から切り離されている
        assert_eq!(spawned(&mark), Seen::Alive);
        // 前に書いた印なら、番号が同じでも別のプロセス
        File::options().write(true).open(&mark).unwrap().set_modified(std::time::SystemTime::now() - Duration::from_secs(3600)).unwrap();
        let seen = spawned(&mark);
        terminate(&mut child);
        assert_eq!(seen, if cfg!(target_os = "macos") { Seen::Gone } else { Seen::Unclear });
    }

    #[test]
    fn lock_shows_whether_its_holder_is_there() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("lock");
        assert_eq!(holder(&path), Seen::Unclear);
        let lock = hold(&path, Duration::ZERO).unwrap().unwrap();
        assert!(holder(&path) == Seen::Alive && hold(&path, Duration::ZERO).unwrap().is_none());
        drop(lock);
        assert!(holder(&path) == Seen::Gone && hold(&path, Duration::ZERO).unwrap().is_some());
    }

    #[test]
    fn short_command_is_read_or_stopped_in_time() {
        let out = finish(Command::new("echo").arg("x"), Duration::from_secs(5)).unwrap();
        assert_eq!(out.stdout, b"x\n");
        let late = finish(Command::new("sleep").arg("60"), Duration::from_millis(50));
        assert_eq!(late.unwrap_err().kind(), io::ErrorKind::TimedOut);
        // 残した裏のプロセスが出力を開いたままなら、途中までの出力を成功とはしない。標準エラーだけなら、読めた分でよい
        let background = |to: &str| finish(Command::new("sh").args(["-c", &format!("echo x; sleep 3 {to} &")]), Duration::from_secs(5));
        assert!(background("2>/dev/null").unwrap_err().to_string().contains("read to the end"));
        assert_eq!(background(">/dev/null").unwrap().stdout, b"x\n");
    }
}
