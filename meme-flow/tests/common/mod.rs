//! 一時の置き場と、外部コマンドの無い PATH で、このパッケージの CLI を試す。
// どの試験も、一部だけを使う
#![allow(dead_code)]

#[cfg(feature = "external-tests")]
use std::io::Write;
use std::path::Path;
#[cfg(feature = "external-tests")]
use std::process::{Command, Stdio};

use meme_flow::config::Paths;
use meme_flow::store::Store;
#[cfg(feature = "external-tests")]
use serde_json::Value;

#[cfg(feature = "external-tests")]
pub struct Done {
    pub exit: i32,
    pub stdout: String,
    pub stderr: String,
}

#[cfg(feature = "external-tests")]
impl Done {
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.stdout).unwrap_or_else(|e| panic!("{e}: {}{}", self.stdout, self.stderr))
    }
}

pub struct Home {
    _temp: tempfile::TempDir,
    path: std::path::PathBuf,
}

impl Home {
    pub fn new() -> Home {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().canonicalize().unwrap().join("home");
        for folder in ["demo", "other"] {
            std::fs::create_dir_all(path.join(folder)).unwrap();
        }
        Home { _temp: temp, path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn paths(&self) -> Paths {
        Paths { state: self.path.join("config/state"), config: self.path.join("config") }
    }

    pub fn store(&self) -> Store {
        Store::open(&self.paths()).unwrap()
    }
}

#[cfg(feature = "external-tests")]
impl Home {
    pub fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_meme-flow"));
        command.args(args).current_dir(self.path.join("demo")).env_clear().env("HOME", &self.path).env("PATH", self.path.join("bin"));
        command.env("MEME_FLOW_STATE_DIR", self.paths().state).env("MEME_FLOW_CONFIG_DIR", self.paths().config);
        command
    }

    pub fn run(&self, args: &[&str], given: &str) -> Done {
        self.run_bytes(args, given.as_bytes())
    }

    pub fn data(&self, args: &[&str], given: &str) -> Value {
        let done = self.run(&[args, &["--json"]].concat(), given);
        assert_eq!(done.exit, 0, "{args:?}: {}{}", done.stdout, done.stderr);
        done.json()["data"].clone()
    }

    pub fn refused(&self, args: &[&str]) -> (i32, String) {
        let done = self.run(&[args, &["--json"]].concat(), "");
        assert_ne!(done.exit, 0, "{args:?}: {}{}", done.stdout, done.stderr);
        (done.exit, done.json()["error"]["code"].as_str().unwrap().to_string())
    }

    pub fn run_bytes(&self, args: &[&str], given: &[u8]) -> Done {
        let mut child = self.command(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
        // 標準入力を読まずに終わるコマンドもある
        let _ = child.stdin.take().unwrap().write_all(given);
        let out = child.wait_with_output().unwrap();
        let text = |bytes| String::from_utf8(bytes).unwrap();
        Done { exit: out.status.code().unwrap(), stdout: text(out.stdout), stderr: text(out.stderr) }
    }
}
