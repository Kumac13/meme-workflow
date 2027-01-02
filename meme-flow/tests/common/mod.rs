//! 一時フォルダの設定と記録で mflw を動かす。本物の設定と記録には触れない。
#![allow(dead_code)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

pub struct Home {
    pub dir: tempfile::TempDir,
}

pub struct Ran {
    pub code: i32,
    pub out: String,
    pub err: String,
}

impl Home {
    pub fn new() -> Home {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("bin")).unwrap();
        Home { dir }
    }

    pub fn path(&self, inside: &str) -> PathBuf {
        self.dir.path().canonicalize().unwrap().join(inside)
    }

    pub fn folder(&self, inside: &str) -> PathBuf {
        let path = self.path(inside);
        fs::create_dir_all(&path).unwrap();
        path
    }

    pub fn config(&self, text: &str) {
        fs::write(self.path("config.toml"), text).unwrap();
    }

    /// PATH の先頭に置くコマンドを作る。
    pub fn tool(&self, name: &str, script: &str) {
        let path = self.path("bin").join(name);
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    pub fn command(&self, cwd: &Path, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_mflw"));
        let path = format!("{}:{}", self.path("bin").display(), std::env::var("PATH").unwrap());
        command.args(args).current_dir(cwd).env("PATH", path).env("HOME", self.path(""));
        command.env("MEME_FLOW_CONFIG", self.path("config.toml")).env("MEME_FLOW_STATE", self.path("state"));
        command.env_remove("MEME_FLOW_SESSION").env_remove("MEME_FLOW_PARENT").env_remove("MGTD_ACTOR");
        command
    }

    pub fn run_in(&self, cwd: &Path, args: &[&str]) -> Ran {
        ran(self.command(cwd, args).output().unwrap())
    }

    pub fn run(&self, args: &[&str]) -> Ran {
        self.run_in(self.dir.path(), args)
    }

    /// 1つ commit のある git リポジトリを作る。
    pub fn repository(&self, inside: &str) -> PathBuf {
        let root = self.folder(inside);
        git(&root, &["init", "-q", "-b", "main"]);
        fs::write(root.join("a.txt"), "main\n").unwrap();
        git(&root, &["add", "."]);
        git(&root, &["commit", "-q", "-m", "first"]);
        root
    }

    pub fn worktree(&self, root: &Path, inside: &str) -> PathBuf {
        let path = self.path(inside);
        git(root, &["worktree", "add", "-q", "-b", inside, path.to_str().unwrap()]);
        path
    }
}

pub fn ran(output: Output) -> Ran {
    Ran {
        code: output.status.code().unwrap_or(-1),
        out: String::from_utf8(output.stdout).unwrap(),
        err: String::from_utf8(output.stderr).unwrap(),
    }
}

pub fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"])
        .arg("-C")
        .arg(dir)
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

pub fn files(dir: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    let mut files: Vec<_> = entries.map(|e| e.path()).collect();
    files.sort();
    files
}

pub fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}
