//! AI に渡す手順の出し方と、手順に書いたコマンドが実際にあるか。

mod common;

use std::fs;

use common::Home;
use serde_json::json;

fn get(home: &Home, args: &[&str]) -> String {
    let done = home.run(&[&["skills", "get"], args].concat(), "");
    assert_eq!(done.exit, 0, "{args:?}: {}", done.stderr);
    done.stdout
}

fn references(home: &Home) -> Vec<String> {
    let list = home.run(&["skills", "list", "--json"], "").json();
    list["data"]["references"].as_array().unwrap().iter().map(|r| r.as_str().unwrap().to_string()).collect()
}

#[test]
fn entries_and_references() {
    let home = Home::new();
    let (entry, full) = (get(&home, &["orchestration"]), get(&home, &["orchestration", "--full"]));
    assert!(entry.contains("name: meme-flow-orchestration\n") && full.starts_with(&entry));
    assert!(get(&home, &["operations"]).contains("name: meme-flow\n"));
    for name in references(&home) {
        let text = get(&home, &["orchestration", "--reference", &name]);
        assert!(text.starts_with("# ") && full.contains(&text) && !entry.contains(&text), "{name}");
    }
}

/// 登録した Project の中の親にだけ出す。設定が壊れているときは、登録外とは見分ける。
#[test]
fn only_for_the_current_project() {
    let home = Home::new();
    let current = ["orchestration", "--current-project"];
    assert_eq!(get(&home, &current), "");
    assert_eq!(home.run(&["project", "add", home.path().join("demo").to_str().unwrap()], "").exit, 0);
    assert_eq!(get(&home, &current), get(&home, &["orchestration"]));

    let args = ["skills", "get", "orchestration", "--current-project"];
    let delegated = home.command(&args).env("MEME_FLOW_DISPATCH", "x").output().unwrap();
    assert!(delegated.status.success() && delegated.stdout.is_empty());
    let outside = home.command(&args).current_dir(home.path().join("other")).output().unwrap();
    assert!(outside.status.success() && outside.stdout.is_empty());

    for wrong in [&["operations", "--current-project"][..], &["orchestration", "--current-project", "--reference", "task"]] {
        let done = home.run(&[&["skills", "get"], wrong, &["--json"]].concat(), "");
        assert_eq!((done.exit, done.json()["error"]["code"].clone()), (2, json!("invalid_input")));
    }
    fs::write(home.paths().config_file(), "{").unwrap();
    let broken = home.run(&[&args[..], &["--json"]].concat(), "");
    assert_eq!((broken.exit, broken.json()["error"]["code"].clone()), (1, json!("invalid_config")));
}

/// 製品に入れる、もう一度入れる、外す。製品の設定には触れない。置き場は、一時の HOME の中だけ。
#[test]
fn installs_only_the_skills() {
    let home = Home::new();
    let settings = [".claude/settings.json", ".codex/hooks.json"].map(|name| home.path().join(name));
    for path in &settings {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "{\"hooks\": ").unwrap();
    }
    let install = |more: &[&str]| -> Vec<String> {
        let done = home.run(&[&["skills", "install", "--agent", "both", "--json"], more].concat(), "");
        assert_eq!(done.exit, 0, "{}", done.stdout);
        done.json()["data"]["skills"].as_array().unwrap().iter().map(|i| i["action"].as_str().unwrap().to_string()).collect()
    };
    assert_eq!(install(&["--dry-run"]), ["create"; 4]);
    assert!(!home.path().join(".claude/skills").exists());
    assert_eq!(install(&[]), ["create"; 4]);
    assert!(home.path().join(".agents/skills/meme-flow/SKILL.md").is_file() && !home.path().join(".codex/rules").exists());
    assert_eq!(install(&[]), ["unchanged"; 4]);
    assert_eq!(install(&["--remove"]), ["remove"; 4]);
    assert!(!home.path().join(".claude/skills/meme-flow").exists());
    assert!(settings.iter().all(|path| fs::read_to_string(path).unwrap() == "{\"hooks\": "));
}

/// 手で直した skill は残す。1つでもあれば、ほかにも書かない。
#[test]
fn keeps_edited_skills() {
    let home = Home::new();
    let skill = home.path().join(".claude/skills/meme-flow");
    fs::create_dir_all(&skill).unwrap();
    fs::write(skill.join("SKILL.md"), "自分で書いた").unwrap();
    for more in ["--dry-run", "--remove", "--json"] {
        let done = home.run(&["skills", "install", "--agent", "both", more, "--json"], "");
        assert_eq!((done.exit, done.json()["error"]["code"].clone()), (1, json!("conflict")));
    }
    assert!(!home.path().join(".agents").exists() && fs::read_to_string(skill.join("SKILL.md")).unwrap() == "自分で書いた");
}

/// 手順の `meme-flow …` は、実在するコマンドと引数だけ。
#[test]
fn documents_use_real_commands() {
    let home = Home::new();
    let mut texts: Vec<(String, String)> = references(&home).into_iter().map(|n| (n.clone(), get(&home, &["operations", "--reference", &n]))).collect();
    texts.extend(["operations", "orchestration"].map(|n| (format!("{n} (entry)"), get(&home, &[n]))));
    texts.push(("guide.md".into(), include_str!("../src/external/guide.md").into()));
    let mut found = 0;
    for (name, text) in &texts {
        assert!(!text.contains("`meme-workflow ") && !text.contains("\nmeme-workflow "), "{name} uses a meme-workflow command");
        for (at, _) in text.match_indices("meme-flow ") {
            let line = text[at..].split(['\n', '`', '|', '<']).next().unwrap();
            let mut words = line.split_whitespace().skip(1).peekable();
            let mut command = meme_flow::cli::command();
            let mut path = vec![];
            while let Some(next) = words.peek().and_then(|w| command.find_subcommand(w)).cloned() {
                path.push(words.next().unwrap());
                command = next;
            }
            let in_code = text[..at].ends_with('`') || text[..at].rsplit('\n').next().unwrap().trim().is_empty();
            if !in_code || (path.is_empty() && words.peek().is_none_or(|w| !w.is_ascii())) {
                continue;
            }
            found += 1;
            assert!(!path.is_empty() && !command.has_subcommands(), "{name}: {line}");
            for option in words.filter(|w| w.starts_with("--") && *w != "--json") {
                assert!(command.get_arguments().any(|a| a.get_long() == Some(&option[2..])), "{name}: {line}");
            }
        }
    }
    assert!(found > 30, "{found}");
}
