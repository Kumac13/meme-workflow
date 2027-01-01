//! Codex の会話を、いま誰が開いているか。会話ごとのロックのファイルを開いているプロセスから決める。
//!
//! 見るのは、ロックのファイルの名前と、それを開いているプロセスだけ。会話の中身は読まない。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::Value;

use super::command::which;
use super::process::output;

const FOLDER: &str = "thread-writer-locks";

#[derive(Debug, Default, PartialEq)]
struct Owners {
    /// 共有のデーモンが開いている会話。画面を閉じても、その中で続く
    daemon: HashSet<String>,
    /// Codex Desktop が開いている会話
    desktop: HashSet<String>,
}

/// Codex Desktop が開いているか。調べられなければ、開いていないとみなす。
pub fn in_desktop(codex: &Path, conversation: &str) -> bool {
    owners(codex, conversation).is_some_and(|o| o.desktop.contains(conversation))
}

/// 共有のデーモンが開いているか。
pub fn shared(codex: &Path, conversation: &str) -> bool {
    owners(codex, conversation).is_some_and(|o| o.daemon.contains(conversation))
}

/// ロックの無い会話は誰も開いていないので、何も動かさずに終える。
fn owners(codex: &Path, conversation: &str) -> Option<Owners> {
    let folder = codex.join(FOLDER).canonicalize().ok()?;
    if !folder.join(format!("{conversation}.lock")).exists() {
        return None;
    }
    let mut lsof = Command::new(which("lsof").unwrap_or_else(|| PathBuf::from("/usr/sbin/lsof")));
    lsof.args(["-nP", "-w", "-a", "-c", "codex", "-Fpn", "+d"]).arg(&folder);
    // 開いているものが無いときも失敗と同じ値を返す。本当の失敗なら、理由だけが出る
    let (_, out, error) = output(lsof)?;
    if out.trim().is_empty() && !error.trim().is_empty() {
        return None;
    }
    let held = held(&out);
    if held.is_empty() {
        return Some(Owners::default());
    }
    let mut ps = Command::new("/bin/ps");
    ps.args(["-ww", "-o", "pid=,tty=,args=", "-p", &held.keys().cloned().collect::<Vec<_>>().join(",")]);
    let (_, processes, _) = output(ps)?;
    let daemon = std::fs::read_to_string(codex.join("app-server-daemon/daemon.pid")).ok();
    let daemon = daemon.and_then(|t| serde_json::from_str::<Value>(&t).ok()).map(|v| v["pid"].to_string().trim_matches('"').to_string());
    Some(sort(&held, &processes, &daemon.unwrap_or_default()))
}

/// lsof の出力から、プロセスごとの、開いている会話。
fn held(out: &str) -> HashMap<String, HashSet<String>> {
    let (mut held, mut pid): (HashMap<String, HashSet<String>>, &str) = (HashMap::new(), "");
    for line in out.lines() {
        if let Some(found) = line.strip_prefix('p') {
            pid = found;
        } else if let Some(name) = line.strip_prefix('n').and_then(|n| n.strip_suffix(".lock")) {
            held.entry(pid.into()).or_default().insert(name.rsplit('/').next().unwrap_or(name).into());
        }
    }
    held
}

/// Desktop では、アプリの中の codex が app-server として開く。端末の無い codex exec などと区別する。
fn sort(held: &HashMap<String, HashSet<String>>, processes: &str, daemon: &str) -> Owners {
    let mut owners = Owners { daemon: held.get(daemon).cloned().unwrap_or_default(), ..Owners::default() };
    for line in processes.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        let [pid, tty, command @ ..] = &words[..] else { continue };
        let Some(server) = command.iter().position(|w| *w == "app-server") else { continue };
        if tty.contains('?') && *pid != daemon && command[..server].join(" ").contains(".app/Contents/Resources/") {
            owners.desktop.extend(held.get(*pid).into_iter().flatten().cloned());
        }
    }
    owners
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_who_holds_a_conversation() {
        let held = held("p10\nn/x/thread-writer-locks/a.lock\nn/x/thread-writer-locks/b.lock\np20\nn/x/c.lock\np30\nn/x/d.lock\np40\nn/x/e.lock\n");
        let processes = "
   10 ??       /Applications/Codex App.app/Contents/Resources/codex app-server --x
   20 ttys001  codex resume c
   30 ??       /opt/bin/codex app-server --listen unix
   40 ??       /opt/bin/codex exec app-server";
        let owners = sort(&held, processes, "30");
        let set = |ids: &[&str]| ids.iter().map(|i| i.to_string()).collect::<HashSet<_>>();
        assert_eq!(owners, Owners { daemon: set(&["d"]), desktop: set(&["a", "b"]) });
        // ロックが無ければ、外のコマンドも動かさない
        let temp = tempfile::tempdir().unwrap();
        assert!(!in_desktop(temp.path(), "a") && !shared(temp.path(), "a"));
    }
}
