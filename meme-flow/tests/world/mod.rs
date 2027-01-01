//! 基盤の試験の土台。一時フォルダの DB と、プロセス内の決まった応答を使う。本物のモデルも、外部の CLI も動かさない。
#![allow(dead_code)]

use std::fs;
use std::path::PathBuf;

use meme_flow::config::{Config, Paths};
use meme_flow::external::command::Start;
use meme_flow::external::tmux::Place;
use meme_flow::external::{Provider, Seen, Status};
use meme_flow::store::external::{Act, Reserve};
use meme_flow::store::{Call, Claim, Finish, Op, Send, Sent, Store};
use meme_flow::types::*;
use serde_json::{Value, json};
use tempfile::TempDir;

pub struct World {
    pub dir: TempDir,
    pub paths: Paths,
    pub store: Store,
    keys: usize,
}

impl World {
    pub fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths { state: dir.path().join("state"), config: dir.path().join("config") };
        for folder in ["config", "demo", "other"] {
            fs::create_dir(dir.path().join(folder)).unwrap();
        }
        let config = json!({"projects": [
            {"name": "demo", "root": dir.path().join("demo")}, {"name": "other", "root": dir.path().join("other")}]});
        fs::write(paths.config_file(), config.to_string()).unwrap();
        let mut store = Store::open(&paths).unwrap();
        store.start_manager("m0", 1).unwrap();
        World { dir, paths, store, keys: 0 }
    }

    /// 設定を書き換える。
    pub fn configure(&self, change: impl FnOnce(&mut Value)) {
        let mut config: Value = serde_json::from_str(&fs::read_to_string(self.paths.config_file()).unwrap()).unwrap();
        change(&mut config);
        fs::write(self.paths.config_file(), config.to_string()).unwrap();
    }

    pub fn demo(&self) -> PathBuf {
        self.dir.path().join("demo").canonicalize().unwrap()
    }

    pub fn parent_in(&mut self, project: &str, permissions: &[&str]) -> String {
        let config = Config::load(&self.paths);
        let project = config.project(project).unwrap();
        self.store.create_parent(&Principal::Human, project, "scripted", &project.root, permissions).unwrap().id
    }

    pub fn parent(&mut self) -> String {
        self.parent_in("demo", &["read", "write"])
    }

    pub fn key(&mut self) -> String {
        self.keys += 1;
        format!("k{}", self.keys)
    }

    /// 本人からの依頼。
    pub fn say(&mut self, to: &str, text: &str) -> Sent {
        let key = self.key();
        self.store.send(&Principal::Human, Channel::Cli, &Send { to: to.into(), key, text: text.into(), ..Send::default() }).unwrap()
    }

    /// 本人からの訂正。
    pub fn correct(&mut self, to: &str, event: &str, text: &str) -> Sent {
        let key = self.key();
        let send = Send { to: to.into(), key, text: text.into(), corrects: Some(event.into()), ..Send::default() };
        self.store.send(&Principal::Human, Channel::Cli, &send).unwrap()
    }

    /// agent の実行の権利を取り、届いているものを取り込む。
    pub fn begin(&mut self, agent: &str) -> Claim {
        let claim = self.store.claim("m0").unwrap().expect("nothing to run");
        assert_eq!(claim.agent.id, agent);
        self.store.take_in(&claim).unwrap();
        claim
    }

    /// 製品で動く親か Master を、開いたという記録だけを作る。製品は動かさない。
    pub fn open(&mut self, agent: &str) -> Claim {
        let found = self.store.agent(agent).unwrap();
        let project = Config::load(&self.paths).project(&found.project).unwrap().clone();
        let start = Start {
            agent: agent.into(), run: new_id(), cwd: project.root.clone(), provider: Provider::parse(&found.runner).unwrap(),
            conversation: None, resume: false, model: String::new(), prompt: None,
        };
        let before = self.store.external(agent).unwrap();
        self.store.reserve_external(&Principal::Human, &Reserve { project: &project, start: &start, before: before.as_ref(), last: false }).unwrap();
        self.store.launched(agent, &start.run, &Place { socket: "/nowhere".into(), pane: "%1".into() }, Some(1), "then").unwrap();
        let external = self.store.external(agent).unwrap().unwrap();
        self.store.observed(agent, &external, &Seen { status: Status::Idle, conversation: None, exit: None, place: None }).unwrap();
        self.store.external_claim(agent, &start.run).unwrap()
    }

    /// 届いたものを読み、最後の依頼に答える。
    pub fn answer(&mut self, claim: &Claim, text: &str) {
        self.store.external_show(claim, 0).unwrap();
        self.store.external_read(claim, i64::MAX).unwrap();
        let (key, asked) = (self.key(), self.store.requests(&claim.agent.id).unwrap().pop().unwrap().event_id);
        self.store.act_external(claim, &key, &Act::Reply { to_event: &asked, done: true, text }).unwrap();
    }

    /// モデルがツールを呼んだことにする。まだ実行しない。
    pub fn plan(&mut self, claim: &Claim, name: &str, input: Value) -> Call {
        let id = self.key();
        self.store.save_response(claim, &[Block::ToolCall { id, name: name.into(), input }], 1, 1).unwrap().remove(0)
    }

    /// 記録の上の操作を1つ行い、その結果の文を返す。
    pub fn act(&mut self, claim: &Claim, op: Op) -> std::result::Result<String, String> {
        let call = self.plan(claim, "op", json!({}));
        assert!(self.store.act(claim, &call, &op).unwrap(), "held");
        self.store.save_results(claim).unwrap();
        let last = self.store.calls(&claim.agent.id, 1).unwrap()[0].clone();
        let text = last["result"].as_str().unwrap().to_string();
        if last["state"] == "succeeded" { Ok(text) } else { Err(text) }
    }

    pub fn request_state(&self, agent: &str, request: &str) -> RequestState {
        self.store.requests(agent).unwrap().into_iter().find(|r| r.id == request).unwrap().state
    }

    /// 最後に入った依頼の ID。
    pub fn last_request(&self, agent: &str) -> String {
        self.store.requests(agent).unwrap().last().unwrap().id.clone()
    }

    pub fn state(&self, agent: &str) -> AgentState {
        self.store.agent(agent).unwrap().state
    }

    /// 本人に見えるもの。
    pub fn heard(&self, agent: &str) -> Vec<(EventKind, String)> {
        self.store.events(agent, 0).unwrap().into_iter().filter(|e| e.to_agent.is_none()).map(|e| (e.kind, e.body)).collect()
    }

    /// 待つ時間を飛ばす。
    pub fn skip_wait(&self) {
        rusqlite::Connection::open(self.paths.db()).unwrap().execute("UPDATE agents SET retry_at=0", []).unwrap();
    }
}

/// A と B が互いの答えを待つ状態を作る。
pub fn deadlock(w: &mut World, a: &str, b: &str) {
    w.say(a, "まとめて");
    let run = w.begin(a);
    w.act(&run, Op::Ask { to: Some(b.into()), request: None, step: "まとめ".into(), text: "幅は?".into() }).unwrap();
    w.store.finish(&run, "").unwrap();
    let (r1, rb) = (w.last_request(a), w.last_request(b));
    let run = w.begin(b);
    w.act(&run, Op::Ask { to: Some(a.into()), request: None, step: "幅".into(), text: "色は?".into() }).unwrap();
    w.store.finish(&run, "").unwrap();
    assert_eq!(w.request_state(b, &rb), RequestState::WaitingReply);
    assert!(w.store.cycles().unwrap().is_empty());
    let run = w.begin(a);
    let ra = w.last_request(a);
    w.act(&run, Op::Hold { request: ra, on: r1 }).unwrap();
    assert!(w.store.cycles().unwrap().is_empty(), "まだ動いている");
    assert_eq!(w.store.finish(&run, "").unwrap(), Finish::Idle);
}

pub fn request_of(sent: &Sent) -> String {
    sent.event.request_id.clone().unwrap()
}

pub fn ask(text: &str) -> Op {
    Op::Ask { to: None, request: None, step: "次の工程".into(), text: text.into() }
}

pub fn send_to(to: &str, text: &str) -> Op {
    Op::Request { to: to.into(), request: None, text: text.into(), corrects: None, tasks: vec![] }
}

pub fn complete(request: &str, text: &str) -> Op {
    Op::Complete { request: request.into(), done: true, text: text.into() }
}
