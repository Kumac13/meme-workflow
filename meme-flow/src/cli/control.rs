//! Master を開く、新しい親に引き継ぐ、本人が取り消す・承認する。
//!
//! by は接続元から決めた主体。承認できるのは本人だけで、それは記録の側(Store::approve)が確かめる。

use std::path::PathBuf;

use serde_json::{Value, json};

use super::args::{Body, Handoff};
use super::{Out, PARENT_PERMISSIONS, here, look, no_project, open_session, product, read_body, view};
use crate::config::{self, Config, Paths};
use crate::external::command::available;
use crate::external::{Open, Provider, Which};
use crate::store::{Agent, NATIVE, NewMaster, Store, Successor};
use crate::types::*;

/// 記録の上で開くだけで、モデルは動かさない。動くのは、依頼か循環待ちの知らせが届いたとき。
pub fn open_master(paths: &Paths, by: &Principal) -> Result<Out> {
    let found = Store::open_to_read(paths)?.master()?;
    let created = found.is_none();
    let agent = match found {
        Some(agent) => agent,
        None => {
            let config = Config::load(paths);
            // Master はどの Project の仕事もしない。Project は、置き場所とモデルの既定を決めるためだけに使う
            let project = here(&config).ok().or(config.projects.first());
            let project = project.ok_or_else(|| Error::unavailable("No project is registered. Add one with project add"))?;
            let model = config.choose_model(project, None)?;
            Store::open(paths)?.open_master(by, &NewMaster { project: project.clone(), model })?
        }
    };
    let look = look(paths, &Store::open_to_read(paths)?)?;
    let mut value = view::agent(&agent, &look)?;
    value["created"] = created.into();
    value["manager"] = look.manager.state.into();
    Ok(Out::Data(value))
}

/// 新しい親を作って、指示を依頼として渡す。引き継ぎ元の依頼・質問・担当は、元が受け持ったままにする。
/// 製品の CLI で開くなら、そこまで行う。開けなければ、依頼を渡したまま失敗にし、同じ KEY でやり直せるようにする。
pub fn handoff(paths: &Paths, by: Principal, args: Handoff) -> Result<Out> {
    // エージェントの中から呼ばれたものは、引き継ぎ元として残す。本人の依頼にはしない
    let (by, source) = match by {
        Principal::Agent { id } => (Principal::Program, Some(id)),
        other => (other, None),
    };
    let title = args.title.trim();
    if args.request_id.trim().is_empty() || title.is_empty() {
        return Err(Error::invalid("Provide a title and a request ID"));
    }
    if args.model.as_deref().is_some_and(|m| m.trim().is_empty() || m.starts_with('-')) {
        return Err(Error::invalid("Invalid model"));
    }
    let text = read_body(args.prompt.prompt_file.as_deref(), args.prompt.prompt.clone())?;
    let asked = args.cwd.as_deref().map(config::normalize);
    let digest = digest(json!([text, args.project, asked, args.model, args.provider]).to_string().as_bytes());

    let before = Store::open_to_read(paths)?;
    let done = match before.handoff_of(&args.request_id, &digest)? {
        Some(done) => done,
        None => {
            let source_agent = source.as_deref().map(|id| before.agent(id)).transpose()?;
            let here = std::env::current_dir()?;
            let (provider, next) = successor(&Config::load(paths), source_agent.as_ref(), here, title, asked, &args)?;
            if let Some(provider) = provider {
                available(provider)?;
            }
            let runner = provider.map_or(NATIVE, Provider::as_str);
            Store::open(paths)?.handoff_on(runner, &by, source.as_deref(), &next, &args.request_id, &digest, &text)?
        }
    };
    let agent = Store::open_to_read(paths)?.agent(&done.agent_id)?;
    if let Some(provider) = product(&agent) {
        open_successor(paths, &by, &agent, provider)?;
    }
    let store = Store::open_to_read(paths)?;
    let look = look(paths, &store)?;
    let (agent, event) = (store.agent(&done.agent_id)?, store.event(&done.event_id)?);
    let progress = view::event(&store, &event, &look)?;
    let shown = view::agent(&agent, &look)?;
    Ok(Out::Data(json!({
        "session_id": agent.id, "title": agent.title, "project": agent.project, "cwd": agent.cwd, "model": agent.model, "state": shown["state"],
        "provider": product(&agent), "session": shown["session"],
        "source_session": done.source_agent, "unfinished": done.unfinished, "event_id": event.id, "seq": event.seq, "request_id": event.request_id,
        "status": progress["status"], "waiting_for": progress["waiting_for"], "duplicate": done.duplicate, "manager": look.manager.state,
        "note": look.note(&agent, &look.waiting_for(&agent)),
    })))
}

/// 後継をどの製品で、どこで始めるか。決めるだけで、何も作らず、製品も探さない。here は、呼んだ場所。
fn successor(config: &Config, source: Option<&Agent>, here: PathBuf, title: &str, asked: Option<PathBuf>, args: &Handoff) -> Result<(Option<Provider>, Successor)> {
    let provider = args.provider.or(source.and_then(product));
    let from = source.map_or(here, |agent| PathBuf::from(&agent.cwd));
    let from = from.canonicalize().unwrap_or(from);
    let project = match (&args.project, source) {
        (Some(name), _) => config.project(name)?,
        (None, Some(agent)) => config.project(&agent.project)?,
        (None, None) => config.project_at(&from).ok_or_else(no_project)?,
    };
    let inside = |dir: &PathBuf| project.scope().iter().any(|s| dir.starts_with(s));
    let cwd = match asked {
        Some(cwd) if !cwd.is_dir() => return Err(Error::invalid(format!("Directory not found: {}", cwd.display()))),
        // 製品には Project のフォルダも渡すので、現行と同じく、worktree など外のフォルダでも始められる
        Some(cwd) if !inside(&cwd) && provider.is_none() => {
            return Err(Error::invalid(format!("{} is outside the project \"{}\", where a parent cannot work", cwd.display(), project.name)));
        }
        Some(cwd) => cwd,
        None if from.is_dir() && inside(&from) => from,
        None => project.root.clone(),
    };
    // 製品の権限は、製品の側で決まる
    let (model, permissions) = match provider {
        Some(_) => (args.model.clone().unwrap_or_default(), vec![]),
        None => (config.choose_model(project, args.model.as_deref())?, PARENT_PERMISSIONS.map(String::from).to_vec()),
    };
    Ok((provider, Successor { title: title.into(), project: project.clone(), model, cwd, permissions }))
}

/// 引き継いだ親を、製品の CLI で開く。もう始まっているものと、本人が止めたものには、何もしない。
fn open_successor(paths: &Paths, by: &Principal, agent: &Agent, provider: Provider) -> Result<()> {
    let mut store = Store::open(paths)?;
    if !store.handoff_unstarted(&agent.id)? {
        return Ok(());
    }
    let config = Config::load(paths);
    let opened = config.project(&agent.project).and_then(|project| {
        open_session(paths, &mut store, by, &Open { project, provider, which: Which::Agent(&agent.id), model: None })
    });
    opened.map(drop).map_err(|e| Error {
        code: "launch_failed",
        message: format!("{e}. The request is kept in parent {}. Run the same command again, or meme-flow agent resume {0}", agent.id),
        retryable: true,
    })
}

/// 依頼を取り消す。その依頼のために頼んだものも取り消される。済んだ操作は残る。
pub fn cancel(paths: &Paths, by: &Principal, request: &str, key: &str, body: Body) -> Result<Out> {
    let text = read_body(body.file.as_deref(), body.text)?;
    Store::open_to_read(paths)?.request(request)?;
    let mut store = Store::open(paths)?;
    let sent = store.cancel(by, Channel::Cli, request, key, &text)?;
    Ok(Out::Data(view::sent(&store, &sent, &look(paths, &store)?)?))
}

/// 求められた承認に答える。何の承認かは event が決めるので、対象・操作・版は引数で受け取らず、答えに出す。
pub fn approve(paths: &Paths, by: &Principal, event: &str, key: &str, granted: bool) -> Result<Out> {
    let asked = |store: &Store| store.approval(event)?.ok_or_else(|| Error::not_found("This event does not ask for an approval"));
    asked(&Store::open_to_read(paths)?)?;
    let mut store = Store::open(paths)?;
    let sent = store.approve(by, Channel::Cli, event, key, granted)?;
    let mut value: Value = view::sent(&store, &sent, &look(paths, &store)?)?;
    value["approval"] = serde_json::to_value(asked(&store)?)?;
    Ok(Out::Data(value))
}

/// 本人としての操作は、試験を動かす側からは呼べない(接続元で決まる)。主体を直接渡して、記録から先を確かめる。
#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Begin, Send};

    fn data(out: Result<Out>) -> Value {
        match out.unwrap() {
            Out::Data(value) => value,
            _ => panic!(),
        }
    }

    fn refused(out: Result<Out>) -> &'static str {
        out.err().unwrap().code
    }

    /// どこで、どの製品で始めるか。決めるだけの関数を見る。作る記録は tests/records.rs と tests/external.rs で見る。
    #[test]
    fn plans_the_successor() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for folder in ["demo/part", "other"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        let paths = Paths { state: root.join("state"), config: root.join("config") };
        std::fs::create_dir_all(&paths.config).unwrap();
        let projects = json!([{"name": "demo", "root": root.join("demo")}, {"name": "other", "root": root.join("other")}]);
        let models = json!({"m": {"kind": "anthropic", "model": "none", "auth": {"env": "NONE"}}});
        std::fs::write(paths.config_file(), json!({"version": 1, "default_model": "m", "models": models, "projects": projects}).to_string()).unwrap();
        let config = Config::load(&paths);
        let plan = |source: Option<&Agent>, here: &str, project: Option<&str>, cwd: Option<&str>, provider| {
            let prompt = crate::cli::args::Prompt { prompt_file: None, prompt: Some("続き".into()) };
            let args = Handoff { title: "t".into(), prompt, project: project.map(String::from), cwd: None, provider, model: None, request_id: "r".into() };
            successor(&config, source, root.join(here), "t", cwd.map(|c| root.join(c)), &args)
        };
        let place = |(provider, next): (Option<Provider>, Successor)| (provider, next.project.name, next.cwd.strip_prefix(&root).unwrap().to_string_lossy().into_owned());
        let expect = |provider, project: &str, cwd: &str| (provider, project.to_string(), cwd.to_string());
        let codex = Some(Provider::Codex);

        assert_eq!(place(plan(None, "demo/part", None, None, codex).unwrap()), expect(codex, "demo", "demo/part"));
        // いまの場所が別の Project なら、渡す先のメインのフォルダで始める
        assert_eq!(place(plan(None, "demo", Some("other"), None, codex).unwrap()), expect(codex, "other", "other"));
        assert_eq!(place(plan(None, "demo", Some("demo"), Some("other"), codex).unwrap()), expect(codex, "demo", "other"));
        assert_eq!(plan(None, "", None, None, codex).err().unwrap().code, "not_found");
        assert_eq!(plan(None, "demo", None, Some("missing"), codex).err().unwrap().code, "invalid_input");

        // 引き継ぎ元の Project と場所を継ぐ
        let project = config.project("demo").unwrap();
        let source = Store::open(&paths).unwrap().create_parent(&Principal::Human, project, "m", &root.join("demo/part"), &[]).unwrap();
        assert_eq!(place(plan(Some(&source), "other", None, None, codex).unwrap()), expect(codex, "demo", "demo/part"));
        let source = Agent { runner: "codex".into(), ..source };
        assert_eq!(place(plan(Some(&source), "other", None, None, None).unwrap()), expect(codex, "demo", "demo/part"));
    }

    #[test]
    fn the_user_approves_and_cancels() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { state: dir.path().join("state"), config: dir.path().join("config") };
        let (root, human) = (dir.path().canonicalize().unwrap(), Principal::Human);
        let project = config::Project { name: "demo".into(), root: root.clone(), subdirs: vec![], default_model: String::new(), description: String::new(), skills: vec![] };
        let mut store = Store::open(&paths).unwrap();
        store.start_manager("m", 1).unwrap();
        let id = store.create_parent(&human, &project, "m", &root, &["write:approval"]).unwrap().id;
        let sent = store.send(&human, Channel::Cli, &Send { to: id.clone(), key: "k".into(), text: "書く".into(), ..Send::default() }).unwrap();
        let request = sent.event.request_id.unwrap();
        let run = store.claim("m").unwrap().unwrap();
        store.take_in(&run).unwrap();
        let attempt = |store: &mut Store, n: usize| {
            let block = Block::ToolCall { id: n.to_string(), name: "write_file".into(), input: json!({}) };
            let call = store.save_response(&run, &[block], 1, 1).unwrap().remove(0);
            let begun = store.begin_approved(&run, &call, "/x", "v1", "中身", "中身").unwrap();
            store.end_call(&call, Ok("")).unwrap();
            store.save_results(&run).unwrap();
            store.take_in(&run).unwrap();
            begun
        };
        assert_eq!(attempt(&mut store, 1), Begin::NotApproved);

        // 承認する前に、何を待っているかと、対象・操作・版が見える
        let shown = |store: &Store| view::agent_detail(store, &store.agent(&id).unwrap(), &look(&paths, store).unwrap()).unwrap();
        let before = shown(&store);
        // 管理プロセスが居ないので、実行中のままの記録は、動いているか分からない。起動すれば続く
        assert_eq!((&before["state"], &before["waiting_for"]), (&json!("unknown"), &json!(["manager"])));
        let asked = before["approvals"][0]["event_id"].as_str().unwrap().to_string();
        assert_eq!(before["approvals"][0]["action"], "write_file");
        assert_eq!((&before["approvals"][0]["target"], &before["approvals"][0]["version"]), (&json!("/x"), &json!("v1")));
        assert_eq!(before["requests"][0]["waiting_for"], json!(["approval"]));
        assert_eq!(before["requests"][0]["waiting_on"], json!([{"who": "user", "for": "approval", "event_id": asked}]));

        assert_eq!(refused(approve(&paths, &Principal::Program, &asked, "p", true)), "forbidden");
        assert_eq!(refused(approve(&paths, &human, &sent.event.id, "p", true)), "not_found");
        let granted = data(approve(&paths, &human, &asked, "a", true));
        assert_eq!((&granted["origin"], &granted["approval"]["state"]), (&json!("human"), &json!("active")));
        assert_eq!(data(approve(&paths, &human, &asked, "a", true))["duplicate"], true);
        assert_eq!(attempt(&mut store, 2), Begin::Held);
        assert_eq!(attempt(&mut store, 3), Begin::Started);

        // 本人の依頼を取り消せるのは、本人だけ
        let body = || Body { text: Some("やめる".into()), file: None };
        assert_eq!(refused(cancel(&paths, &Principal::Program, &request, "c", body())), "forbidden");
        assert_eq!(data(cancel(&paths, &human, &request, "c", body()))["kind"], "cancel");
        assert_eq!(shown(&store)["requests"][0]["state"], "cancelled");
    }
}
