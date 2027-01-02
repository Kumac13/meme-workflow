mod common;

use std::fs;
use std::io::Read;
use std::process::Stdio;
use std::time::{Duration, Instant};

use common::{Home, files, mode, ran};

fn sh(home: &Home, script: &str) -> common::Ran {
    home.run(&["run", "--", "sh", "-c", script])
}

#[test]
fn short_output_is_printed_whole_and_leaves_no_file() {
    let home = Home::new();
    let ran = sh(&home, "echo out; echo err >&2; echo out2; exit 3");
    assert_eq!((ran.code, ran.out.as_str()), (3, "out\nerr\nout2\n"));
    assert!(files(&home.path("state/outputs")).is_empty());

    // ちょうど 2,000 文字(6,000 バイト)は全文、1文字でも超えたら退避
    let exact = sh(&home, "printf 'あ%.0s' $(seq 2000)");
    assert_eq!(exact.out.trim_end().chars().count(), 2000);
    let over = sh(&home, "printf 'あ%.0s' $(seq 2001)");
    assert!(over.out.starts_with("exit 0 | 0s | 1 lines, 6003 bytes | sh -c"), "{}", over.out);
}

#[test]
fn no_output_still_says_something() {
    let ran = sh(&Home::new(), "exit 0");
    assert_eq!((ran.code, ran.out.as_str()), (0, "exit 0 | 0s | no output | sh -c exit 0\n"));
}

#[test]
fn long_failures_show_error_lines_and_the_tail() {
    let home = Home::new();
    let ran = sh(&home, "for i in $(seq 1000); do case $i in *99) echo \"ERROR at $i\";; *) echo \"line $i\";; esac; done; exit 1");
    assert_eq!(ran.code, 1);
    assert!(ran.out.contains("--- error lines (8 of 10)\n99: ERROR at 99\n199: ERROR at 199\n"), "{}", ran.out);
    assert!(ran.out.contains("--- last 15 lines\nline 986\n"));
    let saved = files(&home.path("state/outputs"));
    assert!(ran.out.contains(&format!("full output: {}\n", saved[0].display())));
    assert_eq!(fs::read_to_string(&saved[0]).unwrap().lines().count(), 1000);
    assert_eq!((mode(&saved[0]), mode(&home.path("state/outputs")), mode(&home.path("state"))), (0o600, 0o700, 0o700));
}

#[test]
fn long_successes_show_only_five_lines() {
    let ran = sh(&Home::new(), "for i in $(seq 1000); do echo \"error $i\"; done");
    assert_eq!(ran.code, 0);
    assert!(!ran.out.contains("error lines"));
    assert!(ran.out.contains("--- last 5 lines\nerror 996\n"));
}

#[test]
fn broken_text_and_huge_lines_stay_small() {
    let home = Home::new();
    let bytes = sh(&home, "printf 'a\\377b\\n'");
    assert_eq!(bytes.out, "a\u{fffd}b\n");
    let huge = sh(&home, "head -c 5000000 /dev/zero | tr '\\0' x; exit 1");
    assert!(huge.out.contains("1 lines, 5000000 bytes"));
    assert!(huge.out.len() < 1000, "{}", huge.out.len());
}

#[test]
fn a_signal_becomes_128_plus_its_number() {
    assert_eq!(sh(&Home::new(), "kill -9 $$").code, 137);
}

#[test]
fn a_missing_command_is_an_error() {
    let home = Home::new();
    let ran = home.run(&["run", "--", "no-such-command"]);
    assert_eq!(ran.code, 1);
    assert!(ran.err.starts_with("Cannot run no-such-command:"));
    assert!(files(&home.path("state/outputs")).is_empty());
    assert_eq!(home.run(&["run"]).code, 2);
}

#[test]
fn named_commands_run_in_the_current_folder_with_quoted_arguments() {
    let home = Home::new();
    let inner = home.folder("app/inner");
    home.config(&format!("[projects.app]\nroot = \"{}\"\n[projects.app.run]\nshow = \"pwd; printf '%s|'\"\n", home.path("app").display()));
    let ran = home.run_in(&inner, &["run", "show", "--", "a b", "it's", "$HOME"]);
    assert_eq!(ran.out, format!("{}\na b|it's|$HOME|\n", inner.display()));

    let unknown = home.run_in(&inner, &["run", "nope"]);
    assert_eq!(unknown.code, 2);
    assert!(unknown.err.contains("Available: show"));
    assert!(home.run(&["run", "show"]).err.contains("No project contains"));
    assert_eq!(home.run(&["run", "--project", "app", "show"]).code, 0);
}

#[test]
fn the_deepest_project_wins() {
    let home = Home::new();
    let deep = home.folder("app/deep");
    let app = home.path("app");
    home.config(&format!(
        "[projects.a]\nroot = \"{0}/deep\"\nrun = {{ who = \"echo deep\" }}\n[projects.z]\nroot = \"{0}\"\nrun = {{ who = \"echo app\" }}\n",
        app.display()
    ));
    assert_eq!(home.run_in(&deep, &["run", "who"]).out, "deep\n");
    assert_eq!(home.run_in(&app, &["run", "who"]).out, "app\n");
}

#[test]
fn a_worktree_uses_the_project_but_its_own_files() {
    let home = Home::new();
    let root = home.repository("app");
    let tree = home.worktree(&root, "tree");
    fs::write(tree.join("a.txt"), "changed\n").unwrap();
    home.config(&format!("[projects.app]\nroot = \"{}\"\nrun = {{ show = \"cat a.txt\" }}\n", root.display()));
    assert_eq!(home.run_in(&tree, &["run", "show"]).out, "changed\n");
    assert_eq!(home.run_in(&root, &["run", "show"]).out, "main\n");
}

#[test]
fn output_inside_a_session_goes_to_that_session() {
    let home = Home::new();
    let args = ["run", "--", "seq", "1000"];
    let inside = ran(home.command(home.dir.path(), &args).env("MEME_FLOW_SESSION", "s-1").output().unwrap());
    assert_eq!(inside.code, 0);
    assert_eq!(files(&home.path("state/sessions/s-1/outputs")).len(), 1);
    let outside = ran(home.command(home.dir.path(), &args).env("MEME_FLOW_SESSION", "../x").output().unwrap());
    assert_eq!(outside.code, 2);
}

fn stop_with(signal: i32, code: i32) {
    let home = Home::new();
    // 孫は止める合図を無視するので、強制終了まで待つことになる
    let script = "sh -c 'trap \"\" INT TERM; echo $$; exec sleep 60' & echo started; wait";
    let mut child = home.command(home.dir.path(), &["run", "--", "sh", "-c", script]).stdout(Stdio::piped()).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(500));
    let started = Instant::now();
    unsafe { libc::kill(child.id() as i32, signal) };
    let mut out = String::new();
    child.stdout.take().unwrap().read_to_string(&mut out).unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(code));
    assert!(started.elapsed() < Duration::from_secs(8));
    assert!(out.contains("started"));
    let grandchild = out.lines().find(|l| l.parse::<i32>().is_ok()).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let ps = std::process::Command::new("ps").args(["-o", "stat=", "-p", grandchild]).output().unwrap();
    let state = String::from_utf8(ps.stdout).unwrap();
    assert!(state.trim().is_empty() || state.trim().starts_with('Z'), "still alive: {state}");
}

#[test]
fn sigterm_ends_the_whole_group_and_returns_what_was_printed() {
    stop_with(libc::SIGTERM, 143);
}

#[test]
fn sigint_ends_the_whole_group_and_returns_what_was_printed() {
    stop_with(libc::SIGINT, 130);
}

#[test]
fn json_has_the_same_facts() {
    let home = Home::new();
    let short: serde_json::Value = serde_json::from_str(&home.run(&["run", "--json", "--", "echo", "hi"]).out).unwrap();
    assert_eq!((&short["output"], &short["exit_code"]), (&"hi\n".into(), &0.into()));
    let long = home.run(&["run", "--json", "--", "sh", "-c", "seq 1000; echo failed; exit 4"]);
    let long: serde_json::Value = serde_json::from_str(&long.out).unwrap();
    assert_eq!((&long["exit_code"], &long["errors"][0]["line"]), (&4.into(), &1001.into()));
}
