mod common;

use std::fs;

use common::{Home, mode};

#[test]
fn adding_keeps_comments_and_order() {
    let home = Home::new();
    let root = home.repository("work/app");
    home.config("# 私の設定\n[sub]\nmodel = \"opus\" # 既定\n\n[projects.old]\nroot = \"/old\"\n");
    let ran = home.run(&["project", "add", root.to_str().unwrap(), "--gtd-project", "3"]);
    assert_eq!(ran.code, 0, "{}", ran.err);
    let text = fs::read_to_string(home.path("config.toml")).unwrap();
    assert!(text.starts_with("# 私の設定\n[sub]\nmodel = \"opus\" # 既定\n\n[projects.old]\nroot = \"/old\"\n"), "{text}");
    assert!(text.ends_with("[projects.app]\nroot = \"~/work/app\"\ngtd_project = 3\n"), "{text}");
    assert!(home.run(&["project", "show", "app"]).out.contains("gtd project: 3\n"));
    assert_eq!(home.run(&["project", "list"]).out, format!("app  {}\nold  /old\n", root.display()));
    for again in [vec!["project", "add", root.to_str().unwrap()], vec!["project", "add", root.to_str().unwrap(), "--name", "b"]] {
        assert_eq!(home.run(&again).code, 2);
    }
}

#[test]
fn a_new_config_is_private_and_a_worktree_is_refused() {
    let home = Home::new();
    let root = home.repository("app");
    let tree = home.worktree(&root, "tree");
    let refused = home.run(&["project", "add", tree.to_str().unwrap()]);
    assert_eq!(refused.code, 2);
    assert!(refused.err.contains(&format!("mflw project add {}", root.display())), "{}", refused.err);
    assert_eq!(home.run(&["project", "add", root.to_str().unwrap()]).code, 0);
    assert_eq!(mode(&home.path("config.toml")), 0o600);
}

#[test]
fn unknown_settings_are_named() {
    let home = Home::new();
    home.config("[projects.a]\nroot = \"/a\"\ncolour = 1\n");
    let ran = home.run(&["project", "list"]);
    assert_eq!(ran.code, 2);
    assert!(ran.err.contains("config.toml:3: unknown field `colour`"), "{}", ran.err);
    assert_eq!(home.run(&["run", "--", "true"]).code, 0);
    assert!(home.run(&["doctor"]).out.contains("colour"));
}

#[test]
fn doctor_reports_tools_and_folders() {
    let home = Home::new();
    for tool in ["git", "tmux", "mgtd", "claude"] {
        home.tool(tool, "#!/bin/sh\n");
    }
    let good = home.run(&["doctor"]);
    assert_eq!(good.code, 0, "{}", good.out);
    home.config("[projects.gone]\nroot = \"/no/such/folder\"\n");
    let bad = home.run(&["doctor"]);
    assert_eq!(bad.code, 1);
    assert!(bad.out.contains("ERROR  project gone: /no/such/folder (no such folder)"), "{}", bad.out);
}
