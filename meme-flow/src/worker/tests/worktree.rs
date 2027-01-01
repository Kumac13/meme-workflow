//! 編集する担当のための worktree。使う git リポジトリは、試験ごとの一時フォルダの中だけで、終わったら消える。

use std::os::unix::fs::PermissionsExt;
use std::process::Command;

use super::*;
use crate::model::{Failure, Input, Model, OnSignal, Output, Stop};
use crate::runtime;
use crate::store::worktree::{NewTree, Tree};

/// 途切れた worktree_add の結果を読んだ後、もう一度頼んで終わる、決まった応答。
struct Scripted;

impl Model for Scripted {
    fn infer(&mut self, input: &Input, _: &mut OnSignal) -> std::result::Result<Output, Failure> {
        let seen = |made: &str| input.messages.iter().flat_map(|m| &m.blocks).any(|b| matches!(b, Block::ToolResult { text, .. } if text.contains(made)));
        let (blocks, stop) = match (seen(r#""created":true"#), seen(r#""created":false"#)) {
            (true, false) => (vec![Block::ToolCall { id: new_id(), name: "worktree_add".into(), input: json!({"name": "again"}) }], Stop::Tools),
            (true, true) => (vec![Block::Text { text: "終わり".into() }], Stop::End),
            _ => (vec![Block::Text { text: "結果が無い".into() }], Stop::End),
        };
        Ok(Output { blocks, stop, input_tokens: 1, output_tokens: 1 })
    }
}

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
        PathBuf::from(self.tool(claim, "worktree_add", json!({"name": name})).unwrap()["path"].as_str().unwrap())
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
    fn reserved(&mut self, claim: &Claim, name: &str) -> (Call, Tree) {
        let call = self.plan(claim, "worktree_add", json!({"name": name}));
        assert!(self.store.begin_call(claim, &call, "", "").unwrap());
        let request = self.store.request_for_worker(&self.parent, None, None).unwrap().unwrap();
        let (path, branch, head) = (self.root.join(".claude/worktrees").join(name), format!("refs/heads/{name}"), git(&self.root, &["rev-parse", "HEAD"]));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let (path, main) = (path.to_string_lossy(), self.root.to_string_lossy());
        let new = NewTree { agent: &self.parent, request: &request, call: call.seq, path: &path, main: &main, branch: &branch, head: &head };
        let t = self.store.reserve_tree(&new).unwrap();
        (call, t)
    }
}

/// 変更・未追跡・index・ignored を残したまま、利用者に何も求めずに片付き、親が再開すると同じ姿に戻る。
#[test]
fn changes_survive_the_end_of_the_parent() {
    let (mut p, claim) = Place::with_repository();
    let made = p.tool(&claim, "worktree_add", json!({"name": "直す"})).unwrap();
    let top = p.root.join(".claude/worktrees/直す");
    assert_eq!(made, json!({"path": top, "branch": "直す", "main": p.root, "created": true}));
    // 1つの依頼に1つ。別の名前でも、同じものを返す
    let again = p.tool(&claim, "worktree_add", json!({"name": "other"})).unwrap();
    assert_eq!((again["path"].clone(), again["created"].as_bool()), (json!(top), Some(false)));

    let edit = |cwd: &str| json!({"prompt": "work", "provider": "claude", "mode": "edit", "cwd": cwd});
    assert!(p.employ(&claim, "worker_start", edit("")).unwrap_err().message.contains("worktree add")); // 本体は断る
    let d = p.employ(&claim, "worker_start", edit(&top.to_string_lossy())).unwrap();
    assert_eq!(d.checkout, top.to_string_lossy());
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
    p.db.execute("DELETE FROM dispatches", []).unwrap();
    // 片付けている間にブランチが動いたら、ブランチには触らず、片付けたときの commit のまま戻す
    assert_eq!(p.tidy(), "");
    let ahead = git(&p.root, &["commit-tree", "-p", &before[1], "-m", "ahead", "main^{tree}"]);
    git(&p.root, &["branch", "-q", "-f", "fix", &ahead]);
    p.resume_parent();
    let me = p.parent.clone();
    p.ask(&me, "続き");
    let claim = p.begin(&me);
    let back = p.tool(&claim, "worktree_add", json!({"name": "fix", "request_id": t.request_id})).unwrap();
    assert_eq!((&back["path"], &back["branch"]), (&json!(top), &json!("")));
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
    p.db.execute("DELETE FROM dispatches", []).unwrap();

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
    let again = p.tool(&claim, "worktree_add", json!({"name": "other"})).unwrap();
    assert_eq!((&again["path"], &again["created"]), (&tree["path"], &json!(false)));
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
        let (call, t) = p.reserved(&claim, "fix");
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
        let told = p.workers.settle(&mut p.store, &call).unwrap().unwrap();
        assert!(told.contains("\"path\""), "{stage}: {told}");
        if stage == "half" {
            // 親は、途切れたツールの結果を読んで続ける。もう一度頼んでも同じもの
            assert_eq!(p.store.start_manager("m1", 1).unwrap().len(), 1);
            p.store.end_call(&call, Ok(&told)).unwrap();
            let claim = p.store.claim("m1").unwrap().unwrap();
            let connect = |_: &_| Ok(Box::new(Scripted) as Box<dyn Model>);
            let end = runtime::run(&mut p.store, &Config::load(&p.workers.paths), &connect, &p.workers, &claim, &false.into()).unwrap();
            assert_eq!(end, runtime::End::Idle);
            assert_eq!(p.store.events(&p.parent, 0).unwrap().last().unwrap().body, "終わり");
        }
        let list = git(&p.root, &["worktree", "list", "--porcelain"]);
        assert!(list.matches("worktree ").count() == 2 && !list.contains("locked"), "{stage}: {list}");
        assert_eq!((look(Path::new(&t.path))[0].as_str(), p.tree(Path::new(&t.path)).state), ("refs/heads/fix", TreeState::Ready), "{stage}");
    }

    let (mut p, claim) = Place::with_repository();
    let call = p.plan(&claim, "worktree_add", json!({"name": "fix"}));
    assert!(p.workers.settle(&mut p.store, &call).unwrap().unwrap_err().contains("Not made"));
    p.store.end_call(&call, Err("")).unwrap();
    p.store.save_results(&claim).unwrap();
    // 予約した後に、人が同じ名前のブランチを作っていた
    let (call, t) = p.reserved(&claim, "fix");
    let other = git(&p.root, &["commit-tree", "-m", "theirs", "HEAD^{tree}"]);
    git(&p.root, &["branch", "fix", &other]);
    assert!(p.workers.settle(&mut p.store, &call).unwrap().unwrap_err().contains("Not made"));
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
