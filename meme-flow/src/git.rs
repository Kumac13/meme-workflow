//! git に尋ねる。答えが無いこと(git 管理外、git が無い)は None で返す。

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub fn ask(dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git").arg("-C").arg(dir).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).trim_end_matches('\n').to_string())
}

pub struct Place {
    /// この作業場所の一番上
    pub top: PathBuf,
    /// 本体の checkout。bare リポジトリと worktree だけの構成では None
    pub main: Option<PathBuf>,
    /// 本体と worktree が共有する git の置き場
    pub common: PathBuf,
    /// git worktree add で作った作業場所か
    pub linked: bool,
}

pub fn place(dir: &Path) -> Option<Place> {
    let text = ask(dir, &["rev-parse", "--path-format=absolute", "--show-toplevel", "--git-dir", "--git-common-dir"])?;
    let mut lines = text.lines().map(PathBuf::from);
    let (top, own, common) = (lines.next()?, lines.next()?, lines.next()?);
    let linked = own != common;
    let main = if !linked {
        Some(top.clone())
    } else if ask(&common, &["rev-parse", "--is-bare-repository"])? == "true" {
        None
    } else {
        // 本体の中なら、そこから見た一番上。submodule など、.git が本体の外にあるときは設定から分かる
        ask(&common, &["config", "--get", "core.worktree"])
            .and_then(|path| common.join(path).canonicalize().ok())
            .or_else(|| common.parent().map(Path::to_path_buf))
    };
    Some(Place { top, main, common, linked })
}

/// (ブランチ、HEAD)。ブランチに居なければ、ブランチは None。
pub fn head(dir: &Path) -> (Option<String>, Option<String>) {
    (ask(dir, &["symbolic-ref", "--short", "-q", "HEAD"]), ask(dir, &["rev-parse", "-q", "--verify", "HEAD"]))
}
