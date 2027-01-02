//! 画面。tmux の専用セッションに、左の一覧(ui)と右の会話(placeholder)を並べる。
//!
//! 入力と描画は1つのスレッドで行い、DB の照会と tmux の操作は、それぞれ別のスレッドに頼む。
//! 画面の状態(app, chat)は、頼むことを並べて結果を受け取るだけで、DB にも tmux にも触らない。

mod app;
mod canvas;
mod chat;
mod draw;
mod form;
mod list;
mod subs;
mod text;
mod tmux;
mod transcript;

#[cfg(test)]
mod tests;

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::{self, IsTerminal};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread;
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::crossterm::terminal;

use crate::cli::{self, Look, PARENT_PERMISSIONS};
use crate::config::{Config, Paths, Project};
use crate::external::command::which;
use crate::external::product::Homes;
use crate::external::{self, Open, Opened, Provider, Which, locks, succeed};
use crate::manager;
use crate::store::external::External;
use crate::store::view::Seen;
use crate::store::{Agent, NewMaster, Send, Sent, Store};
use crate::types::{Applies, Channel, Error, Principal, Result, Role, now_ms};
use app::{App, Detail, Did, Do};
use canvas::{Paper, Terminal};
use chat::{Chat, Feed, Mode};
use list::{Product, Records};
use tmux::{Focus, Layout, Target, Tmux};
use transcript::Reader;

/// DB が変わったかを見に行く間隔。見るのは変更の番号だけで、変わっていなければ読まない。
const WATCH: Duration = Duration::from_millis(50);
/// 変わっていなくても読み直す間隔。経過の表示と、管理プロセスが落ちたことは、DB に現れない。
const RELOAD: Duration = Duration::from_millis(900);
/// tmux の配置を見に行く間隔。
const LOOK: Duration = Duration::from_millis(300);
/// 選んでいる行を移した後、右を切り替えるまでの間隔。続けて移っている間は切り替えない。
const SETTLE: Duration = Duration::from_millis(40);
/// 行を移るキーが途切れてから、止めていた並べ替えを行うまでの間隔。
const REST: Duration = Duration::from_millis(1000);
/// 右の画面が、出す相手を確かめる間隔。
const AIM: Duration = Duration::from_millis(30);

/// 左の画面で選んでいたもの。
const VIEW: &str = "tui";

// ---------- 入口 ----------

/// 画面を開く。専用のセッションが無ければ作り、いまの端末をそこへ移す。tmux の外なら、つなぐ。
/// 管理プロセスが止まっていれば、起動する。起動できなくても画面は開き、閉じた後の端末に理由を出す。
pub fn open(paths: &Paths) -> Result<()> {
    let tmux = Tmux::here();
    if tmux.outside() && terminal_only().is_err() {
        return Err(Error::forbidden("There is no terminal here to show the screen in. Open a terminal, then run: meme-flow"));
    }
    if which("tmux").is_none() {
        return Err(Error::unavailable("tmux is not installed. Install it (brew install tmux), then run meme-flow again"));
    }
    if !tmux.outside() && !tmux.shown() {
        return Err(Error::unavailable("No terminal is showing the tmux this was run from, so there is no screen to switch. Open a terminal, then run: meme-flow"));
    }
    // 記録を開けなければ、画面を作る前に、この端末に理由を出す
    let store = Store::open(paths).map_err(|e| {
        // 版の違いなら、することは理由の中にある
        let next = if ["unsupported", "conflict"].contains(&e.code) { "" } else { ". Repair or move the file, then run meme-flow again" };
        Error { message: format!("Could not open {}: {}{next}", paths.db().display(), e.message), ..e }
    })?;
    if let Ok(folder) = std::env::current_dir() {
        tmux::write_from(paths, &folder)?;
    }
    tmux.prepare(paths, &std::env::current_exe()?)?;
    let started = manager::start(paths, &store);
    drop(store);
    tmux.enter()?;
    started.map(drop).map_err(|e| Error { message: format!("{}. Nothing runs until you start it: meme-flow manager start", e.message), ..e })
}

/// 開いている画面の、左と右のプログラムを、いまの版で起動し直す。
pub fn reload(paths: &Paths) -> Result<()> {
    Tmux::here().reload(paths, &std::env::current_exe()?)
}

/// 左の画面を、この端末に描く。
pub fn ui(paths: &Paths) -> Result<()> {
    terminal_only()?;
    let (out, inbox) = channel();
    let (want, wants) = channel();
    let (right, rights) = channel();
    let turn = Arc::new(AtomicU64::new(0));
    let tmux = Tmux::default();

    let view = Store::open(paths)?.view(VIEW)?;
    let mut app = App::new(paths.clone(), view.as_deref());
    spawn(&out, { let paths = paths.clone(); move |out| watch_records(&paths, &out, &wants) });
    let (write, writes) = channel();
    spawn(&out, { let paths = paths.clone(); move |out| write_records(&paths, &tmux, &out, &writes) });
    spawn(&out, { let (paths, tmux, turn) = (paths.clone(), tmux, turn.clone()); move |out| move_panes(&paths, &tmux, &turn, &out, &rights) });
    spawn(&out, { let (tmux, turn) = (tmux, turn.clone()); move |out| look(&tmux, &turn, &out) });
    if let Some(prefix) = tmux.prefix() {
        app.prefix = prefix;
    }
    let _terminal = Terminal::enter()?;
    spawn(&out, read_keys);

    let mut paper = Paper::default();
    let mut pressed = Instant::now();
    loop {
        for todo in std::mem::take(&mut app.todo) {
            turn.store(app.turn, Ordering::Relaxed);
            let _ = match todo {
                Do::Refresh => want.send(Want::Now).is_ok(),
                Do::Detail { agent, full } => want.send(Want::Detail(agent, full)).is_ok(),
                Do::SaveView(_) | Do::Create { .. } | Do::Parent(_) | Do::Stop { .. } | Do::Resume { .. } | Do::Rename(_) | Do::Select(_) => write.send(todo).is_ok(),
                Do::Master | Do::Fork { .. } | Do::Rotate { .. } | Do::Move { .. } | Do::Ack { .. } => write.send(todo).is_ok(),
                todo => right.send(todo).is_ok(),
            };
        }
        turn.store(app.turn, Ordering::Relaxed);
        let (columns, rows) = terminal::size()?;
        paper.show(draw::draw(&mut app, columns, rows), None, &mut io::stdout().lock())?;

        let first = if app.unsettled() {
            match inbox.recv_timeout(SETTLE.saturating_sub(pressed.elapsed())) {
                Err(RecvTimeoutError::Timeout) => {
                    app.settle();
                    continue;
                }
                other => other.ok(),
            }
        } else if app.moving {
            match inbox.recv_timeout(REST.saturating_sub(pressed.elapsed())) {
                Err(RecvTimeoutError::Timeout) => {
                    app.rest();
                    continue;
                }
                other => other.ok(),
            }
        } else {
            inbox.recv().ok()
        };
        let Some(first) = first else { return Ok(()) };
        // 溜まっているものをまとめて扱ってから描く
        for message in std::iter::once(first).chain(inbox.try_iter().take(200)) {
            match message {
                Msg::Key(key) => {
                    pressed = Instant::now();
                    app.key(key);
                }
                Msg::Paste(text) => app.paste(&text),
                Msg::Resized => paper.forget(),
                Msg::Records(records) => app.on_records(*records),
                Msg::Detail(agent, detail) => app.on_detail(agent, *detail),
                Msg::Layout(layout, turn) => app.on_layout(layout, turn),
                Msg::Done(did) => app.on_done(did),
                Msg::Problem(text) => app.message = text,
                Msg::Feed(_) | Msg::Sent(..) | Msg::Answered(..) => {}
            }
        }
    }
}

/// 右の会話の画面を、この端末に描く。
pub fn placeholder(paths: &Paths) -> Result<()> {
    terminal_only()?;
    let (out, inbox) = channel();
    let (load, loads) = channel();
    let (write, writes) = channel();
    drop(Store::open(paths)?);
    spawn(&out, { let paths = paths.clone(); move |out| watch_talk(&paths, &out, &loads) });
    spawn(&out, { let paths = paths.clone(); move |out| write_talk(&paths, &out, &writes) });
    let _terminal = Terminal::enter()?;
    spawn(&out, read_keys);

    let (mut chat, mut paper) = (Chat::default(), Paper::default());
    let (mut pressed, mut typed) = (Instant::now(), false);
    let aim = |chat: &mut Chat| {
        if let Some((agent, inside)) = tmux::read_target(paths) {
            chat.aim(&agent, inside);
        }
    };
    loop {
        aim(&mut chat);
        if typed && pressed.elapsed() > Duration::from_millis(300) {
            typed = false;
            chat.keep();
        }
        for todo in std::mem::take(&mut chat.todo) {
            let _ = match todo {
                chat::Do::Load { agent, limit } => load.send((agent, limit)).is_ok(),
                todo => write.send(todo).is_ok(),
            };
        }
        let (columns, rows) = terminal::size()?;
        let (buf, cursor) = chat.draw(columns, rows);
        paper.show(buf, cursor, &mut io::stdout().lock())?;

        let first = match inbox.recv_timeout(AIM) {
            Ok(first) => first,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        };
        for message in std::iter::once(first).chain(inbox.try_iter().take(200)) {
            if matches!(message, Msg::Key(_) | Msg::Paste(_)) {
                // 左で相手を変えた直後のキーが、前の相手に入らないようにする
                aim(&mut chat);
                (pressed, typed) = (Instant::now(), true);
            }
            match message {
                Msg::Key(key) => chat.key(key),
                Msg::Paste(text) => chat.paste(&text),
                Msg::Resized => paper.forget(),
                Msg::Feed(feed) => chat.on_feed(*feed),
                Msg::Sent(agent, result) => chat.on_sent(&agent, result),
                Msg::Answered(event, result) => chat.on_answered(&event, result),
                _ => {}
            }
        }
    }
}

/// 本人の端末でだけ動かす。ここからの入力は、本人のものとして記録するため。
fn terminal_only() -> Result<()> {
    if io::stdin().is_terminal() && io::stdout().is_terminal() { Ok(()) } else { Err(Error::forbidden("Run this in a terminal")) }
}

// ---------- 裏のスレッド ----------

enum Msg {
    Key(KeyEvent),
    Paste(String),
    Resized,
    Records(Box<Records>),
    Detail(String, Box<Detail>),
    Layout(Layout, u64),
    Done(Did),
    Problem(String),
    Feed(Box<Feed>),
    Sent(String, std::result::Result<String, String>),
    /// 承認か拒否の結果。相手は、承認を求めたイベント
    Answered(String, std::result::Result<String, String>),
}

enum Want {
    Now,
    Detail(String, bool),
}

fn spawn(out: &Sender<Msg>, work: impl FnOnce(Sender<Msg>) + std::marker::Send + 'static) {
    let out = out.clone();
    thread::spawn(move || work(out));
}

fn read_keys(out: Sender<Msg>) {
    while let Ok(event) = event::read() {
        let message = match event {
            Event::Key(key) if key.kind != KeyEventKind::Release => Msg::Key(key),
            Event::Paste(text) => Msg::Paste(text),
            Event::Resize(..) => Msg::Resized,
            _ => continue,
        };
        if out.send(message).is_err() {
            return;
        }
    }
}

/// 会話の名前などと、subs を、記録から読むもの。
struct Readers {
    info: Reader,
    subs: subs::Reader,
}

impl Readers {
    fn new(homes: Homes, workflow: PathBuf) -> Readers {
        Readers { info: Reader::new(homes.clone()), subs: subs::Reader::new(homes, workflow) }
    }
}

fn read_records(paths: &Paths, store: &Store, reader: &mut Readers) -> Result<Records> {
    let at = now_ms();
    let look = Look { manager: manager::status(paths, store)?, sessions: external::observe(store)?, states: HashMap::new() };
    let mut seen = store.overview()?;
    let mut products: HashMap<String, Product> = seen.iter_mut().filter_map(|s| Some((s.agent.id.clone(), as_seen(s, &look)?))).collect();
    for product in products.values_mut() {
        if let Some(id) = &product.conversation {
            product.info = reader.info.read(product.provider, id);
        }
    }
    let parents: Vec<_> = products.iter().filter_map(|(agent, p)| Some((agent.clone(), p.provider, p.conversation.clone()?))).collect();
    let subs = reader.subs.read(&parents);
    let master = seen.iter().find(|s| s.agent.role == Role::Master && s.agent.transferred_to.is_none());
    let calls = master.map(|m| store.called(&m.agent.id)).transpose()?.unwrap_or_default();
    Ok(Records { calls, products, subs, moved: store.shown_under()?, seen, config: Config::load(paths), manager: look.manager.running(), waits: store.waits()?, holders: store.holders()?, from: tmux::read_from(paths), at })
}

/// 製品の CLI で動く親なら、記録の状態を、いま見えた状態に替える。管理プロセスが居なくても、分からなくはならない。
fn as_seen(seen: &mut Seen, look: &Look) -> Option<Product> {
    let product = Product::of(&seen.agent, look)?;
    (seen.agent.state, seen.unwatched) = (look.state(&seen.agent), false);
    Some(product)
}

fn read_detail(store: &Store, agent: &str, full: bool) -> Result<Detail> {
    Ok(Detail { situation: Some(store.situation(agent)?), talk: if full { Some(store.talk(agent, 200)?) } else { None } })
}

/// DB が変わったら、一覧と、選んでいるものの記録を読む。
fn watch_records(paths: &Paths, out: &Sender<Msg>, wants: &Receiver<Want>) {
    let mut store: Option<Store> = None;
    let (mut version, mut read, mut detail): (i64, Option<Instant>, Option<(String, bool)>) = (0, None, None);
    let (mut alone, mut kept) = (false, Instant::now());
    let mut reader = Readers::new(Homes::from_env(), subs::workflow_db());
    loop {
        let (mut now, mut asked) = (false, false);
        let first = match wants.recv_timeout(WATCH) {
            Ok(want) => Some(want),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        // 続けて移っている間は、最後に選んだものだけを読む
        for want in first.into_iter().chain(wants.try_iter()) {
            match want {
                Want::Now => now = true,
                Want::Detail(agent, full) => (detail, asked) = (Some((agent, full)), true),
            }
        }
        let mut step = || -> Result<()> {
            if store.is_none() {
                store = Some(Store::open(paths)?);
            }
            let Some(store) = &mut store else { return Ok(()) };
            if alone && kept.elapsed() >= external::KEEP {
                kept = Instant::now();
                external::keep_up(store)?; // 管理プロセスが居ない間は、画面が代わりに写す
            }
            let seen = store.version()?;
            let changed = seen != version;
            if now || changed || read.is_none_or(|r| r.elapsed() >= RELOAD) {
                let records = read_records(paths, store, &mut reader)?;
                alone = !records.manager;
                (version, read) = (seen, Some(Instant::now()));
                let _ = out.send(Msg::Records(Box::new(records)));
            }
            if let Some((agent, full)) = detail.as_ref().filter(|_| asked || changed) {
                let _ = out.send(Msg::Detail(agent.clone(), Box::new(read_detail(store, agent, *full)?)));
            }
            Ok(())
        };
        if let Err(e) = step() {
            let _ = out.send(Msg::Problem(e.message));
            thread::sleep(RELOAD);
        }
    }
}

/// 記録を変える操作。頼まれた順に行い、済んだら、変わった後の一覧を結果より先に渡す。
fn write_records(paths: &Paths, tmux: &Tmux, out: &Sender<Msg>, jobs: &Receiver<Do>) {
    let (mut store, me) = (None, Principal::Human);
    let mut reader = Readers::new(Homes::from_env(), subs::workflow_db());
    for job in jobs.iter() {
        let mut work = || -> Result<Option<Did>> {
            if store.is_none() {
                store = Some(Store::open(paths)?);
            }
            let Some(store) = store.as_mut() else { return Ok(None) };
            Ok(match &job {
                Do::SaveView(view) => {
                    store.save_view(VIEW, view)?;
                    None
                }
                Do::Select(agent) => {
                    store.select(agent)?;
                    None
                }
                Do::Rename(project) => {
                    store.project_id(project)?;
                    None
                }
                Do::Ack { agent, through } => {
                    store.ack(&me, agent, *through)?;
                    None
                }
                Do::Create { project, start, cwd, model } => {
                    if !cwd.is_dir() {
                        return Err(Error::unavailable(format!("Directory not found: {}", crate::config::short_path(cwd))));
                    }
                    Some(match start {
                        Some(provider) => {
                            let ask = Open { project, provider: *provider, which: Which::New, model: Some(model.as_str()).filter(|m| !m.is_empty()), cwd: Some(cwd) };
                            opened(tmux, &cli::open_session(paths, store, &me, &ask)?, Some(&project.name), String::new())?
                        }
                        None => {
                            let model = Config::load(paths).choose_model(project, None)?;
                            native(store.create_parent(&me, project, &model, cwd, &PARENT_PERMISSIONS)?.id, Some(&project.name), String::new())
                        }
                    })
                }
                Do::Parent(project) => {
                    let ask = Open { project, provider: cli::DEFAULT, which: Which::Last, model: None, cwd: None };
                    Some(opened(tmux, &cli::open_session(paths, store, &me, &ask)?, Some(&project.name), String::new())?)
                }
                Do::Master => Some(match cli::open_master(paths, store, &me, None)? {
                    (_, _, Some(new)) => opened(tmux, &new, Some(list::MASTER), String::new())?,
                    (master, ..) => native(master.id, Some(list::MASTER), String::new()),
                }),
                Do::Fork { agent, title, project, model } | Do::Rotate { agent, title, project, model } => {
                    let rotating = matches!(job, Do::Rotate { .. });
                    let said = format!("{} \"{title}\"", if rotating { "Rotated" } else { "Forked" });
                    let Some(provider) = cli::product(&store.agent(agent)?) else {
                        let new = if rotating { rotate(store, agent, project, model)? } else { store.fork(&me, agent, model)?.id };
                        follow(store, agent, &new)?;
                        return Ok(Some(native(new, None, said)));
                    };
                    let place = RefCell::new(None);
                    let start = |store: &mut Store, new: &Agent| {
                        follow(store, agent, &new.id)?;
                        let ask = Open { project, provider, which: Which::Agent(&new.id), model: None, cwd: None };
                        *place.borrow_mut() = Some(cli::open_session(paths, store, &me, &ask)?);
                        Ok(())
                    };
                    if rotating {
                        tmux.restore()?;
                        succeed::rotate(store, &me, agent, project, model, &start)?;
                    } else {
                        succeed::fork(store, &me, agent, project, model, &start)?;
                    }
                    place.take().map(|new| opened(tmux, &new, None, said)).transpose()?
                }
                Do::Stop { agent, title } => {
                    let done = match cli::product(&store.agent(agent)?) {
                        Some(_) => tmux.restore().and_then(|()| cli::stop(store, &me, agent)).map_err(|e| Error { message: format!("Could not close \"{title}\": {}", e.message), ..e }),
                        None => cli::stop(store, &me, agent),
                    };
                    done.map(|()| Some(Did::Said(format!("Closed \"{title}\""))))?
                }
                Do::Resume { agent } => {
                    let conversation = store.external(agent)?.filter(|e| e.provider == Provider::Codex).and_then(|e| e.conversation);
                    if conversation.is_some_and(|c| locks::in_desktop(&Homes::from_env().codex, &c)) {
                        return Err(Error::conflict("This session is open in Codex Desktop. Close it there, then press r"));
                    }
                    if cli::product(&store.agent(agent)?).is_some() {
                        tmux.restore()?; // 前の出力が残っているペインは、開き直すと閉じる
                    }
                    Some(match cli::resume(paths, store, &me, agent)? {
                        Some(new) => opened(tmux, &new, None, String::new())?,
                        // 担当と native には、製品の画面が無い
                        None => native(agent.clone(), None, String::new()),
                    })
                }
                Do::Move { agent, project } => {
                    let (_, written) = cli::show_under(paths, &Config::load(paths), || Ok(me.clone()), agent, project.as_deref()).map_err(|e| Error { message: format!("Could not move: {}", e.message), ..e })?;
                    Some(Did::Moved { agent: agent.clone(), asked: project.clone(), written: written.map(String::from) })
                }
                _ => None,
            })
        };
        let opening = matches!(job, Do::Create { .. } | Do::Parent(_) | Do::Master | Do::Fork { .. } | Do::Rotate { .. } | Do::Resume { .. });
        let did = work().unwrap_or_else(|e| Some(if opening { Did::NotOpened(e.message) } else { Did::Said(e.message) }));
        if let Some(did) = did {
            if let Some(records) = store.as_ref().and_then(|s| read_records(paths, s, &mut reader).ok()) {
                let _ = out.send(Msg::Records(Box::new(records)));
            }
            let _ = out.send(Msg::Done(did));
        }
    }
}

/// 管理プロセスが動かす会話を開いた。右には、記録の会話を出す。
fn native(agent: String, group: Option<&str>, said: String) -> Did {
    Did::Opened { agent, pane: String::new(), group: group.map(String::from), said }
}

/// 製品の会話を開いた。右に出せるのは、この画面と同じ tmux サーバーにあるペインだけ。
fn opened(tmux: &Tmux, new: &Opened, group: Option<&str>, said: String) -> Result<Did> {
    let Some(place) = &new.seen.place else { return Err(Error::unavailable("The session was opened, but its tmux pane was not found")) };
    if place.socket != tmux.socket() {
        return Err(Error::unavailable(format!("The session was opened in another tmux server ({})", place.socket)));
    }
    Ok(Did::Opened { agent: new.agent.id.clone(), pane: place.pane.clone(), group: group.map(String::from), said })
}

/// 一覧での所属を変えてあった会話の後継は、同じ Project の下に出す。
fn follow(store: &mut Store, from: &str, to: &str) -> Result<()> {
    let Some(name) = store.shown_under()?.remove(from) else { return Ok(()) };
    store.show_under(&Principal::Human, to, Some(&name))
}

/// native の新しい会話を作り、元の仕事を引き継がせる。引き継げなければ、元のまま何も残らない。
fn rotate(store: &mut Store, from: &str, project: &Project, model: &str) -> Result<String> {
    let me = Principal::Human;
    let done = match store.agent(from)?.role {
        Role::Master => store.replace_master(&me, from, &NewMaster { project: project.clone(), provider: None, model: model.into() }),
        _ => store.replace_parent(&me, from, model),
    };
    done.map(|new| new.id).map_err(|why| Error { message: format!("{}. Not rotated", why.message), ..why })
}

fn look(tmux: &Tmux, turn: &AtomicU64, out: &Sender<Msg>) {
    loop {
        let before = turn.load(Ordering::Relaxed);
        if let Some(layout) = tmux.read()
            && out.send(Msg::Layout(layout, before)).is_err()
        {
            return;
        }
        thread::sleep(LOOK);
    }
}

/// 古い一覧から頼まれても、いま同じ親の会話があるペインだけを動かす。
fn with_current_pane<T>(
    target: &Target,
    observe: impl FnOnce(&str) -> Result<Option<(External, external::Seen)>>,
    socket: impl FnOnce() -> String,
    action: impl FnOnce() -> Result<T>,
) -> Result<T> {
    if !target.agent.is_empty() && !target.pane.is_empty() {
        let missing = || Error::unavailable("This session is not in a tmux pane");
        let socket = socket();
        let (record, seen) = observe(&target.agent)?.ok_or_else(missing)?;
        if !seen.place.as_ref().is_some_and(|place| place.pane == target.pane && place.socket == socket) {
            return Err(missing());
        }
        if seen.different_conversation(&record) {
            return Err(Error::conflict(external::DIFFERENT_CONVERSATION));
        }
        if record.conversation.is_some() && seen.conversation.is_none() && seen.status != external::Status::Ended {
            return Err(Error::unavailable("Could not verify which conversation is open in this pane"));
        }
    }
    action()
}

/// 右のペインを動かす操作。頼まれた順に行う。
fn move_panes(paths: &Paths, tmux: &Tmux, turn: &AtomicU64, out: &Sender<Msg>, jobs: &Receiver<Do>) {
    let observe = |agent: &str| external::observe_one(&Store::open_to_read(paths)?, agent);
    let socket = || tmux.socket();
    let show = |target: &Target, focus| with_current_pane(target, observe, socket, || tmux.show(paths, target, focus));
    for job in jobs.iter() {
        let before = turn.load(Ordering::Relaxed);
        let said = |result: Result<()>| result.err().map(|e| Did::Said(e.message));
        let did = match job {
            Do::Show(target) => Some(match show(&target, Focus::Keep) {
                Ok(inside) => Did::Shown { inside, turn: before },
                Err(e) => Did::Said(e.message),
            }),
            Do::Enter(target) => Some(Did::Entered(show(&target, Focus::Enter).map_err(|e| e.message))),
            Do::Restore => said(tmux.restore()),
            Do::Leave(Some(target)) => said(with_current_pane(&target, observe, socket, || tmux.leave(Some(&target.pane)))),
            Do::Leave(None) => said(tmux.leave(None)),
            Do::FocusList => {
                tmux.focus_list();
                None
            }
            Do::Fit => {
                tmux.read().iter().for_each(|lay| tmux.fit(lay));
                None
            }
            Do::Kill(panes) => {
                tmux.kill(&panes);
                None
            }
            Do::ClosePane(pane) => {
                let closed = tmux.restore().is_ok() && tmux.kill(&[pane]);
                Some(Did::Said(if closed { "Closed the pane" } else { "Could not close the pane" }.into()))
            }
            Do::Adopt(target) => {
                tmux.read().iter().for_each(|lay| tmux.adopt(lay, &target));
                None
            }
            Do::Notify(text) => {
                tmux.notify(&text);
                None
            }
            Do::Codex { conversation, target, refused } => Some(Did::Entered(with_current_pane(&target, observe, socket, || match refused {
                _ if locks::in_desktop(&Homes::from_env().codex, &conversation) => Err(Error::unavailable(if open_desktop(&conversation) { "" } else { "Could not open the session" })),
                Some(why) => Err(Error::unavailable(why)),
                None => tmux.show(paths, &target, Focus::Enter),
            }).map_err(|e| e.message))),
            Do::Type(keys) => {
                tmux.type_keys(&keys.iter().filter_map(key_name).collect::<Vec<_>>());
                None
            }
            Do::Requests => Some(Did::Requests(tmux.requests())),
            Do::Beside { key, origin, target, folder } => Some(beside(tmux, key, &origin, target, folder)),
            Do::Vim { target, folder, file } => Some(Did::Beside(open_tool(tmux, &target, "vim", &folder, &["--".into(), file]).map_err(|e| e.message))),
            _ => None,
        };
        if let Some(did) = did {
            let _ = out.send(Msg::Done(did));
        }
    }
}

/// tmux の send-keys に渡す名前。真なら、文字のまま送る。
fn key_name(key: &KeyEvent) -> Option<(bool, String)> {
    let named = |name: &str| Some((false, if key.modifiers.contains(KeyModifiers::ALT) { format!("M-{name}") } else { name.to_string() }));
    match key.code {
        KeyCode::Char(c) if key.modifiers.contains(KeyModifiers::CONTROL) => named(&format!("C-{c}")),
        KeyCode::Char(c) => Some((true, c.to_string())),
        KeyCode::Enter => named("Enter"),
        KeyCode::Backspace => named("BSpace"),
        KeyCode::Delete => named("DC"),
        KeyCode::Tab => named("Tab"),
        KeyCode::Left => named("Left"),
        KeyCode::Right => named("Right"),
        KeyCode::Up => named("Up"),
        KeyCode::Down => named("Down"),
        KeyCode::Home => named("Home"),
        KeyCode::End => named("End"),
        _ => None,
    }
}

/// Codex Desktop で会話を開くときの URL。
fn desktop_url(id: &str) -> String {
    format!("codex://threads/{id}")
}

/// Codex Desktop で、その会話を開く。
fn open_desktop(id: &str) -> bool {
    Command::new("open").arg(desktop_url(id)).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

fn open_tool(tmux: &Tmux, target: &Target, tool: &str, folder: &str, args: &[String]) -> Result<()> {
    let found = std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|d| d.join(tool).is_file()));
    if !found {
        return Err(Error::unavailable(format!("{tool} is not installed")));
    }
    let command: Vec<String> = std::iter::once(tool.to_string()).chain(args.iter().cloned()).collect();
    let title = tmux::side_title(tool, folder, tmux::checkout(folder).as_ref());
    tmux.open_side(target, tool, "", folder, &title, &command)
}

/// prefix の後の t / e / s / v。選んでいる会話の隣に、tig / vim / シェルを開く。
fn beside(tmux: &Tmux, key: char, origin: &str, target: Target, folder: String) -> Did {
    // 隣のシェルで押したときは、そのシェルの居る場所で開く
    let here = tmux.read().and_then(|l| l.pane(origin).filter(|p| p.side == "shell").map(|p| p.path.clone()));
    let folder = here.unwrap_or(folder);
    let fail = |why: String| Did::Beside(Err(why));
    if !std::path::Path::new(&folder).is_dir() {
        return fail(format!("Directory not found: {}", crate::config::short_path(std::path::Path::new(&folder))));
    }
    let checkout = tmux::checkout(&folder);
    let done = match (key, &checkout) {
        ('s' | 'v', _) => tmux.open_side(&target, "shell", if key == 's' { "-v" } else { "-h" }, &folder, &tmux::side_title("shell", &folder, checkout.as_ref()), &[]),
        (_, None) => return fail("Not a git repository".into()),
        ('t', _) => open_tool(tmux, &target, "tig", &folder, &["status".into()]),
        ('e', Some(c)) => match tmux::changed_files(&c.top) {
            None => return fail("Could not read the changed files".into()),
            Some(files) if files.is_empty() => return fail(format!("No changed files in {}", c.top.rsplit('/').next().unwrap_or(&c.top))),
            Some(files) if files.len() == 1 => open_tool(tmux, &target, "vim", &folder, &["--".into(), format!("{}/{}", c.top, files[0])]),
            Some(files) => return Did::Files { target, folder, top: c.top.clone(), files },
        },
        _ => return fail(format!("Unknown key: {key}")),
    };
    Did::Beside(done.map_err(|e| e.message))
}

fn read_feed(paths: &Paths, store: &Store, agent: &str, limit: i64) -> Result<Feed> {
    let at = now_ms();
    let manager = manager::status(paths, store)?;
    let running = manager.running();
    let mut seen = store.overview()?.into_iter().find(|s| s.agent.id == agent);
    let product = match &mut seen {
        Some(seen) if cli::product(&seen.agent).is_some() => as_seen(seen, &Look { manager, sessions: external::observe(store)?, states: HashMap::new() }),
        _ => None,
    };
    Ok(Feed {
        agent: agent.to_string(),
        seen,
        product,
        titles: store.titles()?,
        talk: store.talk(agent, limit)?,
        questions: store.open_questions(agent)?,
        approvals: store.open_approvals(agent)?,
        open: store.requests(agent)?.into_iter().rev().filter(|r| !r.state.finished()).collect(),
        own: store.own_events(agent, 5)?,
        manager: running,
        draft: store.view(&draft_name(agent))?,
        limit,
        at,
    })
}

fn draft_name(agent: &str) -> String {
    format!("draft:{agent}")
}

fn watch_talk(paths: &Paths, out: &Sender<Msg>, loads: &Receiver<(String, i64)>) {
    let mut store: Option<Store> = None;
    let (mut version, mut read, mut wanted): (i64, Option<Instant>, Option<(String, i64)>) = (0, None, None);
    loop {
        let first = match loads.recv_timeout(WATCH) {
            Ok(load) => Some(load),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        let asked = first.into_iter().chain(loads.try_iter()).last();
        let new = asked.is_some();
        wanted = asked.or(wanted);
        let Some((agent, limit)) = &wanted else { continue };
        let mut step = || -> Result<()> {
            if store.is_none() {
                store = Some(Store::open(paths)?);
            }
            let Some(store) = &store else { return Ok(()) };
            let seen = store.version()?;
            if new || seen != version || read.is_none_or(|r| r.elapsed() >= RELOAD) {
                let feed = read_feed(paths, store, agent, *limit)?;
                (version, read) = (seen, Some(Instant::now()));
                let _ = out.send(Msg::Feed(Box::new(feed)));
            }
            Ok(())
        };
        if step().is_err() {
            thread::sleep(RELOAD);
        }
    }
}

/// 本人が打ったものを、記録に残す。
fn write_talk(paths: &Paths, out: &Sender<Msg>, jobs: &Receiver<chat::Do>) {
    let mut store = None;
    let mut drafts: HashMap<String, String> = HashMap::new();
    for job in jobs.iter() {
        let done: Option<fn(String, std::result::Result<String, String>) -> Msg> = match &job {
            chat::Do::Send { .. } => Some(Msg::Sent),
            chat::Do::Approve { .. } => Some(Msg::Answered),
            _ => None,
        };
        let mut work = || -> Result<String> {
            if store.is_none() {
                store = Some(Store::open(paths)?);
            }
            let Some(store) = store.as_mut() else { return Ok(String::new()) };
            match &job {
                chat::Do::Send { agent, key, mode, text } => return send(paths, store, agent, key, mode, text),
                chat::Do::Approve { event, key, granted, .. } => {
                    let sent = store.approve(&Principal::Human, Channel::Tui, event, key, *granted)?;
                    let when = applies(paths, store, &sent);
                    return Ok([if *granted { "Approved" } else { "Refused" }, &when].join("  ").trim_end().to_string());
                }
                chat::Do::SaveDraft { agent, draft } => {
                    store.save_view(&draft_name(agent), draft)?;
                    drafts.insert(agent.clone(), draft.clone());
                }
                chat::Do::Ack { agent, through } => drop(store.ack(&Principal::Human, agent, *through)?),
                chat::Do::Load { .. } => {}
            }
            Ok(String::new())
        };
        let result = work().map_err(|e| e.message);
        if let (Some(done), chat::Do::Send { agent: of, .. } | chat::Do::Approve { event: of, .. }) = (done, job) {
            let _ = out.send(done(of, result));
        }
    }
}

/// 送って、いつ相手の入力になるかを返す。
fn send(paths: &Paths, store: &mut Store, agent: &str, key: &str, mode: &Mode, text: &str) -> Result<String> {
    let me = Principal::Human;
    let sent = match mode {
        Mode::Cancel(request) => store.cancel(&me, Channel::Tui, request, key, text)?,
        Mode::Reply(event) => store.reply(&me, Channel::Tui, event, key, text)?,
        Mode::Request | Mode::Correct(_) => {
            let corrects = if let Mode::Correct(event) = mode { Some(event.clone()) } else { None };
            store.send(&me, Channel::Tui, &Send { to: agent.into(), key: key.into(), text: text.into(), corrects, tasks: vec![] })?
        }
    };
    Ok(applies(paths, store, &sent))
}

/// いつ相手の入力になるか。すぐなら空。製品の CLI で動く親なら、コマンドと同じ文にする。
fn applies(paths: &Paths, store: &Store, sent: &Sent) -> String {
    let product = sent.event.to_agent.as_ref().and_then(|id| cli::product(&store.agent(id).ok()?));
    if product.is_some() {
        return cli::sent_note(paths, store, sent).unwrap_or_else(|e| format!("Stored. {}", e.message));
    }
    let running = manager::status(paths, store).is_ok_and(|s| s.running());
    match sent.applies {
        Some(Applies::WaitingResume) => "保存済み・再開待ち (r: resume)".into(),
        Some(_) if !running => draw::WAITING.into(),
        _ => String::new(),
    }
}
