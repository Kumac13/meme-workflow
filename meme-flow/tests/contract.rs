//! contract/ に採った現行の出力と、meme-flow の出力を比べる。違いは、理由を書いた contract/differences.json にあるものだけを許す。

#[cfg(feature = "external-tests")]
mod common;

#[cfg(feature = "external-tests")]
use common::Home;
#[cfg(feature = "external-tests")]
use meme_flow::config::{Project, add_project};
#[cfg(feature = "external-tests")]
use meme_flow::types::Principal;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

#[cfg(feature = "external-tests")]
const SID: &str = "00000000-0000-4000-8000-000000000001";

fn load(name: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("contract").join(name);
    serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
}

/// 理由のある項目の一覧。
fn reasons<'a>(differences: &'a Value, key: &str) -> BTreeMap<&'a str, &'a Value> {
    let entries: BTreeMap<_, _> = differences[key].as_object().unwrap().iter().map(|(k, v)| (k.as_str(), v)).collect();
    for (name, entry) in &entries {
        let reason = entry.as_str().or(entry["reason"].as_str()).unwrap_or_default();
        assert!(!reason.is_empty(), "{key} {name} has no reason");
    }
    entries
}

/// 名前だけの違いと、使い方の文をそろえる。ID は、現れる順が違っても比べられるよう、番号を落とす。
#[cfg(feature = "external-tests")]
fn level(text: &str) -> String {
    if text.starts_with("Usage:\n") {
        return "<USAGE>".into();
    }
    let text = text.replace("meme-workflow", "meme-flow").replace("projects.json", "config.json");
    let mut out = String::new();
    let mut rest = text.as_str();
    while let Some(at) = rest.find("<ID") {
        out += &rest[..at];
        out += "<ID>";
        rest = &rest[at + rest[at..].find('>').unwrap() + 1..];
    }
    out + rest
}

/// UUID を <ID> に替える。
#[cfg(feature = "external-tests")]
fn scrub(text: &str) -> String {
    let is_id = |s: &str| s.len() == 36 && s.bytes().enumerate().all(|(i, b)| if [8, 13, 18, 23].contains(&i) { b == b'-' } else { b.is_ascii_hexdigit() });
    let (mut out, mut at) = (String::new(), 0);
    while at < text.len() {
        match text.get(at..at + 36).filter(|s| is_id(s)) {
            Some(id) if !id.starts_with("00000000-") => (out, at) = (out + "<ID>", at + 36),
            _ => {
                let c = text[at..].chars().next().unwrap();
                out.push(c);
                at += c.len_utf8();
            }
        }
    }
    out
}

/// 採ったときと同じ順に動かす。
#[cfg(feature = "external-tests")]
#[test]
fn external_tests_outputs() {
    let differences = load("differences.json");
    let (listed, elsewhere) = (reasons(&differences, "outputs"), reasons(&differences, "commands"));
    let (mut wrong, mut seen) = (vec![], BTreeSet::new());
    for name in ["cli-project", "cli-context", "cli-other"] {
        let home = Home::new();
        let root = home.path().to_string_lossy().into_owned();
        let mut session = String::new();
        if name != "cli-project" {
            let project = add_project(&home.paths(), &format!("{root}/demo"), Some("demo")).unwrap();
            home.store().project_id(&project).unwrap();
        }
        for (i, case) in load(&format!("{name}.json"))["data"].as_array().unwrap().iter().enumerate() {
            let args: Vec<&str> = case["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap()).collect();
            if args.first().is_some_and(|a| elsewhere.contains_key(a)) {
                continue;
            }
            let key = format!("{name} {i}: {}", args.join(" "));
            // reload は tmux の照会に進む。コマンドの定義だけを arguments で確かめる。
            if matches!(args[..], ["reload", ..]) {
                seen.insert(key);
                continue;
            }
            // 担当を始めるものと、親や Master を開くものは、製品の起動に至るので、引数で断られるときだけ動かす
            if matches!(args[..], ["worker", "start" | "send", ..] | ["parent" | "master", "open", ..] | ["session", "handoff", ..]) {
                // --json は、解析の前に取り除かれる
                let words = ["meme-flow"].into_iter().chain(args.iter().copied().filter(|a| *a != "--json"));
                if meme_flow::cli::command().try_get_matches_from(words).is_ok() {
                    continue;
                }
            }
            if session.is_empty() && args.contains(&SID) {
                // 現行の、登録に無い場所で動いていた会話に当たるもの
                let gone = Project { name: "gone".into(), root: home.path().join("gone"), subdirs: vec![], default_model: String::new(), description: String::new(), skills: vec![] };
                session = home.store().create_parent(&Principal::Human, &gone, "m", &gone.root, &[]).unwrap().id;
            }
            let given: Vec<String> = args.iter().map(|a| if *a == SID { session.clone() } else { a.replace("<HOME>", &root) }).collect();
            let done = home.run(&given.iter().map(String::as_str).collect::<Vec<_>>(), case["stdin"].as_str().unwrap());
            let tidy = |text: &str| {
                let text = text.replace(&root, "<HOME>");
                let text = if session.is_empty() { text } else { text.replace(&session, SID).replace(&session[..8], &SID[..8]) };
                level(&scrub(&text))
            };
            let now = json!({"exit": done.exit, "stdout": tidy(&done.stdout), "stderr": tidy(&done.stderr)});
            let before = json!({"exit": case["exit"], "stdout": level(case["stdout"].as_str().unwrap()), "stderr": level(case["stderr"].as_str().unwrap())});
            match listed.get(key.as_str()) {
                Some(entry) => {
                    seen.insert(key.clone());
                    if now == before {
                        wrong.push(format!("{key}\n  no longer differs. Remove it from differences.json"));
                    } else if entry["now"] != now {
                        wrong.push(format!("{key}\n  listed {}\n  now    {now}", entry["now"]));
                    }
                }
                None if now != before => wrong.push(format!("{key}\n  before {before}\n  now    {now}")),
                None => {}
            }
        }
    }
    wrong.extend(listed.keys().filter(|k| !seen.contains(**k)).map(|k| format!("{k}\n  is not a captured case")));
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// 引数の形を比べる。キーは「コマンド 引数」か、コマンドごと無いものは「コマンド」。
fn shapes(data: &Value) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (command, options) in data.as_object().unwrap() {
        out.insert(command.clone(), String::new());
        for o in options.as_array().unwrap() {
            let shape = format!("required={} value={} choices={}", o["required"], o["takes_value"], o["choices"]);
            out.insert(format!("{command} {}", o["name"].as_str().unwrap()), shape);
        }
    }
    out
}

fn walk(command: &clap::Command, path: &str, out: &mut serde_json::Map<String, Value>) {
    for sub in command.get_subcommands() {
        walk(sub, format!("{path} {}", sub.get_name()).trim(), out);
    }
    if command.has_subcommands() {
        return;
    }
    let options = command.get_arguments().filter(|a| a.get_id() != "help").map(|a| {
        let name = a.get_long().map_or_else(|| a.get_id().to_string(), |l| format!("--{l}"));
        let takes = a.get_action().takes_values();
        let choices: Vec<String> = if takes { a.get_possible_values().iter().map(|v| v.get_name().to_string()).collect() } else { vec![] };
        let choices = if choices.is_empty() { Value::Null } else { json!(choices) };
        json!({"name": name, "required": a.is_required_set(), "takes_value": takes, "choices": choices})
    });
    out.insert(path.to_string(), options.collect());
}

#[test]
fn arguments() {
    let differences = load("differences.json");
    let (listed, elsewhere) = (reasons(&differences, "arguments"), reasons(&differences, "commands"));
    let mut now = serde_json::Map::new();
    walk(&meme_flow::cli::command(), "", &mut now);
    let (before, now) = (shapes(&load("cli-args.json")["data"]), shapes(&Value::Object(now)));
    let skipped = |key: &str| elsewhere.contains_key(key.split(' ').next().unwrap());
    let changed: BTreeSet<&str> = before.keys().chain(now.keys()).filter(|k| before.get(*k) != now.get(*k) && !skipped(k)).map(String::as_str).collect();
    // コマンドごと無いか、新しいなら、その引数は1つずつ書かない
    let whole = |key: &&str| listed.keys().any(|k| key.strip_prefix(k).is_some_and(|rest| rest.starts_with(' ')) && changed.contains(k));
    let unlisted: Vec<_> = changed.iter().filter(|k| !listed.contains_key(**k) && !whole(k)).map(|k| (k, before.get::<str>(k), now.get::<str>(k))).collect();
    let stale: Vec<_> = listed.keys().filter(|k| !changed.contains(**k)).collect();
    assert!(unlisted.is_empty() && stale.is_empty(), "not in differences.json: {unlisted:#?}\nno longer differs: {stale:#?}");
}

/// 比較の表に、現行のコマンドが全部あり、対応の書き方が引数の定義と合う。表のコマンドは動かさない。
#[test]
fn coverage_lists_every_command() {
    let text = include_str!("../contract/coverage.md");
    let rows: BTreeMap<&str, &str> = text
        .lines()
        .filter_map(|line| line.strip_prefix("| `")?.split_once("` | "))
        .map(|(name, rest)| (name, rest.split(" |").next().unwrap()))
        .collect();
    let arguments = load("cli-args.json");
    // argparse を通さずに読む入口と、引数で動きが変わるものは、採った引数の表に無い
    let apart = [
        "(引数なし)", "-h", "ui", "placeholder", "list", "adopt", "adopt --dry", "path", "project add", "project assign", "project clear",
        "events ack", "server start --all", "server autostart install", "server autostart remove",
    ];
    let expected: BTreeSet<&str> = arguments["data"].as_object().unwrap().keys().map(String::as_str).chain(apart).collect();
    assert_eq!(rows.keys().copied().collect::<BTreeSet<_>>(), expected);
    for (name, status) in rows.into_iter().filter(|(name, _)| !["(引数なし)", "-h"].contains(name)) {
        let mut at = Some(meme_flow::cli::command());
        for word in name.split(' ') {
            // worker は、残りの引数をそのまま受け取る
            at = at.and_then(|c| if c.has_subcommands() { c.find_subcommand(word).cloned() } else { Some(c) });
        }
        match status {
            "同じ" | "違う" => assert!(at.is_some(), "{name}"),
            "未対応" | "持たない" => assert!(at.is_none(), "{name}"),
            other => panic!("{name}: {other}"),
        }
    }
}
