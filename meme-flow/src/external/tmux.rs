//! 製品の CLI を動かす tmux のペイン。meme-workflow のセッションとは名前を分け、自分が印を付けたペインだけを扱う。

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;

use serde::Serialize;

use super::command::{AGENT_ENV, OTHERS, RUN_ENV};
use super::process::output;
use crate::cli::MARKS;
use crate::types::{Error, Result};

/// 別の tmux サーバー(tmux -L の名前)で動かすときに使う。
pub const SOCKET_ENV: &str = "MEME_FLOW_TMUX_SOCKET";
/// ペインに付ける、エージェントの ID。画面(src/tui)も、これで製品のペインを見つける。
pub const MARK: &str = "@mflow_agent";

fn format() -> String {
    format!("#{{pane_id}}|#{{{MARK}}}|#{{pane_dead}}|#{{pane_dead_status}}|#{{pane_pid}}|#{{socket_path}}|#{{pane_title}}")
}

/// 画面に出すペインの場所。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Place {
    pub socket: String,
    pub pane: String,
}

#[derive(Debug, Clone)]
pub struct Pane {
    pub place: Place,
    pub agent: String,
    /// 中のプロセスは終わり、出力だけが残っている
    pub dead: bool,
    pub exit: Option<i64>,
    pub pid: Option<u32>,
    pub title: String,
}

pub struct Tmux(Vec<String>);

enum Failure {
    /// サーバーが動いていない。ペインは1つも無い
    NoServer,
    Other(String),
}

impl Tmux {
    /// 新しく開くときの tmux サーバー。
    pub fn here() -> Tmux {
        Tmux(std::env::var(SOCKET_ENV).ok().filter(|s| !s.is_empty()).map_or(vec![], |name| vec!["-L".into(), name]))
    }

    /// 開いたときのサーバー。
    pub fn at(socket: &str) -> Tmux {
        Tmux(vec!["-S".into(), socket.into()])
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut tmux = Command::new("tmux");
        // -u が無いと、言語の設定が無い場所で、題の日本語が _ になる
        tmux.arg("-u").args(&self.0).args(args);
        // このコマンドがサーバーを起動すると、環境変数が後から開くペインに残る。呼んだ AI の道具と、呼んだ親や担当のものは渡さない
        for name in MARKS.into_iter().chain(OTHERS).chain([AGENT_ENV, RUN_ENV]) {
            tmux.env_remove(name);
        }
        tmux
    }

    fn run(&self, args: &[&str]) -> std::result::Result<String, Failure> {
        match output(self.command(args)) {
            None => Err(Failure::Other("tmux could not be run, or did not answer".into())),
            Some((true, out, _)) => Ok(out),
            Some((false, _, error)) if error.contains("no server running") || error.contains("No such file or directory") => Err(Failure::NoServer),
            Some((false, _, error)) => Err(Failure::Other(error.trim().to_string())),
        }
    }

    /// 自分が印を付けたペイン。エージェントの ID で引く。見られなければ Err。
    pub fn panes(&self) -> Result<HashMap<String, Pane>> {
        match self.run(&["list-panes", "-a", "-F", &format()]) {
            Ok(out) => Ok(out.lines().filter_map(parse).filter(|p| !p.agent.is_empty()).map(|p| (p.agent.clone(), p)).collect()),
            Err(Failure::NoServer) => Ok(HashMap::new()),
            Err(Failure::Other(why)) => Err(Error::unavailable(format!("Could not read tmux panes: {why}"))),
        }
    }

    /// Project のセッションに窓を足し、argv をそのまま動かす。入力は何も打ち込まない。
    pub fn open(&self, project: &str, cwd: &Path, argv: &[String], agent: &str) -> Result<Pane> {
        let name = session_name(project);
        let (target, cwd) = (format!("={name}:"), cwd.to_string_lossy());
        // すぐ終わっても出力を読めるように、印と設定を付けてから中身に差し替える
        let hold = ["-c", &cwd, "-P", "-F", "#{pane_id}", "/bin/sh", "-c", "exec sleep 86400"];
        let window = [&["new-window", "-d", "-t", &target][..], &hold].concat();
        let pane = self.run(&window).or_else(|_| {
            let session = [&["new-session", "-d", "-x", "200", "-y", "50", "-s", &name][..], &hold].concat();
            // 同時に作られていれば、そのセッションに足す
            self.run(&session).or_else(|_| self.run(&window))
        });
        let pane = pane.map_err(failed)?.trim().to_string();
        let start = ["set-option", "-p", "-t", &pane, MARK, agent, ";", "set-option", "-p", "-t", &pane, "remain-on-exit", "on", ";"];
        let start = [&start[..], &["respawn-pane", "-k", "-t", &pane, "-c", &cwd]].concat();
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        let opened = self.run(&[&start[..], &argv].concat()).and_then(|_| self.run(&["list-panes", "-a", "-F", &format()]));
        match opened {
            Ok(out) => out.lines().filter_map(parse).find(|p| p.place.pane == pane).ok_or_else(|| Error::unavailable("The new tmux pane disappeared")),
            Err(e) => {
                let _ = self.run(&["kill-pane", "-t", &pane]);
                Err(failed(e))
            }
        }
    }

    /// 印が合うときだけ、ペインを閉じる。
    pub fn close(&self, pane: &str, agent: &str) -> Result<()> {
        let same = format!("#{{==:#{{{MARK}}},{agent}}}");
        self.run(&["if-shell", "-F", "-t", pane, &same, &format!("kill-pane -t {pane}")]).map(drop).map_err(failed)
    }
}

fn failed(e: Failure) -> Error {
    Error::unavailable(match e {
        Failure::NoServer => "tmux is not running".to_string(),
        Failure::Other(why) => format!("tmux failed: {why}"),
    })
}

fn parse(line: &str) -> Option<Pane> {
    let fields: Vec<&str> = line.splitn(7, '|').collect();
    let [pane, agent, dead, exit, pid, socket, title] = fields[..] else { return None };
    Some(Pane {
        place: Place { socket: socket.into(), pane: pane.into() },
        agent: agent.into(),
        dead: dead == "1",
        exit: exit.parse().ok(),
        pid: pid.parse().ok(),
        title: title.into(),
    })
}

/// Project の窓を置く tmux セッションの名前。tmux は名前に . と : を使えない。
pub fn session_name(project: &str) -> String {
    let words: Vec<&str> = project.split(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_')).filter(|w| !w.is_empty()).collect();
    format!("mflow-{}", if words.is_empty() { "project".into() } else { words.join("_") })
}

/// 一時のフォルダに置いた専用の tmux サーバーで、sleep とすぐ終わるシェルだけを動かす。利用者の tmux の設定は読まない。
#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// 失敗しても、サーバーを残さない。
    struct Server(Tmux);

    impl Drop for Server {
        fn drop(&mut self) {
            let _ = self.0.run(&["kill-server"]);
        }
    }

    #[test]
    fn marks_and_closes_only_its_own_panes() {
        let temp = tempfile::tempdir().unwrap();
        let socket = temp.path().join("t").to_string_lossy().into_owned();
        let server = Server(Tmux(["-f", "/dev/null", "-S", &socket].map(String::from).to_vec()));
        let tmux = &server.0;
        let removed: Vec<_> = tmux.command(&[]).get_envs().filter(|(_, v)| v.is_none()).map(|(k, _)| k.to_string_lossy().into_owned()).collect();
        assert!(["CLAUDECODE", "MEME_WORKFLOW_PARENT_ID", "MEME_FLOW_AGENT"].iter().all(|n| removed.iter().any(|r| r == n)), "{removed:?}");
        assert!(tmux.panes().unwrap().is_empty(), "no server yet");
        let open = |agent: &str, argv: &[&str]| tmux.open("de.mo", temp.path(), &argv.iter().map(|a| a.to_string()).collect::<Vec<_>>(), agent).unwrap();
        let kept = open("a", &["sleep", "600"]);
        let ended = open("b", &["/bin/sh", "-c", "exit 3"]);
        // 印の無いペインは、自分のものに数えない
        assert!(tmux.run(&["new-window", "-d", "-t", "=mflow-de_mo:", "sleep", "600"]).is_ok());

        let until = Instant::now() + Duration::from_secs(20);
        let panes = loop {
            let panes = tmux.panes().unwrap();
            if panes["b"].dead {
                break panes;
            }
            assert!(Instant::now() < until, "the pane did not end");
            std::thread::sleep(Duration::from_millis(50));
        };
        assert_eq!((panes.len(), panes["b"].exit, &panes["b"].place), (2, Some(3), &ended.place));
        assert_eq!((panes["a"].dead, panes["a"].pid, &panes["a"].place), (false, kept.pid, &kept.place));
        assert!(kept.pid.is_some());

        tmux.close(&kept.place.pane, "b").unwrap();
        assert!(tmux.panes().unwrap().contains_key("a"), "the mark does not match");
        tmux.close(&kept.place.pane, "a").unwrap();
        assert!(!tmux.panes().unwrap().contains_key("a"));
    }
}
