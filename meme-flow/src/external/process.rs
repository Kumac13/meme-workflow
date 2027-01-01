//! プロセスの一覧と、そのつながり。

use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct Process {
    pub parent: u32,
    /// 始まった時刻。番号が使い回されたことを見分ける
    pub started: String,
    pub command: String,
}

pub struct Processes(HashMap<u32, Process>);

impl Processes {
    /// いまの一覧。読めなければ None。
    pub fn read() -> Option<Processes> {
        let mut ps = Command::new("/bin/ps");
        // 時刻は、呼んだ場所の言語と時間帯によらない形で出す
        ps.args(["-axo", "pid=,ppid=,lstart=,command="]).env("LC_ALL", "C").env("TZ", "UTC");
        let (ok, out, _) = output(ps)?;
        ok.then(|| Processes::listed(&out))
    }

    /// ps の出力から。
    pub(super) fn listed(out: &str) -> Processes {
        Processes(out.lines().filter_map(parse).collect())
    }

    pub fn get(&self, pid: u32) -> Option<&Process> {
        self.0.get(&pid)
    }

    /// 親から順に、先祖。途中で切れていれば、そこまで。
    pub fn ancestors(&self, pid: u32) -> Vec<(u32, &Process)> {
        let (mut at, mut found) = (pid, vec![]);
        while let Some(parent) = self.get(at).map(|p| p.parent).filter(|p| *p > 1 && found.len() < self.0.len()) {
            let Some(process) = self.get(parent) else { break };
            found.push((parent, process));
            at = parent;
        }
        found
    }

    /// pid が root そのものか、その子孫か。
    pub fn inside(&self, pid: u32, root: u32) -> bool {
        pid == root || self.ancestors(pid).iter().any(|(p, _)| *p == root)
    }

    /// root と、その子孫。
    pub fn within(&self, root: u32) -> Vec<(u32, &Process)> {
        self.0.iter().filter(|(pid, _)| self.inside(**pid, root)).map(|(pid, p)| (*pid, p)).collect()
    }
}

/// `pid ppid 曜日 月 日 時刻 年 コマンド`。
fn parse(line: &str) -> Option<(u32, Process)> {
    let mut rest = line;
    let mut word = || {
        let (word, left) = rest.trim_start().split_once(' ')?;
        rest = left;
        Some(word)
    };
    let (pid, parent) = (word()?.parse().ok()?, word()?.parse().ok()?);
    let started = [word()?, word()?, word()?, word()?, word()?].join(" ");
    Some((pid, Process { parent, started, command: rest.trim_start().to_string() }))
}

/// 外のコマンドを動かす。(成功したか, 標準出力, 標準エラー)。始められないか、5秒で終わらなければ None。
pub(super) fn output(mut command: Command) -> Option<(bool, String, String)> {
    let child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().ok()?;
    let pid = child.id() as libc::pid_t;
    let (done, wait) = mpsc::channel();
    thread::spawn(move || done.send(child.wait_with_output()));
    match wait.recv_timeout(Duration::from_secs(5)) {
        Ok(out) => {
            let out = out.ok()?;
            let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
            Some((out.status.success(), text(&out.stdout), text(&out.stderr)))
        }
        Err(_) => {
            // SAFETY: 自分が始めて、まだ終わりを受け取っていない子だけに送る
            unsafe { libc::kill(pid, libc::SIGKILL) };
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_real_processes() {
        let (pid, process) = parse("  12     1 Thu Dec 31 10:18:54 2026     /usr/libexec/logd -x y").unwrap();
        assert_eq!((pid, process.parent, process.started.as_str(), process.command.as_str()), (12, 1, "Thu Dec 31 10:18:54 2026", "/usr/libexec/logd -x y"));
        let now = Processes::read().unwrap();
        let (parent, _) = now.ancestors(std::process::id())[0];
        assert!(now.inside(std::process::id(), parent) && !now.inside(parent, std::process::id()));
        assert!(now.within(parent).iter().any(|(pid, _)| *pid == std::process::id()));
    }
}
