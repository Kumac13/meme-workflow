//! 画面。左に slot と server の一覧、右に選んだもののペインを出す。
//!
//! 表示は CLI の一覧と同じ関数で読み、操作は同じことをする mflw のコマンドを別のプロセスで動かす。
//! 画面を閉じても、作業も記録も変わらない。

mod borrow;
mod draw;
mod keys;
mod model;

use std::collections::HashMap;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, Event, KeyEventKind};
use ratatui::crossterm::terminal;

use crate::error::{At, Result, failed, misuse};
use crate::state::{self, State};
use crate::{clock, config, gtd, process, signals, tmux};
use borrow::{Layout, Target};
use keys::{Act, Job, Prompt, Then};
use model::{Collector, Key, Row, Snapshot, Work};

/// 記録を読み直す間隔
const REFRESH: Duration = Duration::from_secs(1);
/// 選んだまま止まってから、右を替えるまで
const SETTLE: Duration = Duration::from_millis(300);
/// Task を使い回す時間
const KEEP: Duration = Duration::from_secs(30);
const TICK: Duration = Duration::from_millis(50);

/// 引数なしの mflw。画面を用意して、そこに入る。
pub fn open() -> Result<()> {
    if state::env("MEME_FLOW_SESSION").is_some() {
        return Err(failed("The screen is for a person, not for a session. Commands: mflw --help"));
    }
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        return Err(misuse("The screen needs a terminal. Commands: mflw --help"));
    }
    let lock = State::locate()?.lock("screen.lock")?;
    let list = borrow::prepare(terminal::size().unwrap_or((200, 50)))?;
    drop(lock);
    tmux::enter(&list)
}

/// 左の一覧。専用の tmux セッションの中で動く。
pub fn run() -> Result<()> {
    signals::watch();
    let state = State::locate()?;
    let folder = state.dir("screen")?;
    tidy(&folder);
    // 前の画面が途中で落ちて、借りたままになっているものを返す
    borrow::show(&Target::Nothing)?;
    let mut app = App::new(state, folder);
    let mut terminal = ratatui::try_init().map_err(|e| failed(format!("Cannot draw the screen: {e}")))?;
    let result = app.stay(&mut terminal);
    ratatui::restore();
    borrow::show(&Target::Nothing).and(result)
}

/// 動かしている mflw。
struct Working {
    /// 操作している slot か server
    on: String,
    /// slot を消しているか。ペインを借り直さない
    closing: bool,
    /// 終わったら、伝えること。終わった後の一覧が読めたときに、一緒に出す。それまでは次の操作をさせない
    ended: Option<String>,
}

/// 終わった mflw の結果。
struct Done {
    job: Job,
    began: Instant,
    /// 標準出力。失敗なら、理由
    result: std::result::Result<Vec<u8>, String>,
}

/// 読み始めた時刻と、読んだもの
type Latest = Mutex<Option<(Instant, Result<Snapshot>)>>;
type Works = Arc<Mutex<HashMap<u64, (Instant, Work)>>>;

struct App {
    /// 動かしている mflw の出力を置く所
    folder: PathBuf,
    snapshot: Snapshot,
    rows: Vec<Row>,
    selected: usize,
    message: Option<String>,
    prompt: Option<Prompt>,
    working: Vec<Working>,
    /// 入ったばかりの slot。次に読んだ一覧で、これを選ぶ
    entered: Option<String>,
    /// 右に出しているもの。分からなければ None
    shown: Option<Target>,
    /// 選ぶものが替わった時刻
    moved: Instant,
    /// 画面を離れたとき、端末が映し始めていた時刻。映し直されるまで、何も借りない
    left: Option<i64>,
    /// これより前に読み始めた記録は使わない
    after: Instant,
    latest: Arc<Latest>,
    wake: Sender<()>,
    works: Works,
    ask_work: Sender<u64>,
    done: (Sender<Done>, Receiver<Done>),
    dirty: bool,
}

impl App {
    fn new(state: State, folder: PathBuf) -> App {
        let latest = Arc::new(Latest::default());
        let (wake, woken) = channel();
        let place = latest.clone();
        std::thread::spawn(move || watch(&state, &place, &woken));
        let works = Works::default();
        let (ask_work, asked) = channel();
        let known = works.clone();
        std::thread::spawn(move || read_works(&known, &asked));
        App {
            folder,
            snapshot: Snapshot::default(),
            rows: Vec::new(),
            selected: 0,
            message: None,
            prompt: None,
            working: Vec::new(),
            entered: None,
            shown: Some(Target::Nothing),
            moved: Instant::now(),
            left: None,
            after: Instant::now(),
            latest,
            wake,
            works,
            ask_work,
            done: channel(),
            dirty: true,
        }
    }

    fn stay(&mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        let broken = |e| failed(format!("Cannot use the terminal: {e}"));
        while signals::received().is_none_or(|signal| signal == libc::SIGINT) {
            self.take_snapshot();
            while let Ok(done) = self.done.1.try_recv() {
                self.finish(done);
            }
            self.follow();
            if std::mem::take(&mut self.dirty) {
                self.draw(terminal)?;
            }
            if !event::poll(TICK).map_err(broken)? {
                continue;
            }
            self.dirty = true;
            if let Event::Key(key) = event::read().map_err(broken)?
                && key.kind != KeyEventKind::Release
            {
                self.left = None;
                self.message = None;
                let act = match self.prompt.take() {
                    Some(prompt) => keys::answer(key, prompt),
                    None => keys::press(key, self.rows.get(self.selected)),
                };
                if let Err(error) = self.act(act) {
                    self.message = Some(error.message);
                }
            }
        }
        Ok(())
    }

    fn take_snapshot(&mut self) {
        let Some((began, read)) = self.latest.lock().ok().and_then(|mut latest| latest.take()) else { return };
        if began < self.after {
            return;
        }
        self.dirty = true;
        for ended in self.working.extract_if(.., |working| working.ended.is_some()).filter_map(|working| working.ended) {
            self.message = Some(ended).filter(|text| !text.is_empty());
        }
        match read {
            Ok(snapshot) => {
                if !self.snapshot.layout.is_on_list() && snapshot.layout.is_on_list() {
                    // 右から戻ったら、さかのぼるのをやめて、今の出力を見せる
                    snapshot.layout.scrolled().iter().for_each(|pane| borrow::unscroll(pane));
                }
                // 出していたペインが閉じられたら、並びを直す
                if matches!(&self.shown, Some(Target::Pane(pane)) if !snapshot.layout.has(pane)) {
                    self.shown = None;
                }
                if self.left.is_some_and(|at| snapshot.layout.attached_at() != at) {
                    self.left = None;
                }
                self.snapshot = snapshot;
                self.arrange();
            }
            Err(error) => self.message = Some(error.message),
        }
    }

    /// 行を組み直す。選んでいるものは、場所が変わっても選んだままにする。
    fn arrange(&mut self) {
        let chosen = self.entered.take().map(Key::Slot).or_else(|| self.rows.get(self.selected).map(|row| row.key.clone()));
        self.rows = model::rows(&self.snapshot, clock::now());
        let at = match chosen {
            Some(key) => self.rows.iter().position(|row| row.key == key),
            // 初めは、最初の slot を選ぶ
            None => self.rows.iter().position(|row| matches!(row.key, Key::Slot(_))),
        };
        self.selected = at.unwrap_or(self.selected).min(self.rows.len().saturating_sub(1));
    }

    fn select(&mut self, at: usize) {
        let at = at.min(self.rows.len().saturating_sub(1));
        if at != self.selected {
            (self.selected, self.moved) = (at, Instant::now());
        }
    }

    /// 選んだまま止まったら、右を替え、Task を読む。画面が映っていない間は、借りたものを返しておく。
    fn follow(&mut self) {
        let seen = self.left.is_none() && self.snapshot.layout.is_shown();
        if seen && (self.entered.is_some() || self.moved.elapsed() < SETTLE) {
            return;
        }
        let row = self.rows.get(self.selected).filter(|_| seen);
        let closing = |row: &&Row| self.working.iter().any(|working| working.closing && Key::Slot(working.on.clone()) == row.key);
        let target = row.filter(|row| !closing(row)).map_or(Target::Nothing, |row| row.target.clone());
        let task = row.and_then(|row| row.task);
        if self.shown.as_ref() != Some(&target) {
            self.show(target);
        }
        let Some((task, mut works)) = task.zip(self.works.lock().ok()) else { return };
        if works.get(&task).is_none_or(|(at, _)| at.elapsed() >= KEEP) {
            // 読み終わるまでは、前のものを出しておく
            let before = works.remove(&task).map_or(Work::Reading, |(_, work)| work);
            works.insert(task, (Instant::now(), before));
            let _ = self.ask_work.send(task);
        }
    }

    fn show(&mut self, target: Target) {
        // 失敗しても、同じことを繰り返さない。選び直すか、ペインが替われば、またやる
        if let Err(error) = borrow::show(&target) {
            self.message = Some(error.message);
        }
        self.shown = Some(target);
        self.dirty = true;
    }

    fn draw(&mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        let row = self.rows.get(self.selected);
        let works = self.works.lock().map_err(|_| failed("The reader of Tasks crashed."))?;
        let work = row.and_then(|row| Some(&works.get(&row.task?)?.1));
        let detail = row.map(|row| model::detail(&self.snapshot, row, work, clock::now())).unwrap_or_default();
        let errors = (!self.snapshot.errors.is_empty()).then(|| self.snapshot.errors.join("\n"));
        let nothing = (self.rows.is_empty() && errors.is_none()).then(|| "No projects. Add one with N".to_string());
        let message = self.message.clone().or(errors).or(nothing);
        let help = keys::help(row.map(|row| &row.key));
        let screen = draw::Screen {
            rows: &self.rows,
            selected: self.selected,
            detail: &detail,
            message: message.as_deref(),
            prompt: self.prompt.as_ref(),
            help: &help,
            active: self.snapshot.layout.is_on_list(),
        };
        terminal.draw(|frame| draw::draw(frame, &screen)).map_err(|e| failed(format!("Cannot draw the screen: {e}")))?;
        Ok(())
    }

    fn act(&mut self, act: Act) -> Result<()> {
        match act {
            Act::Nothing => {}
            Act::Move(by) => self.select(self.selected.saturating_add_signed(by)),
            Act::Project(by) => self.switch(by)?,
            Act::Enter => self.enter()?,
            Act::Leave => {
                self.left = Some(self.snapshot.layout.attached_at());
                self.shown = Some(Target::Nothing);
                borrow::leave()?;
            }
            Act::Ask(prompt) => self.prompt = Some(prompt),
            Act::Say(text) => self.message = Some(text),
            Act::Run(job) => self.start(job)?,
        }
        Ok(())
    }

    /// 隣の Project へ移る。右の中にいたら、移った先でも右の中にいる。
    fn switch(&mut self, by: isize) -> Result<()> {
        let inside = !Layout::read()?.is_on_list();
        let Some(at) = model::neighbor(&self.rows, self.selected, by) else { return Ok(()) };
        self.select(at);
        if !inside {
            return Ok(());
        }
        match self.rows[at].target.clone() {
            target @ Target::Pane(_) => {
                borrow::show(&target)?;
                self.shown = Some(target);
                borrow::focus(false)
            }
            // 出すものが無ければ、一覧へ戻る
            Target::Nothing => borrow::back(),
        }
    }

    fn enter(&mut self) -> Result<()> {
        let Some(row) = self.rows.get(self.selected) else { return Ok(()) };
        let (target, read) = (row.target.clone(), matches!(row.key, Key::Server(_)));
        if self.shown.as_ref() != Some(&target) {
            borrow::show(&target)?;
            self.shown = Some(target);
        }
        borrow::focus(read)
    }

    /// mflw を別のプロセスで動かす。端末から切り離すので、画面を閉じても最後まで進む。
    fn start(&mut self, job: Job) -> Result<()> {
        if self.working.iter().any(|working| working.on == job.on) {
            self.message = Some(format!("Still working on {}", job.on));
            return Ok(());
        }
        let closing = job.args.starts_with(&["slot".into(), "close".into()]);
        if closing {
            // 借りたまま消すと、並びが崩れる。返せなければ、消さない
            borrow::show(&Target::Nothing)?;
            self.shown = Some(Target::Nothing);
        }
        let program = std::env::current_exe().map_err(|e| failed(format!("Cannot find mflw itself: {e}")))?;
        let name = state::stamp();
        // 出力をパイプにすると、画面が閉じたときに、途中で終わらされる
        let (out, err) = (self.folder.join(format!("{name}.out")), self.folder.join(format!("{name}.err")));
        let mut command = process::command(&program.to_string_lossy());
        command.args(&job.args).stdin(Stdio::null()).stdout(state::create_private(&out).at(&out)?).stderr(state::create_private(&err).at(&err)?);
        command.current_dir(config::home()?);
        process::detach(&mut command);
        let mut child = command.spawn().map_err(|e| failed(format!("Cannot start mflw: {e}")))?;
        self.message = Some(format!("… mflw {}", job.args.join(" ")));
        self.working.push(Working { on: job.on.clone(), closing, ended: None });
        let (send, began) = (self.done.0.clone(), Instant::now());
        std::thread::spawn(move || {
            let ended = child.wait();
            let [said, error] = [&out, &err].map(|file| std::fs::read(file).unwrap_or_default());
            [&out, &err].iter().for_each(|file| _ = std::fs::remove_file(file));
            let error = String::from_utf8_lossy(&error).trim().to_string();
            let result = match ended {
                Ok(status) if status.success() => Ok(said),
                _ => Err(if error.is_empty() { "mflw failed without a reason.".into() } else { error }),
            };
            let _ = send.send(Done { job, began, result });
        });
        Ok(())
    }

    fn finish(&mut self, done: Done) {
        // 操作の前に読んだ記録は使わない
        self.after = Instant::now();
        let _ = self.wake.send(());
        let text = match (done.result, done.job.then) {
            (Err(error), _) => error,
            (Ok(_), Then::Say(text)) => text,
            // 待つ間に別のことを始めていたら、連れて行かない
            (Ok(_), Then::Talk) if self.moved > done.began || self.prompt.is_some() => format!("{} is ready. Enter it with Enter", done.job.on),
            (Ok(said), Then::Talk) => self.join(&done.job.on, &said).err().map(|error| error.message).unwrap_or_default(),
        };
        self.working.iter_mut().filter(|working| working.on == done.job.on).for_each(|working| working.ended = Some(text.clone()));
    }

    /// 始まった対話を右に出して、そこに入る。said は `slot open --json` の出力。
    fn join(&mut self, name: &str, said: &[u8]) -> Result<()> {
        let value: serde_json::Value = serde_json::from_slice(said).unwrap_or_default();
        let pane = value["pane"].as_str().ok_or_else(|| failed(format!("{name} has no pane.")))?;
        let target = Target::Pane(pane.into());
        self.entered = Some(name.into());
        borrow::show(&target)?;
        self.shown = Some(target);
        borrow::focus(false)
    }
}

/// 1秒ごとか、起こされたときに、記録を読む。キーの操作を待たせないため、別のスレッドで動く。
fn watch(state: &State, latest: &Latest, woken: &Receiver<()>) {
    let mut collector = Collector::default();
    loop {
        // 端末が消えると、キーの読み取り(crossterm)が返らず、CPU を使い続ける。借りたものは、次に開いたときに返す
        if signals::received() == Some(libc::SIGHUP) {
            std::process::exit(128 + libc::SIGHUP);
        }
        let began = Instant::now();
        let read = collector.collect(state);
        if let Ok(mut latest) = latest.lock() {
            *latest = Some((began, read));
        }
        if let Err(RecvTimeoutError::Disconnected) = woken.recv_timeout(REFRESH) {
            return;
        }
    }
}

/// 頼まれた Task を、順に読む。
fn read_works(works: &Mutex<HashMap<u64, (Instant, Work)>>, asked: &Receiver<u64>) {
    while let Ok(task) = asked.recv() {
        let work = match gtd::work(task) {
            Ok(work) => Work::Read { title: work.task.title, status: work.task.status, place: work.place.map(|(_, text)| text) },
            Err(error) => Work::Failed(error.message),
        };
        if let Ok(mut works) = works.lock() {
            works.insert(task, (Instant::now(), work));
        }
    }
}

/// 前の画面が残した、コマンドの出力を消す。
fn tidy(folder: &Path) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|kind| kind == "out" || kind == "err") {
            let _ = std::fs::remove_file(path);
        }
    }
}
