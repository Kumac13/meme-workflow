//! 誰がこのコマンドを動かしたか。接続元だけから決め、引数と本文の名乗りは使わない。

use std::io::{IsTerminal, stderr};

use crate::config::Paths;
use crate::external::command::{AGENT_ENV, RUN_ENV};
use crate::external::process::Processes;
use crate::external;
use crate::store::{Claim, Store};
use crate::types::{Error, Principal, Result};

/// AI の道具が、自分の動かすコマンドに渡す環境変数。
pub const MARKS: [&str; 7] = ["CLAUDECODE", "CLAUDE_CODE_SESSION_ID", "CODEX_SESSION_ID", "CODEX_THREAD_ID", "CODEX_SANDBOX", "GEMINI_CLI", "AI_AGENT"];
/// AI の道具のコマンド名。
const TOOLS: [&str; 7] = ["claude", "codex", "gemini", "opencode", "aider", "cursor-agent", "copilot"];
/// 担当の実行が、起動した製品に渡す環境変数。src/worker が入ったら、そこの DISPATCH_ENV を使う
const DISPATCH_ENV: &str = "MEME_FLOW_DISPATCH";

pub struct Caller {
    pub principal: Principal,
    /// そう決めた理由
    pub reason: String,
    /// 製品の中の親なら、いまの起動として書く権利
    pub claim: Option<Claim>,
    /// 古い起動か、交代した後の親か、親だと確かめられないもの。読めるが、書けない
    refused: Option<Error>,
}

impl Caller {
    fn new(principal: Principal, reason: impl Into<String>) -> Caller {
        Caller { principal, reason: reason.into(), claim: None, refused: None }
    }
}

fn set(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// 担当の中か。担当が親の環境変数を引き継いでいても、親としては扱わない。
pub fn delegated() -> bool {
    set(DISPATCH_ENV).is_some()
}

/// 記録を変えるコマンドを動かした人。古い起動と、交代した後の親なら、何も変えずに失敗にする。
pub fn writer(paths: &Paths) -> Result<Caller> {
    let caller = identify(paths);
    match caller.refused {
        Some(e) => Err(e),
        None => Ok(caller),
    }
}

pub fn identify(paths: &Paths) -> Caller {
    if delegated() {
        return Caller::new(Principal::Program, "called from delegated work");
    }
    if let Some(id) = set(AGENT_ENV) {
        return agent(paths, id);
    }
    let mark = MARKS.iter().find(|name| set(name).is_some());
    // 出力を読み取る道具は、標準エラーを端末につながない。標準入力は本文に使うので見ない
    decide(stderr().is_terminal(), mark.copied(), || {
        let all = Processes::read()?;
        let found = all.ancestors(std::process::id());
        (!found.is_empty()).then(|| found.into_iter().map(|(_, p)| p.command.clone()).collect())
    })
}

/// 製品で動く親の中か。親とみなすのは、いまの起動のプロセスの中にいるときだけ。
/// 渡された起動の ID が古ければ、プロセスを確かめられなくても、古いと分かる。プログラムとして書かせることもしない。
fn agent(paths: &Paths, id: String) -> Caller {
    let program = |reason: String, refused| Caller { refused, ..Caller::new(Principal::Program, reason) };
    // プログラムとして書かせると、読んだことにならず、同じキーの送り直しが2件になる
    let unknown = || {
        let reason = format!("{AGENT_ENV} is set, but it could not be confirmed that this runs inside that agent");
        let refused = Error { retryable: true, ..Error::unavailable(format!("{reason}. Nothing was changed. Try again, without running it in the background")) };
        program(reason, Some(refused))
    };
    let Ok(store) = Store::open_to_read(paths) else { return unknown() };
    let Ok(Some(session)) = store.external(&id) else { return unknown() };
    let inside = Processes::read().is_some_and(|all| external::calling(&store, &id, &all, std::process::id()));
    let given = set(RUN_ENV);
    let Some(run) = given.or(session.run.filter(|_| inside)) else { return unknown() };
    match store.external_claim(&id, &run) {
        Err(e) => program(e.message.clone(), Some(e)),
        Ok(claim) if inside => Caller { claim: Some(claim), ..Caller::new(Principal::Agent { id: id.clone() }, format!("started inside agent {id}")) },
        Ok(_) => unknown(),
    }
}

/// 本人とみなすのは、端末があり、AI の道具から呼ばれていないと確かめられたときだけ。分からなければ、プログラムとして扱う。
fn decide(terminal: bool, mark: Option<&str>, ancestors: impl FnOnce() -> Option<Vec<String>>) -> Caller {
    let program = |reason: String| Caller::new(Principal::Program, reason);
    if !terminal {
        return program("standard error is not a terminal".into());
    }
    if let Some(mark) = mark {
        return program(format!("{mark} is set"));
    }
    match ancestors() {
        None => program("the calling processes could not be read".into()),
        Some(commands) => match commands.iter().find_map(|c| tool(c)) {
            Some(tool) => program(format!("called from {tool}")),
            None if straight_from_tmux(&commands) => program("tmux started this command directly. Type it in a shell instead".into()),
            None => Caller::new(Principal::Human, "terminal"),
        },
    }
}

/// tmux の窓のコマンドとして動いているか(tmux new-window 'meme-flow …')。製品の中の AI も、この形なら本人の端末に見える。
/// 本人が窓のシェルで打ったものなら、間に -c の無いシェルが居る。シェルに打ち込む形(send-keys)は、本人と見分けられない。
fn straight_from_tmux(commands: &[String]) -> bool {
    let words = |c: &str| c.split_whitespace().map(String::from).collect::<Vec<_>>();
    let base = |word: &str| word.rsplit('/').next().unwrap_or_default().trim_start_matches('-').to_string();
    let Some(at) = commands.iter().position(|c| words(c).first().is_some_and(|w| base(w).trim_end_matches(':') == "tmux")) else { return false };
    let runs_one = |command: &String| {
        let words = words(command);
        let shell = words.first().is_some_and(|w| ["sh", "bash", "zsh", "fish", "dash"].contains(&base(w).as_str()));
        shell && words.iter().skip(1).any(|w| w.starts_with('-') && !w.starts_with("--") && w.contains('c'))
    };
    commands[..at].iter().all(runs_one)
}

/// コマンド行が AI の道具なら、その名前。スクリプトとして動くものは、2つ目の語で見分ける。
fn tool(command: &str) -> Option<&'static str> {
    let name = |word: &str| word.rsplit('/').next().unwrap_or_default().trim_start_matches('-').to_string();
    let mut words = command.split_whitespace();
    let first = words.next()?;
    if first.contains("/claude/versions/") {
        return Some("claude");
    }
    let mut names = vec![name(first)];
    if ["node", "bun", "deno"].contains(&names[0].as_str()) || names[0].to_lowercase().starts_with("python") {
        names.extend(words.find(|w| !w.starts_with('-')).map(name));
    }
    TOOLS.into_iter().find(|t| names.iter().any(|n| n == t || n.strip_suffix(".js") == Some(t)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origin(terminal: bool, mark: Option<&str>, ancestors: Option<&[&str]>) -> Principal {
        decide(terminal, mark, || ancestors.map(|a| a.iter().map(|s| s.to_string()).collect())).principal
    }

    #[test]
    fn only_a_terminal_without_ai_tools_is_the_user() {
        assert_eq!(origin(true, None, Some(&["-zsh", "tmux new -s work", "vim claude"])), Principal::Human);
        // tmux の窓のシェルで打ったもの。エディタの中からや、スクリプトを通したものも同じ
        for commands in [&["-zsh", "tmux"][..], &["fish", "/opt/homebrew/bin/tmux -u"], &["/bin/sh -c x", "vim", "tmux"], &["sh run.sh", "-fish", "tmux"], &["zsh", "zsh -c zsh", "tmux"]] {
            assert_eq!(origin(true, None, Some(commands)), Principal::Human, "{commands:?}");
        }
        // 窓のコマンドとして、じかに動かしたもの
        for commands in [&["tmux new -s work"][..], &["zsh -c x", "tmux"], &["/opt/homebrew/bin/fish -lc x", "tmux: server"]] {
            assert_eq!(origin(true, None, Some(commands)), Principal::Program, "{commands:?}");
        }
        assert_eq!(origin(false, None, Some(&["-zsh"])), Principal::Program);
        assert_eq!(origin(true, Some("CLAUDECODE"), Some(&["-zsh"])), Principal::Program);
        assert_eq!(origin(true, None, None), Principal::Program);
        for command in ["claude", "/opt/bin/codex exec x", "node /opt/bin/gemini", "/Users/x/.local/share/claude/versions/2.1.0 -p", "python3.12 -u /bin/aider"] {
            assert_eq!(origin(true, None, Some(&["/bin/zsh -c x", command])), Principal::Program, "{command}");
        }
    }
}
