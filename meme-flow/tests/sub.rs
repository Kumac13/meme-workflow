mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::{Home, Ran, mode, ran};
use serde_json::Value;

/// 製品の代わり。渡されたものを作業場所の外に残し、FAKE の値に合わせて動く。
const PRODUCT: &str = r#"#!/bin/sh
cat > "$HOME/got.stdin"
printf '%s\n' "$@" > "$HOME/got.args"
env > "$HOME/got.env"
say() { echo '{"type":"assistant","message":{"id":"m1","content":[{"type":"text","text":"途中の発言"}],"usage":{"input_tokens":2,"cache_creation_input_tokens":'${PEAK:-100}',"cache_read_input_tokens":0,"output_tokens":5}}}'; }
echo 'not json'
say; say
case "$FAKE" in
  fail) echo '{"type":"result","is_error":true,"subtype":"success","result":"API Error","usage":{"input_tokens":1}}'; exit 1;;
  crash) echo 'something broke' >&2; kill -9 $$;;
  silent) exit 0;;
  slow) sleep 2;;
  hang) (trap "" TERM; echo $$ > "$HOME/got.pid"; exec sleep 60) & sh -c 'echo $PPID' > "$HOME/got.parent"; wait;;
  edit) echo changed > b.txt;;
  leave) sleep 30 & ;;
esac
echo '{"type":"result","is_error":false,"result":"結論: できた","usage":{"input_tokens":4,"cache_creation_input_tokens":8138,"cache_read_input_tokens":7744,"output_tokens":308}}'
echo '{"type":"system","subtype":"later"}'
"#;

const REQUEST: &str = "# 目的\n原因を調べる\n# 完了条件\n分かったら終わり\n";

struct Lab {
    home: Home,
}

impl Lab {
    fn new() -> Lab {
        let home = Home::new();
        home.tool("claude", PRODUCT);
        fs::write(home.path("request.md"), REQUEST).unwrap();
        Lab { home }
    }

    fn start_in(&self, cwd: &Path, fake: &str, more: &[&str]) -> Ran {
        let request = self.home.path("request.md");
        let mut args = vec!["sub", "start", "--title", "原因を  調べる", "--file", request.to_str().unwrap()];
        args.extend(more);
        let mut command = self.home.command(cwd, &args);
        ran(command.env("FAKE", fake).env("CLAUDECODE", "1").env("MEME_WORKFLOW_TOKEN", "x").output().unwrap())
    }

    /// 起動して ID を返す。
    fn start(&self, fake: &str) -> String {
        let ran = self.start_in(&self.home.folder("work"), fake, &["--mode", "read", "--task", "2377"]);
        assert_eq!(ran.code, 0, "{}", ran.err);
        ran.out.trim().to_string()
    }

    fn meta(&self, id: &str) -> Value {
        serde_json::from_slice(&fs::read(self.record(id, "meta.json")).unwrap()).unwrap()
    }

    fn record(&self, id: &str, name: &str) -> PathBuf {
        self.home.path("state/sessions").join(id).join(name)
    }

    fn until(&self, what: &str, done: impl Fn() -> bool) {
        let since = Instant::now();
        while !done() {
            assert!(since.elapsed() < Duration::from_secs(10), "{what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn is_running(pid: &str) -> bool {
    let ps = std::process::Command::new("ps").args(["-o", "stat=", "-p", pid.trim()]).output().unwrap();
    let state = String::from_utf8(ps.stdout).unwrap();
    !state.trim().is_empty() && !state.trim().starts_with('Z')
}

#[test]
fn a_sub_reports_and_leaves_its_records() {
    let lab = Lab::new();
    let id = lab.start("");
    let waited = lab.home.run(&["sub", "wait", &id]);
    assert_eq!(waited.code, 0);
    assert!(waited.out.contains("succeeded") && waited.out.contains("#2377  原因を 調べる\n--- report\n結論: できた\n"), "{}", waited.out);

    let meta = lab.meta(&id);
    assert_eq!((&meta["state"], &meta["exit_code"], &meta["peak_context"]), (&"succeeded".into(), &0.into(), &102.into()));
    assert_eq!(meta["usage"], serde_json::json!({"input": 4, "cache_write": 8138, "cache_read": 7744, "output": 308}));
    assert_eq!((&meta["repo"], &meta["branch"], &meta["project"]), (&Value::Null, &Value::Null, &Value::Null));
    assert_eq!(fs::read_to_string(lab.record(&id, "request.md")).unwrap(), REQUEST);
    assert_eq!(fs::read_to_string(lab.record(&id, "report.md")).unwrap(), "結論: できた\n");
    assert_eq!(fs::read_to_string(lab.record(&id, "raw.jsonl")).unwrap().lines().count(), 5);
    for name in ["meta.json", "request.md", "context.md", "raw.jsonl", "stderr.log", "report.md"] {
        assert_eq!(mode(&lab.record(&id, name)), 0o600, "{name}");
    }
    assert_eq!(mode(&lab.record(&id, "")), 0o700);

    let show = lab.home.run(&["sub", "show", &id]);
    assert!(show.out.contains("tokens: input 4, cache write 8138, cache read 7744, output 308 | peak context 102"), "{}", show.out);
    assert_eq!(lab.home.run(&["sub", "show", &id, "--request"]).out, REQUEST);
}

#[test]
fn the_product_gets_the_context_and_a_clean_environment() {
    let lab = Lab::new();
    let id = lab.start("");
    lab.home.run(&["sub", "wait", &id]);
    let stdin = fs::read_to_string(lab.home.path("got.stdin")).unwrap();
    assert_eq!(stdin, fs::read_to_string(lab.record(&id, "context.md")).unwrap());
    let at = |text: &str| stdin.find(text).unwrap_or_else(|| panic!("{text}"));
    assert!(at("# 共通の決まり") < at("あなたは sub") && at("あなたは sub") < at(REQUEST.trim_end()) && at("分かったら終わり") < at(&id));

    let args = fs::read_to_string(lab.home.path("got.args")).unwrap();
    let session = lab.meta(&id)["product_session"].as_str().unwrap().to_string();
    assert!(args.contains(&format!("--model\nopus\n--session-id\n{session}\n--tools\nRead,Glob,Grep,Bash\n")), "{args}");

    let env = fs::read_to_string(lab.home.path("got.env")).unwrap();
    for set in [format!("MEME_FLOW_SESSION={id}"), "MGTD_ACTOR=ai".into(), "MEME_WORKFLOW_DISPATCH=meme-flow".into()] {
        assert!(env.lines().any(|l| l == set), "{set}");
    }
    for unset in ["CLAUDECODE=", "MEME_FLOW_PARENT=", "MEME_WORKFLOW_TOKEN="] {
        assert!(!env.lines().any(|l| l.starts_with(unset)), "{unset}");
    }
}

#[test]
fn failures_keep_what_was_said() {
    let lab = Lab::new();
    let cases = [("fail", 1, "error: API Error"), ("crash", 137, "(exit 137): something broke"), ("silent", 0, "Ended without a result (exit 0)")];
    for (fake, code, error) in cases {
        let id = lab.start(fake);
        let waited = lab.home.run(&["sub", "wait", &id]);
        assert_eq!(waited.code, 0);
        assert!(waited.out.contains("  failed  ") && waited.out.contains(error), "{fake}: {}", waited.out);
        assert_eq!(lab.meta(&id)["exit_code"], code);
        if fake != "fail" {
            assert!(waited.out.contains("途中の発言"));
            assert_eq!(lab.meta(&id)["usage"]["cache_write"], 100);
        }
    }
}

#[test]
fn a_child_that_keeps_the_output_open_does_not_block_the_end() {
    let lab = Lab::new();
    let id = lab.start("leave");
    let since = Instant::now();
    assert!(lab.home.run(&["sub", "wait", &id, "--timeout", "15"]).out.contains("succeeded"));
    assert!(since.elapsed() < Duration::from_secs(10));
}

#[test]
fn waiting_ends_when_the_time_is_up() {
    let lab = Lab::new();
    let (fast, slow) = (lab.start(""), lab.start("slow"));
    let waited = lab.home.run(&["sub", "wait", &fast, &slow, "--timeout", "1"]);
    assert_eq!(waited.code, 0);
    assert!(waited.out.contains("結論: できた") && waited.out.contains("1 still running after 1s"), "{}", waited.out);
    assert!(lab.home.run(&["sub", "list"]).out.contains("running"));
    assert!(!lab.home.run(&["sub", "wait", &fast, &slow]).out.contains("still running"));
    assert_eq!(lab.home.run(&["sub", "wait", "s-none"]).code, 1);
    assert_eq!(lab.home.run(&["sub", "show", "../x"]).code, 2);
}

#[test]
fn stopping_ends_the_product_and_its_children() {
    let lab = Lab::new();
    let id = lab.start("hang");
    lab.until("product started", || lab.home.path("got.parent").exists() && lab.home.path("got.pid").exists());
    let child = fs::read_to_string(lab.home.path("got.pid")).unwrap();
    let stopped = lab.home.run(&["sub", "stop", &id]);
    assert_eq!(stopped.code, 0, "{}", stopped.err);
    assert!(stopped.out.contains("  stopped  "));
    assert_eq!(lab.meta(&id)["state"], "stopped");
    // got.pid は、サブシェルの $$ なので製品自身の番号。子は、端末の一覧から探す
    assert!(!is_running(&child));
    let ps = std::process::Command::new("ps").args(["-ax", "-o", "pgid=,stat=,command="]).output().unwrap();
    let group = lab.meta(&id)["pid"].to_string();
    let ps = String::from_utf8_lossy(&ps.stdout).into_owned();
    assert!(!ps.lines().any(|l| l.trim().starts_with(&format!("{group} ")) && !l.contains(" Z")), "{ps}");
    assert!(lab.home.run(&["sub", "stop", &id]).out.starts_with("Already ended.\n"));
}

#[test]
fn a_killed_supervisor_is_lost_and_can_be_closed() {
    let lab = Lab::new();
    let root = lab.home.repository("app");
    let tree = lab.home.worktree(&root, "tree");
    let id = lab.start_in(&tree, "hang", &["--mode", "edit"]).out.trim().to_string();
    lab.until("product started", || lab.home.path("got.pid").exists());
    let product = fs::read_to_string(lab.home.path("got.pid")).unwrap();
    unsafe { libc::kill(lab.meta(&id)["pid"].as_i64().unwrap() as i32, libc::SIGKILL) };
    lab.until("lost", || lab.home.run(&["sub", "list"]).out.contains("  lost  "));
    assert_eq!(lab.meta(&id)["state"], "running");

    // 製品がまだ動いているので、同じ場所では始めない
    assert!(is_running(&product));
    assert!(lab.start_in(&tree, "", &["--mode", "edit"]).err.contains("already editing"));
    assert_eq!(lab.home.run(&["sub", "stop", &id]).code, 0);
    assert!(!is_running(&product));
    assert_eq!(lab.meta(&id)["state"], "stopped");
    let next = lab.start_in(&tree, "", &["--mode", "edit"]);
    assert_eq!(next.code, 0, "{}", next.err);
    lab.home.run(&["sub", "wait", next.out.trim()]);
}

#[test]
fn closing_the_terminal_does_not_stop_a_sub() {
    let lab = Lab::new();
    let request = lab.home.path("request.md");
    let socket = format!("mflw-test-{}", std::process::id());
    let tmux = |args: &[&str]| std::process::Command::new("tmux").args(["-L", &socket, "-f", "/dev/null"]).args(args).status().unwrap();
    let command = lab.home.command(lab.home.dir.path(), &[]);
    let vars: Vec<String> = command
        .get_envs()
        .filter_map(|(k, v)| Some(format!("{}='{}'", k.to_str()?, v?.to_str()?)))
        .collect();
    let line = format!(
        "env {} FAKE=slow '{}' sub start --title t --mode read --file '{}' > '{}'; sleep 60",
        vars.join(" "),
        env!("CARGO_BIN_EXE_mflw"),
        request.display(),
        lab.home.path("id").display()
    );
    assert!(tmux(&["new-session", "-d", &line]).success());
    lab.until("started", || fs::read_to_string(lab.home.path("id")).is_ok_and(|t| t.ends_with('\n')));
    assert!(tmux(&["kill-server"]).success());
    let id = fs::read_to_string(lab.home.path("id")).unwrap();
    assert!(lab.home.run(&["sub", "wait", id.trim()]).out.contains("succeeded"));
}

#[test]
fn edits_need_a_worktree_and_run_one_at_a_time() {
    let lab = Lab::new();
    let root = lab.home.repository("app");
    let tree = lab.home.worktree(&root, "tree");
    lab.home.config(&format!("[projects.app]\nroot = \"{}\"\n[sub]\nmodel = \"sonnet\"\n", root.display()));
    let refused = lab.start_in(&root, "", &["--mode", "edit"]);
    assert_eq!(refused.code, 2);
    assert!(refused.err.contains("git -C") && refused.err.contains("worktree add"), "{}", refused.err);

    let first = lab.start_in(&tree, "slow", &["--mode", "edit"]);
    assert_eq!(first.code, 0, "{}", first.err);
    let second = lab.start_in(&tree, "", &["--mode", "edit"]);
    assert_eq!(second.code, 1);
    assert!(second.err.contains(&format!("mflw sub wait {}", first.out.trim())));
    let read = lab.start_in(&tree, "", &["--mode", "read"]);
    assert_eq!(read.code, 0);
    lab.home.run(&["sub", "wait", first.out.trim(), read.out.trim()]);

    let third = lab.start_in(&tree, "edit", &["--mode", "edit", "--model", "haiku"]);
    let id = third.out.trim();
    lab.home.run(&["sub", "wait", id]);
    let meta = lab.meta(id);
    assert_eq!((&meta["project"], &meta["branch"], &meta["model"]), (&"app".into(), &"tree".into(), &"haiku".into()));
    assert_eq!(meta["repo"], root.to_str().unwrap());
    assert!(meta["head_before"].is_string() && meta["head_before"] == meta["head_after"]);
    assert!(lab.home.run(&["sub", "show", id]).out.contains("--- uncommitted files now (1)\n?? b.txt\n"));
    assert!(fs::read_to_string(lab.home.path("got.args")).unwrap().contains("Read,Glob,Grep,Bash,Edit,Write\n"));
    assert_eq!(lab.meta(first.out.trim())["model"], "sonnet");

    // git 管理外のフォルダでは、そのまま変更できる
    let plain = lab.start_in(&lab.home.folder("plain"), "", &["--mode", "edit"]);
    assert_eq!(plain.code, 0, "{}", plain.err);
    lab.home.run(&["sub", "wait", plain.out.trim()]);
}

#[test]
fn a_request_without_a_finish_line_is_refused() {
    let lab = Lab::new();
    fs::write(lab.home.path("request.md"), "# 目的\n調べる\n完了条件は無い\n").unwrap();
    let ran = lab.start_in(lab.home.dir.path(), "", &["--mode", "read"]);
    assert_eq!(ran.code, 2);
    assert!(ran.err.contains("# 完了条件"));
    assert!(!lab.home.path("state/sessions").exists());
}

#[test]
fn a_large_context_is_pointed_out() {
    let lab = Lab::new();
    let request = lab.home.path("request.md");
    let args = ["sub", "start", "--title", "t", "--mode", "read", "--file", request.to_str().unwrap()];
    let id = ran(lab.home.command(lab.home.dir.path(), &args).env("PEAK", "150000").env("MEME_FLOW_PARENT", "gtd").output().unwrap()).out;
    let waited = lab.home.run(&["sub", "wait", id.trim()]);
    assert!(waited.out.contains("Split the request into smaller ones."), "{}", waited.out);
    assert_eq!(lab.meta(id.trim())["parent"], "gtd");
    assert!(fs::read_to_string(lab.home.path("got.env")).unwrap().contains("MEME_FLOW_PARENT=gtd\n"));
}

#[test]
fn the_list_is_short_by_default() {
    let lab = Lab::new();
    let id = lab.start("");
    lab.home.run(&["sub", "wait", &id]);
    let mut meta = lab.meta(&id);
    for n in 0..24 {
        let copy = format!("s-20200101-0000{n:02}-aaaa");
        meta["id"] = copy.clone().into();
        meta["started_at"] = format!("2020-01-01T00:00:{n:02}Z").into();
        fs::create_dir(lab.home.path("state/sessions").join(&copy)).unwrap();
        fs::write(lab.record(&copy, "meta.json"), meta.to_string()).unwrap();
    }
    let short = lab.home.run(&["sub", "list"]).out;
    assert_eq!(short.lines().count(), 21);
    assert!(short.starts_with(&id) && short.ends_with("20 of 25 shown. Next: --all\n"), "{short}");
    assert_eq!(lab.home.run(&["sub", "list", "--all"]).out.lines().count(), 25);
}
