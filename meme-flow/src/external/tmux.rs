//! 製品の CLI を動かす tmux のペイン。meme-workflow のセッションとは名前を分け、自分が印を付けたペインだけを扱う。

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;

use serde::Serialize;

use super::process::output;
use crate::types::{Error, Result};

/// 別の tmux サーバー(tmux -L の名前)で動かすときに使う。
pub const SOCKET_ENV: &str = "MEME_FLOW_TMUX_SOCKET";
/// ペインに付ける、エージェントの ID。画面(src/tui)も、これで製品のペインを見つける。
pub const MARK: &str = "@mflow_agent";

fn format() -> String {
    format!("#{{pane_id}}|#{{{MARK}}}|#{{pane_dead}}|#{{pane_dead_status}}|#{{pane_pid}}|#{{socket_path}}|#{{pane_title}}")
}

/// tmux に渡す環境変数。利用者・場所・端末・言語と、本人の鍵の代理や画面につなぐもの、製品の記録の置き場。
/// ほかのものは、ペインのログインシェルが、利用者の設定から作る。
const PASSED: [&str; 32] = [
    "HOME", "USER", "LOGNAME", "SHELL", "PATH", "TMPDIR", "TZ", "LANG", "LANGUAGE", "TERM", "TERMINFO", "TERMINFO_DIRS", "COLORTERM", "TERM_PROGRAM",
    "TERM_PROGRAM_VERSION", "TMUX", "TMUX_PANE", "TMUX_TMPDIR", "SSH_AUTH_SOCK", "SSH_AGENT_PID", "SSH_ASKPASS", "SSH_CONNECTION", "SSH_TTY", "DISPLAY",
    "WAYLAND_DISPLAY", "WINDOWID", "XAUTHORITY", "KRB5CCNAME", "EDITOR", "VISUAL", "CLAUDE_CONFIG_DIR", "CODEX_HOME",
];

fn passes(name: &str) -> bool {
    PASSED.contains(&name) || name.starts_with("LC_") || name.starts_with("XDG_")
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
        // このコマンドがサーバーを起動すると、環境変数が後から開くペインに残る。呼んだ AI の道具・親・担当のものと、資格が混ざらないように、渡すものだけを挙げる
        tmux.env_clear().envs(std::env::vars_os().filter(|(name, _)| name.to_str().is_some_and(passes)));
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
            Ok(out) => Ok(by_agent(&out)),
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

/// 印の付いたペイン。同じ親に、前に終わった出力だけのものが残っていれば、動いているほうを採る。
fn by_agent(out: &str) -> HashMap<String, Pane> {
    let mut panes: Vec<Pane> = out.lines().filter_map(parse).filter(|p| !p.agent.is_empty()).collect();
    panes.sort_by_key(|p| !p.dead);
    panes.into_iter().map(|p| (p.agent.clone(), p)).collect()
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

/// 一時のフォルダに置いた専用の tmux サーバーに、1分で終わる sleep のペインを自分で置く。製品を開く open は通さない。利用者の tmux の設定は読まない。
#[cfg(test)]
mod tests {
    use super::*;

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
        assert!(tmux.panes().unwrap().is_empty(), "no server yet");
        let place = |first: &[&str]| tmux.run(&[first, &["-P", "-F", "#{pane_id}", "sleep", "60"]].concat()).ok().unwrap().trim().to_string();
        let kept = place(&["new-session", "-d", "-s", "mflow-demo"]);
        // 印の無いペインは、自分のものに数えない
        place(&["new-window", "-d", "-t", "=mflow-demo:"]);
        assert!(tmux.panes().unwrap().is_empty());
        assert!(tmux.run(&["set-option", "-p", "-t", &kept, MARK, "a"]).is_ok());
        let panes = tmux.panes().unwrap();
        assert_eq!((panes.len(), panes["a"].dead, &panes["a"].place.pane, panes["a"].pid.is_some()), (1, false, &kept, true));

        tmux.close(&kept, "b").unwrap();
        assert!(tmux.panes().unwrap().contains_key("a"), "the mark does not match");
        tmux.close(&kept, "a").unwrap();
        assert!(tmux.panes().unwrap().is_empty());
    }

    /// 知らない名前の資格も、渡るものに入らない。試験を動かす側の環境を、そのまま渡してもいない。
    #[test]
    fn passes_only_listed_variables() {
        let kept = ["PATH", "HOME", "SSH_AUTH_SOCK", "LC_ALL", "XDG_CONFIG_HOME", "CODEX_HOME"];
        let dropped = [
            "CLAUDECODE", "CLAUDE_CODE_MESSAGING_TOKEN", "CLAUDE_CODE_MESSAGING_SOCKET", "MEME_WORKFLOW_TOKEN", "MEME_WORKFLOW_DISPATCH", "MEME_WORKFLOW_PARENT_ID",
            "MEME_FLOW_AGENT", "MEME_FLOW_RUN", "MEME_FLOW_TOKEN", "ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "OPENAI_API_KEY", "CODEX_API_KEY", "GH_TOKEN", "SOMETHING_NEW",
        ];
        assert!(kept.iter().all(|n| passes(n)) && !dropped.iter().any(|n| passes(n)));
        let command = Tmux(vec![]).command(&[]);
        let given: Vec<_> = command.get_envs().map(|(name, value)| (name.to_str().unwrap(), value.is_some())).collect();
        // cargo が、試験に必ず渡す
        assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some() && !given.iter().any(|(name, _)| *name == "CARGO_MANIFEST_DIR"));
        assert!(given.contains(&("PATH", true)) && given.iter().all(|(name, _)| passes(name)), "{given:?}");
        // env_clear していなければ、挙げなかったものも引き継がれる
        assert!(format!("{command:?}").starts_with("env -i "), "{command:?}");
    }

    #[test]
    fn reads_ended_panes_and_names_sessions() {
        let both = by_agent("%1|a|0||10|/s|now\n%2|a|1|3||/s|before\n%3|b|1|0||/s|\n%4||0||11|/s|");
        assert_eq!((both.len(), both["a"].place.pane.as_str(), both["b"].dead), (2, "%1", true));
        let ended = parse("%3|a|1|3||/s|a | title").unwrap();
        assert_eq!((ended.agent.as_str(), ended.dead, ended.exit, ended.pid, ended.title.as_str()), ("a", true, Some(3), None, "a | title"));
        assert_eq!(["de.mo", "日本 語", ":"].map(session_name), ["mflow-de_mo", "mflow-日本_語", "mflow-project"]);
    }
}
