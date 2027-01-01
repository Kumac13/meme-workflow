//! Project ごとの手順の公開範囲と、skill を入れるときのファイル保護。

mod common;

use std::fs;

use common::Home;
use serde_json::json;

fn get(home: &Home, args: &[&str]) -> String {
    let done = home.run(&[&["skills", "get"], args].concat(), "");
    assert_eq!(done.exit, 0, "{}", done.stderr);
    done.stdout
}

#[test]
fn external_tests_only_for_the_current_project() {
    let home = Home::new();
    let current = ["orchestration", "--current-project"];
    assert_eq!(get(&home, &current), "");
    let projects = json!([{"name": "demo", "root": home.path().join("demo")}]);
    fs::create_dir_all(&home.paths().config).unwrap();
    fs::write(home.paths().config_file(), json!({"version": 1, "projects": projects}).to_string()).unwrap();
    let entry = get(&home, &["orchestration"]);
    assert!(!entry.is_empty());
    assert_eq!(get(&home, &current), entry);

    let args = ["skills", "get", "orchestration", "--current-project"];
    let delegated = home.command(&args).env("MEME_FLOW_DISPATCH", "x").output().unwrap();
    assert!(delegated.status.success() && delegated.stdout.is_empty());
    let outside = home.command(&args).current_dir(home.path().join("other")).output().unwrap();
    assert!(outside.status.success() && outside.stdout.is_empty());

    assert_eq!(home.refused(&["skills", "get", "operations", "--current-project"]), (2, "invalid_input".into()));
    assert_eq!(home.refused(&[&args[..], &["--reference", "task"]].concat()), (2, "invalid_input".into()));
    fs::write(home.paths().config_file(), "{").unwrap();
    assert_eq!(home.refused(&args), (1, "invalid_config".into()));
}

#[test]
fn external_tests_installation_preserves_settings_and_edited_skills() {
    let home = Home::new();
    let settings = [".claude/settings.json", ".codex/hooks.json"].map(|name| home.path().join(name));
    for path in &settings {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "{\"hooks\": ").unwrap();
    }
    let args = ["skills", "install", "--agent", "both"];
    home.data(&args, "");
    assert!(settings.iter().all(|path| fs::read_to_string(path).unwrap() == "{\"hooks\": "));
    assert!(!home.path().join(".codex/rules").exists());

    let edited = home.path().join(".claude/skills/meme-flow/SKILL.md");
    let other = home.path().join(".agents/skills/meme-flow/SKILL.md");
    let other_content = fs::read(&other).unwrap();
    fs::write(&edited, "自分で書いた").unwrap();
    assert_eq!(home.refused(&args), (1, "conflict".into()));
    assert_eq!(home.refused(&[&args[..], &["--remove"]].concat()), (1, "conflict".into()));
    assert_eq!(fs::read_to_string(edited).unwrap(), "自分で書いた");
    assert_eq!(fs::read(other).unwrap(), other_content);
}
