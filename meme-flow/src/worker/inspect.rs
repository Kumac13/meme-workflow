//! Claude の auto 判定とは別に、inspect のプロセス全体に適用する macOS の書き込み制限。

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use super::{process, worktree};

pub(super) struct Sandbox {
    profile: String,
    parameters: Vec<OsString>,
}

impl Sandbox {
    pub(super) fn for_worker(provider: &str, mode: &str, project: &Path, checkout: &Path) -> io::Result<Option<Self>> {
        if provider != "claude" || mode != "inspect" {
            return Ok(None);
        }
        if !cfg!(target_os = "macos") {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "Claude inspect requires the macOS write sandbox"));
        }

        let mut sandbox = Self {
            profile: "(version 1)\n(allow default)\n".into(),
            parameters: Vec::new(),
        };
        let mut roots = BTreeSet::new();
        let mut gitfiles = BTreeSet::new();
        // checkout の外から調べる場合も、登録した Project の本体を保護する。
        for path in [project, checkout] {
            let path = path.canonicalize()?;
            let mut outermost = path.as_path();
            for root in path.ancestors() {
                let git = root.join(".git");
                if git.exists() {
                    outermost = root;
                    if git.is_file() {
                        gitfiles.insert(root.to_path_buf());
                    }
                }
            }
            roots.insert(outermost.to_path_buf());
        }
        // 外にあるリンク worktree からは、親フォルダをたどっても本体に届かない。
        for root in gitfiles {
            roots.insert(worktree::main_checkout(&root)?);
        }
        let mut ancestors = BTreeSet::new();
        for root in &roots {
            sandbox.deny("file-write* file-link", "subpath", root);
            ancestors.extend(root.ancestors().skip(1).map(Path::to_path_buf));
        }
        // 親フォルダを移しても、保護されたファイルのパスを変えられないようにする。
        for path in ancestors {
            sandbox.deny("file-write-unlink", "literal", &path);
        }
        Ok(Some(sandbox))
    }

    fn deny(&mut self, operations: &str, filter: &str, path: &Path) {
        let name = format!("PATH{}", self.parameters.len());
        self.profile.push_str(&format!("(deny {operations} ({filter} (param \"{name}\")))\n"));
        let mut parameter = OsString::from(name + "=");
        parameter.push(path);
        self.parameters.push(parameter);
    }

    pub(super) fn command(&self, program: impl AsRef<OsStr>) -> Command {
        let mut command = Command::new("/usr/bin/sandbox-exec");
        command.arg("-p").arg(&self.profile);
        for parameter in &self.parameters {
            command.arg("-D").arg(parameter);
        }
        command.arg("--").arg(program);
        command
    }

    pub(super) fn check(&self) -> io::Result<()> {
        let status = process::finish(self.command("/usr/bin/true").env_clear().stdin(Stdio::null()), Duration::from_secs(5))?.status;
        if status.success() {
            Ok(())
        } else {
            Err(io::Error::other("Cannot apply the macOS write sandbox for Claude inspect"))
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::fs;
    use std::os::unix::fs::symlink;

    use super::*;

    #[test]
    fn inspect_write_guard_preserves_reads_or_blocks_launch() {
        let temp = tempfile::tempdir().unwrap();
        let temp = temp.path().canonicalize().unwrap();
        let project = temp.join("main ' checkout");
        let checkout = temp.join("other checkout");
        fs::create_dir(&project).unwrap();
        fs::create_dir(&checkout).unwrap();
        let sandbox = Sandbox::for_worker("claude", "inspect", &project, &checkout).unwrap().unwrap();
        assert_write_guard(&sandbox, &temp, &project, &checkout);
    }

    #[test]
    fn inspect_launch_protects_main_when_project_is_an_external_linked_worktree() {
        let temp = tempfile::tempdir().unwrap();
        let temp = temp.path().canonicalize().unwrap();
        let main = temp.join("main ' checkout");
        let linked = temp.join("external worktree");
        fs::create_dir(&main).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .env_clear()
                .env("PATH", std::env::var_os("PATH").unwrap())
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .current_dir(&main)
                .args(["-c", "core.hooksPath=/dev/null"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        git(&["init", "--quiet", "--template="]);
        git(&["-c", "user.name=test", "-c", "user.email=test@example.invalid", "commit", "--quiet", "--allow-empty", "-m", "first"]);
        git(&["worktree", "add", "--quiet", "--detach", linked.to_str().unwrap()]);

        let sandbox = Sandbox::for_worker("claude", "inspect", &linked, &linked).unwrap().unwrap();
        // sandbox を適用できない環境でも、両方が書き込み禁止に含まれることを確かめる。
        for path in [&linked, &main] {
            assert!(
                sandbox.parameters.iter().enumerate().any(|(index, parameter)| {
                    let name = format!("PATH{index}");
                    let mut expected = OsString::from(format!("{name}="));
                    expected.push(path);
                    parameter == &expected && sandbox.profile.contains(&format!("(deny file-write* file-link (subpath (param \"{name}\")))"))
                }),
                "Missing sandbox rule for {}", path.display(),
            );
        }
        assert_write_guard(&sandbox, &temp, &main, &linked);
    }

    fn assert_write_guard(sandbox: &Sandbox, temp: &Path, protected: &Path, checkout: &Path) {
        let file = protected.join("original");
        fs::write(&file, "original").unwrap();
        let alias = temp.join("alias");
        symlink(&file, &alias).unwrap();
        let scratch = temp.join("scratch");

        let ready = sandbox.check();
        let script = r#"
            printf 'started\n'
            [ "$(/bin/cat "$1")" = original ] || exit 10
            /bin/sh -c 'printf modified > "$1"' sh "$1" && exit 11
            (printf modified > "$2") && exit 12
            (printf new > "$3") && exit 13
            (printf scratch > "$4") || exit 14
            exit 0
        "#;
        let result = process::finish(
            sandbox
                .command("/bin/sh")
                .args(["-c", script, "sh"])
                .args([&file, &alias, &checkout.join("new"), &scratch])
                .current_dir(checkout)
                .env_clear(),
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "original");
        assert!(!checkout.join("new").exists());
        let stderr = String::from_utf8_lossy(&result.stderr);
        if ready.is_ok() {
            assert!(result.status.success(), "{}: {stderr}", result.status);
            assert_eq!(result.stdout, b"started\n");
            assert_eq!(fs::read_to_string(&scratch).unwrap(), "scratch");
            println!("sandbox applied: read and scratch write allowed, checkout writes denied");
        } else {
            // 既に別の sandbox に入っている試験環境では、起動前の拒否を確かめる。
            assert!(stderr.contains("sandbox_apply: Operation not permitted"), "{stderr}");
            assert!(!result.status.success() && result.stdout.is_empty() && !scratch.exists());
            println!("sandbox could not be applied: payload did not start ({})", stderr.trim());
        }
    }
}
