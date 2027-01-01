//! 編集する担当のための worktree。使う git リポジトリは、試験ごとの一時フォルダの中だけで、終わったら消える。

use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use super::*;
use crate::external::{self, Open, Provider, Which, command::Start, tmux::Place as Pane};
use crate::store::external::Reserve;
use crate::store::worktree::{NewTree, Tree};

fn git(folder: &Path, args: &[&str]) -> String {
    let who = ["-c", "user.name=test", "-c", "user.email=test@example.invalid", "-c", "commit.gpgsign=false"];
    let out = Command::new("git").arg("-C").arg(folder).args(who).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().trim_end().into()
}

/// 見える姿の全部。ブランチ、commit、index、変更、未追跡、ignored。
fn look(top: &Path) -> Vec<String> {
    let seen = [&["symbolic-ref", "HEAD"][..], &["rev-parse", "HEAD"], &["status", "--porcelain=v1", "--ignored", "-uall"], &["diff"], &["diff", "--cached"]];
    seen.map(|args| git(top, args)).into()
}

impl Place {
    /// commit が1つある git リポジトリの Project と、依頼を受けた親。
    fn with_repository() -> (Place, Claim) {
        let mut p = Place::new();
        git(&p.root, &["init", "-q", "-b", "main"]);
        git(&p.root, &["config", "core.hooksPath", "/dev/null"]); // 利用者の設定にある hook を動かさない
        fs::write(p.root.join(".gitignore"), "ignored/\nnode_modules/\n").unwrap();
        fs::write(p.root.join("kept.txt"), "one\n").unwrap();
        fs::write(p.root.join("package.json"), "{}\n").unwrap();
        git(&p.root, &["add", "."]);
        git(&p.root, &["commit", "-q", "-m", "first"]);
        let me = p.parent.clone();
        p.ask(&me, "仕事");
        let claim = p.begin(&me);
        p.workers.patience.stopped = 0;
        (p, claim)
    }

    fn add(&mut self, claim: &Claim, name: &str) -> PathBuf {
        let request = self.store.requests(&claim.agent.id).unwrap().into_iter().find(|r| !r.state.finished()).map(|r| r.id);
        self.add_for(claim, request.as_deref(), name).unwrap()
    }

    /// 担当を予約する前に、worktree だけを用意する。
    fn add_for(&mut self, claim: &Claim, request: Option<&str>, name: &str) -> Result<PathBuf> {
        let project = Config::load(&self.workers.paths).projects.remove(0);
        let root = self.root.clone();
        self.workers.add_tree(&mut self.store, &claim.agent.id, &project, &root, request, name).map(|(_, t)| t.path.into())
    }

    fn stop_parent(&mut self) {
        self.store.stop(&Principal::Human, &self.parent.clone()).unwrap();
    }

    fn resume_parent(&mut self) {
        self.store.resume(&Principal::Human, &self.parent.clone()).unwrap();
    }

    /// 間を空けずに、もう一度見回る。返すのは、残した理由。
    fn tidy(&mut self) -> String {
        self.db.execute("UPDATE worktrees SET retry_at=0", []).unwrap();
        self.workers.tidy(&mut self.store).err().map(|e| e.message).unwrap_or_default()
    }

    fn tree(&self, top: &Path) -> Tree {
        self.store.tree_at(&top.to_string_lossy()).unwrap().unwrap()
    }

    fn parked(&self, t: &Tree) -> PathBuf {
        self.workers.paths.state.join("worktrees").join(&t.id).join("tree")
    }

    /// 作る予約まで済んで、落ちた。
    fn reserved(&mut self, name: &str) -> Tree {
        let request = self.store.requests(&self.parent).unwrap().remove(0).id;
        let (path, branch, head) = (self.root.join(".claude/worktrees").join(name), format!("refs/heads/{name}"), git(&self.root, &["rev-parse", "HEAD"]));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let (path, main) = (path.to_string_lossy(), self.root.to_string_lossy());
        let new = NewTree { agent: &self.parent, request: Some(&request), path: &path, main: &main, branch: &branch, head: &head };
        self.store.reserve_tree(&new).unwrap()
    }
}

/// 親のツールでも、途切れた後に同じ依頼でもう一度頼めば、同じ worktree が返る。
#[test]
fn the_tool_returns_the_worktree_it_was_making() {
    let (mut p, claim) = Place::with_repository();
    let t = p.reserved("fix");
    let call = p.plan(&claim, "worktree_add", json!({"name": "fix"}));
    assert!(p.store.begin_call(&claim, &call, "", "").unwrap());
    assert!(p.workers.settle(&mut p.store, &call).unwrap().unwrap_err().contains("Call worktree_add again"));
    for name in ["fix", "other"] {
        let again = Call { input: json!({"name": name}), ..call.clone() };
        assert_eq!(p.workers.call(&mut p.store, &claim, &again).unwrap(), json!({"path": t.path, "branch": "fix", "main": p.root}));
    }
}

/// 変更・未追跡・index・ignored を残したまま、利用者に何も求めずに片付き、親が再開すると同じ姿に戻る。
#[test]
fn changes_survive_the_end_of_the_parent() {
    let (mut p, claim) = Place::with_repository();
    let top = p.root.join(".claude/worktrees/直す");
    let mut input = json!({"prompt": "work", "provider": "claude", "mode": "edit"});
    assert!(p.employ(&claim, input.clone()).unwrap_err().message.contains("--worktree NAME")); // 本体は断る

    // 担当を頼むと、worktree も用意される。送り直しでは、担当も worktree も増えない
    input["worktree"] = json!("直す");
    let order = p.order_of(&claim.agent.id, &input);
    let (d, new) = p.reserve_as(&agent(&claim.agent.id), &order).unwrap();
    assert_eq!((new, d.checkout.as_str(), d.worker.cwd.as_str()), (true, &*top.to_string_lossy(), &*top.to_string_lossy()));
    let (again, new) = p.reserve_as(&agent(&claim.agent.id), &order).unwrap();
    assert_eq!((again.id.as_str(), new), (d.id.as_str(), false));
    // 1つの依頼に1つ。別の名前でも同じものを使うので、前の担当が終わるまで次は動かない
    input["worktree"] = json!("other");
    assert_eq!(code(p.employ(&claim, input.clone())), "conflict");
    input["mode"] = json!("read-only");
    assert_eq!(code(p.employ(&claim, input)), "conflict");
    let list = git(&p.root, &["worktree", "list", "--porcelain"]);
    assert!(list.matches("worktree ").count() == 2 && list.contains("branch refs/heads/直す"), "{list}");
    fs::write(top.join("kept.txt"), "one\ntwo\n").unwrap();
    git(&top, &["add", "kept.txt"]);
    fs::write(top.join("kept.txt"), "one\ntwo\nthree\n").unwrap();
    fs::write(top.join("new.txt"), "new\n").unwrap();
    fs::create_dir(top.join("ignored")).unwrap();
    fs::write(top.join("ignored/data"), "x\n").unwrap();
    p.end(&d);
    let before = look(&top);
    assert!(before[2].contains("MM kept.txt") && before[2].contains("?? new.txt") && before[2].contains("!! ignored/data"), "{before:?}");

    assert!(p.tidy().is_empty() && top.exists()); // 親が止まるまでは残す
    p.stop_parent();
    p.workers.patience.stopped = 60;
    assert!(p.tidy().is_empty() && top.exists()); // 止めたばかり
    p.workers.patience.stopped = 0;
    assert_eq!(p.tidy(), "");
    let t = p.tree(&top);
    assert!(t.state == TreeState::Saved && !top.exists() && p.parked(&t).join("new.txt").exists());
    // ブランチは残り、ほかで出せる
    assert!(!git(&p.root, &["worktree", "list", "--porcelain"]).contains("branch refs/heads/直す"));
    assert_eq!(git(&p.root, &["rev-parse", "直す"]), before[1]);

    p.resume_parent();
    assert_eq!(p.tidy(), "");
    assert_eq!(look(&top), before);
    assert!(!p.parked(&t).exists() && git(&p.root, &["for-each-ref", "refs/meme-flow"]).is_empty());
}

/// 片付けた worktree を作業場所にする製品の親を再開すると、製品を始める前に元の場所へ戻り、始めるまで片付かない。
#[test]
fn a_parent_reopens_in_the_worktree_that_was_put_away() {
    let (mut p, claim) = Place::with_repository();
    let top = p.add(&claim, "fix");
    fs::write(top.join("kept.txt"), "two\n").unwrap();
    fs::write(top.join("new.txt"), "new\n").unwrap();
    let before = look(&top);
    let project = Config::load(&p.workers.paths).projects.remove(0);
    let start = Start { agent: "a".into(), run: new_id(), cwd: top.clone(), provider: Provider::Codex, conversation: None, resume: false, model: String::new(), prompt: None };
    p.store.reserve_external(&Principal::Human, &Reserve { project: &project, start: &start, before: None, last: false }).unwrap();
    let nowhere = p.root.join("no-tmux").to_string_lossy().into_owned();
    p.store.launched("a", &start.run, &Pane { socket: nowhere, pane: "%1".into() }, None, "").unwrap();
    external::stop(&mut p.store, &Principal::Human, "a").unwrap();
    p.stop_parent();
    assert_eq!(p.tidy(), "");
    assert!(!top.exists() && p.parked(&p.tree(&top)).join("new.txt").exists());

    // 起動の手前で断り、製品は動かさない
    let ask = Open { project: &project, provider: Provider::Codex, which: Which::Agent("a"), model: None, cwd: None };
    let (paths, workers) = (p.workers.paths.clone(), p.workers.clone());
    let opened = external::open(&paths, &mut p.store, &Principal::Human, &ask, &|start| {
        workers.tidy(&mut Store::open(&paths)?)?;
        assert_eq!((&start.cwd, look(&top)), (&top, before.clone()));
        Err(Error::new("reached", "launch"))
    });
    assert_eq!(code(opened), "reached");
}

/// git には commit だけに見えても、中身ごと残す。reflog にしか無い commit、フィルターや設定で見えない変更、書けないフォルダも戻る。
#[test]
fn what_git_does_not_show_survives() {
    let (mut p, claim) = Place::with_repository();
    let top = p.add(&claim, "fix");
    git(&p.root, &["config", "core.fileMode", "false"]);
    git(&p.root, &["config", "filter.hide.clean", "sed s/stain/fixed/"]);
    fs::write(top.join(".gitattributes"), "kept.txt filter=hide\n").unwrap();
    fs::write(top.join("kept.txt"), "fixed\n").unwrap();
    git(&top, &["add", "."]);
    git(&top, &["commit", "-q", "-m", "fix"]);
    // ブランチを外して作った commit。元のブランチに戻ると、reflog にしか無い
    git(&top, &["checkout", "-q", "--detach"]);
    git(&top, &["commit", "-q", "--allow-empty", "-m", "aside"]);
    let aside = git(&top, &["rev-parse", "HEAD"]);
    git(&top, &["checkout", "-q", "fix"]);
    fs::write(top.join("kept.txt"), "stain\n").unwrap();
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    let permit = |path: &Path, mode: u32| fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    permit(&top.join("package.json"), 0o755);
    let closed = top.join("node_modules/some");
    fs::create_dir_all(&closed).unwrap();
    fs::write(closed.join("index.js"), "x").unwrap();
    permit(&closed, 0o555);
    permit(&top, 0o555);
    let before = look(&top);
    assert_eq!(before[2], "!! node_modules/some/index.js");
    p.stop_parent();
    assert_eq!(p.tidy(), "");
    let t = p.tree(&top);
    assert!(t.state == TreeState::Saved && !top.exists() && mode(&p.parked(&t)) == 0o555);
    assert_eq!(git(&p.root, &["rev-parse", &format!("refs/meme-flow/saved/{}", t.id)]), before[1]);

    // 人がブランチを消していても、commit から戻る
    git(&p.root, &["branch", "-q", "-D", "fix"]);
    let order = Order { mode: "edit".into(), cwd: top.to_string_lossy().into(), ..p.order("more") };
    let (d, _) = p.reserve_as(&human(), &order).unwrap();
    assert_eq!(look(&top), before);
    assert_eq!((mode(&top), mode(&closed), mode(&top.join("package.json"))), (0o555, 0o555, 0o755));
    assert_eq!(fs::read_to_string(top.join("kept.txt")).unwrap(), "stain\n");
    assert!(git(&top, &["reflog", "--format=%H"]).contains(&aside));
    permit(&top, 0o755); // 一時フォルダを消せるように
    permit(&closed, 0o755);
    assert_eq!(p.tidy(), "");
    assert!(top.exists()); // 担当が動いている
    p.end(&d);
    p.db.execute_batch("DELETE FROM dispatch_launches; DELETE FROM dispatches;").unwrap();
    // 片付けている間にブランチが動いたら、ブランチには触らず、片付けたときの commit のまま戻す
    assert_eq!(p.tidy(), "");
    let ahead = git(&p.root, &["commit-tree", "-p", &before[1], "-m", "ahead", "main^{tree}"]);
    git(&p.root, &["branch", "-q", "-f", "fix", &ahead]);
    p.resume_parent();
    let me = p.parent.clone();
    p.ask(&me, "続き");
    let claim = p.begin(&me);
    let back = p.add_for(&claim, t.request_id.as_deref(), "fix").unwrap();
    assert_eq!((&back, git(&top, &["rev-parse", "--abbrev-ref", "HEAD"]).as_str()), (&top, "HEAD"));
    assert_eq!((git(&top, &["rev-parse", "HEAD"]), git(&p.root, &["rev-parse", "fix"])), (before[1].clone(), ahead));
    assert_eq!(fs::read_to_string(top.join("kept.txt")).unwrap(), "stain\n");
}

/// 使っているもの、残すと決めてあるもの、meme-flow が作っていないものには触らない。
#[test]
fn what_is_in_use_or_not_ours_stays() {
    let (mut p, claim) = Place::with_repository();
    let top = p.add(&claim, "使用中");
    let theirs = p.root.join(".claude/worktrees/theirs");
    git(&p.root, &["worktree", "add", "-q", "-b", "theirs", &theirs.to_string_lossy()]);
    p.stop_parent();
    let before = look(&top);

    // 本物の lsof で、中を作業フォルダにしたプロセスを見つける
    p.workers.opened = super::super::worktree::opened;
    let mut user = Command::new("sleep").arg("60").current_dir(&top).spawn().unwrap();
    let why = p.tidy();
    user.kill().unwrap();
    user.wait().unwrap();
    assert!(why.contains(&format!("Processes are using it: {} sleep", user.id())), "{why}");
    // 移した後に見つかったら、元の姿に戻す
    p.workers.opened = |top| Ok(if top.ends_with("tree") { vec!["1 x".into()] } else { vec![] });
    assert!(p.tidy().contains("Processes are using it"));
    assert_eq!((look(&top), p.tree(&top).state), (before.clone(), TreeState::Ready));
    p.workers.opened = |_| Ok(vec![]);

    git(&p.root, &["worktree", "lock", "--reason", "mine", &top.to_string_lossy()]);
    assert!(p.tidy().contains("git worktree lock mine"));
    git(&p.root, &["worktree", "unlock", &top.to_string_lossy()]);

    let inner = top.join("ignored/inner");
    fs::create_dir_all(&inner).unwrap();
    git(&inner, &["init", "-q"]);
    assert!(p.tidy().contains("Another repository"));
    fs::remove_dir_all(top.join("ignored")).unwrap();

    let config = p.workers.paths.config_file();
    let kept = fs::read_to_string(&config).unwrap();
    let projects = json!({"projects": [{"name": "demo", "root": p.root}, {"name": "inside", "root": top}]});
    fs::write(&config, projects.to_string()).unwrap();
    assert!(p.tidy().contains("folder of project \"inside\""));
    fs::write(&config, kept).unwrap();

    // meme-flow の外の会話が使ったら、終わったかどうか分からない
    let order = Order { cwd: top.to_string_lossy().into(), ..p.order("outside") };
    let (d, _) = p.reserve_as(&program(Some("abcdef12")), &order).unwrap();
    p.end(&d);
    assert!(p.tidy().is_empty() && top.exists());
    p.db.execute_batch("DELETE FROM dispatch_launches; DELETE FROM dispatches;").unwrap();

    // 交代先が動いていれば、まだ使う
    let next = p.another_parent().owner.unwrap().id().to_string();
    let me = p.parent.clone();
    p.resume_parent();
    p.store.transfer(&Principal::Human, &me, &next).unwrap();
    assert_eq!(p.store.agent(&me).unwrap().state, AgentState::Stopped);
    assert!(p.tidy().is_empty() && top.exists());
    // 交代先には、引き継いだ worktree が伝わり、同じ依頼では同じものを使う
    let tree = &taken_over(&p, &next)["worktrees"][0];
    let request = p.store.requests(&next).unwrap().remove(0).id;
    assert_eq!(tree, &json!({"path": top, "branch": "使用中", "main": p.root, "for_request": request}));
    let claim = p.begin(&next);
    assert_eq!(json!(p.add(&claim, "other")), tree["path"]);
    // 製品の画面で直接頼まれた仕事には、依頼が無い。同じ名前なら同じもの、別の名前なら別のものになる
    let alone = p.add_for(&claim, None, "alone").unwrap();
    assert_eq!(p.add_for(&claim, None, "alone").unwrap(), alone);
    assert_ne!(p.add_for(&claim, None, "alone2").unwrap(), alone);
    p.store.stop(&Principal::Human, &next).unwrap();

    // 同じ場所に人が作り直したものは、もう meme-flow のものではない
    git(&p.root, &["worktree", "remove", &top.to_string_lossy()]);
    git(&p.root, &["worktree", "add", "-q", &top.to_string_lossy(), "使用中"]);
    assert_eq!(p.tidy(), "");
    assert!(p.store.tree_at(&top.to_string_lossy()).unwrap().is_none());
    assert_eq!(look(&top), before);
    assert!(theirs.exists());
}

/// 作る途中のどこで落ちても、worktree とブランチは1つ。作れていないものを、作れたとは言わない。
#[test]
fn crash_while_making_leaves_one_worktree() {
    for stage in ["reserved", "branch", "half", "marked", "made"] {
        let (mut p, claim) = Place::with_repository();
        let t = p.reserved("fix");
        match stage {
            "branch" => drop(git(&p.root, &["branch", "fix"])),
            "half" | "marked" => {
                let why = format!("meme-flow is making this ({})", t.id);
                git(&p.root, &["worktree", "add", "-q", "--lock", "--reason", &why, "-b", "fix", &t.path]);
                if stage == "marked" {
                    fs::write(p.root.join(".git/worktrees/fix/meme-flow"), &t.id).unwrap(); // ロックを外す前に落ちた
                }
            }
            "made" => p.workers.tidy(&mut p.store).unwrap(), // 結果を残す前に落ちた
            _ => {}
        }
        // もう一度頼むと、続きから作る
        assert_eq!(p.add(&claim, "fix"), Path::new(&t.path), "{stage}");
        let list = git(&p.root, &["worktree", "list", "--porcelain"]);
        assert!(list.matches("worktree ").count() == 2 && !list.contains("locked"), "{stage}: {list}");
        assert_eq!((look(Path::new(&t.path))[0].as_str(), p.tree(Path::new(&t.path)).state), ("refs/heads/fix", TreeState::Ready), "{stage}");
    }

    let (mut p, claim) = Place::with_repository();
    // 予約した後に、人が同じ名前のブランチを作っていた
    let t = p.reserved("fix");
    let other = git(&p.root, &["commit-tree", "-m", "theirs", "HEAD^{tree}"]);
    git(&p.root, &["branch", "fix", &other]);
    let request = t.request_id.clone();
    assert_eq!(code(p.add_for(&claim, request.as_deref(), "fix")), "conflict");
    assert_eq!(git(&p.root, &["rev-parse", "fix"]), other);
    assert!(!Path::new(&t.path).exists() && p.store.tree(&t.id).is_err());
}

/// 片付ける途中のどこで落ちても、次の見回りが元の姿に戻してから、やり直す。
#[test]
fn crash_while_putting_away_loses_nothing() {
    for stage in ["marked", "renamed", "moved", "detached"] {
        let (mut p, claim) = Place::with_repository();
        let top = p.add(&claim, "fix");
        fs::write(top.join("kept.txt"), "two\n").unwrap();
        git(&top, &["add", "."]);
        fs::write(top.join("new.txt"), "new\n").unwrap();
        let before = look(&top);
        p.stop_parent();
        let t = p.tree(&top);
        assert!(p.store.save_tree(&t, 0).unwrap());
        let parked = p.parked(&t);
        fs::create_dir_all(parked.parent().unwrap()).unwrap();
        match stage {
            "marked" => {}
            "renamed" => fs::rename(&top, &parked).unwrap(), // git が記録を直す前に落ちた
            _ => drop(git(&p.root, &["worktree", "move", &t.path, &parked.to_string_lossy()])),
        }
        if stage == "detached" {
            git(&parked, &["update-ref", "--no-deref", "HEAD", &before[1]]);
        }
        p.resume_parent();
        assert_eq!(p.tidy(), "", "{stage}");
        assert_eq!((look(&top), p.tree(&top).state), (before.clone(), TreeState::Ready), "{stage}");
        p.stop_parent();
        assert_eq!(p.tidy(), "", "{stage}");
        assert!(!top.exists() && parked.join("new.txt").exists(), "{stage}");
        // 戻す場所に別のものがあれば、上書きせず、残したものもそのまま
        fs::create_dir(&top).unwrap();
        p.resume_parent();
        assert!(p.tidy().contains("Another folder"), "{stage}");
        assert!(parked.join("new.txt").exists());
        fs::remove_dir(&top).unwrap();
        assert_eq!(p.tidy(), "");
        assert_eq!(look(&top), before, "{stage}");
    }
}
