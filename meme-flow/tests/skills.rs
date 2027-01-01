//! AI に渡す手順の出し方と、手順に書いたコマンドが実際にあるか。

mod common;

use std::fs;

use common::Home;
use serde_json::{Value, json};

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

/// 製品に入れる、もう一度入れる、外す。ほかの設定と meme-workflow の hook は変えない。置き場は、一時の HOME の中だけ。
#[test]
fn installs_next_to_what_is_there() {
    let home = Home::new();
    let (claude, codex) = (home.path().join(".claude/settings.json"), home.path().join(".codex/hooks.json"));
    let others = json!({"model": "x", "hooks": {
        "UserPromptSubmit": [{"hooks": [{"type": "command", "command": "python3 -I /x/hooks/note-sync.py"}]}],
        "PostToolUse": [{"matcher": "Edit", "hooks": [{"type": "command", "command": "python3 -I /x/hooks/note-sync.py"}]}],
    }, "permissions": {"allow": ["Bash(ls:*)"]}});
    for path in [&claude, &codex] {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("{others:#}\n")).unwrap();
    }
    let read = |path: &std::path::Path| serde_json::from_slice::<Value>(&fs::read(path).unwrap()).unwrap();
    let install = |more: &[&str]| -> Vec<(String, String)> {
        let done = home.run(&[&["skills", "install", "--agent", "both", "--json"], more].concat(), "");
        assert_eq!(done.exit, 0, "{}", done.stdout);
        let data = done.json()["data"].clone();
        data["skills"].as_array().unwrap().iter().map(|i| (format!("{} {}", i["agent"].as_str().unwrap(), i["skill"].as_str().unwrap()), i["action"].as_str().unwrap().to_string())).collect()
    };
    let actions = |all: &[(String, String)]| all.iter().map(|(_, action)| action.clone()).collect::<Vec<_>>();
    let hooks = |home: &Home| home.run(&["doctor", "--json"], "").json()["data"]["hooks"].clone();

    // Claude Code には、入れなくても、親を開くときに渡す
    assert_eq!((&hooks(&home)["claude"]["state"], &hooks(&home)["codex"]["state"]), (&json!("at_launch"), &json!("missing")));
    let planned = install(&["--dry-run"]);
    assert_eq!(actions(&planned), ["create", "create", "update", "create", "create", "update"]);
    assert_eq!(read(&claude), others);
    assert!(!home.path().join(".claude/skills").exists());

    assert_eq!(install(&[]), planned);
    let now = read(&claude);
    assert_eq!((&now["model"], &now["permissions"], &now["hooks"]["PostToolUse"]), (&others["model"], &others["permissions"], &others["hooks"]["PostToolUse"]));
    assert_eq!(now["hooks"]["UserPromptSubmit"][0], others["hooks"]["UserPromptSubmit"][0]);
    for (path, events) in [(&claude, ["SessionStart", "UserPromptSubmit", "PostToolBatch", "Stop"]), (&codex, ["SessionStart", "UserPromptSubmit", "PostToolUse", "Stop"])] {
        for event in events {
            let last = read(path)["hooks"][event].as_array().unwrap().last().unwrap()["hooks"][0]["command"].as_str().unwrap().to_string();
            // meme-flow の外の会話では、何も起動しない
            assert!(last.starts_with("[ -z \"$MEME_FLOW_AGENT\" ] || [ ! -x ") && last.contains(" hook c"), "{last}");
        }
    }
    // 起動の引数で渡すものと同じ中身。Claude Code は、同じものを1回だけ動かす
    let launched: Value = serde_json::from_str(&meme_flow::external::hook::settings()).unwrap();
    for (event, groups) in launched["hooks"].as_object().unwrap() {
        assert_eq!(now["hooks"][event].as_array().unwrap().last(), Some(&groups[0]));
    }
    assert!(home.path().join(".agents/skills/meme-flow/SKILL.md").is_file() && !home.path().join(".codex/rules").exists());
    let bytes = [fs::read(&claude).unwrap(), fs::read(&codex).unwrap()];
    assert!(actions(&install(&[])).iter().all(|a| a == "unchanged"));
    assert_eq!([fs::read(&claude).unwrap(), fs::read(&codex).unwrap()], bytes);
    let shown = hooks(&home);
    assert_eq!((&shown["claude"]["state"], &shown["codex"]["state"]), (&json!("installed"), &json!("installed")));
    assert!(shown["codex"]["next"].as_str().unwrap().contains("/hooks"));

    assert!(actions(&install(&["--remove"])).iter().all(|a| a == "remove"));
    assert_eq!((read(&claude), read(&codex)), (others.clone(), others));
    assert!(!home.path().join(".claude/skills/meme-flow").exists());
}

/// 読めない設定と、手で直した skill は残す。1つでもあれば、ほかにも書かない。
#[test]
fn refuses_to_repair_settings() {
    let home = Home::new();
    let settings = home.path().join(".claude/settings.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    let refused = |more: &str| {
        let done = home.run(&["skills", "install", "--agent", "both", more, "--json"], "");
        assert_eq!((done.exit, done.json()["error"]["code"].clone()), (1, json!("conflict")));
        assert!(!home.path().join(".codex").exists() && !home.path().join(".agents").exists());
    };
    for broken in ["{\"hooks\": ", "[]", "{\"hooks\": []}", "{\"hooks\": {\"Stop\": {}}}"] {
        fs::write(&settings, broken).unwrap();
        refused("--dry-run");
        home.run(&["skills", "install", "--agent", "both"], "");
        refused("--remove");
        assert_eq!(fs::read_to_string(&settings).unwrap(), broken);
    }
    assert_eq!(home.run(&["doctor", "--json"], "").json()["data"]["hooks"]["claude"]["state"], "broken");
    fs::remove_file(&settings).unwrap();
    let skill = home.path().join(".claude/skills/meme-flow");
    fs::create_dir_all(&skill).unwrap();
    fs::write(skill.join("SKILL.md"), "自分で書いた").unwrap();
    refused("--dry-run");
    assert!(!settings.exists());
}

/// 手順の `meme-flow …` は、実在するコマンドと引数だけ。まだ使えないものは、そう書いた節にだけ出す。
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
            if ["worker", "report", "ask"].contains(&path[0]) {
                let section = text[..at].rfind("\n## ").map_or("", |s| text[s + 1..].lines().next().unwrap());
                assert_eq!(section, "## まだ使えないもの", "{name}: {line}");
            }
        }
    }
    assert!(found > 30, "{found}");
}
