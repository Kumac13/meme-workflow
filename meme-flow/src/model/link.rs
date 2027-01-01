//! 推論に使う CLI のプロセス。起動・1行ずつの受け渡し・後始末だけを行い、中身は読まない。

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::Duration;

use serde_json::Value;

use super::Failure;
use super::talk::{Received, Wire};
use crate::worker::process::{terminate, which};

/// CLI に渡す環境変数。`*` で終わるものは、その前までが同じ名前のすべて。
/// API の鍵・接続先・クラウドの資格・呼んだ側の会話の印は挙げない。使うのは、CLI のログインだけ。
const PASSED: &[&str] = &[
    "HOME", "USER", "LOGNAME", "SHELL", "PATH", "TMPDIR", "LANG", "LC_*", "TZ", "XDG_*", "__CF_USER_TEXT_ENCODING",
    "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY", "http_proxy", "https_proxy", "all_proxy", "no_proxy",
    "SSL_CERT_FILE", "SSL_CERT_DIR", "NIX_SSL_CERT_FILE", "NODE_EXTRA_CA_CERTS",
    // ログインの置き場
    "CLAUDE_CONFIG_DIR", "CODEX_HOME", "CODEX_CA_CERTIFICATE",
];

/// 管理プロセスが後始末をできずに消えたら、まとまりごと終わらせる見張りを付けて、CLI に替わる。
const GUARD: &str = r#"(while kill -0 $PPID; do /bin/sleep 1; done; kill -KILL -$$) </dev/null >/dev/null 2>&1 &
exec "$@""#;

fn passed(all: impl Iterator<Item = (OsString, OsString)>) -> Vec<(OsString, OsString)> {
    let known = |name: &str| PASSED.iter().any(|p| p.strip_suffix('*').map_or(*p == name, |head| name.starts_with(head)));
    all.filter(|(name, _)| name.to_str().is_some_and(known)).collect()
}

pub struct Process {
    child: Child,
    /// 閉じると、CLI の標準入力も閉じる
    input: Option<Sender<String>>,
    output: Receiver<Value>,
}

impl Process {
    /// Project の設定や指示を拾わないよう、`/` で始める。標準エラーは、管理プロセスのログに出る。
    pub fn start(product: &str, args: &[String], env: &[(&str, &str)]) -> Result<Process, Failure> {
        let program = which(product).ok_or_else(|| Failure::Invalid(format!("{product} executable not found")))?;
        let mut command = Command::new("/bin/sh");
        command.args(["-c", GUARD, "meme-flow-model"]).arg(program).args(args).current_dir("/");
        command.env_clear().envs(passed(std::env::vars_os())).envs(env.iter().copied());
        Process::spawn(command).map_err(|e| Failure::Temporary(format!("Could not start {product} ({e})")))
    }

    fn spawn(mut command: Command) -> std::io::Result<Process> {
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).process_group(0).spawn()?;
        let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
        let (input, lines) = mpsc::channel::<String>();
        // CLI が読まなくても、取消を待たせないように、別のスレッドで書く。書けなければ、出力の終わりとして分かる
        thread::spawn(move || {
            let Some(mut stdin) = stdin else { return };
            while let Ok(line) = lines.recv() {
                if stdin.write_all(line.as_bytes()).and_then(|()| stdin.flush()).is_err() {
                    return;
                }
            }
        });
        let (found, output) = mpsc::channel();
        thread::spawn(move || {
            let Some(stdout) = stdout else { return };
            for line in BufReader::new(stdout).split(b'\n') {
                let Ok(line) = line else { return };
                // JSON でない行は、製品の知らせ
                if let Ok(value) = serde_json::from_slice(&line)
                    && found.send(value).is_err()
                {
                    return;
                }
            }
        });
        Ok(Process { child, input: Some(input), output })
    }
}

impl Wire for Process {
    fn send(&mut self, line: &Value) {
        if let Some(input) = &self.input {
            let _ = input.send(format!("{line}\n"));
        }
    }

    fn receive(&mut self, wait: Duration) -> Received {
        match self.output.recv_timeout(wait) {
            Ok(line) => Received::Line(line),
            Err(RecvTimeoutError::Timeout) => Received::Nothing,
            Err(RecvTimeoutError::Disconnected) => Received::Closed,
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        self.input = None;
        terminate(&mut self.child);
    }
}

/// プロセスの後始末だけを、ふつうのコマンドで確かめる。製品の名前と引数は通さない。
#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    fn group_is_gone(pid: i32) -> bool {
        // SAFETY: シグナル 0 は、何も送らずに有無だけを確かめる
        unsafe { libc::killpg(pid, 0) != 0 }
    }

    #[test]
    fn nothing_is_left_when_the_connection_or_the_manager_ends() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", GUARD, "guard", "/bin/cat"]);
        let mut process = Process::spawn(command).unwrap();
        process.send(&serde_json::json!({"a": 1}));
        assert!(matches!(process.receive(Duration::from_secs(5)), Received::Line(v) if v["a"] == 1));
        let pid = process.child.id() as i32;
        assert!(!group_is_gone(pid));
        drop(process);
        assert!(group_is_gone(pid));

        // 起動した側が、後始末をせずに消えた。-m は、裏のものを別のまとまりで始める
        let script = r#"/bin/sh -c "$1" guard /bin/sleep 60 >/dev/null 2>&1 & echo $!; /bin/sleep 0.3"#;
        let out = Command::new("/bin/sh").args(["-mc", script, "manager", GUARD]).output().unwrap();
        let pid: i32 = String::from_utf8_lossy(&out.stdout).trim().parse().unwrap();
        let until = Instant::now() + Duration::from_secs(10);
        while !group_is_gone(pid) {
            assert!(Instant::now() < until, "the group is still there");
            thread::sleep(Duration::from_millis(50));
        }
    }

    #[test]
    fn keys_and_endpoints_do_not_reach_the_cli() {
        let names = [
            "HOME", "LC_ALL", "CLAUDE_CONFIG_DIR", "CODEX_HOME", "ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "OPENAI_API_KEY", "CODEX_API_KEY",
            "ANTHROPIC_BASE_URL", "OPENAI_BASE_URL", "CLAUDE_CODE_OAUTH_TOKEN", "CODEX_ACCESS_TOKEN", "CLAUDE_CODE_USE_BEDROCK", "AWS_PROFILE", "MEME_FLOW_RUN", "CLAUDECODE",
        ];
        let found = passed(names.iter().map(|n| (n.into(), "1".into())));
        assert_eq!(found.iter().map(|(n, _)| n.to_str().unwrap()).collect::<Vec<_>>(), ["HOME", "LC_ALL", "CLAUDE_CONFIG_DIR", "CODEX_HOME"]);
    }
}
