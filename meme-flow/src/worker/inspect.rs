//! Claude の auto 判定とは別に、inspect のプロセス全体に適用する macOS の書き込み制限。

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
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
        Self::for_paths(project, checkout, worktree::main_checkout).map(Some)
    }

    fn for_paths(project: &Path, checkout: &Path, main_checkout: impl Fn(&Path) -> io::Result<PathBuf>) -> io::Result<Self> {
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
            roots.insert(main_checkout(&root)?);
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
        Ok(sandbox)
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

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn inspect_denies_checkout_writes_and_ancestor_removal() {
        let temp = tempfile::tempdir().unwrap();
        let temp = temp.path().canonicalize().unwrap();
        let project = temp.join("registered worktree");
        let checkout = temp.join("other checkout");
        let main = temp.join("main ' checkout");
        fs::create_dir(&project).unwrap();
        fs::create_dir(&checkout).unwrap();
        fs::File::create(project.join(".git")).unwrap();
        let sandbox = Sandbox::for_paths(&project, &checkout, |root| {
            assert_eq!(root, project);
            Ok(main.clone())
        }).unwrap();

        let assert_rule = |path: &Path, operations, filter| {
            assert!(
                sandbox.parameters.iter().enumerate().any(|(index, parameter)| {
                    let mut expected = OsString::from(format!("PATH{index}="));
                    expected.push(path);
                    parameter == &expected && sandbox.profile.contains(&format!("(deny {operations} ({filter} (param \"PATH{index}\")))\n"))
                }),
                "Missing {operations} {filter} rule for {}", path.display(),
            );
        };
        for root in [&project, &checkout, &main] {
            assert_rule(root, "file-write* file-link", "subpath");
        }
        for ancestor in temp.ancestors() {
            assert_rule(ancestor, "file-write-unlink", "literal");
        }
        assert_eq!(sandbox.parameters.len(), 3 + temp.ancestors().count());

        let failed = Sandbox::for_paths(&project, &checkout, |_| Err(io::Error::other("Could not locate main checkout")));
        assert_eq!(failed.err().unwrap().to_string(), "Could not locate main checkout");
    }
}
