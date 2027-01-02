//! parent。宛先と tmux のペインを持ち、頼まれるたびに、新しいセッションで動く。

use std::io::IsTerminal;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::{self, Config};
use crate::context::{self, Parts, head};
use crate::error::{At, Failure, Result, failed, misuse};
use crate::product::{Product, Usage};
use crate::session::{self, Meta, Status};
use crate::state::{self, State};
use crate::{clock, events, git, gtd, process, sub, supervise, tmux};

/// 人が見る必要があるときの状態
pub const NEEDS_YOU: &str = "needs you";

/// 人の依頼が無いまま、報告で続けて起きる回数の上限
const HOPS: u32 = 10;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Request,
    SubReports,
    /// 対話。待ち行列には入らない
    Talk,
}

/// 対話の「届いたもの」
const TALK: &str = "これは人との対話。頼んだ sub が終わっても、対話の間は自動では届かない。要るときは `mflw sub wait ID` で待つ。読まなかった報告は、対話が終わった後に届く。\n\nまだ何もせず、ユーザの発言を待つ。";

/// 待ち行列の1件。
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct Item {
    id: String,
    kind: Kind,
    task: Option<u64>,
    /// 依頼の原文。セッションを始めるまで、ここに置く
    file: Option<PathBuf>,
    #[serde(default)]
    subs: Vec<String>,
    hops: u32,
    created_at: String,
    /// 頼んだセッション。人が頼んだものは None
    from: Option<String>,
}

/// parents/<名前>.json
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct Parent {
    /// 動いているセッション
    session: Option<String>,
    queue: Vec<Item>,
    tmux: String,
    pane: Option<String>,
    /// 最後に始めたセッションの hops
    #[serde(default)]
    hops: u32,
    /// 次を始められなかった理由
    #[serde(default)]
    error: Option<String>,
}

/// 次にすること。
#[derive(Debug, PartialEq)]
enum Next {
    /// 待ち行列の、この位置のものを始める
    Start(usize),
    Wait,
    /// 自動で起きる回数の上限に達した
    NeedsYou,
}

/// 対話を始めるときに、することを決める。
#[derive(Debug, PartialEq)]
enum Door<'a> {
    Start,
    /// 動いている対話に入る
    Enter,
    /// 動いている対話を終わらせて、新しく始める
    Replace(&'a Meta),
    /// 1回だけ動かすセッションが動いている
    Busy(&'a Meta),
}

fn door(running: Option<&Meta>, renew: bool) -> Door<'_> {
    match running {
        None => Door::Start,
        Some(meta) if !meta.is_talk() => Door::Busy(meta),
        Some(meta) if renew => Door::Replace(meta),
        Some(_) => Door::Enter,
    }
}

fn is_sub(meta: &Meta) -> bool {
    meta.kind == "sub"
}

impl Parent {
    fn running<'a>(&self, sessions: &'a [Meta]) -> Option<&'a Meta> {
        sessions.iter().find(|m| Some(&m.id) == self.session.as_ref() && m.state.is_live())
    }

    fn busy(&self, sessions: &[Meta]) -> bool {
        self.running(sessions).is_some()
    }

    /// 起動した sub がすべて終わっていれば、まだ読まれていない報告を1件にまとめて待ち行列に入れる。
    /// 何度呼んでも同じになるので、sub が同時に終わっても1件のまま。
    fn collect(&mut self, sessions: &[Meta], id: &str, now: &str) {
        let unread: Vec<&Meta> = sessions.iter().filter(|m| is_sub(m) && !m.state.is_live() && m.received_at.is_none()).rev().collect();
        for item in &mut self.queue {
            item.subs.retain(|sub| unread.iter().any(|m| m.id == *sub));
        }
        self.queue.retain(|item| item.kind != Kind::SubReports || !item.subs.is_empty());
        let Some(latest) = unread.last().filter(|_| !sessions.iter().any(|m| is_sub(m) && m.state.is_live())) else { return };
        // sub に Task が無くても、起動したセッションの Task で続ける
        let launcher = sessions.iter().find(|m| Some(&m.id) == latest.parent_session.as_ref());
        let task = launcher.and_then(|m| m.task).or(latest.task);
        let subs = unread.iter().map(|m| m.id.clone()).collect();
        match self.queue.iter_mut().find(|item| item.kind == Kind::SubReports) {
            Some(item) => (item.subs, item.task) = (subs, task),
            None => self.queue.push(Item {
                id: id.into(),
                kind: Kind::SubReports,
                task,
                file: None,
                subs,
                hops: self.hops + 1,
                created_at: now.into(),
                from: latest.parent_session.clone(),
            }),
        }
    }

    fn next(&self, sessions: &[Meta]) -> Next {
        self.next_but(sessions, &[])
    }

    /// failed は、今回始められなかったもの。1件の失敗で、残りを止めない。
    fn next_but(&self, sessions: &[Meta], failed: &[String]) -> Next {
        if self.busy(sessions) {
            return Next::Wait;
        }
        let working = sessions.iter().any(|m| is_sub(m) && m.state.is_live());
        let ready = |item: &Item| (item.kind != Kind::SubReports || !working) && !failed.contains(&item.id);
        match self.queue.iter().position(|item| ready(item) && item.hops < HOPS) {
            Some(at) => Next::Start(at),
            None if self.queue.iter().any(ready) => Next::NeedsYou,
            None => Next::Wait,
        }
    }

    /// 人が頼んだので、自動で起きた回数を数え直す。
    fn reset_hops(&mut self) {
        self.hops = 0;
        self.queue.iter_mut().for_each(|item| item.hops = 0);
    }

    /// 一覧に出す状態。sessions は新しい順。動いているものがある間は、それを先に出す。
    fn status(&self, sessions: &[Meta]) -> &'static str {
        let last = sessions.iter().find(|m| !is_sub(m)).map(|m| m.state);
        let broken = matches!(last, Some(Status::Failed | Status::Lost)) || self.error.is_some();
        match self.next(sessions) {
            _ if self.running(sessions).is_some_and(Meta::is_talk) => "talking",
            _ if self.busy(sessions) => "running",
            Next::NeedsYou => NEEDS_YOU,
            _ if broken => NEEDS_YOU,
            _ if sessions.iter().any(|m| is_sub(m) && m.state.is_live()) => "waiting",
            _ if !unread(sessions).is_empty() => NEEDS_YOU,
            _ => "idle",
        }
    }
}

/// 人がまだ読んでいない報告。新しい順。
/// 対話は、人がその場で読んでいる。sub に頼んで終わったものは、報告で起きた次のセッションに続くので数えない。
fn unread(sessions: &[Meta]) -> Vec<&Meta> {
    let continued = |meta: &Meta| sessions.iter().any(|m| !is_sub(m) && m.parent_session.as_ref() == Some(&meta.id));
    sessions.iter().filter(|m| !is_sub(m) && !m.is_talk() && m.state == Status::Succeeded && m.seen_at.is_none() && !continued(m)).collect()
}

/// 画面に出す、parent の今の姿。
#[derive(Clone, Debug)]
pub struct Glance {
    pub status: &'static str,
    /// その状態になった時刻
    pub since: Option<i64>,
    pub reasons: Vec<String>,
    /// 最後のセッションの Task
    pub task: Option<u64>,
    pub waiting: usize,
    /// トークンの分かる、最後のセッション
    pub usage: Option<Usage>,
    pub pane: Option<String>,
    pub subs: Vec<Meta>,
}

/// sessions は、この parent のもの。新しい順。
pub fn glance(parent: &Parent, sessions: &[Meta]) -> Glance {
    let last = sessions.iter().find(|m| !is_sub(m));
    let time = |meta: &Meta| clock::parse(if meta.state.is_live() { &meta.started_at } else { meta.ended_at.as_ref().unwrap_or(&meta.started_at) });
    Glance {
        status: parent.status(sessions),
        since: last.and_then(time),
        reasons: reasons(parent, sessions),
        task: last.and_then(|m| m.task),
        waiting: parent.queue.len(),
        usage: sessions.iter().filter(|m| !is_sub(m)).find_map(|m| m.usage),
        pane: parent.pane.clone(),
        subs: sessions.iter().filter(|m| is_sub(m)).cloned().collect(),
    }
}

/// 記録のファイル。画面が、変わったときだけ読む。
pub fn record(state: &State, name: &str) -> PathBuf {
    state.root.join("parents").join(format!("{name}.json"))
}

fn file(state: &State, name: &str) -> Result<PathBuf> {
    Ok(state.dir("parents")?.join(format!("{name}.json")))
}

fn load(state: &State, name: &str) -> Result<Parent> {
    let path = file(state, name)?;
    match std::fs::read(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Parent { tmux: format!("mf-{name}"), ..Parent::default() }),
        read => serde_json::from_slice(&read.at(&path)?).map_err(|e| failed(format!("{}: {e}", path.display()))),
    }
}

fn save(state: &State, name: &str, parent: &Parent) -> Result<()> {
    state::replace(&file(state, name)?, format!("{:#}\n", json!(parent)).as_bytes())
}

/// 記録は置き換えて書くので、鍵は別のファイルにかける。
fn lock(state: &State, name: &str) -> Result<std::fs::File> {
    state.dir("parents")?;
    state.lock(&format!("parents/{name}.lock"))
}

/// この parent と、この parent が起動した sub。新しい順。
fn sessions_of(all: &[Meta], name: &str) -> Vec<Meta> {
    all.iter().filter(|m| m.parent.as_deref() == Some(name)).cloned().collect()
}

pub fn add(name: &str, project: &str, product: Option<&str>, model: Option<&str>, json: bool) -> Result<()> {
    process::find("tmux").ok_or_else(|| failed("tmux is not in PATH. Check: mflw doctor"))?;
    config::add_parent(name, project, product, model)?;
    let config = config::load()?;
    let state = State::locate()?;
    let _lock = lock(&state, name)?;
    // 前に同じ名前で使ったものがあれば、続きにする
    let mut parent = load(&state, name)?;
    parent.pane = Some(tmux::pane(name, &parent.tmux, parent.pane.as_deref(), &config.project(project)?.root)?);
    save(&state, name, &parent)?;
    if json {
        println!("{}", json!({"name": name, "project": project, "tmux": parent.tmux, "pane": parent.pane}));
    } else {
        println!("Added parent {name}. Ask it: mflw parent run {name} --file PATH\nWatch: tmux attach -t {}", parent.tmux);
    }
    Ok(())
}

pub fn run(name: &str, task: Option<u64>, path: &Path, json: bool) -> Result<()> {
    let config = config::load()?;
    config.parent(name)?;
    let request = sub::read_request(path)?;
    if request.trim().is_empty() {
        return Err(misuse("The request is empty."));
    }
    // 待っている間に誤りが分かると、頼んだ人に伝わらない
    task.map(gtd::work).transpose()?;
    let state = State::locate()?;
    let from = state::env("MEME_FLOW_SESSION");
    let hops = match (&from, state::env("MEME_FLOW_PARENT")) {
        (None, _) => 0,
        // AI どうしで頼み合って、止まらなくなるのを防ぐ
        (Some(_), Some(caller)) => load(&state, &caller)?.hops + 1,
        (Some(_), None) => 1,
    };
    let _lock = lock(&state, name)?;
    let mut parent = load(&state, name)?;
    if from.is_none() {
        parent.reset_hops();
    }
    let id = format!("q-{}", state::stamp());
    let kept = state.dir("parents/requests")?.join(format!("{id}.md"));
    state::replace(&kept, request.as_bytes())?;
    parent.queue.push(Item {
        id: id.clone(),
        kind: Kind::Request,
        task,
        file: Some(kept.clone()),
        subs: Vec::new(),
        hops,
        created_at: clock::rfc3339(clock::now()),
        from,
    });
    save(&state, name, &parent)?;
    let started = advance(&state, name, &mut parent).map_err(|error| {
        // 預かったままにすると、直した後の頼み直しで二重になる
        parent.queue.retain(|item| item.id != id);
        parent.error = parent.error.take().filter(|_| !parent.queue.is_empty());
        let _ = std::fs::remove_file(&kept);
        let note = save(&state, name, &parent).err().map(|e| format!("\n{}", e.message)).unwrap_or_default();
        Failure { message: format!("{}\nThe request was not kept. Ask again after fixing this.{note}", error.message), ..error }
    })?;
    let waiting = parent.queue.iter().any(|item| item.id == id);
    if json {
        println!("{}", json!({"started": started, "queued": waiting.then_some(&id), "waiting": parent.queue.len()}));
        return Ok(());
    }
    match (waiting, &parent.session) {
        (false, _) => println!("Started {}", started.as_deref().unwrap_or("nothing")),
        (true, Some(session)) => println!("Queued {id}. {} waiting; {session} is running.", parent.queue.len()),
        (true, None) => println!("Queued {id}. {} waiting. Check: mflw parent show {name}", parent.queue.len()),
    }
    println!("Watch: tmux attach -t {}\nRead the report: mflw parent show {name}", parent.tmux);
    Ok(())
}

/// この parent が起動した sub が、まだ動いているか。
pub fn has_running_subs(state: &State, name: &str) -> bool {
    sessions_of(&state.sessions(), name).iter().any(|m| is_sub(m) && m.state.is_live())
}

/// セッションが終わった後に、その parent の次を始める。始めたら、その ID を返す。見届けるプロセスが呼ぶ。
pub fn after(state: &State, ended: &Meta) -> Result<Option<String>> {
    let Some(name) = &ended.parent else { return Ok(None) };
    let _lock = lock(state, name)?;
    let mut parent = load(state, name)?;
    // 人が止めたときは、続けて次を始めない
    if !is_sub(ended) && ended.state == Status::Stopped {
        parent.session.take_if(|session| *session == ended.id);
        return save(state, name, &parent).map(|()| None);
    }
    advance(state, name, &mut parent)
}

/// 待ち行列を見直し、始められるものがあれば、1つ始める。始めたセッションの ID を返す。鍵をかけて呼ぶ。
fn advance(state: &State, name: &str, parent: &mut Parent) -> Result<Option<String>> {
    let result = advanced(state, name, parent);
    if let Err(error) = &result {
        parent.error = Some(error.message.clone());
    }
    save(state, name, parent)?;
    result
}

/// この parent のセッション。見届けるプロセスが落ちたものは、記録を閉じる。
fn settled(state: &State, name: &str) -> Result<Vec<Meta>> {
    let mut sessions = sessions_of(&state.sessions(), name);
    for meta in sessions.iter_mut().filter(|m| !is_sub(m) && m.state == Status::Lost) {
        close_lost(state, meta)?;
    }
    Ok(sessions)
}

fn advanced(state: &State, name: &str, parent: &mut Parent) -> Result<Option<String>> {
    let config = config::load()?;
    let sessions = settled(state, name)?;
    let busy = parent.busy(&sessions);
    parent.session.take_if(|_| !busy);
    parent.collect(&sessions, &format!("q-{}", state::stamp()), &clock::rfc3339(clock::now()));
    let (mut skipped, mut errors) = (Vec::new(), Vec::new());
    while let Next::Start(at) = parent.next_but(&sessions, &skipped) {
        let id = parent.queue[at].id.clone();
        let item = parent.queue[at].clone();
        match begin(state, &config, name, parent, &item, &sessions) {
            Ok(started) => {
                // 始められなかったものは待ち行列に残し、理由を見せる
                parent.error = errors.pop().map(|error: Failure| error.message);
                return Ok(Some(started));
            }
            Err(error) => {
                skipped.push(id);
                errors.push(error);
            }
        }
    }
    errors.pop().map_or(Ok(None), Err)
}

/// 見届けるプロセスが落ちたセッションの、残った製品を止めて記録を閉じる。同じ parent で2つ動かさないため。
fn close_lost(state: &State, meta: &mut Meta) -> Result<()> {
    process::end(&process::left_behind(&process::table(), meta.pid.unwrap_or(0)), std::time::Duration::from_secs(7));
    supervise::salvage(state, meta);
    (meta.state, meta.error) = (Status::Failed, Some("The supervisor was gone before the session ended.".into()));
    meta.ended_at = Some(clock::rfc3339(clock::now()));
    state.save(meta)
}

/// 組み立てたコンテクストと、そのもとになった依頼。
struct Built {
    context: String,
    arrived: String,
}

fn build(state: &State, config: &Config, name: &str, item: Option<&Item>, task: Option<u64>, sessions: &[Meta]) -> Result<Built> {
    let settings = config.parent(name)?;
    let project = (settings.project.as_str(), config.project(&settings.project)?);
    let role = settings.role.as_ref().map(|path| std::fs::read_to_string(path).map_err(|e| misuse(format!("{}: {e}", path.display()))));
    let role = role.transpose()?;
    let arrived = match item {
        Some(Item { file: Some(path), .. }) => std::fs::read_to_string(path).at(path)?,
        Some(Item { kind: Kind::Talk, .. }) => TALK.into(),
        Some(item) => {
            let subs = item.subs.iter().filter_map(|id| sessions.iter().find(|m| m.id == *id));
            context::reports(&subs.map(|meta| (meta, sub::report(state, meta))).collect::<Vec<_>>())
        }
        None => "(ここに依頼の原文か、sub の報告が入る)".into(),
    };
    let premises = gtd::premises(project.1)?;
    let work = task.map(gtd::work).transpose()?;
    let past: Vec<&Meta> = sessions.iter().filter(|m| !is_sub(m) && !m.state.is_live()).collect();
    let last = latest(&past, task);
    let history = last.map(|meta| history(state, meta)).transpose()?;
    let today = clock::minute(clock::now());
    let parts = Parts {
        name,
        role: role.as_deref(),
        project,
        premises: &premises,
        today: &today[..10],
        work: work.as_ref(),
        last: last.zip(history.as_deref()),
        past: &past,
        arrived: &arrived,
    };
    Ok(Built { context: context::parent(&parts), arrived })
}

/// Task が同じ直近のもの。無ければ、直近のもの。past は新しい順。
fn latest<'a>(past: &[&'a Meta], task: Option<u64>) -> Option<&'a Meta> {
    past.iter().find(|m| m.task == task).or(past.first()).copied()
}

/// 実行履歴。切り出しに要る道具の入力は、ファイルに移した全文に戻す。
fn history(state: &State, meta: &Meta) -> Result<Vec<events::Event>> {
    let dir = state.session(&meta.id)?;
    let mut all = events::read(&dir).unwrap_or_default();
    for event in all.iter_mut().filter(|e| e.kind == events::Kind::ToolCall) {
        if let Some(text) = event.full.as_ref().and_then(|file| std::fs::read_to_string(dir.join(file)).ok()) {
            event.text = text;
        }
    }
    Ok(all)
}

fn begin(state: &State, config: &Config, name: &str, parent: &mut Parent, item: &Item, sessions: &[Meta]) -> Result<String> {
    let talk = item.kind == Kind::Talk;
    let built = build(state, config, name, Some(item), item.task, sessions)?;
    let settings = config.parent(name)?;
    let root = &config.project(&settings.project)?.root;
    if !root.is_dir() {
        return Err(misuse(format!("Not a folder: {}. Fix projects.{}.root in the config.", root.display(), settings.project)));
    }
    let product = settings.product.as_deref().map_or(Ok(Product::DEFAULT), Product::parse)?;
    process::find(product.program()).ok_or_else(|| failed(format!("{} is not in PATH. Check: mflw doctor", product.program())))?;
    let pane = tmux::pane(name, &parent.tmux, parent.pane.as_deref(), root)?;

    let (branch, head_before) = git::head(root);
    let mut meta = Meta {
        v: 1,
        id: session::new_id(),
        kind: "parent".into(),
        parent: Some(name.into()),
        parent_session: item.from.clone(),
        project: Some(settings.project.clone()),
        task: item.task,
        title: entitled(item, &built.arrived, sessions),
        product: product.name().into(),
        model: settings.model.as_deref().unwrap_or(product.default_model()).into(),
        mode: if talk { session::TALK } else { "read" }.into(),
        cwd: root.clone(),
        product_session: uuid::Uuid::new_v4().to_string(),
        repo: git::place(root).map(|p| p.main.unwrap_or(p.common)),
        branch,
        head_before,
        head_after: None,
        pid: None,
        pid_started: None,
        state: Status::Starting,
        exit_code: None,
        error: None,
        started_at: clock::rfc3339(clock::now()),
        ended_at: None,
        usage: None,
        peak_context: 0,
        received_at: None,
        seen_at: None,
    };
    let dir = state.dir(Path::new("sessions").join(&meta.id))?;
    state::replace(&dir.join("request.md"), built.arrived.as_bytes())?;
    state::replace(&dir.join("context.md"), built.context.as_bytes())?;
    state::replace(&dir.join("stderr.log"), b"")?;
    state.save(&meta)?;

    // このペインで動いている見届けるプロセスが呼んだときは、動かし直した後に続きを行えない。先に記録する
    let before = parent.clone();
    parent.queue.retain(|waiting| waiting.id != item.id);
    (parent.session, parent.pane, parent.hops, parent.error) = (Some(meta.id.clone()), Some(pane.clone()), item.hops, None);
    save(state, name, parent)?;
    item.subs.iter().try_for_each(|sub| state.receive(sub, Some(&meta.started_at)))?;
    let mut watch = vec!["supervise", meta.id.as_str()];
    watch.extend(talk.then_some("--interactive"));
    if let Err(error) = tmux::respawn(&pane, root, &watch) {
        *parent = before;
        (meta.state, meta.error, meta.ended_at) = (Status::Failed, Some(error.message.clone()), Some(meta.started_at.clone()));
        state.save(&meta)?;
        item.subs.iter().try_for_each(|sub| state.receive(sub, None))?;
        return Err(error);
    }
    if let Some(file) = &item.file {
        let _ = std::fs::remove_file(file);
    }
    Ok(meta.id)
}

/// 一覧と「これまでのセッション」に出す題。
fn entitled(item: &Item, arrived: &str, sessions: &[Meta]) -> String {
    match item.kind {
        Kind::Request => first_line(arrived),
        Kind::Talk => "Conversation".into(),
        Kind::SubReports => {
            let titles: Vec<_> = sessions.iter().filter(|m| item.subs.contains(&m.id)).map(|m| m.title.as_str()).collect();
            head(&format!("Reports: {}", titles.join("、")), 60)
        }
    }
}

/// 見出しでない最初の行。見出ししか無ければ、その文章。
fn first_line(text: &str) -> String {
    let lines = || text.lines().map(str::trim).filter(|line| !line.is_empty());
    let line = lines().find(|line| !line.starts_with('#')).or_else(|| lines().next()).unwrap_or_default();
    head(line.trim_start_matches(['#', '-', ' ']), 60)
}

/// parent のセッションが sub の報告を読んだら、もう一度届けない。
pub fn received(state: &State, metas: &[Meta]) -> Result<()> {
    let Some(reader) = state::env("MEME_FLOW_SESSION").and_then(|id| state.load(&id).ok()) else { return Ok(()) };
    let Some(name) = reader.parent.as_ref().filter(|_| !is_sub(&reader)) else { return Ok(()) };
    if !metas.iter().any(|m| is_news(m, name)) {
        return Ok(());
    }
    let _lock = lock(state, name)?;
    for meta in metas {
        if is_news(&state.load(&meta.id)?, name) {
            state.receive(&meta.id, Some(&clock::rfc3339(clock::now())))?;
        }
    }
    Ok(())
}

/// この parent に、まだ届いていない報告か。
fn is_news(meta: &Meta, name: &str) -> bool {
    is_sub(meta) && meta.parent.as_deref() == Some(name) && !meta.state.is_live() && meta.state != Status::Lost && meta.received_at.is_none()
}

/// 対話を始めて、そこに入る。renew なら、動いている対話を終わらせて始め直す。
pub fn talk(name: &str, task: Option<u64>, renew: bool, json: bool) -> Result<()> {
    if state::env("MEME_FLOW_SESSION").is_some() {
        return Err(failed("Conversations are started by a person, not from inside a session."));
    }
    let config = config::load()?;
    config.parent(name)?;
    let state = State::locate()?;
    let lock = lock(&state, name)?;
    let mut parent = load(&state, name)?;
    let mut sessions = settled(&state, name)?;
    let started = match door(parent.running(&sessions), renew) {
        Door::Busy(meta) => {
            return Err(failed(format!("{} is running. Wait until it ends, or stop it: mflw parent stop {name}", meta.id)));
        }
        Door::Enter => None,
        door => {
            // 鍵を持ったまま終わらせるので、間に待ち行列のものは始まらない
            if let Door::Replace(meta) = door {
                let id = meta.id.clone();
                sub::halt(&state, &id)?;
                sessions = settled(&state, name)?;
            }
            parent.reset_hops();
            let created_at = clock::rfc3339(clock::now());
            let item = Item { id: String::new(), kind: Kind::Talk, task, file: None, subs: Vec::new(), hops: 0, created_at, from: None };
            let started = begin(&state, &config, name, &mut parent, &item, &sessions)?;
            save(&state, name, &parent)?;
            Some(started)
        }
    };
    drop(lock);
    let pane = parent.pane.as_deref().ok_or_else(|| failed(format!("{name} has no pane. Start again: mflw parent new {name}")))?;
    if json {
        println!("{}", json!({"started": started, "session": parent.session, "tmux": parent.tmux, "pane": pane}));
        return Ok(());
    }
    if let Some(id) = &started {
        println!("Started {id}");
    }
    if renew || !std::io::stdin().is_terminal() {
        println!("Enter it: mflw parent open {name}");
        return Ok(());
    }
    tmux::enter(pane)
}

pub fn stop(name: &str, json: bool) -> Result<()> {
    config::load()?.parent(name)?;
    let state = State::locate()?;
    let session = load(&state, name)?.session.map(|id| state.load(&id)).transpose()?.filter(|m| m.state.is_live() || m.state == Status::Lost);
    let stopped = session.map(|meta| sub::halt(&state, &meta.id)).transpose()?;
    let _lock = lock(&state, name)?;
    let mut parent = load(&state, name)?;
    if let Some(meta) = &stopped {
        parent.session.take_if(|session| *session == meta.id);
        save(&state, name, &parent)?;
    }
    if json {
        println!("{}", json!({"stopped": stopped, "waiting": parent.queue.len()}));
        return Ok(());
    }
    println!("{}", stopped.map_or_else(|| "Nothing is running.".into(), |meta| meta.row()));
    if !parent.queue.is_empty() {
        println!("{} waiting. They start with the next request: mflw parent run {name} --file PATH", parent.queue.len());
    }
    Ok(())
}

pub fn list(json: bool) -> Result<()> {
    let config = config::load()?;
    let state = State::locate()?;
    let all = state.sessions();
    let mut rows = Vec::new();
    for (name, settings) in &config.parents {
        let (parent, sessions) = (load(&state, name)?, sessions_of(&all, name));
        let last = sessions.iter().find(|m| !is_sub(m));
        let context = last.and_then(|m| std::fs::read_to_string(state.session(&m.id).ok()?.join("context.md")).ok());
        let warning = context.as_deref().and_then(context::warning);
        let status = parent.status(&sessions);
        if json {
            rows.push(json!({"name": name, "project": settings.project, "status": status, "task": last.and_then(|m| m.task), "waiting": parent.queue.len(),
                "session": last.map(|m| &m.id), "usage": last.and_then(|m| m.usage), "error": parent.error, "warning": warning}));
            continue;
        }
        let task = last.and_then(|m| m.task).map(|id| format!("  #{id}")).unwrap_or_default();
        let usage = last.and_then(|m| m.usage).map(|u| format!("  {}", u.text())).unwrap_or_default();
        println!("{name}  {status}{task}  {} waiting{usage}", parent.queue.len());
        reasons(&parent, &sessions).into_iter().chain(warning).for_each(|line| println!("  {line}"));
    }
    if json {
        println!("{}", Value::from(rows));
    } else if config.parents.is_empty() {
        println!("No parents. Add one: mflw parent add NAME --project PROJECT");
    }
    Ok(())
}

/// 人が見る必要がある理由。
fn reasons(parent: &Parent, sessions: &[Meta]) -> Vec<String> {
    let mut lines: Vec<_> = parent.error.iter().map(|error| format!("Cannot start what is waiting: {error}")).collect();
    if parent.next(sessions) == Next::NeedsYou {
        lines.push(format!("It woke up {HOPS} times without you. Your next request lets it go on."));
    }
    let last = sessions.iter().find(|m| !is_sub(m)).filter(|m| !m.state.is_live());
    lines.extend(last.and_then(|m| Some(format!("{}: {}", m.id, head(m.error.as_ref()?, 200)))));
    let unread = unread(sessions);
    lines.extend(unread.first().map(|m| format!("{} unread: {}", unread.len(), m.title)));
    lines
}

pub fn show(name: &str, session: Option<&str>, json: bool) -> Result<()> {
    config::load()?.parent(name)?;
    let state = State::locate()?;
    let (parent, sessions) = (load(&state, name)?, sessions_of(&state.sessions(), name));
    let mut own = sessions.iter().filter(|m| !is_sub(m));
    let chosen = match session {
        Some(id) => Some(own.find(|m| m.id == id).ok_or_else(|| failed(format!("{id} is not a session of {name}. List: mflw log sessions --parent {name}")))?),
        None => own.find(|m| !m.state.is_live()),
    };
    let report = chosen.and_then(|meta| sub::report(&state, meta));
    let titled = |item: &Item| match &item.file {
        Some(file) => first_line(&std::fs::read_to_string(file).unwrap_or_default()),
        None => entitled(item, "", &sessions),
    };
    if json {
        let queue: Vec<_> = parent.queue.iter().map(|item| json!({"id": item.id, "kind": item.kind, "task": item.task, "title": titled(item), "subs": item.subs, "created_at": item.created_at})).collect();
        println!("{}", json!({"name": name, "status": parent.status(&sessions), "running": parent.session, "session": chosen, "report": report, "queue": queue, "error": parent.error}));
        return Ok(());
    }
    println!("{name}  {}", parent.status(&sessions));
    reasons(&parent, &sessions).iter().for_each(|line| println!("  {line}"));
    sessions.iter().filter(|m| m.state.is_live()).for_each(|meta| println!("now: {}", meta.row()));
    if !parent.queue.is_empty() {
        println!("--- waiting ({})", parent.queue.len());
    }
    for item in &parent.queue {
        let task = item.task.map(|id| format!("  #{id}")).unwrap_or_default();
        println!("{}{task}  {}", item.id, titled(item));
    }
    // まだ読んでいないものが前にもあれば、続けて出す
    let older = unread(&sessions).into_iter().filter(|m| session.is_none() && chosen.is_some_and(|c| c.id != m.id));
    let shown: Vec<_> = chosen.into_iter().chain(older).collect();
    for (at, meta) in shown.iter().enumerate() {
        let heading = if at == 0 { "last session" } else { "\n--- also unread" };
        print!("--- {heading}\n{}\n{}", meta.row(), sub::outcome(meta, sub::report(&state, meta).as_deref()));
    }
    if shown.is_empty() {
        println!("No session has ended yet.");
    }
    // AI が読んでも、人が読んだことにはならない
    if state::env("MEME_FLOW_SESSION").is_none() {
        let now = clock::rfc3339(clock::now());
        shown.iter().filter(|m| !m.state.is_live() && m.state != Status::Lost).try_for_each(|meta| state.see(&meta.id, &now))?;
    }
    Ok(())
}

/// 次に渡すコンテクスト。Task の指定が無ければ、待ち行列の先頭のもの。
pub fn preview(name: &str, task: Option<u64>, json: bool) -> Result<()> {
    let config = config::load()?;
    let state = State::locate()?;
    config.parent(name)?;
    let (parent, sessions) = (load(&state, name)?, sessions_of(&state.sessions(), name));
    let item = parent.queue.first().filter(|item| task.is_none() || item.task == task);
    let built = build(&state, &config, name, item, task.or(item.and_then(|i| i.task)), &sessions)?;
    let warning = context::warning(&built.context);
    if json {
        println!("{}", json!({"context": built.context, "chars": built.context.chars().count(), "warning": warning}));
        return Ok(());
    }
    print!("{}", built.context);
    if let Some(warning) = warning {
        eprintln!("{warning}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::sample;

    fn sub(id: &str, state: Status) -> Meta {
        Meta { state, parent: Some("web".into()), parent_session: Some("s-p".into()), ..sample(id) }
    }

    fn own(state: Status) -> Meta {
        Meta { kind: "parent".into(), task: Some(7), parent: Some("web".into()), state, seen_at: Some("now".into()), ..sample("s-p") }
    }

    fn request(hops: u32) -> Item {
        let at = sample("s").started_at;
        Item { id: "q-r".into(), kind: Kind::Request, task: None, file: None, subs: Vec::new(), hops, created_at: at, from: None }
    }

    fn collected(parent: &Parent, sessions: &[Meta]) -> Parent {
        let mut parent = parent.clone();
        parent.collect(sessions, "q-1", "now");
        parent
    }

    #[test]
    fn a_parent_wakes_once_after_all_its_subs_ended() {
        let idle = Parent::default();
        let one_left = [sub("s-2", Status::Running), sub("s-1", Status::Succeeded), own(Status::Succeeded)];
        let waiting = collected(&idle, &one_left);
        assert!(waiting.queue.is_empty() && waiting.next(&one_left) == Next::Wait && waiting.status(&one_left) == "waiting");

        let ended = [sub("s-2", Status::Failed), sub("s-1", Status::Succeeded), own(Status::Succeeded)];
        // 2つの見届けるプロセスが、続けて同じことをする
        let woken = collected(&collected(&waiting, &ended), &ended);
        assert_eq!(woken.queue.len(), 1);
        let item = &woken.queue[0];
        assert_eq!((item.subs.join(" "), item.task, item.hops, item.from.as_deref()), ("s-1 s-2".into(), Some(7), 1, Some("s-p")));
        assert_eq!(woken.next(&ended), Next::Start(0));

        let read = ended.map(|m| Meta { received_at: Some("now".into()), ..m });
        assert!(collected(&woken, &read).queue.is_empty(), "reports that were read are not delivered again");
    }

    #[test]
    fn only_one_session_runs_and_the_rest_waits_in_order() {
        let parent = Parent { session: Some("s-p".into()), queue: vec![request(0)], ..Parent::default() };
        let busy = [sub("s-1", Status::Succeeded), own(Status::Running)];
        let parent = collected(&parent, &busy);
        assert_eq!((parent.queue.len(), parent.next(&busy), parent.status(&busy)), (2, Next::Wait, "running"));
        let free = [sub("s-1", Status::Succeeded), own(Status::Succeeded)];
        assert_eq!(parent.next(&free), Next::Start(0));
        // 先頭を始められなくても、次に進む
        assert_eq!(parent.next_but(&free, &["q-r".into()]), Next::Start(1));
        assert_eq!(parent.next_but(&free, &["q-r".into(), "q-1".into()]), Next::Wait);
    }

    #[test]
    fn a_conversation_is_entered_replaced_or_refused() {
        let talk = Meta { mode: session::TALK.into(), ..own(Status::Running) };
        let once = own(Status::Running);
        assert_eq!([door(None, false), door(None, true)], [Door::Start, Door::Start]);
        assert_eq!([door(Some(&talk), false), door(Some(&talk), true)], [Door::Enter, Door::Replace(&talk)]);
        assert_eq!([door(Some(&once), false), door(Some(&once), true)], [Door::Busy(&once), Door::Busy(&once)]);

        // 対話の間に届いたものは、終わってから始まる
        let parent = Parent { session: Some("s-p".into()), queue: vec![request(0)], ..Parent::default() };
        let talking = [talk.clone()];
        assert_eq!((parent.next(&talking), parent.status(&talking)), (Next::Wait, "talking"));
        assert_eq!(parent.next(&[Meta { state: Status::Succeeded, ..talk }]), Next::Start(0));
    }

    #[test]
    fn a_report_is_held_while_a_later_sub_runs_but_a_request_is_not() {
        let first = [sub("s-1", Status::Succeeded), own(Status::Running)];
        let mut parent = collected(&Parent::default(), &first);
        let later = [sub("s-2", Status::Running), sub("s-1", Status::Succeeded), own(Status::Succeeded)];
        parent = collected(&parent, &later);
        assert_eq!((parent.queue.len(), parent.next(&later)), (1, Next::Wait));
        parent.queue.push(request(0));
        assert_eq!(parent.next(&later), Next::Start(1));
        let all = [sub("s-2", Status::Succeeded), sub("s-1", Status::Succeeded), own(Status::Succeeded)];
        assert_eq!(collected(&parent, &all).queue[0].subs, ["s-1", "s-2"]);
    }

    #[test]
    fn waking_up_by_itself_has_a_limit_until_a_person_asks() {
        let ended = [sub("s-1", Status::Succeeded), own(Status::Succeeded)];
        let after = |hops| collected(&Parent { hops, ..Parent::default() }, &ended);
        assert_eq!(after(HOPS - 2).next(&ended), Next::Start(0));
        let mut parent = after(HOPS - 1);
        assert_eq!((parent.next(&ended), parent.status(&ended)), (Next::NeedsYou, "needs you"));
        parent.reset_hops();
        assert_eq!((parent.next(&ended), parent.hops), (Next::Start(0), 0));
    }

    #[test]
    fn failures_ask_for_a_person_and_a_stop_does_not() {
        let status = |parent: &Parent, state| parent.status(&[own(state)]);
        let idle = Parent::default();
        assert_eq!([Status::Failed, Status::Lost, Status::Stopped, Status::Succeeded].map(|s| status(&idle, s)), ["needs you", "needs you", "idle", "idle"]);
        let stuck = Parent { error: Some("mgtd failed".into()), ..idle };
        assert_eq!(status(&stuck, Status::Succeeded), "needs you");
        assert!(reasons(&stuck, &[own(Status::Succeeded)])[0].ends_with("mgtd failed"));
    }

    #[test]
    fn an_unread_report_asks_for_a_person_once_nothing_is_running() {
        let parent = Parent::default();
        let new = |id: &str| Meta { id: id.into(), seen_at: None, ..own(Status::Succeeded) };
        let ids = |sessions: &[Meta]| unread(sessions).iter().map(|m| m.id.clone()).collect::<Vec<_>>();
        assert_eq!((parent.status(&[new("s-1")]), parent.status(&[own(Status::Succeeded)])), ("needs you", "idle"));
        assert_eq!(parent.status(&[sub("s-2", Status::Running), new("s-p")]), "waiting");

        // sub に頼んで終わり、報告で起きた続きがある
        let next = Meta { parent_session: Some("s-p".into()), ..new("s-3") };
        assert_eq!(ids(&[next.clone(), sub("s-2", Status::Succeeded), new("s-p")]), ["s-3"]);
        // 別の依頼の報告は、どちらも残る
        assert_eq!(ids(&[new("s-2"), new("s-1")]), ["s-2", "s-1"]);
        let talk = Meta { mode: session::TALK.into(), ..new("s-1") };
        assert!(ids(&[talk, Meta { state: Status::Stopped, ..new("s-1") }]).is_empty());

        let seen = glance(&parent, &[next, sub("s-2", Status::Succeeded)]);
        assert_eq!((seen.status, seen.subs.len(), seen.task, seen.reasons.len()), ("needs you", 1, Some(7), 1));
        assert_eq!(seen.since, clock::parse("2027-01-02T06:10:51Z"));
    }

    #[test]
    fn the_last_session_of_the_same_task_comes_first() {
        let (a, b) = (Meta { task: Some(1), ..sample("s-2") }, Meta { task: Some(2), ..sample("s-1") });
        let past = [&a, &b];
        let id = |task| latest(&past, task).map(|m| m.id.as_str());
        assert_eq!([id(Some(2)), id(Some(3)), id(None)], [Some("s-1"), Some("s-2"), Some("s-2")]);
        assert_eq!(first_line("# 目的\n\n- 集計を直す\n"), "集計を直す");
        assert_eq!(first_line("# 集計を直す\n"), "集計を直す");
    }

    #[test]
    fn a_parent_is_saved_and_an_unknown_one_starts_empty() {
        let dir = tempfile::tempdir().unwrap();
        let state = State { root: dir.path().into() };
        let mut parent = load(&state, "web").unwrap();
        assert_eq!((parent.tmux.as_str(), &parent.session), ("mf-web", &None));
        parent.queue.push(request(3));
        save(&state, "web", &parent).unwrap();
        assert_eq!(load(&state, "web").unwrap(), parent);
    }
}
