//! プロセスの起動・識別・停止。pid は使い回されるので、番号だけでは同じものと決めない。

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, UNIX_EPOCH};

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

/// 見届けるプロセスが動いている間、持ち続けるロック。プロセスが消えると、OS が外す。
pub fn hold(path: &Path) -> io::Result<Option<File>> {
    let file = OpenOptions::new().create(true).truncate(false).write(true).mode(0o600).open(path)?;
    let until = Instant::now() + Duration::from_secs(2);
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
    command.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).process_group(0);
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    let Ok(mut child) = command.spawn() else { return String::new() };
    let Some(mut out) = child.stdout.take() else { return String::new() };
    let reader = thread::spawn(move || {
        let mut text = vec![];
        let _ = out.read_to_end(&mut text);
        String::from_utf8_lossy(&text).trim().to_string()
    });
    let until = Instant::now() + Duration::from_secs(8);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return if status.success() { reader.join().unwrap_or_default() } else { String::new() },
            Ok(None) if Instant::now() < until => thread::sleep(Duration::from_millis(10)),
            _ => {
                terminate(&mut child);
                return String::new();
            }
        }
    }
}
