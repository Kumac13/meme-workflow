//! 画面。左に parent と server の一覧、右に選んだもののペインを出す。
//!
//! 表示は記録のファイルから読み、操作は同じことをする mflw のコマンドを別のプロセスで動かす。
//! 画面を閉じても、作業も記録も変わらない。

mod borrow;
mod draw;
mod edit;
mod keys;
mod model;

use std::collections::HashMap;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ratatui::DefaultTerminal;
use ratatui::crossterm::event::{self, Event, KeyEventKind};
use ratatui::crossterm::terminal;

use crate::error::{At, Result, failed, misuse};
use crate::state::{self, State};
use crate::{clock, config, gtd, process, signals, tmux};
use borrow::{Layout, Target};
use edit::Written;
use keys::{Act, Job, Prompt, Then};
use model::{Collector, Key, Place, Row, Snapshot};

/// 記録を読み直す間隔
const REFRESH: Duration = Duration::from_secs(1);
/// 選んだまま止まってから、右を替えるまで
const SETTLE: Duration = Duration::from_millis(300);
/// 現在地を使い回す時間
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

/// 終わった mflw の結果。
struct Done {
    job: Job,
    /// 標準出力のファイル。失敗なら、理由
    result: std::result::Result<PathBuf, String>,
}

/// 読み始めた時刻と、読んだもの
type Latest = Mutex<Option<(Instant, Result<Snapshot>)>>;
type Places = Arc<Mutex<HashMap<u64, (Instant, Place)>>>;

struct App {
    folder: PathBuf,
    snapshot: Snapshot,
    rows: Vec<Row>,
    selected: usize,
    hide: bool,
    scroll: usize,
    message: Option<String>,
    prompt: Option<Prompt>,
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
    places: Places,
    ask_place: Sender<u64>,
    done: (Sender<Done>, Receiver<Done>),
    dirty: bool,
}

impl App {
    fn new(state: State, folder: PathBuf) -> App {
        let latest = Arc::new(Latest::default());
        let (wake, woken) = channel();
        let slot = latest.clone();
        std::thread::spawn(move || watch(&state, &slot, &woken));
        let places = Places::default();
        let (ask_place, asked) = channel();
        let known = places.clone();
        std::thread::spawn(move || read_places(&known, &asked));
        App {
            folder,
            snapshot: Snapshot::default(),
            rows: Vec::new(),
            selected: 0,
            hide: false,
            scroll: 0,
            message: None,
            prompt: None,
            shown: Some(Target::Nothing),
            moved: Instant::now(),
            left: None,
            after: Instant::now(),
            latest,
            wake,
            places,
            ask_place,
            done: channel(),
            dirty: true,
        }
    }

    fn stay(&mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        let broken = |e| failed(format!("Cannot use the terminal: {e}"));
        while signals::received().is_none_or(|signal| signal == libc::SIGINT) {
            self.take_snapshot();
            while let Ok(done) = self.done.1.try_recv() {
                self.finish(done, terminal)?;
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
                if let Err(error) = self.act(act, terminal) {
                    self.message = Some(error.message);
                }
            }
        }
        Ok(())
    }

    fn take_snapshot(&mut self) {
        let Some((began, read)) = self.latest.lock().ok().and_then(|mut slot| slot.take()) else { return };
        if began < self.after {
            return;
        }
        self.dirty = true;
        match read {
            Ok(snapshot) => {
                let was_right = !self.snapshot.layout.is_on_list();
                if was_right && snapshot.layout.is_on_list() {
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
        let chosen = self.rows.get(self.selected).map(|row| row.key.clone());
        self.rows = model::rows(&self.snapshot, self.hide, clock::now());
        let at = chosen.and_then(|key| self.rows.iter().position(|row| row.key == key));
        self.selected = at.unwrap_or(self.selected).min(self.rows.len().saturating_sub(1));
    }

    fn select(&mut self, at: usize) {
        let at = at.min(self.rows.len().saturating_sub(1));
        if at != self.selected {
            (self.selected, self.scroll, self.moved) = (at, 0, Instant::now());
        }
    }

    /// 選んだまま止まったら、右を替え、現在地を読む。画面が映っていない間は、借りたものを返しておく。
    fn follow(&mut self) {
        let seen = self.left.is_none() && self.snapshot.layout.is_shown();
        let row = self.rows.get(self.selected);
        let target = row.filter(|_| seen).map_or(Target::Nothing, |row| row.target.clone());
        if self.moved.elapsed() < SETTLE && seen {
            return;
        }
        if self.shown.as_ref() != Some(&target) {
            self.show(target);
        }
        let task = self.rows.get(self.selected).filter(|row| seen && matches!(row.key, Key::Parent(_))).and_then(|row| row.task);
        let Some((task, mut places)) = task.zip(self.places.lock().ok()) else { return };
        let old = places.get(&task).is_none_or(|(at, _)| at.elapsed() >= KEEP);
        if old {
            // 読み終わるまでは、前のものを出しておく
            let before = places.remove(&task).map_or(Place::Reading, |(_, place)| place);
            places.insert(task, (Instant::now(), before));
            let _ = self.ask_place.send(task);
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
        let places = self.places.lock().map_err(|_| failed("The reader of Tasks crashed."))?;
        let place = row.and_then(|row| Some(&places.get(&row.task?)?.1));
        let detail = row.map(|row| model::detail(&self.snapshot, row, place, clock::now())).unwrap_or_default();
        let errors = (!self.snapshot.errors.is_empty()).then(|| self.snapshot.errors.join("\n"));
        let nothing = (self.rows.is_empty() && errors.is_none()).then(|| "No projects. Add one with N".to_string());
        let message = self.message.clone().or(errors).or(nothing);
        let help = keys::help(row.map(|row| &row.key));
        let screen = draw::Screen {
            rows: &self.rows,
            selected: self.selected,
            detail: &detail,
            scroll: self.scroll,
            message: message.as_deref(),
            prompt: self.prompt.as_ref(),
            help: &help,
            active: self.snapshot.layout.is_on_list(),
        };
        let mut scroll = 0;
        terminal.draw(|frame| scroll = draw::draw(frame, &screen)).map_err(|e| failed(format!("Cannot draw the screen: {e}")))?;
        self.scroll = scroll;
        Ok(())
    }

    fn act(&mut self, act: Act, terminal: &mut DefaultTerminal) -> Result<()> {
        match act {
            Act::Nothing => {}
            Act::Move(by) => self.select(self.selected.saturating_add_signed(by)),
            Act::Top => self.select(0),
            Act::Bottom => self.select(usize::MAX),
            Act::Project(by) => self.switch(by)?,
            Act::Scroll(by) => self.scroll = self.scroll.saturating_add_signed(by),
            Act::Hide => {
                self.hide = !self.hide;
                self.arrange();
            }
            Act::Enter => self.enter()?,
            Act::Leave => {
                self.left = Some(self.snapshot.layout.attached_at());
                self.shown = Some(Target::Nothing);
                borrow::leave()?;
            }
            Act::Ask(prompt) => self.prompt = Some(prompt),
            Act::Say(text) => self.message = Some(text),
            Act::Run(job) => self.start(job)?,
            Act::Write(draft) => {
                let (path, before) = edit::open(&self.folder, &draft, &self.snapshot.config)?;
                outside(terminal, "${EDITOR:-vi}", &path)?;
                match edit::written(&draft, &path, &before, &self.snapshot.config)? {
                    Written::Run(job) => self.start(job)?,
                    Written::Saved => self.message = Some("Saved. It takes effect at the next start".into()),
                    Written::Nothing => self.message = Some("Empty or unchanged. Nothing was done".into()),
                }
                self.refresh();
            }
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
            _ => borrow::back(),
        }
    }

    fn enter(&mut self) -> Result<()> {
        let Some(row) = self.rows.get(self.selected) else { return Ok(()) };
        let (target, read) = (row.target.clone(), matches!(row.key, Key::Server(_)));
        if target == Target::Nothing {
            self.message = Some(if read { "No output yet. Start it with r" } else { "Nothing has run here yet. Talk with p" }.into());
            return Ok(());
        }
        if self.shown.as_ref() != Some(&target) {
            borrow::show(&target)?;
            self.shown = Some(target);
        }
        borrow::focus(read)
    }

    /// 記録を読み直させる。これより前に読んだものは使わない。
    fn refresh(&mut self) {
        self.after = Instant::now();
        let _ = self.wake.send(());
    }

    /// mflw を別のプロセスで動かす。端末から切り離すので、画面を閉じても最後まで進む。
    fn start(&mut self, job: Job) -> Result<()> {
        let program = std::env::current_exe().map_err(|e| failed(format!("Cannot find mflw itself: {e}")))?;
        let name = state::stamp();
        // 出力をパイプにすると、画面が閉じたときに、途中で終わらされる
        let (out, err) = (self.folder.join(format!("{name}.out")), self.folder.join(format!("{name}.err")));
        let mut command = process::command(&program.to_string_lossy());
        command.args(&job.args).stdin(Stdio::null()).stdout(state::create_private(&out).at(&out)?).stderr(state::create_private(&err).at(&err)?);
        command.current_dir(config::home()?);
        process::detach(&mut command);
        let mut child = command.spawn().map_err(|e| failed(format!("Cannot start mflw: {e}")))?;
        self.message = Some(format!("… mflw {}", job.args.iter().take(3).cloned().collect::<Vec<_>>().join(" ")));
        let send = self.done.0.clone();
        std::thread::spawn(move || {
            let ended = child.wait();
            let said = std::fs::read_to_string(&err).unwrap_or_default();
            let _ = std::fs::remove_file(&err);
            let result = match ended {
                Ok(status) if status.success() => Ok(out),
                _ => {
                    let _ = std::fs::remove_file(&out);
                    Err(if said.trim().is_empty() { "mflw failed without a reason.".into() } else { said.trim().to_string() })
                }
            };
            let _ = send.send(Done { job, result });
        });
        Ok(())
    }

    fn finish(&mut self, done: Done, terminal: &mut DefaultTerminal) -> Result<()> {
        self.dirty = true;
        self.refresh();
        let out = match done.result {
            Ok(out) => out,
            Err(error) => {
                self.message = Some(error);
                return Ok(());
            }
        };
        if let Some(draft) = &done.job.draft {
            let _ = std::fs::remove_file(draft);
        }
        let shown = match done.job.then {
            Then::Say(text) => {
                self.message = Some(text);
                Ok(())
            }
            Then::Page => {
                self.message = None;
                outside(terminal, "${PAGER:-less}", &out)
            }
            Then::Talk(name) => {
                self.message = None;
                self.join(&name, &std::fs::read(&out).unwrap_or_default())
            }
        };
        let _ = std::fs::remove_file(&out);
        // 見せられなくても、画面は続ける
        if let Err(error) = shown {
            self.message = Some(error.message);
        }
        Ok(())
    }

    /// 始まった対話を右に出して、そこに入る。output は `parent open --json` の出力。
    fn join(&mut self, name: &str, output: &[u8]) -> Result<()> {
        let value: serde_json::Value = serde_json::from_slice(output).unwrap_or_default();
        let pane = value["pane"].as_str().ok_or_else(|| failed(format!("{name} has no pane.")))?;
        if let Some(at) = self.rows.iter().position(|row| row.key == Key::Parent(name.into())) {
            self.select(at);
            self.rows[at].target = Target::Pane(pane.into());
        }
        let target = Target::Pane(pane.into());
        borrow::show(&target)?;
        self.shown = Some(target);
        borrow::focus(false)
    }
}

/// 端末を渡して、エディタかページャを動かす。終わるまで待つ。
fn outside(terminal: &mut DefaultTerminal, program: &str, path: &Path) -> Result<()> {
    ratatui::restore();
    borrow::zoom(true);
    let line = format!("exec {program} \"$1\"");
    let ended = process::command("sh").args(["-c", &line, "sh"]).arg(path).status();
    borrow::zoom(false);
    *terminal = ratatui::try_init().map_err(|e| failed(format!("Cannot draw the screen: {e}")))?;
    terminal.clear().map_err(|e| failed(format!("Cannot draw the screen: {e}")))?;
    let ended = ended.map_err(|e| failed(format!("Cannot run sh: {e}")))?;
    ended.success().then_some(()).ok_or_else(|| failed(format!("{program} failed.")))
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
        if let Ok(mut slot) = latest.lock() {
            *slot = Some((began, read));
        }
        if let Err(std::sync::mpsc::RecvTimeoutError::Disconnected) = woken.recv_timeout(REFRESH) {
            return;
        }
    }
}

/// 頼まれた Task の現在地を、順に読む。
fn read_places(places: &Mutex<HashMap<u64, (Instant, Place)>>, asked: &Receiver<u64>) {
    while let Ok(task) = asked.recv() {
        let place = match gtd::work(task) {
            Ok(work) => work.place.map_or(Place::None, |(_, text)| Place::Text(text)),
            Err(error) => Place::Failed(error.message),
        };
        if let Ok(mut places) = places.lock() {
            places.insert(task, (Instant::now(), place));
        }
    }
}

/// 前の画面が残した、コマンドの出力を消す。下書きは残す。
fn tidy(folder: &Path) {
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|kind| kind == "out" || kind == "err") {
            let _ = std::fs::remove_file(path);
        }
    }
}
