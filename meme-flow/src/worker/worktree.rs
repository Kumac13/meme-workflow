//! 編集する担当のための git の worktree。親の依頼ごとに1つ作り、使った親が全部止まったら片付け、再開したら元に戻す。
//!
//! 触るのは、ここで作ったものだけ。git の側の置き場に書いた印(MARK)で見分けるので、同じ場所に人が作り直したものは別のものになる。
//! 片付けは、worktree を丸ごと状態の保存先へ移す(git worktree move)。中身は写さないので、変更・未追跡・index・途中の merge がそのまま残る。
//! 移した後はパスを使う書き込みが入らない。中を使っているプロセスがあれば、元の場所に戻す。
//! 中身が commit だけなら、移した後に消して、commit を参照(REF)で残す。ブランチは残し、ほかで出せるように、移したものからは外す。
//!
//! git を動かす間は、worktree ごとのロックを子のプロセスにも持たせる。ロックを取れれば、途中で落ちた処理も、その git も、もういない。

use std::collections::HashSet;
use std::fs::{self, DirBuilder, File};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use serde_json::{Value, json};

use super::{Workers, attempt, check_directory, process, project};
use crate::config::{Config, Project, expand, normalize};
use crate::store::worktree::{NewTree, Tree, Use};
use crate::store::{Call, Store};
use crate::types::*;

/// git の側の置き場(.git/worktrees/名前)に書く印。中身は記録の ID。
const MARK: &str = "meme-flow";
/// 片付けた worktree の commit を残す参照。後ろに記録の ID が付く。
const REF: &str = "refs/meme-flow/saved/";
/// ほかの処理を待つ上限。
const WAIT: Duration = Duration::from_secs(60);
/// git の置き場に、commit だけの worktree でもあるもの。ほかのものがあれば、途中の merge や rebase とみなして中身ごと残す。
const PLAIN: [&str; 11] =
    ["HEAD", "ORIG_HEAD", "FETCH_HEAD", "COMMIT_EDITMSG", "index", "gitdir", "commondir", "logs", "refs", "locked", MARK];
// ignored のうち、中身を見て作り直せると分かるもの。名前だけでは決めない
const VENV: [&str; 10] = ["bin", "lib", "lib64", "include", "share", "Scripts", "Lib", "Include", "pyvenv.cfg", ".gitignore"];
const NODE_MODULES: [&str; 7] = [".bin", ".package-lock.json", ".modules.yaml", ".pnpm", ".yarn-state.yml", ".yarn-integrity", ".cache"];
const EGG_INFO: [&str; 7] = ["PKG-INFO", "SOURCES.txt", "top_level.txt", "dependency_links.txt", "requires.txt", "entry_points.txt", "not-zip-safe"];

impl Workers {
    /// 親の依頼のための worktree。もうあれば、それを返す。
    pub(super) fn add_tree(&self, store: &mut Store, parent: &str, call: &Call) -> Result<Value> {
        let text = |key: &str| call.input[key].as_str().filter(|s| !s.is_empty());
        let name = text("name").ok_or_else(|| Error::new("invalid", "Missing \"name\""))?;
        let request = store.request_for_worker(parent, text("request_id"), None)?.ok_or_else(|| Error::not_found("You have no open request"))?;
        let agent = store.agent(parent)?;
        let (project, _) = project(&self.paths, &store.project_root(&agent.project_id)?)?;
        let folder = Path::new(&agent.cwd).join(expand(text("cwd").unwrap_or_default()));
        let (cwd, _) = check_directory(&project, &folder.to_string_lossy())?;
        let all = listed(&cwd, None).map_err(|e| Error::new("invalid", format!("Not a git repository: {}. {}", cwd.display(), e.message)))?;
        let main = all.first().map(|e| e.path.clone()).ok_or_else(|| Error::unavailable("git listed no worktree"))?;
        if let Some(t) = store.tree_of_request(&request, &main)? {
            if t.state != TreeState::Ready || marked(&t) {
                let (_lock, t) = self.ready(store, &t.id, WAIT)?;
                return Ok(shown(&t, false));
            }
            store.forget_tree(&t.id)?; // 人が消した
        }
        if name.contains('/') || !git(&cwd, None, &["check-ref-format", "--branch", name])?.status.success() {
            return Err(Error::new("invalid", "The name must be a valid branch name without /"));
        }
        let main = Path::new(&main);
        let head = need(main, None, &["rev-parse", "--verify", "HEAD^{commit}"])?;
        // 担当が使えるように、Project の中に置く。Project がリポジトリの一部なら、その下になる
        let scope: Vec<PathBuf> = project.scope().iter().map(|p| normalize(&p.to_string_lossy())).collect();
        let base = if scope.iter().any(|s| main.starts_with(s)) { main } else { scope.iter().find(|s| cwd.starts_with(s)).map_or(main, |s| s) };
        let place = base.join(".claude/worktrees");
        fs::create_dir_all(&place)?;
        let place = place.canonicalize()?;
        if !scope.iter().any(|s| place.starts_with(s)) {
            return Err(Error::new("invalid", format!("{} is outside the project", place.display())));
        }
        let (path, branch) = (place.join(name), format!("refs/heads/{name}"));
        if tip(main, None, &branch)?.is_some() {
            return Err(Error::conflict(format!("A branch named {name} already exists. Choose another name")));
        }
        if fs::symlink_metadata(&path).is_ok() {
            return Err(Error::conflict(format!("{} already exists. Choose another name", path.display())));
        }
        let new = NewTree {
            agent: parent,
            request: &request,
            call: call.seq,
            path: &path.to_string_lossy(),
            main: &main.to_string_lossy(),
            branch: &branch,
            head: &head,
        };
        let t = store.reserve_tree(&new)?;
        let (_lock, t) = self.ready(store, &t.id, WAIT)?;
        Ok(shown(&t, true))
    }

    /// 結果を残す前に途切れた worktree_add。作りかけなら、続きから作る。確かめられなければ None。
    pub(super) fn settle_tree(&self, store: &mut Store, call: &Call) -> Option<std::result::Result<String, String>> {
        let Some(t) = store.tree_of_call(call.seq).ok()? else {
            return Some(Err("Not made: the run stopped before the worktree was reserved".into()));
        };
        match self.ready(store, &t.id, Duration::from_secs(2)) {
            Ok((_lock, t)) => Some(Ok(shown(&t, true).to_string())),
            Err(e) => store.tree_of_call(call.seq).ok()?.is_none().then(|| Err(format!("Not made: {}", e.message))),
        }
    }

    /// path が、片付けた worktree の中なら戻す。返すロックを持っている間は、片付けが始まらない。
    pub(super) fn hold_tree(&self, store: &mut Store, path: &str) -> Result<Option<File>> {
        let path = normalize(path);
        // 無いフォルダのリンクは解決できないので、あるところまでを解決する
        let real = path.ancestors().find_map(|a| Some(a.canonicalize().ok()?.join(path.strip_prefix(a).ok()?))).unwrap_or(path);
        let real = real.to_string_lossy();
        match store.tree_at(real.trim_end_matches('/'))? {
            Some(t) => Ok(Some(self.ready(store, &t.id, WAIT)?.0)),
            None => Ok(None),
        }
    }

    /// 使い終わった worktree を片付け、再開した親の分を戻し、途中で落ちた分を終わらせる。管理プロセスが定期的に呼ぶ。
    pub fn tidy(&self, store: &mut Store) -> Result<()> {
        let mut failed = Ok(());
        for t in store.trees_due()? {
            let done = attempt(|| self.tidy_one(store, &t));
            failed = failed.and(match done {
                Err(e) if e.code == "busy" => Ok(()), // ほかの処理が使っている。次の回に任せる
                Err(e) => store.tree_failed(&t.id, &e.message).and(Err(Error { message: format!("{}: {}", t.path, e.message), ..e })),
                Ok(()) => Ok(()),
            });
        }
        failed
    }

    fn tidy_one(&self, store: &mut Store, t: &Tree) -> Result<()> {
        match (t.state, store.tree_use(t, self.patience.stopped)?) {
            (TreeState::Making | TreeState::Saving, _) | (TreeState::Saved, Use::Open) => self.ready(store, &t.id, Duration::ZERO).map(drop),
            (TreeState::Ready, Use::Over) => self.put_away(store, &t.id),
            (TreeState::Saved, _) if !t.kept && self.parked(t).exists() => {
                let lock = self.lock(t, Duration::ZERO)?;
                let t = store.tree(&t.id)?;
                if t.state == TreeState::Saved && !t.kept { self.discard(&t, &lock) } else { Ok(()) }
            }
            _ => Ok(()),
        }
    }

    fn lock(&self, t: &Tree, wait: Duration) -> Result<File> {
        let folder = self.paths.state.join("checkouts");
        DirBuilder::new().recursive(true).mode(0o700).create(&folder)?;
        let lock = process::hold(&folder.join(format!("{}.lock", digest(t.path.as_bytes()))), wait)?;
        lock.ok_or_else(|| Error { code: "busy", message: format!("{} is in use by another meme-flow process. Try again", t.path), retryable: true })
    }

    fn parked(&self, t: &Tree) -> PathBuf {
        let state = self.paths.state.canonicalize().unwrap_or_else(|_| self.paths.state.clone());
        state.join("worktrees").join(&t.id).join("tree")
    }

    /// どの状態からでも、使えるところまで進める。
    fn ready(&self, store: &mut Store, id: &str, wait: Duration) -> Result<(File, Tree)> {
        let lock = self.lock(&store.tree(id)?, wait)?;
        let t = store.tree(id)?;
        match t.state {
            TreeState::Ready => {}
            TreeState::Making => {
                if let Err(e) = make(&t, &lock) {
                    // 何も作れていないときだけ、記録から外す
                    if !marked(&t) && !half_made(&t, &lock)? {
                        store.forget_tree(id)?;
                    }
                    return Err(e);
                }
                store.tree_ready(id)?;
            }
            TreeState::Saving | TreeState::Saved => self.bring_back(store, &t, &lock)?,
        }
        Ok((lock, store.tree(id)?))
    }

    fn put_away(&self, store: &mut Store, id: &str) -> Result<()> {
        let lock = self.lock(&store.tree(id)?, Duration::ZERO)?;
        let mut t = store.tree(id)?;
        if t.state != TreeState::Ready {
            return Ok(());
        }
        if !marked(&t) {
            return store.forget_tree(id); // 人が消したか、作り直した
        }
        let (top, main, held) = (Path::new(&t.path), Path::new(&t.main), Some(&lock));
        let stay = |why: String| Err(Error::unavailable(why));
        let registered = |p: &&Project| p.scope().into_iter().chain(p.folders().into_iter().map(|(_, f)| f)).any(|f| f.starts_with(top));
        if let Some(p) = Config::load(&self.paths).projects.iter().find(registered) {
            return stay(format!("It is a folder of project \"{}\"", p.name));
        }
        if let Some(why) = listed(main, held)?.into_iter().find(|e| e.path == t.path).and_then(|e| e.locked) {
            return stay(format!("git worktree lock {why}"));
        }
        if admin(top).is_some_and(|a| a.join("index.lock").exists()) {
            return stay("A git command is running (index.lock)".into());
        }
        if let Some(inner) = repository_in(top)? {
            return stay(format!("Another repository or worktree is inside: {}", inner.display()));
        }
        self.unused(top)?;
        t.head = need(top, held, &["rev-parse", "--verify", "HEAD"])?;
        t.branch = branch(top, held)?;
        if !store.save_tree(&t, self.patience.stopped)? {
            return Ok(()); // 調べている間に使われ始めた
        }
        match self.park(&t, &lock) {
            Ok(kept) => {
                store.tree_saved(id, kept)?;
                if kept { Ok(()) } else { self.discard(&t, &lock) }
            }
            Err(e) => self.bring_back(store, &t, &lock).and(Err(e)),
        }
    }

    fn unused(&self, top: &Path) -> Result<()> {
        let using = (self.opened)(top)?;
        if using.is_empty() { Ok(()) } else { Err(Error::unavailable(format!("Processes are using it: {}", using[..using.len().min(5)].join("; ")))) }
    }

    /// 状態の保存先へ移す。中身を残しておく必要があるかを返す。
    fn park(&self, t: &Tree, lock: &File) -> Result<bool> {
        let (main, parked, lock) = (Path::new(&t.main), self.parked(t), Some(lock));
        need(main, lock, &["update-ref", &format!("{REF}{}", t.id), &t.head])?;
        DirBuilder::new().recursive(true).mode(0o700).create(parked.parent().unwrap_or(&parked))?;
        need(main, lock, &["worktree", "move", &t.path, &parked.to_string_lossy()])?;
        // 相対パスや開いたファイルへの書き込みは、移した後も届く
        self.unused(&parked)?;
        if !t.branch.is_empty() {
            need(&parked, lock, &["update-ref", "--no-deref", "HEAD", &t.head])?;
        }
        Ok(!only_commits(&parked, t, lock)?)
    }

    /// commit だけだと確かめた worktree を消す。途中で落ちたら、tidy がやり直す。
    fn discard(&self, t: &Tree, lock: &File) -> Result<()> {
        let parked = self.parked(t);
        if parked.exists() {
            fs::remove_dir_all(&parked)?;
        }
        let path = parked.to_string_lossy();
        if listed(Path::new(&t.main), Some(lock))?.iter().any(|e| e.path == path) {
            need(Path::new(&t.main), Some(lock), &["worktree", "remove", "--force", &path])?;
        }
        Ok(())
    }

    /// 元の場所に、片付けたときの姿で戻す。戻せなければ、残したものはそのまま。
    fn bring_back(&self, store: &mut Store, t: &Tree, lock: &File) -> Result<()> {
        let (top, main, parked) = (Path::new(&t.path), Path::new(&t.main), self.parked(t));
        if !marked(t) {
            if t.kept {
                if fs::symlink_metadata(top).is_ok() {
                    return Err(Error::conflict(format!("Another folder is at {}", t.path)));
                }
                let from = parked.to_string_lossy();
                // 移している途中で落ちていれば、git の記録は前の場所を指している
                need(main, Some(lock), &["worktree", "repair", &from])?;
                fs::create_dir_all(top.parent().unwrap_or(top))?;
                need(main, Some(lock), &["worktree", "move", &from, &t.path])?;
            } else {
                self.discard(t, lock)?;
                checkout(t, lock, false)?;
            }
        }
        // ブランチが、先に進まず、ほかで出されてもいなければ、また出す。違えば、変更を元の commit の上に置いたままにする
        if !t.branch.is_empty() && branch(top, Some(lock))?.is_empty() && need(top, Some(lock), &["rev-parse", "--verify", "HEAD"])? == t.head {
            let now = tip(main, Some(lock), &t.branch)?;
            if now.is_none() {
                need(main, Some(lock), &["update-ref", &t.branch, &t.head, ""])?;
            }
            if now.is_none_or(|now| now == t.head) && !listed(main, Some(lock))?.iter().any(|e| e.branch == t.branch) {
                need(top, Some(lock), &["symbolic-ref", "HEAD", &t.branch])?;
            }
        }
        store.tree_ready(&t.id)?;
        need(main, Some(lock), &["update-ref", "-d", &format!("{REF}{}", t.id)])?;
        if let Some(folder) = parked.parent().filter(|f| f.exists()) {
            fs::remove_dir(folder)?;
        }
        Ok(())
    }
}

fn shown(t: &Tree, created: bool) -> Value {
    json!({"path": t.path, "branch": t.branch.trim_start_matches("refs/heads/"), "main": t.main, "created": created})
}

// ---------- git ----------

/// 呼んだ側の GIT_DIR などには従わない。lock は、この git が終わるまで外れない。
fn command(folder: &Path, lock: Option<&File>) -> Result<Command> {
    let mut command = Command::new("git");
    command.args(["--no-optional-locks", "-c", "core.fsmonitor=false", "-C"]).arg(folder).env("LC_ALL", "C");
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_COMMON_DIR"] {
        command.env_remove(name);
    }
    command.stdin(lock.map_or(Ok(Stdio::null()), |l| l.try_clone().map(Stdio::from))?);
    Ok(command)
}

fn finish(command: &mut Command) -> Result<Output> {
    process::finish(command, Duration::from_secs(300)).map_err(|e| Error::unavailable(format!("Could not run git: {e}")))
}

fn git(folder: &Path, lock: Option<&File>, args: &[&str]) -> Result<Output> {
    finish(command(folder, lock)?.args(["-c", "core.hooksPath=/dev/null"]).args(args))
}

fn output(out: &Output, what: &[&str]) -> Result<String> {
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).trim_end_matches('\n').to_string());
    }
    let what = what.iter().take(2).copied().collect::<Vec<_>>().join(" ");
    Err(Error::unavailable(format!("git {what} failed: {}", String::from_utf8_lossy(&out.stderr).trim())))
}

fn need(folder: &Path, lock: Option<&File>, args: &[&str]) -> Result<String> {
    output(&git(folder, lock, args)?, args)
}

/// 出しているブランチ。無ければ空。
fn branch(top: &Path, lock: Option<&File>) -> Result<String> {
    Ok(output(&git(top, lock, &["symbolic-ref", "--quiet", "HEAD"])?, &[]).unwrap_or_default())
}

fn tip(main: &Path, lock: Option<&File>, branch: &str) -> Result<Option<String>> {
    Ok(output(&git(main, lock, &["rev-parse", "--verify", "--quiet", branch])?, &[]).ok())
}

#[derive(Default)]
struct Entry {
    path: String,
    branch: String,
    locked: Option<String>,
}

/// リポジトリの worktree の並び。先頭が本体。
fn listed(folder: &Path, lock: Option<&File>) -> Result<Vec<Entry>> {
    let text = need(folder, lock, &["worktree", "list", "--porcelain"])?;
    let entry = |block: &str| {
        let mut entry = Entry::default();
        for line in block.lines() {
            match line.split_once(' ').unwrap_or((line, "")) {
                ("worktree", path) => entry.path = path.into(),
                ("branch", branch) => entry.branch = branch.into(),
                ("locked", why) => entry.locked = Some(why.into()),
                _ => {}
            }
        }
        entry
    };
    Ok(text.split("\n\n").filter(|b| !b.trim().is_empty()).map(entry).collect())
}

/// リンク worktree の、git の側の置き場。本体や git 管理外なら None。
fn admin(top: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(top.join(".git")).ok()?;
    let folder = top.join(text.strip_prefix("gitdir:")?.trim());
    folder.join("commondir").is_file().then_some(folder)
}

/// 記録した場所にあるのが、ここで作り終えたものか。
fn marked(t: &Tree) -> bool {
    admin(Path::new(&t.path)).and_then(|a| fs::read_to_string(a.join(MARK)).ok()).is_some_and(|id| id == t.id)
}

fn reason(t: &Tree) -> String {
    format!("meme-flow is making this ({})", t.id)
}

/// 作りかけか。git は作り始めてすぐに、ロックの理由を書く。
fn half_made(t: &Tree, lock: &File) -> Result<bool> {
    let reason = reason(t);
    Ok(listed(Path::new(&t.main), Some(lock))?.iter().any(|e| e.locked.as_ref() == Some(&reason)))
}

fn make(t: &Tree, lock: &File) -> Result<()> {
    if marked(t) {
        return Ok(());
    }
    // ブランチは、作り始めた commit のままなら、途中で落ちた前の回のもの
    if tip(Path::new(&t.main), Some(lock), &t.branch)?.is_some_and(|tip| tip != t.head) {
        return Err(Error::conflict("A branch with this name was made by someone else. Choose another name"));
    }
    checkout(t, lock, true)
}

/// t の場所に出して、印を付ける。作りかけが残っていれば、作り直す。まだ誰にも渡していないので、中にあるのは git が出したものだけ。
fn checkout(t: &Tree, lock: &File, hooks: bool) -> Result<()> {
    let (top, main) = (Path::new(&t.path), Path::new(&t.main));
    if half_made(t, lock)? {
        let _ = fs::remove_dir(top); // 空のフォルダまでしか作れていなかった
        need(main, Some(lock), &["worktree", "remove", "--force", "--force", &t.path])?;
    }
    if fs::symlink_metadata(top).is_ok() {
        return Err(Error::conflict(format!("Another folder is at {}", t.path)));
    }
    let name = t.branch.trim_start_matches("refs/heads/");
    let now = tip(main, Some(lock), &t.branch)?;
    // ブランチが先へ進んでいれば、その先端を出す。t.head を含まない所へ動いていれば、t.head を失わないように、ブランチ無しで出す
    let ahead = |now: &String| git(main, Some(lock), &["merge-base", "--is-ancestor", &t.head, now]).map(|o| o.status.success());
    let left = !now.as_ref().map_or(Ok(true), ahead)?;
    let taken = left || name.is_empty() || listed(main, Some(lock))?.iter().any(|e| e.branch == t.branch);
    let what: &[&str] = match now {
        _ if taken => &["--detach", &t.path, &t.head],
        None => &["-b", name, &t.path, &t.head],
        Some(_) => &[&t.path, name],
    };
    let reason = reason(t);
    let add = ["worktree", "add", "--quiet", "--lock", "--reason", &reason];
    let mut command = command(main, Some(lock))?;
    // 新しく作るときは、手で作るときと同じく、利用者の hook を動かす
    if !hooks {
        command.args(["-c", "core.hooksPath=/dev/null"]);
    }
    output(&finish(command.args(add).args(what))?, &add)?;
    let admin = admin(top).ok_or_else(|| Error::unavailable("git made no worktree"))?;
    fs::write(admin.join(MARK), &t.id)?;
    need(main, Some(lock), &["worktree", "unlock", &t.path]).map(drop)
}

// ---------- 中身 ----------

/// 消しても、commit から同じものを作り直せるか。分からなければ偽(中身ごと残す)。
fn only_commits(top: &Path, t: &Tree, lock: Option<&File>) -> Result<bool> {
    let Some(admin) = admin(top).filter(|_| !t.branch.is_empty()) else { return Ok(false) };
    for entry in fs::read_dir(&admin)? {
        let entry = entry?;
        let name = entry.file_name();
        if !PLAIN.iter().any(|p| name == *p) || (name == "refs" && fs::read_dir(entry.path())?.next().is_some()) {
            return Ok(false);
        }
    }
    // git status は、変更を見ないよう印を付けたファイルを出さない
    if need(top, lock, &["ls-files", "-v", "-z"])?.split('\0').any(|e| !e.is_empty() && !e.starts_with("H ")) {
        return Ok(false);
    }
    let status = ["status", "--porcelain=v1", "-z", "--no-renames", "--untracked-files=normal", "--ignored=traditional", "--ignore-submodules=none"];
    let mut skip = HashSet::from([top.join(".git")]);
    for entry in need(top, lock, &status)?.split('\0').filter(|e| !e.is_empty()) {
        match entry.strip_prefix("!! ").map(|name| top.join(name.trim_end_matches('/'))) {
            Some(path) if disposable(&path) => skip.insert(path),
            _ => return Ok(false),
        };
    }
    Ok(!hollow(top, &skip)?)
}

/// 下のフォルダにある別のリポジトリか worktree。パスで結ばれているので、移すと、そちらの git の記録が壊れる。
fn repository_in(folder: &Path) -> Result<Option<PathBuf>> {
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() || entry.file_name() == ".git" {
            continue;
        }
        let path = entry.path();
        if fs::symlink_metadata(path.join(".git")).is_ok() {
            return Ok(Some(path));
        }
        if let Some(found) = repository_in(&path)? {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

/// git が知らせないもの(空のフォルダ、ソケットなど)があるか。
fn hollow(folder: &Path, skip: &HashSet<PathBuf>) -> Result<bool> {
    let mut empty = true;
    for entry in fs::read_dir(folder)? {
        let (entry, kind) = entry.and_then(|e| Ok((e.path(), e.file_type()?)))?;
        empty = false;
        if skip.contains(&entry) {
            continue;
        }
        if kind.is_socket() || kind.is_fifo() || kind.is_block_device() || kind.is_char_device() || (kind.is_dir() && hollow(&entry, skip)?) {
            return Ok(true);
        }
    }
    Ok(empty)
}

/// ignored の1つが、中身まで見て、消しても作り直せると分かるか。
fn disposable(path: &Path) -> bool {
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let base = name(path);
    let compiled = |n: &str| n.ends_with(".pyc") || n.ends_with(".pyo");
    let Ok(kind) = fs::symlink_metadata(path).map(|m| m.file_type()) else { return false };
    if kind.is_file() {
        return base == ".DS_Store" || (compiled(&base) && path.parent().is_some_and(|p| name(p) == "__pycache__"));
    }
    let Ok(Ok(inside)) = fs::read_dir(path).map(|all| all.map(|e| e.and_then(|e| Ok((name(&e.path()), e.file_type()?)))).collect::<std::io::Result<Vec<_>>>()) else {
        return false;
    };
    if !kind.is_dir() {
        return false;
    }
    let has = |wanted: &str| inside.iter().any(|(n, _)| n == wanted);
    let only = |known: &[&str]| inside.iter().all(|(n, _)| known.contains(&n.as_str()));
    match base.as_str() {
        "__pycache__" => inside.iter().all(|(n, kind)| compiled(n) && kind.is_file()),
        ".pytest_cache" | ".mypy_cache" | ".ruff_cache" => has("CACHEDIR.TAG"),
        ".venv" | "venv" => has("pyvenv.cfg") && only(&VENV),
        "node_modules" => {
            path.parent().is_some_and(|p| p.join("package.json").is_file()) && inside.iter().all(|(n, kind)| NODE_MODULES.contains(&n.as_str()) || kind.is_dir())
        }
        other => other.ends_with(".egg-info") && has("PKG-INFO") && only(&EGG_INFO),
    }
}

/// top の中を開いているプロセス(`pid コマンド: パス`)。作業フォルダと実行中のプログラムも含む。
pub(super) fn opened(top: &Path) -> Result<Vec<String>> {
    // macOS の lsof は /usr/sbin にある。PATH の狭い起動でも見つける
    let program = process::which("lsof").unwrap_or("/usr/sbin/lsof".into());
    let mut command = Command::new(program);
    command.args(["-n", "-P", "-w", "-F", "pcn"]).env("LC_ALL", "en_US.UTF-8").stdin(Stdio::null());
    let out = process::finish(&mut command, Duration::from_secs(30)).map_err(|e| Error::unavailable(format!("Could not run lsof: {e}")))?;
    if out.stdout.is_empty() {
        return Err(Error::unavailable("Could not read which processes use the folder"));
    }
    Ok(users_of(&out.stdout, top))
}

pub(super) fn users_of(out: &[u8], top: &Path) -> Vec<String> {
    let top = plain(top.to_string_lossy().as_bytes());
    let (mut pid, mut command, mut found) = (String::new(), String::new(), vec![]);
    for line in out.split(|b| *b == b'\n') {
        let Some((kind, value)) = line.split_first() else { continue };
        let text = String::from_utf8_lossy(value);
        match kind {
            b'p' => (pid, command) = (text.into_owned(), String::new()),
            b'c' => command = text.into_owned(),
            b'n' if value.starts_with(b"/") && Path::new(&plain(value)).starts_with(&top) => {
                if !found.iter().any(|(p, _)| *p == pid) {
                    found.push((pid.clone(), format!("{pid} {command}: {text}")));
                }
            }
            _ => {}
        }
    }
    found.into_iter().map(|(_, user)| user).collect()
}

/// lsof が出すパスを、比べられる形にする。lsof は、表示できないと見た文字のバイトを `\xNN` で出す。
fn plain(raw: &[u8]) -> String {
    let (mut bytes, mut at) = (vec![], 0);
    while at < raw.len() {
        let code = raw[at..].strip_prefix(b"\\x").and_then(|r| r.get(..2)).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
        bytes.push(code.unwrap_or(raw[at]));
        at += if code.is_some() { 4 } else { 1 };
    }
    let name = String::from_utf8_lossy(&bytes).to_lowercase();
    match name.strip_prefix("/system/volumes/data/") {
        Some(rest) => format!("/{rest}"),
        None => name,
    }
}
