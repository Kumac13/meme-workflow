//! 製品の CLI を起動するコマンドの組み立て。ここでは何も動かさない。

use std::path::{Path, PathBuf};

use super::{Provider, hook, product};
use crate::config::{Paths, Project};
use crate::store::write_whole;
use crate::types::{Error, Result, digest};
use crate::worker::{DISPATCH_ENV, TOKEN_ENV};

/// 起動した製品と、その中のコマンドに渡す、エージェントの ID。
pub const AGENT_ENV: &str = "MEME_FLOW_AGENT";
/// どの起動か。開き直した後に、前の起動から残ったコマンドを見分ける。
pub const RUN_ENV: &str = "MEME_FLOW_RUN";
/// 親を開いた meme-flow の場所。hook は、これを動かす。
pub const PROGRAM_ENV: &str = "MEME_FLOW_PROGRAM";

/// 別の親や担当の中だと示すもの。meme-workflow のものと、meme-flow の担当のもの。
/// tmux サーバーの環境に残っていると、開いた製品がそれを引き継ぎ、どちらの記録でも取り違えられる。
pub const OTHERS: [&str; 7] = [
    "MEME_WORKFLOW_PARENT_ID", "MEME_WORKFLOW_DISPATCH", "MEME_WORKFLOW_TOKEN", "MEME_WORKFLOW_GUIDE", "MEME_WORKFLOW_GUARD",
    DISPATCH_ENV, TOKEN_ENV,
];

/// API の鍵。あると、製品が利用者の契約ではなく従量課金で動きうるので、製品の親にも担当にも渡さない。
pub const KEYS: [&str; 4] = ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "OPENAI_API_KEY", "CODEX_API_KEY"];

/// 何を起動するか。
#[derive(Debug, Clone)]
pub struct Start {
    pub agent: String,
    /// この起動の実行の ID
    pub run: String,
    pub cwd: PathBuf,
    pub provider: Provider,
    /// 製品の会話の ID。Codex の新しい会話では、まだ無い
    pub conversation: Option<String>,
    /// 前の会話を続ける
    pub resume: bool,
    /// 空なら、製品の設定のまま
    pub model: String,
    /// 新しい会話の、最初の発言
    pub prompt: Option<String>,
}

/// 製品と tmux があるか。無いと分かっているときは、親も依頼も作らない。
pub fn available(provider: Provider) -> Result<()> {
    if which(provider.as_str()).is_none() {
        let product = if provider == Provider::Codex { "Codex CLI" } else { "Claude Code" };
        return Err(Error::unavailable(format!("{product} executable not found")));
    }
    if which("tmux").is_none() { Err(Error::unavailable("tmux executable not found")) } else { Ok(()) }
}

/// 引き継いだ親の、最初の発言。指示は依頼のイベントにある。/ で始まる文はコマンドとして読まれうるので、そうしない。
pub fn first_message(agent: &str) -> String {
    format!("引き継ぎ: meme-flow events --agent {agent} --after 0 --json で、この親に届いた依頼を読んで始めてください")
}

/// 利用者のシェルを通す。認証や指示を足す関数を、シェルに定義していることがあるため。
pub fn launch(paths: &Paths, project: &Project, start: &Start) -> Result<Vec<String>> {
    available(start.provider)?;
    // Codex の hook は、起動の引数では渡せない。skills install で入れる
    let files = match start.provider {
        Provider::Claude => Some([keep(paths, "guide", "md", &guide_text()?)?, keep(paths, "hooks", "json", &hook::settings())?]),
        Provider::Codex => None,
    };
    let line = reachable(&std::env::current_exe()?, &line(&environment(paths, start)?, &argv(project, start, files.as_ref())));
    Ok(through_shell(&std::env::var("SHELL").unwrap_or_default(), &line))
}

/// 製品に渡す環境変数。シェルの関数を通すので env -u は使えない。消す代わりに空にする(どちらのコマンドも、空は無いものとして扱う)。
fn environment(paths: &Paths, start: &Start) -> Result<Vec<(&'static str, String)>> {
    let program = std::env::current_exe()?.to_string_lossy().into_owned();
    let own = [(AGENT_ENV, start.agent.clone()), (RUN_ENV, start.run.clone()), (PROGRAM_ENV, program)];
    let places = paths.env()?.map(|(name, dir)| (name, dir.to_string_lossy().into_owned()));
    // 鍵は、ログインシェルの設定や、前からある tmux サーバーの環境からも入りうる
    Ok(OTHERS.into_iter().chain(KEYS).map(|name| (name, String::new())).chain(own).chain(places).collect())
}

/// 中の AI が `meme-flow` の1語で動かせるよう、この実行ファイルのフォルダを PATH の最後に足す。先にあるものは隠さない。
fn reachable(program: &Path, line: &str) -> String {
    let folder = program.parent().unwrap_or(Path::new("/")).to_string_lossy();
    format!("PATH=\"$PATH\":{} {line}", quote(&folder))
}

/// files は、Claude Code に渡す案内と、hook の設定。
fn argv(project: &Project, start: &Start, files: Option<&[PathBuf; 2]>) -> Vec<String> {
    let mut out = vec![start.provider.as_str().to_string()];
    let mut add = |words: &[&str]| out.extend(words.iter().map(|w| w.to_string()));
    if let Some(prompt) = &start.prompt {
        // --add-dir が後ろの語も取るので、先に置く
        add(&[prompt]);
    }
    match start.provider {
        Provider::Claude => {
            if let Some(id) = &start.conversation {
                add(&[if start.resume { "--resume" } else { "--session-id" }, id]);
            }
            if let Some([guide, hooks]) = files {
                add(&["--append-system-prompt-file", &guide.to_string_lossy(), "--settings", &hooks.to_string_lossy()]);
            }
        }
        Provider::Codex => {
            if let Some(id) = start.conversation.as_ref().filter(|_| start.resume) {
                add(&["resume", id]);
            }
            // 会話の ID と状態を、ペインの題に出させる。ファイルは書けず、範囲の外で動かすものは人が承認する
            add(&["-c", product::CODEX_TITLE, "--sandbox", "read-only", "--ask-for-approval", "on-request", "-c", "approvals_reviewer=\"user\""]);
        }
    }
    if !start.model.is_empty() {
        add(&["--model", &start.model]);
    }
    if start.provider == Provider::Claude {
        // 始める場所の外にある、Project のフォルダ。Codex の読むだけの範囲は、どのフォルダも読める
        for folder in project.scope().iter().filter(|f| !f.starts_with(&start.cwd)) {
            add(&["--add-dir", &folder.to_string_lossy()]);
        }
    }
    out
}

/// 環境変数は行の前に置く。tmux に渡すと、そのセッションで後から開くシェルまで、この親に結び付く。
fn line(env: &[(&str, String)], argv: &[String]) -> String {
    let env = env.iter().map(|(name, value)| format!("{name}={}", quote(value)));
    env.chain(argv.iter().map(|a| quote(a))).collect::<Vec<_>>().join(" ")
}

/// sh と fish のどちらでも、同じ1つの語になる書き方。fish は '' の中の \ も読むので、外に出す。
pub(crate) fn quote(word: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "-_./=:,@%+".contains(c);
    if !word.is_empty() && word.chars().all(plain) {
        return word.to_string();
    }
    let mut out = String::from("'");
    for c in word.chars() {
        match c {
            '\'' => out += "'\\''",
            '\\' => out += "'\\\\'",
            c => out.push(c),
        }
    }
    out + "'"
}

fn through_shell(shell: &str, line: &str) -> Vec<String> {
    let name = shell.rsplit('/').next().unwrap_or_default();
    // 書き方の分からないシェルは使わない
    let shell = if shell.starts_with('/') && ["fish", "zsh", "bash"].contains(&name) { shell } else { "/bin/sh" };
    [shell, "-l", "-i", "-c", line].map(String::from).to_vec()
}

/// 起動時に渡すファイル。名前に中身のハッシュを入れ、別の版が、開いている親のものを書き換えないようにする。
fn keep(paths: &Paths, name: &str, kind: &str, text: &str) -> Result<PathBuf> {
    let folder = std::path::absolute(&paths.state)?.join("external");
    std::fs::create_dir_all(&folder)?;
    let path = folder.join(format!("{name}-{}.{kind}", &digest(text.as_bytes())[..16]));
    if !path.is_file() {
        write_whole(&path, text.as_bytes())?;
    }
    Ok(path)
}

/// 親としての案内の文。Codex には、会話が開いたときの hook で渡す。
pub(super) fn guide_text() -> Result<String> {
    Ok(include_str!("guide.md").replace("{command}", &std::env::current_exe()?.to_string_lossy()))
}

/// PATH の中の場所。見つけるだけで、動かさない。
pub fn which(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let path = std::env::var_os("PATH")?;
    let runs = |p: &PathBuf| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    std::env::split_paths(&path).map(|dir| dir.join(name)).find(runs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(root: &Path) -> Project {
        Project { name: "demo".into(), root: root.into(), subdirs: vec!["in".into(), "../out".into()], default_model: String::new(), description: String::new() }
    }

    fn words(provider: Provider, conversation: Option<&str>, resume: bool, model: &str, handed: bool) -> String {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap().join("demo");
        for folder in ["in", "../out"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        let start = Start {
            agent: "a".into(),
            run: "r".into(),
            cwd: if handed { root.join("in") } else { root.clone() },
            provider,
            conversation: conversation.map(String::from),
            resume,
            model: model.into(),
            prompt: handed.then(|| "読む".into()),
        };
        // ほかの親や担当の印は、引き継がせない
        let env = environment(&Paths { state: root.join("s"), config: root.join("c") }, &start).unwrap();
        assert!(OTHERS.iter().chain(&KEYS).all(|name| env.contains(&(name, String::new()))) && env.contains(&(AGENT_ENV, "a".into())));
        argv(&project(&root), &start, Some(&["/g".into(), "/h".into()])).join(" ").replace(&*root.parent().unwrap().to_string_lossy(), "")
    }

    #[test]
    fn product_arguments() {
        assert_eq!(words(Provider::Claude, Some("id"), false, "", false), "claude --session-id id --append-system-prompt-file /g --settings /h --add-dir /out");
        assert_eq!(words(Provider::Claude, Some("id"), true, "m", false), "claude --resume id --append-system-prompt-file /g --settings /h --model m --add-dir /out");
        // 引き継ぎ。始める場所の外になるメインのフォルダも渡す
        assert_eq!(words(Provider::Claude, Some("id"), false, "", true), "claude 読む --session-id id --append-system-prompt-file /g --settings /h --add-dir /demo --add-dir /out");
        let access = "-c tui.terminal_title=[\"thread-id\",\"run-state\",\"activity\"] --sandbox read-only --ask-for-approval on-request -c approvals_reviewer=\"user\"";
        assert_eq!(words(Provider::Codex, None, false, "m", false), format!("codex {access} --model m"));
        assert_eq!(words(Provider::Codex, Some("id"), true, "", false), format!("codex resume id {access}"));
        assert_eq!(words(Provider::Codex, None, false, "", true), format!("codex 読む {access}"));
    }

    /// 本物のシェルが、元の語に戻す。動かすのは printf だけで、利用者のシェルの設定は読まない。
    #[test]
    fn shells_read_back_the_same_words() {
        let home = tempfile::tempdir().unwrap();
        let given = ["a b", "it's", "back\\slash\\", "$HOME `x` \"q\"", "日本語;", "", "x=[\"y\"]"].map(String::from);
        let argv = [vec!["printf".to_string(), "%s|".into()], given.to_vec()].concat();
        let line = line(&[("X", "1 2".into()), ("EMPTY", String::new())], &argv);
        for shell in ["/bin/sh", "/bin/zsh", "/opt/homebrew/bin/fish"].into_iter().filter(|s| Path::new(s).exists()) {
            let out = std::process::Command::new(shell).args(["-c", &line]).env_clear().env("HOME", home.path()).output().unwrap();
            assert_eq!(String::from_utf8(out.stdout).unwrap(), given.join("|") + "|", "{shell}");
        }
        // PATH に無くても、中のコマンドから1語で動く。先にあるものが優先される
        let folder = home.path().join("it's here");
        std::fs::create_dir(&folder).unwrap();
        for name in ["meme-flow", "ls"] {
            std::os::unix::fs::symlink("/usr/bin/true", folder.join(name)).unwrap();
        }
        let line = reachable(&folder.join("meme-flow"), &self::line(&[("X", "1".into())], &["/bin/sh", "-c", "command -v meme-flow ls"].map(String::from)));
        for shell in ["/bin/sh", "/bin/zsh", "/opt/homebrew/bin/fish"].into_iter().filter(|s| Path::new(s).exists()) {
            let out = std::process::Command::new(shell).args(["-c", &line]).env_clear().env("HOME", home.path()).env("PATH", "/usr/bin:/bin").output().unwrap();
            let found = String::from_utf8(out.stdout).unwrap();
            assert!(found.starts_with(&*folder.join("meme-flow").to_string_lossy()) && !found.contains("here/ls"), "{shell}: {found}");
        }
        assert_eq!(through_shell("/usr/local/bin/nu", "x")[0], "/bin/sh");
    }
}
