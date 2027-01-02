//! プロセスを調べて止める。PID は使い回されるので、開始時刻も合わせて見分ける。

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq)]
pub struct Process {
    pub pid: i32,
    parent: i32,
    group: i32,
    started: String,
}

/// 動いているプロセス。終わって回収を待つだけのもの(ゾンビ)は除く。
fn table(only: Option<i32>) -> Vec<Process> {
    let mut ps = Command::new("ps");
    match only {
        Some(pid) => ps.args(["-p", &pid.to_string()]),
        None => ps.arg("-ax"),
    };
    ps.args(["-o", "pid=,ppid=,pgid=,stat=,lstart="]).env("LC_ALL", "C").env("TZ", "UTC");
    let Ok(output) = ps.stdin(Stdio::null()).stderr(Stdio::null()).output() else { return Vec::new() };
    let row = |line: &str| {
        let mut words = line.split_whitespace();
        let (pid, parent, group) = (words.next()?.parse().ok()?, words.next()?.parse().ok()?, words.next()?.parse().ok()?);
        let stat = words.next()?;
        let started = kernel_start(pid).unwrap_or_else(|| words.collect::<Vec<_>>().join(" "));
        (!stat.starts_with('Z')).then_some(Process { pid, parent, group, started })
    };
    String::from_utf8_lossy(&output.stdout).lines().filter_map(row).collect()
}

/// Linux の ps は、開始時刻を時計から計算し直すので、時計の調整で1秒ずれることがある。起動からの時間を使う。
#[cfg(target_os = "linux")]
fn kernel_start(pid: i32) -> Option<String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    stat.rsplit_once(')')?.1.split_whitespace().nth(19).map(str::to_string)
}

#[cfg(not(target_os = "linux"))]
fn kernel_start(_: i32) -> Option<String> {
    None
}

pub fn started(pid: i32) -> Option<String> {
    table(Some(pid)).pop().map(|p| p.started)
}

/// その番号と開始時刻のプロセスと、その子孫。子孫が先。
pub fn tree(pid: i32) -> Vec<Process> {
    let all = table(None);
    let roots = all.iter().filter(|p| p.pid == pid).cloned().collect();
    descend(roots, &all)
}

/// 先頭のプロセスが終わった後の、グループの残りと、その子孫。先頭と同じ番号のプロセスがいれば、別のものなので空。
pub fn left_behind(group: i32) -> Vec<Process> {
    let all = table(None);
    if all.iter().any(|p| p.pid == group) {
        return Vec::new();
    }
    let roots = all.iter().filter(|p| p.group == group).cloned().collect();
    descend(roots, &all)
}

fn descend(mut found: Vec<Process>, all: &[Process]) -> Vec<Process> {
    let mut at = 0;
    while at < found.len() {
        let parent = found[at].pid;
        let children: Vec<_> = all.iter().filter(|p| p.parent == parent && !found.contains(p)).cloned().collect();
        found.extend(children);
        at += 1;
    }
    found.reverse();
    found
}

pub fn signal(pid: i32, signal: i32) -> bool {
    // SAFETY: kill はメモリに触れない
    pid > 1 && unsafe { libc::kill(pid, signal) == 0 }
}

fn alive(wanted: &[Process]) -> Vec<Process> {
    if wanted.is_empty() {
        return Vec::new();
    }
    let now = table(None);
    wanted.iter().filter(|w| now.iter().any(|p| p.pid == w.pid && p.started == w.started)).cloned().collect()
}

/// SIGTERM を送って待ち、残ったものに SIGKILL を送る。
pub fn end(processes: &[Process], grace: Duration) {
    let mut left = alive(processes);
    for process in &left {
        signal(process.pid, libc::SIGTERM);
    }
    let since = Instant::now();
    while !left.is_empty() && since.elapsed() < grace {
        std::thread::sleep(Duration::from_millis(100));
        left = alive(&left);
    }
    for process in left {
        signal(process.pid, libc::SIGKILL);
    }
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
    fn a_tree_is_found_and_ended() {
        let mut child = Command::new("sh").args(["-c", "sleep 60 & wait"]).spawn().unwrap();
        let pid = child.id() as i32;
        std::thread::sleep(Duration::from_millis(200));
        assert!(started(pid).is_some());
        let tree = tree(pid);
        assert_eq!((tree.len(), tree[1].pid), (2, pid));
        end(&tree, Duration::from_secs(5));
        assert!(alive(&tree).is_empty());
        child.wait().unwrap();
        assert_eq!(started(pid), None);
    }
}
