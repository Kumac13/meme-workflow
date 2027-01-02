//! git に尋ねる。答えが無いこと(git 管理外、git が無い)は None で返す。

use std::path::{Path, PathBuf};
use std::process::Stdio;

use crate::error::{Result, failed};
use crate::process;

pub fn ask(dir: &Path, args: &[&str]) -> Option<String> {
    let output = process::command("git").arg("-C").arg(dir).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    output.status.success().then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// 失敗したら、git の言う理由を返す。
pub fn run(dir: &Path, args: &[&str]) -> Result<String> {
    let fail = |reason: &str| failed(format!("git {} failed: {reason}", args.join(" ")));
    let output = process::command("git").arg("-C").arg(dir).args(args).stdin(Stdio::null()).output().map_err(|e| fail(&e.to_string()))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let text = String::from_utf8_lossy(&output.stderr).into_owned();
    let reason = text.lines().find(|line| line.starts_with("fatal:") || line.starts_with("error:")).or(text.lines().last());
    Err(fail(reason.unwrap_or("no reason given")))
}

/// worktree を作る、リポジトリの中の場所
pub const TREES: &str = ".claude/worktrees";

/// commit されていないファイル。中に作った worktree は数えない。top は作業場所の一番上。git に聞けなければ None。
pub fn changed(top: &Path) -> Option<Vec<String>> {
    let exclude = format!(":(exclude){TREES}");
    let text = ask(top, &["status", "--porcelain", "--untracked-files=all", "--", ".", &exclude])?;
    Some(read_changed(&text))
}

/// 状態の2文字を除いた、ファイルの名前。
fn read_changed(text: &str) -> Vec<String> {
    text.lines().filter_map(|line| line.get(3..)).map(str::to_string).collect()
}

/// `git worktree list` の1件。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tree {
    pub path: PathBuf,
    pub branch: Option<String>,
    /// フォルダが無くなっている
    pub gone: bool,
}

/// 本体と、すべての worktree。
pub fn trees(dir: &Path) -> Result<Vec<Tree>> {
    run(dir, &["worktree", "list", "--porcelain"]).map(|text| read_trees(&text))
}

fn read_trees(text: &str) -> Vec<Tree> {
    let one = |part: &str| {
        let field = |name: &str| part.lines().find_map(|line| line.strip_prefix(name));
        let branch = field("branch refs/heads/").map(str::to_string);
        Some(Tree { path: field("worktree ")?.into(), branch, gone: field("prunable").is_some() })
    };
    text.split("\n\n").filter_map(one).collect()
}

pub fn has(dir: &Path, reference: &str) -> bool {
    ask(dir, &["rev-parse", "-q", "--verify", reference]).is_some()
}

#[derive(Clone, Debug, PartialEq)]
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
    let paths = ask(dir, &["rev-parse", "--path-format=absolute", "--show-toplevel", "--git-dir", "--git-common-dir"])?;
    let core = ask(Path::new(paths.lines().nth(2)?), &["config", "--get-regexp", r"^core\.(bare|worktree)$"]);
    read_place(&paths, &core.unwrap_or_default())
}

/// paths は、作業場所の一番上、git の置き場、共有の置き場。core は、共有の置き場の設定。
fn read_place(paths: &str, core: &str) -> Option<Place> {
    let mut lines = paths.lines().map(PathBuf::from);
    let (top, own, common) = (lines.next()?, lines.next()?, lines.next()?);
    let setting = |name: &str| core.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix(' '));
    let linked = own != common;
    let main = match (linked, setting("core.bare"), setting("core.worktree")) {
        (false, ..) => Some(top.clone()),
        (true, Some("true"), _) => None,
        // submodule など、git の置き場が本体の外にあるとき
        (true, _, Some(path)) => Some(joined(&common, Path::new(path))),
        (true, ..) => common.parent().map(Path::to_path_buf),
    };
    Some(Place { top, main, common, linked })
}

/// `..` を畳んでつなぐ。
fn joined(base: &Path, path: &Path) -> PathBuf {
    let mut joined = base.to_path_buf();
    for part in path.components() {
        match part {
            std::path::Component::ParentDir => {
                joined.pop();
            }
            part => joined.push(part),
        }
    }
    joined
}

/// (ブランチ、HEAD)。ブランチに居なければ、ブランチは None。
pub fn head(dir: &Path) -> (Option<String>, Option<String>) {
    let line = |args: &[&str]| ask(dir, args).map(|text| text.trim_end().to_string());
    (line(&["symbolic-ref", "--short", "-q", "HEAD"]), line(&["rev-parse", "-q", "--verify", "HEAD"]))
}

#[cfg(test)]
mod tests {
    use super::*;

    macro_rules! read {
        ($name:literal) => {
            read_place(include_str!(concat!("testdata/git/", $name, ".place")), include_str!(concat!("testdata/git/", $name, ".core"))).unwrap()
        };
    }

    #[test]
    fn worktrees_and_changes_are_read() {
        let trees = read_trees(include_str!("testdata/git/worktrees.txt"));
        let all: Vec<_> = trees.iter().map(|t| (t.path.to_str().unwrap(), t.branch.as_deref(), t.gone)).collect();
        let tree = "/work/app/.claude/worktrees/fix/agg";
        assert_eq!(all, [("/work/app", Some("main"), false), (tree, Some("fix/agg"), false), ("/work/gone", Some("gone"), true), ("/work/loose", None, false)]);
        assert_eq!(read_changed(" M a.rs\n?? 新しい/b\n"), ["a.rs", "新しい/b"]);
    }

    #[test]
    fn the_main_checkout_is_found_from_every_kind_of_place() {
        let place = |top: &str, main: Option<&str>, common: &str, linked| Place { top: top.into(), main: main.map(Into::into), common: common.into(), linked };
        assert_eq!(read!("main"), place("/work/app", Some("/work/app"), "/work/app/.git", false));
        assert_eq!(read!("worktree"), place("/work/app-fix", Some("/work/app"), "/work/app/.git", true));
        assert_eq!(read!("bare"), place("/work/bare-tree", None, "/work/app.git", true));
        assert_eq!(read!("submodule"), place("/work/sub-tree", Some("/work/outer/sub"), "/work/outer/.git/modules/sub", true));
        assert_eq!(read_place("", ""), None);
    }
}
