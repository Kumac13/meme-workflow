//! 誰がこのコマンドを動かしたか。接続元だけから決め、引数と本文の名乗りは使わない。

use std::io::{IsTerminal, stderr};
use std::process::{Command, Stdio};

use crate::types::Principal;

/// AI の道具が、自分の動かすコマンドに渡す環境変数。
const MARKS: [&str; 7] = ["CLAUDECODE", "CLAUDE_CODE_SESSION_ID", "CODEX_SESSION_ID", "CODEX_THREAD_ID", "CODEX_SANDBOX", "GEMINI_CLI", "AI_AGENT"];
/// AI の道具のコマンド名。
const TOOLS: [&str; 7] = ["claude", "codex", "gemini", "opencode", "aider", "cursor-agent", "copilot"];

pub struct Caller {
    pub principal: Principal,
    /// そう決めた理由
    pub reason: String,
}

pub fn identify() -> Caller {
    let mark = MARKS.iter().find(|name| std::env::var_os(name).is_some_and(|v| !v.is_empty()));
    // 出力を読み取る道具は、標準エラーを端末につながない。標準入力は本文に使うので見ない
    decide(stderr().is_terminal(), mark.copied(), ancestors)
}

/// 本人とみなすのは、端末があり、AI の道具から呼ばれていないと確かめられたときだけ。分からなければ、プログラムとして扱う。
fn decide(terminal: bool, mark: Option<&str>, ancestors: impl FnOnce() -> Option<Vec<String>>) -> Caller {
    let program = |reason: String| Caller { principal: Principal::Program, reason };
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
            None => Caller { principal: Principal::Human, reason: "terminal".into() },
        },
    }
}

/// このプロセスの親から順に、先祖のコマンド行。
fn ancestors() -> Option<Vec<String>> {
    let out = Command::new("/bin/ps").args(["-axo", "pid=,ppid=,command="]).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let rows: std::collections::HashMap<u32, (u32, &str)> = text
        .lines()
        .filter_map(|line| {
            let (pid, rest) = line.trim_start().split_once(' ')?;
            let (parent, command) = rest.trim_start().split_once(' ')?;
            Some((pid.parse().ok()?, (parent.parse().ok()?, command)))
        })
        .collect();
    let (mut pid, mut found) = (rows.get(&std::process::id())?.0, vec![]);
    while pid > 1 && found.len() < rows.len() {
        let (parent, command) = rows.get(&pid)?;
        found.push(command.to_string());
        pid = *parent;
    }
    Some(found)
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
        assert_eq!(origin(false, None, Some(&["-zsh"])), Principal::Program);
        assert_eq!(origin(true, Some("CLAUDECODE"), Some(&["-zsh"])), Principal::Program);
        assert_eq!(origin(true, None, None), Principal::Program);
        for command in ["claude", "/opt/bin/codex exec x", "node /opt/bin/gemini", "/Users/x/.local/share/claude/versions/2.1.0 -p", "python3.12 -u /bin/aider"] {
            assert_eq!(origin(true, None, Some(&["/bin/zsh -c x", command])), Principal::Program, "{command}");
        }
    }

    /// 本物のプロセスの一覧から、先祖をたどれる。
    #[test]
    fn reads_ancestors() {
        assert!(!ancestors().unwrap().is_empty());
    }
}
