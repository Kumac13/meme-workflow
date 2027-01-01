//! プロセスの起動・識別・停止。pid は使い回されるので、番号だけでは同じものと決めない。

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

/// spawn で始めたプロセスが動いているか。書いた時刻と始まった時刻が違えば、番号を使い回した別のプロセス。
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
        Ok(None) => Seen::Gone,
        Err(_) => Seen::Unclear,
    }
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

/// spawn で始めた子を、終わるまで見る。間隔ごとに stop を呼び、真なら、まとまりごと止める。返すのは、終わり方と、こちらが止めたか。
pub fn watch(child: &mut Child, mut stop: impl FnMut() -> bool) -> (Option<ExitStatus>, bool) {
    loop {
        thread::sleep(TICK);
        let unwanted = stop();
        match child.try_wait() {
            Ok(Some(status)) => return (Some(status), false),
            Ok(None) => {}
            Err(e) => eprintln!("meme-flow: {e}"),
        }
        if unwanted {
            terminate(child);
            return (child.wait().ok(), true);
        }
    }
}

/// 自分が始めた、まだ回収していないプロセスのまとまりを止める。記録から読んだ pid には使わない。
pub fn terminate(child: &mut Child) {
    let signal = |child: &Child, signal| {
        // SAFETY: 回収していない子の pid は、使い回されない
        unsafe { libc::killpg(child.id() as i32, signal) }
    };
    if !matches!(child.try_wait(), Ok(None)) {
        return;
    }
    signal(child, libc::SIGTERM);
    let until = Instant::now() + Duration::from_secs(2);
    while Instant::now() < until {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        thread::sleep(Duration::from_millis(20));
    }
    signal(child, libc::SIGKILL);
    let _ = child.wait();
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
    command.args(args).stdin(Stdio::null());
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    match finish(&mut command, Duration::from_secs(8)) {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout).trim().to_string(),
        _ => String::new(),
    }
}

/// 出力を別のスレッドで読む。
struct Reader {
    thread: JoinHandle<()>,
    bytes: Arc<Mutex<Vec<u8>>>,
}

impl Reader {
    fn new(pipe: Option<impl Read + Send + 'static>) -> Reader {
        let bytes = Arc::new(Mutex::new(vec![]));
        let to = bytes.clone();
        let thread = thread::spawn(move || {
            let (Some(mut pipe), mut block) = (pipe, [0; 1 << 16]) else { return };
            while let Ok(n @ 1..) = pipe.read(&mut block) {
                to.lock().unwrap_or_else(PoisonError::into_inner).extend_from_slice(&block[..n]);
            }
        });
        Reader { thread, bytes }
    }

    /// 読めた分。コマンドが残した裏のプロセスが出力を開いたままなら、少し待って、そこまでにする。
    fn take(self) -> Vec<u8> {
        let until = Instant::now() + Duration::from_secs(1);
        while !self.thread.is_finished() && Instant::now() < until {
            thread::sleep(Duration::from_millis(1));
        }
        std::mem::take(&mut self.bytes.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

/// command を終わりまで動かす。limit を過ぎたら止めて、エラーにする。標準入力は、呼ぶ側が決める。
pub fn finish(command: &mut Command, limit: Duration) -> io::Result<Output> {
    let mut child = command.stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0).spawn()?;
    let (out, err) = (Reader::new(child.stdout.take()), Reader::new(child.stderr.take()));
    let until = Instant::now() + limit;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(Output { status, stdout: out.take(), stderr: err.take() }),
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

    fn alive(group: u32) -> bool {
        // SAFETY: シグナル 0 は、何も送らずに有無だけを確かめる
        unsafe { libc::kill(-(group as i32), 0) == 0 }
    }

    #[test]
    fn child_is_watched_to_its_end_or_stopped_with_its_group() {
        let temp = tempfile::tempdir().unwrap();
        let mark = temp.path().join("child");
        let mut child = spawn(&mut Command::new("false"), &mark).unwrap();
        let (status, stopped) = watch(&mut child, || false);
        assert_eq!((status.unwrap().code(), stopped, spawned(&mark)), (Some(1), false, Seen::Gone));

        // 孫も同じまとまりで止まる
        let mut child = spawn(Command::new("sh").args(["-c", "sleep 60 & wait"]), &mark).unwrap();
        let mut ticks = 0;
        let (status, stopped) = watch(&mut child, || {
            ticks += 1;
            assert_eq!(spawned(&mark), Seen::Alive);
            ticks == 2
        });
        assert!(stopped && !status.unwrap().success());
        let until = Instant::now() + Duration::from_secs(5);
        while alive(child.id()) {
            assert!(Instant::now() < until, "the group is still there");
            thread::sleep(Duration::from_millis(10));
        }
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
    }
}
