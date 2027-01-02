//! 子プロセスを作り、待ち、止める唯一の場所。テストの中で呼ばれたら panic する。

use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::PathBuf;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

fn refuse_in_tests() {
    if cfg!(test) {
        panic!("tests must not touch other processes or wait");
    }
}

#[allow(clippy::disallowed_methods)]
pub fn command(program: &str) -> Command {
    refuse_in_tests();
    Command::new(program)
}

#[allow(clippy::disallowed_methods)]
pub fn pause(time: Duration) {
    refuse_in_tests();
    std::thread::sleep(time);
}

/// 端末から切り離し、自分を先頭とする新しいグループで動かす。/dev/tty での質問もできなくなる。
pub fn detach(command: &mut Command) {
    // SAFETY: setsid は、fork の後に呼んでよい
    unsafe {
        command.pre_exec(|| if libc::setsid() < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) });
    }
}

/// detach で作ったグループに送る。送れたら true。signal が 0 なら、残っているかを調べるだけ。
pub fn signal_group(group: i32, signal: i32) -> bool {
    refuse_in_tests();
    // SAFETY: killpg はメモリに触れない
    group > 1 && unsafe { libc::killpg(group, signal) == 0 }
}

/// 止めている途中で、次にすること。
#[derive(Debug, PartialEq)]
pub enum Ending {
    Wait,
    Kill,
    Done,
}

/// waited は、止める合図を送ってからの時間。remaining は、まだ残っているか。
pub fn ending(remaining: bool, waited: Duration, grace: Duration) -> Ending {
    match remaining {
        false => Ending::Done,
        true if waited < grace => Ending::Wait,
        true => Ending::Kill,
    }
}

/// 動いているプロセス。PID は使い回されるので、開始時刻も合わせて見分ける。
#[derive(Clone, Debug, PartialEq)]
pub struct Process {
    pub pid: i32,
    parent: i32,
    group: i32,
    started: String,
    /// 制御端末。無ければ `?` を含む
    pub terminal: String,
    pub command: String,
}

pub fn table() -> Vec<Process> {
    ps(&["-ax"])
}

/// そのプロセスの開始時刻。いなければ None。
pub fn started(pid: i32) -> Option<String> {
    ps(&["-p", &pid.to_string()]).pop().map(|p| p.started)
}

/// 動いているものの、番号と開始時刻。調べられなければ None。
pub fn started_all(pids: &[i32]) -> Option<Vec<(i32, String)>> {
    // 自分も入れる。1つも返らなければ、いないのではなく、ps が失敗している
    let list: Vec<_> = pids.iter().copied().chain([std::process::id() as i32]).map(|pid| pid.to_string()).collect();
    let found = ps(&["-p", &list.join(",")]);
    (!found.is_empty()).then(|| found.iter().map(Process::identity).collect())
}

fn ps(which: &[&str]) -> Vec<Process> {
    // macOS では、端末の名前(tty)で読むと、端末が次々に作られている間、数秒かかることがある
    const TERMINAL: &str = if cfg!(target_os = "macos") { "tdev=" } else { "tty=" };
    let mut ps = command("ps");
    ps.args(which).args(["-ww", "-o", &format!("pid=,ppid=,pgid=,stat=,lstart=,{TERMINAL},command=")]).env("LC_ALL", "C").env("TZ", "UTC");
    let text = ps.stdin(Stdio::null()).stderr(Stdio::null()).output().map(|o| o.stdout).unwrap_or_default();
    read_table(&String::from_utf8_lossy(&text), kernel_start)
}

/// 終わって回収を待つだけのもの(ゾンビ)は除く。exact は、ps より確かな開始時刻。
pub fn read_table(text: &str, exact: impl Fn(i32) -> Option<String>) -> Vec<Process> {
    let row = |line: &str| {
        let mut words = line.split_whitespace();
        let mut number = || words.next()?.parse::<i32>().ok();
        let (pid, parent, group) = (number()?, number()?, number()?);
        let stat = words.next()?;
        // `Sat Jan  2 07:44:41 2027`
        let clock = words.by_ref().take(5).collect::<Vec<_>>().join(" ");
        let started = exact(pid).unwrap_or(clock);
        let terminal = words.next().unwrap_or("?").to_string();
        (!stat.starts_with('Z')).then(|| Process { pid, parent, group, started, terminal, command: words.collect::<Vec<_>>().join(" ") })
    };
    text.lines().filter_map(row).collect()
}

/// Linux の ps は、開始時刻を時計から計算し直すので、時計の調整で1秒ずれることがある。起動からの時間を使う。
/// /proc が無い macOS では None。
fn kernel_start(pid: i32) -> Option<String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat.rsplit_once(')')?.1.split_whitespace().nth(19).map(str::to_string)
}

/// そのプロセスと、その子孫。
pub fn tree(all: &[Process], pid: i32) -> Vec<Process> {
    descend(all.iter().filter(|p| p.pid == pid).cloned().collect(), all)
}

/// そのプロセスと、同じ端末で動いているものと、それぞれの子孫。親が先に終わって、親子の関係が切れたものも含む。
pub fn terminal(all: &[Process], pid: i32) -> Vec<Process> {
    let Some(first) = all.iter().find(|p| p.pid == pid) else { return Vec::new() };
    let beside = all.iter().filter(|p| p.pid != pid && p.terminal == first.terminal && !p.terminal.contains('?'));
    descend(std::iter::once(first).chain(beside).cloned().collect(), all)
}

/// pid が、ancestor から始まったものか。
pub fn is_under(all: &[Process], pid: i32, ancestor: i32) -> bool {
    let parent = |pid: i32| all.iter().find(|p| p.pid == pid).map(|p| p.parent);
    std::iter::successors(Some(pid), |pid| parent(*pid)).take(all.len() + 1).any(|pid| pid == ancestor)
}

/// 先頭のプロセスが終わった後の、グループの残りと、その子孫。先頭と同じ番号のプロセスがいれば、番号を使い回した別のものなので空。
pub fn left_behind(all: &[Process], group: i32) -> Vec<Process> {
    if all.iter().any(|p| p.pid == group) {
        return Vec::new();
    }
    descend(all.iter().filter(|p| p.group == group).cloned().collect(), all)
}

fn descend(mut found: Vec<Process>, all: &[Process]) -> Vec<Process> {
    let mut at = 0;
    while at < found.len() {
        let parent = found[at].pid;
        let children: Vec<_> = all.iter().filter(|p| p.parent == parent && !found.contains(p)).cloned().collect();
        found.extend(children);
        at += 1;
    }
    found
}

impl Process {
    pub fn is_child_of(&self, pid: i32) -> bool {
        self.parent == pid
    }

    /// 後で、同じものがまだいるかを調べるための印。
    pub fn identity(&self) -> (i32, String) {
        (self.pid, self.started.clone())
    }
}

/// 印の付いたもののうち、今もいるもの。番号が同じでも、開始時刻が違えば別のもの。
pub fn surviving(wanted: &[(i32, String)], now: &[Process]) -> Vec<i32> {
    wanted.iter().filter(|(pid, started)| now.iter().any(|p| p.pid == *pid && p.started == *started)).map(|(pid, _)| *pid).collect()
}

/// wanted のうち、今もいるもの。
pub fn remaining(wanted: &[Process], now: &[Process]) -> Vec<Process> {
    wanted.iter().filter(|w| !surviving(&[w.identity()], now).is_empty()).cloned().collect()
}

pub fn signal(pid: i32, signal: i32) {
    refuse_in_tests();
    // SAFETY: kill はメモリに触れない。失敗するのは、もういないとき
    unsafe { libc::kill(pid, signal) };
}

/// SIGTERM を送って待ち、残ったものに SIGKILL を送る。
pub fn end(processes: &[Process], grace: Duration) {
    let since = Instant::now();
    let left = || remaining(processes, &table());
    left().iter().for_each(|p| signal(p.pid, libc::SIGTERM));
    while ending(!left().is_empty(), since.elapsed(), grace) == Ending::Wait {
        pause(Duration::from_millis(100));
    }
    left().iter().for_each(|p| signal(p.pid, libc::SIGKILL));
}

/// 呼んだ側に返す終了コード。シグナルで終わったときは 128 + 番号。
pub fn exit_code(status: ExitStatus) -> i32 {
    status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
}

/// PATH からコマンドを探す。
pub fn find(tool: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(tool))
        .find(|file| file.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[should_panic(expected = "tests must not")]
    fn tests_cannot_start_programs() {
        command("true");
    }

    #[test]
    fn what_remains_is_killed_only_after_the_grace() {
        let grace = Duration::from_secs(5);
        assert_eq!(ending(true, Duration::from_secs(1), grace), Ending::Wait);
        assert_eq!(ending(true, grace, grace), Ending::Kill);
        assert_eq!(ending(false, grace, grace), Ending::Done);
    }

    #[test]
    fn a_signal_becomes_128_plus_its_number() {
        assert_eq!(exit_code(ExitStatus::from_raw(3 << 8)), 3);
        assert_eq!(exit_code(ExitStatus::from_raw(libc::SIGKILL)), 137);
    }

    fn sample() -> Vec<Process> {
        read_table(include_str!("testdata/ps.txt"), |_| None)
    }

    fn pids(found: Vec<Process>) -> Vec<i32> {
        found.iter().map(|p| p.pid).collect()
    }

    #[test]
    fn only_the_product_and_its_descendants_are_chosen() {
        let all = sample();
        assert_eq!(all.len(), 5, "the zombie is not running");
        assert_eq!(pids(tree(&all, 32574)), [32574, 32577, 32578, 32579]);
        assert_eq!(pids(tree(&all, 32573)), [32573]);
        assert_eq!(tree(&all, 1), []);
        assert_eq!([is_under(&all, 32579, 32574), is_under(&all, 32573, 32574)], [true, false]);
    }

    #[test]
    fn a_reused_number_is_never_chosen() {
        let all = sample();
        // 先頭がいるうちは、別のものが番号を使い回したとみなす
        assert_eq!(left_behind(&all, 32574), []);
        let orphans: Vec<_> = all.iter().filter(|p| p.pid != 32574).cloned().collect();
        assert_eq!(pids(left_behind(&orphans, 32574)), [32577, 32578, 32579]);

        let mut later = all.clone();
        later[0].started = "Sat Jan 2 09:00:00 2027".into();
        assert_eq!(pids(remaining(&all[..2], &later)), [32574]);
    }
}
