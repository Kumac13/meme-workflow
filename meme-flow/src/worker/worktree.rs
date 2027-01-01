//! 編集する担当のための git の worktree。親の依頼ごとに1つ(依頼が無ければ名前ごとに1つ)作り、使った親が全部止まったら片付け、再開したら元に戻す。
//!
//! 触るのは、ここで作ったものだけ。git の側の置き場に書いた印(MARK)で見分けるので、同じ場所に人が作り直したものは別のものになる。
//! 片付けは、worktree を丸ごと状態の保存先へ移す(git worktree move)。中身は写さないので、変更・未追跡・index・reflog・途中の merge がそのまま残る。
//! commit だけに見えても消さない。git の知らせない変更(フィルターを通すファイル、実行権限など)や、reflog にしか無い commit があるため。
//! 移した後はパスを使う書き込みが入らない。中を使っているプロセスがあれば、元の場所に戻す。
//! ブランチは残し、ほかで出せるように、移したものからは外す。そのときの commit は、参照(REF)でも残す。
//!
//! git を動かす間は、worktree ごとのロックを子のプロセスにも持たせる。ロックを取れれば、途中で落ちた処理も、その git も、もういない。

use std::ffi::OsStr;
use std::fs::{self, DirBuilder, File, Permissions};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use serde_json::{Value, json};

use super::{Workers, attempt, check_directory, process, project};
use crate::config::{Config, Project, expand, normalize};
use crate::store::{Call, Store};
use crate::store::worktree::{NewTree, Tree, Use};
use crate::types::*;

/// git の側の置き場(.git/worktrees/名前)に書く印。中身は記録の ID。
const MARK: &str = "meme-flow";
/// 片付けた worktree の commit を残す参照。後ろに記録の ID が付く。
const REF: &str = "refs/meme-flow/saved/";
/// ほかの処理を待つ上限。
const WAIT: Duration = Duration::from_secs(60);

impl Workers {
    /// 親のツール worktree_add。依頼ごとに1つなので、もうあれば、それを返す。
    pub(super) fn call_tree(&self, store: &mut Store, parent: &str, call: &Call) -> Result<Value> {
        let text = |key: &str| call.input[key].as_str().filter(|s| !s.is_empty());
        let name = text("name").ok_or_else(|| Error::new("invalid", "Missing \"name\""))?;
        let request = store.request_of_call(parent, text("request_id"), None)?.ok_or_else(|| Error::not_found("You have no open request"))?;
        let agent = store.agent(parent)?;
        let (project, _) = project(&self.paths, &store.project_root(&agent.project_id)?)?;
        let folder = Path::new(&agent.cwd).join(expand(text("cwd").unwrap_or_default()));
        let (cwd, _) = check_directory(&project, &folder.to_string_lossy())?;
        let (_lock, t) = self.add_tree(store, parent, &project, &cwd, Some(&request), name)?;
        // いま出しているもの。片付けている間にブランチが進んでいれば、外したまま戻るので空になる
        let branch = branch(Path::new(&t.path), None).unwrap_or_default();
        Ok(json!({"path": t.path, "branch": branch.trim_start_matches("refs/heads/"), "main": t.main}))
    }

    /// 担当のために、フォルダ cwd のリポジトリから作る worktree。返すロックを持っている間は、片付けが始まらない。
    /// 親の依頼 request のためなら、もうあれば、名前が違ってもそれを使う。依頼が無ければ、同じ親が同じ名前で作ったものを使う。
    pub(super) fn add_tree(&self, store: &mut Store, parent: &str, project: &Project, cwd: &Path, request: Option<&str>, name: &str) -> Result<(File, Tree)> {
        let all = listed(cwd, None).map_err(|e| Error::new("invalid", format!("Not a git repository: {}. {}", cwd.display(), e.message)))?;
        let main = all.first().map(|e| e.path.clone()).ok_or_else(|| Error::unavailable("git listed no worktree"))?;
        if name.is_empty() || name.contains('/') || !git(cwd, None, &["check-ref-format", "--branch", name])?.status.success() {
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
        let before = match request {
            Some(request) => store.tree_of_request(request, &main.to_string_lossy())?,
            None => store.tree_of_parent(parent, &path.to_string_lossy())?,
        };
        if let Some(t) = before {
            if t.state != TreeState::Ready || marked(&t) {
                return self.ready(store, &t.id, WAIT);
            }
            store.forget_tree(&t.id)?; // 人が消した
        }
        if tip(main, None, &branch)?.is_some() {
            return Err(Error::conflict(format!("A branch named {name} already exists. Choose another name")));
        }
        if fs::symlink_metadata(&path).is_ok() {
            return Err(Error::conflict(format!("{} already exists. Choose another name", path.display())));
        }
        let new = NewTree { agent: parent, request, path: &path.to_string_lossy(), main: &main.to_string_lossy(), branch: &branch, head: &head };
        // 作る途中で落ちても、もう一度頼むか、次の見回りで続きから作る
        let t = store.reserve_tree(&new)?;
        self.ready(store, &t.id, WAIT)
    }

    /// path が、片付けた worktree の中なら戻す。返すロックを持っている間は、片付けが始まらない。
    pub(crate) fn hold_tree(&self, store: &mut Store, path: &str) -> Result<Option<File>> {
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
        self.recover(store, &t, &mut Git(&lock))?;
        Ok((lock, store.tree(id)?))
    }

    fn recover(&self, store: &mut Store, t: &Tree, git: &mut impl CheckoutGit) -> Result<()> {
        match t.state {
            TreeState::Ready => {}
            TreeState::Making => {
                if let Err(e) = make(t, git) {
                    // 何も作れていないときだけ、記録から外す
                    if !marked(t) && !half_made(t, git)? {
                        store.forget_tree(&t.id)?;
                    }
                    return Err(e);
                }
                store.tree_ready(&t.id)?;
            }
            TreeState::Saving | TreeState::Saved => self.bring_back(store, t, git)?,
        }
        Ok(())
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
            Ok(()) => store.tree_saved(id),
            Err(e) => self.bring_back(store, &t, &mut Git(&lock)).and(Err(e)),
        }
    }

    fn unused(&self, top: &Path) -> Result<()> {
        let using = (self.opened)(top)?;
        if using.is_empty() { Ok(()) } else { Err(Error::unavailable(format!("Processes are using it: {}", using[..using.len().min(5)].join("; ")))) }
    }

    /// 状態の保存先へ移す。
    fn park(&self, t: &Tree, lock: &File) -> Result<()> {
        let (main, parked) = (Path::new(&t.main), self.parked(t));
        need(main, Some(lock), &["update-ref", &format!("{REF}{}", t.id), &t.head])?;
        DirBuilder::new().recursive(true).mode(0o700).create(parked.parent().unwrap_or(&parked))?;
        relocate(main, &mut Git(lock), Path::new(&t.path), &parked)?;
        // 相対パスや開いたファイルへの書き込みは、移した後も届く
        self.unused(&parked)?;
        if !t.branch.is_empty() {
            need(&parked, Some(lock), &["update-ref", "--no-deref", "HEAD", &t.head])?;
        }
        Ok(())
    }

    /// 元の場所に、片付けたときの姿で戻す。戻せなければ、残したものはそのまま。
    fn bring_back(&self, store: &mut Store, t: &Tree, git: &mut impl CheckoutGit) -> Result<()> {
        let (top, main, parked) = (Path::new(&t.path), Path::new(&t.main), self.parked(t));
        if !marked(t) {
            if fs::symlink_metadata(top).is_ok() {
                return Err(Error::conflict(format!("Another folder is at {}", t.path)));
            }
            // 移している途中で落ちていれば、git の記録は前の場所を指している
            git.need(main, &["worktree", "repair", &parked.to_string_lossy()])?;
            fs::create_dir_all(top.parent().unwrap_or(top))?;
            relocate(main, git, &parked, top)?;
        }
        // ブランチが、先に進まず、ほかで出されてもいなければ、また出す。違えば、変更を元の commit の上に置いたままにする
        if !t.branch.is_empty() && git.branch(top)?.is_empty() && git.need(top, &["rev-parse", "--verify", "HEAD"])? == t.head {
            let now = git.tip(main, &t.branch)?;
            if now.is_none() {
                git.need(main, &["update-ref", &t.branch, &t.head, ""])?;
            }
            if now.is_none_or(|now| now == t.head) && !git.listed(main)?.iter().any(|e| e.branch == t.branch) {
                git.need(top, &["symbolic-ref", "HEAD", &t.branch])?;
            }
        }
        store.tree_ready(&t.id)?;
        git.need(main, &["update-ref", "-d", &format!("{REF}{}", t.id)])?;
        if let Some(folder) = parked.parent().filter(|f| f.exists()) {
            fs::remove_dir(folder)?;
        }
        Ok(())
    }
}

/// git worktree move。書けないフォルダは別の親の下へ移せないので、その間だけ、一番上のフォルダを書けるようにする。中の権限には触らない。
fn relocate(main: &Path, git: &mut impl CheckoutGit, from: &Path, to: &Path) -> Result<()> {
    let mode = fs::metadata(from)?.permissions().mode();
    let closed = mode & 0o700 != 0o700;
    if closed {
        fs::set_permissions(from, Permissions::from_mode(mode | 0o700))?;
    }
    let moved = git.need(main, &["worktree", "move", &from.to_string_lossy(), &to.to_string_lossy()]);
    if closed {
        fs::set_permissions(if to.exists() { to } else { from }, Permissions::from_mode(mode))?;
    }
    moved.map(drop)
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

/// 先頭の worktree は本体。パスの改行や引用符もそのまま読める形式で取得する。
pub(super) fn main_checkout(folder: &Path) -> io::Result<PathBuf> {
    let out = git(folder, None, &["worktree", "list", "--porcelain", "-z"]).map_err(|error| io::Error::other(error.message))?;
    let main = out.stdout.split(|&byte| byte == 0).next().and_then(|entry| entry.strip_prefix(b"worktree "));
    match main.filter(|path| out.status.success() && !path.is_empty()) {
        Some(path) => Path::new(OsStr::from_bytes(path)).canonicalize(),
        None => Err(io::Error::other(format!("Cannot locate the main worktree for {}", folder.display()))),
    }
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

// 復旧中に観測する Git の状態と、ロックを持って行う操作。
trait CheckoutGit {
    fn branch(&mut self, top: &Path) -> Result<String>;
    fn tip(&mut self, main: &Path, name: &str) -> Result<Option<String>>;
    fn listed(&mut self, main: &Path) -> Result<Vec<Entry>>;
    fn need(&mut self, folder: &Path, args: &[&str]) -> Result<String>;
    fn add(&mut self, main: &Path, args: &[&str]) -> Result<()>;
}

struct Git<'a>(&'a File);

impl CheckoutGit for Git<'_> {
    fn branch(&mut self, top: &Path) -> Result<String> {
        branch(top, Some(self.0))
    }

    fn tip(&mut self, main: &Path, name: &str) -> Result<Option<String>> {
        tip(main, Some(self.0), name)
    }

    fn listed(&mut self, main: &Path) -> Result<Vec<Entry>> {
        listed(main, Some(self.0))
    }

    fn need(&mut self, folder: &Path, args: &[&str]) -> Result<String> {
        need(folder, Some(self.0), args)
    }

    fn add(&mut self, main: &Path, args: &[&str]) -> Result<()> {
        // 手で作るときと同じく、利用者の hook を動かす
        output(&finish(command(main, Some(self.0))?.args(args))?, args).map(drop)
    }
}

/// 作りかけか。git は作り始めてすぐに、ロックの理由を書く。
fn half_made(t: &Tree, git: &mut impl CheckoutGit) -> Result<bool> {
    let reason = reason(t);
    Ok(git.listed(Path::new(&t.main))?.iter().any(|e| e.locked.as_ref() == Some(&reason)))
}

fn make(t: &Tree, git: &mut impl CheckoutGit) -> Result<()> {
    let (top, main) = (Path::new(&t.path), Path::new(&t.main));
    let unlock = ["worktree", "unlock", &t.path];
    if marked(t) {
        // 印を書いた後、ロックを外す前に落ちていた
        return if half_made(t, git)? { git.need(main, &unlock).map(drop) } else { Ok(()) };
    }
    // ブランチは、作り始めた commit のままなら、途中で落ちた前の回のもの
    let branch = git.tip(main, &t.branch)?;
    if branch.as_ref().is_some_and(|tip| *tip != t.head) {
        return Err(Error::conflict("A branch with this name was made by someone else. Choose another name"));
    }
    // 作りかけが残っていれば、作り直す。まだ誰にも渡していないので、中にあるのは git が出したものだけ
    if half_made(t, git)? {
        let _ = fs::remove_dir(top); // 空のフォルダまでしか作れていなかった
        git.need(main, &["worktree", "remove", "--force", "--force", &t.path])?;
    }
    if fs::symlink_metadata(top).is_ok() {
        return Err(Error::conflict(format!("Another folder is at {}", t.path)));
    }
    let name = t.branch.trim_start_matches("refs/heads/");
    let what: &[&str] = if branch.is_none() { &["-b", name, &t.path, &t.head] } else { &[&t.path, name] };
    let reason = reason(t);
    let mut add = vec!["worktree", "add", "--quiet", "--lock", "--reason", &reason];
    add.extend_from_slice(what);
    git.add(main, &add)?;
    let admin = admin(top).ok_or_else(|| Error::unavailable("git made no worktree"))?;
    fs::write(admin.join(MARK), &t.id)?;
    git.need(main, &unlock).map(drop)
}

// ---------- 中身 ----------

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

#[cfg(test)]
mod recovery_tests {
    use super::*;
    use crate::config::Paths;

    const BRANCH: &str = "refs/heads/fix";
    const HEAD: &str = "base";

    #[derive(Default)]
    struct RecoveryGit {
        locked: Option<String>,
        occupied: bool,
        detached: bool,
        fail_move: bool,
    }

    impl CheckoutGit for RecoveryGit {
        fn branch(&mut self, _: &Path) -> Result<String> {
            Ok(if self.detached { "" } else { BRANCH }.into())
        }

        fn tip(&mut self, _: &Path, _: &str) -> Result<Option<String>> {
            Ok(Some(HEAD.into()))
        }

        fn listed(&mut self, _: &Path) -> Result<Vec<Entry>> {
            let mut entries = Vec::new();
            if let Some(reason) = &self.locked {
                entries.push(Entry { locked: Some(reason.clone()), ..Entry::default() });
            }
            if self.occupied {
                entries.push(Entry { branch: BRANCH.into(), ..Entry::default() });
            }
            Ok(entries)
        }

        fn need(&mut self, _: &Path, args: &[&str]) -> Result<String> {
            match args {
                ["worktree", "unlock", ..] => self.locked = None,
                ["worktree", "move", from, to] => {
                    if self.fail_move {
                        return Err(Error::unavailable("move interrupted"));
                    }
                    fs::rename(from, to)?;
                }
                ["rev-parse", ..] => return Ok(HEAD.into()),
                ["symbolic-ref", ..] => self.detached = false,
                ["worktree", "repair", ..] | ["update-ref", "-d", ..] => {}
                _ => panic!("unexpected recovery operation: {args:?}"),
            }
            Ok(String::new())
        }

        fn add(&mut self, _: &Path, _: &[&str]) -> Result<()> {
            panic!("recovery must not create another worktree")
        }
    }

    struct Fixture {
        _temp: tempfile::TempDir,
        workers: Workers,
        store: Store,
        tree: Tree,
    }

    impl Fixture {
        fn new(state: TreeState) -> Self {
            let temp = tempfile::tempdir().unwrap();
            let home = temp.path().canonicalize().unwrap();
            let paths = Paths { state: home.join("state"), config: home.join("config") };
            let root = home.join("main");
            fs::create_dir_all(&root).unwrap();
            fs::create_dir_all(&paths.config).unwrap();
            fs::write(paths.config_file(), json!({"projects": [{"name": "test", "root": root}]}).to_string()).unwrap();
            let mut store = Store::open(&paths).unwrap();
            let project = Config::load(&paths).projects.remove(0);
            let parent = store.create_parent(&Principal::Human, &project, "", &root, &[]).unwrap().id;
            let path = root.join("fix");
            let tree = store.reserve_tree(&NewTree {
                agent: &parent,
                request: None,
                path: path.to_str().unwrap(),
                main: root.to_str().unwrap(),
                branch: BRANCH,
                head: HEAD,
            }).unwrap();
            if state == TreeState::Saving {
                store.stop(&Principal::Human, &parent).unwrap();
                store.tree_ready(&tree.id).unwrap();
                assert!(store.save_tree(&tree, 0).unwrap());
            }
            if state == TreeState::Saved {
                store.tree_saved(&tree.id).unwrap();
            }
            let tree = store.tree(&tree.id).unwrap();
            let workers = Workers { paths, program: PathBuf::new(), patience: super::super::PATIENCE, opened: |_| Ok(vec![]) };
            Self { _temp: temp, workers, store, tree }
        }

        fn mark_at(&self, at: &Path) {
            let admin = Path::new(&self.tree.main).join("admin");
            fs::create_dir_all(&admin).unwrap();
            fs::write(admin.join("commondir"), "../").unwrap();
            fs::write(admin.join(MARK), &self.tree.id).unwrap();
            fs::create_dir_all(at).unwrap();
            fs::write(at.join(".git"), format!("gitdir: {}", admin.display())).unwrap();
        }

        fn recover(&mut self, git: &mut RecoveryGit) -> Result<()> {
            self.workers.recover(&mut self.store, &self.tree, git)
        }

        fn state(&self) -> TreeState {
            self.store.tree(&self.tree.id).unwrap().state
        }
    }

    #[test]
    fn interrupted_creation_unlocks_the_owned_worktree() {
        let mut f = Fixture::new(TreeState::Making);
        f.mark_at(Path::new(&f.tree.path));
        let mut git = RecoveryGit { locked: Some(reason(&f.tree)), ..RecoveryGit::default() };

        f.recover(&mut git).unwrap();

        assert_eq!(f.state(), TreeState::Ready);
        assert!(git.locked.is_none());
    }

    #[test]
    fn recovery_keeps_checkout_detached_when_branch_is_used_elsewhere() {
        let mut f = Fixture::new(TreeState::Saving);
        f.mark_at(Path::new(&f.tree.path));
        let mut git = RecoveryGit { occupied: true, detached: true, ..RecoveryGit::default() };

        f.recover(&mut git).unwrap();

        assert_eq!(f.state(), TreeState::Ready);
        assert!(git.detached);
    }

    #[test]
    fn saved_recovery_protects_another_folder_and_retries_a_failed_move() {
        let mut f = Fixture::new(TreeState::Saved);
        let top = PathBuf::from(&f.tree.path);
        let parked = f.workers.parked(&f.tree);
        f.mark_at(&parked);
        fs::write(parked.join("edit"), "saved work").unwrap();
        fs::create_dir(&top).unwrap();
        fs::write(top.join("edit"), "other work").unwrap();
        let mut git = RecoveryGit::default();

        assert_eq!(f.recover(&mut git).unwrap_err().code, "conflict");
        assert_eq!(fs::read_to_string(top.join("edit")).unwrap(), "other work");
        assert_eq!(f.state(), TreeState::Saved);
        fs::remove_file(top.join("edit")).unwrap();
        fs::remove_dir(&top).unwrap();

        git.fail_move = true;
        assert_eq!(f.recover(&mut git).unwrap_err().message, "move interrupted");
        assert_eq!(f.state(), TreeState::Saved);
        assert_eq!(fs::read_to_string(parked.join("edit")).unwrap(), "saved work");

        git.fail_move = false;
        f.recover(&mut git).unwrap();
        assert_eq!(f.state(), TreeState::Ready);
        assert_eq!(fs::read_to_string(top.join("edit")).unwrap(), "saved work");
    }
}
