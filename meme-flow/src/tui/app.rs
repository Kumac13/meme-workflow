//! 左の画面の状態と、キーの扱い。DB と tmux には触らず、してほしいこと(Do)を並べて、結果(Did)を受け取る。

use std::collections::{BTreeMap, BTreeSet};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::{Value, json};

use super::draw::WAITING;
use super::form::{Form, Step};
use super::list::{Group, Key, Kind, MASTER, OTHER, RECENT_ENDED, Records, Row, build, hold, label_of};
use super::text::clip;
use super::tmux::{Layout, Pane, Target};
use crate::cli::{DEFAULT, new_master};
use crate::config::{Paths, Project};
use crate::external::{Provider, registered};
use crate::external::command::available;
use crate::external::product::Homes;
use crate::store::view::{Said, Situation, Talk};
use crate::types::{AgentState, Result, Role};

/// n で始められるもの。先頭が Enter で決まるもので、p で開くのもこれ。None は、管理プロセスが動かす親(native)。
pub const STARTS: [Option<Provider>; 3] = [Some(DEFAULT), Some(Provider::Codex), None];

pub fn start_name(start: Option<Provider>) -> &'static str {
    start.map_or(crate::store::NATIVE, label_of)
}

/// m で移す先を選ぶキー。0 は、変えた所属を元に戻す。
pub const MOVE_KEYS: &str = "123456789abcdefghijklmnopqrstuvwxyz";

/// f / R で選べる Claude Code のモデル。
const CLAUDE_MODELS: [&str; 3] = ["fable", "opus", "sonnet"];

/// この端末に何があるか。ファイルがあるかを見るだけで、製品は動かさない。
pub struct Machine {
    pub available: fn(Provider) -> Result<()>,
    pub codex_models: fn() -> Vec<String>,
}

/// いま操作している場所。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Projects,
    Sessions,
    /// 右の会話の中
    Input,
}

impl Level {
    pub fn name(self) -> &'static str {
        match self {
            Self::Projects => "PROJECTS",
            Self::Sessions => "SESSIONS",
            Self::Input => "INPUT",
        }
    }
}

/// 裏で行うこと。相手は、頼んだ時点で決めて渡す。後から選択が動いても、相手は変わらない。
#[derive(Debug, Clone)]
pub enum Do {
    /// 一覧を、間隔を待たずに読み直す
    Refresh,
    /// 下段に出す記録を読む。full なら、届いたものの経過も
    Detail { agent: String, full: bool },
    SaveView(String),
    Show(Target),
    /// 右に出して、中へ入る
    Enter(Target),
    Restore,
    Leave(Option<Target>),
    FocusList,
    Fit,
    Kill(Vec<String>),
    ClosePane(String),
    Adopt(Target),
    Notify(String),
    /// 中へ入るまでの間に打たれたキーを、右へ送る
    Type(Vec<KeyEvent>),
    /// prefix の後のキーを読む
    Requests,
    Beside { key: char, origin: String, target: Target, folder: String },
    Vim { target: Target, folder: String, file: String },
    /// model が空なら、製品の設定のまま。native では使わず、設定の既定のモデルにする
    Create { project: Project, start: Option<Provider>, cwd: std::path::PathBuf, model: String },
    /// Project で最後に選んだ、既定の製品の親を開く。無ければ作る
    Parent(Project),
    Stop { agent: String, title: String },
    Resume { agent: String },
    /// Master を開く。無ければ作る。何で動かすかは cli::new_master が決める
    Master,
    /// model が空なら、製品の設定のまま
    Fork { agent: String, title: String, project: Project, model: String },
    /// project は、Master の置き場所に使う
    Rotate { agent: String, title: String, project: Project, model: String },
    /// Codex の会話へ入る。Desktop が開いていれば、そちらで開く。refused は、右では開けない理由
    Codex { conversation: String, target: Target, refused: Option<String> },
    /// 一覧での所属を変える。None なら元に戻す
    Move { agent: String, project: Option<String> },
    /// 本人が読んだ位置
    Ack { agent: String, through: i64 },
    /// 名前を直した Project を、記録にも伝える
    Rename(Project),
    /// 最後に入った会話として覚える
    Select(String),
}

#[derive(Debug, Clone)]
pub enum Did {
    Entered(std::result::Result<bool, String>),
    /// turn は、tmux を読み始めたときの番号
    Shown { inside: bool, turn: u64 },
    /// 会話を開いた(作った・再開した・引き継いだ)。中へ入る。group は、新しく作ったときの Project。pane は、製品の画面のペイン
    Opened { agent: String, pane: String, group: Option<String>, said: String },
    /// 会話を開けなかった
    NotOpened(String),
    /// 一覧での所属を変えた。written は書いた名前、asked は頼んだ名前
    Moved { agent: String, asked: Option<String>, written: Option<String> },
    Requests(Vec<(char, String)>),
    /// vim で開く候補が2つ以上ある
    Files { target: Target, folder: String, top: String, files: Vec<String> },
    Beside(std::result::Result<(), String>),
    Said(String),
}

/// 答えを待っている問い。
#[derive(Debug, Clone)]
pub enum Ask {
    Close { key: Key, title: String },
    /// 新しく始めるもの
    Start { project: Project },
    /// 新しい会話の場所
    Folder { project: Project, start: Option<Provider>, dirs: Vec<(String, std::path::PathBuf)> },
    /// f / R で始める会話のモデル。(出す名前, 渡す値) の並びで、先頭が既定
    Model { agent: String, title: String, rotate: bool, project: Project, models: Vec<(String, String)> },
    /// 一覧で移す先
    Move { agent: String, projects: Vec<String> },
    Form(Form),
    File { target: Target, folder: String, top: String, files: Vec<String>, at: usize, inside: bool },
}

#[derive(Debug, Clone, Default)]
pub struct Detail {
    pub situation: Option<Situation>,
    pub talk: Option<Talk>,
}

pub struct App {
    pub paths: Paths,
    pub machine: Machine,
    pub records: Option<Records>,
    pub panes: Vec<Pane>,
    pub groups: Vec<Group>,
    pub level: Level,
    /// 右から戻ったときに居る場所
    pub back: Level,
    pub project: Option<String>,
    /// Project の名前 → その中で選んでいる行
    inner: BTreeMap<String, Key>,
    pub all_ended: bool,
    /// 終わった subs(Master なら呼び出し先)も出している親の ID
    open: BTreeSet<String>,
    pub plain: bool,
    /// 下段に、届いたものの経過も出す
    pub full: bool,
    pub inside: bool,
    pub prefix: String,
    pub top: usize,
    pub note_top: usize,
    pub note_height: usize,
    /// 下段に出している対象。替わったら先頭から出す
    pub note_of: Option<(String, Option<Key>, bool)>,
    pub message: String,
    pub ask: Option<Ask>,
    /// 下段の記録。エージェントの ID で引くので、遅れて届いた別の行のものは出ない
    details: BTreeMap<String, Detail>,
    wanted: Option<(String, bool)>,
    warned: Vec<String>,
    pub todo: Vec<Do>,
    /// 選んだ行が変わり、まだ右を切り替えていない
    pub moved: bool,
    /// 続けて行を移っている途中。止まるまで、着信で行を並べ替えない
    pub moving: bool,
    /// 右へ入る途中。済むまでキーを待たせる
    pub entering: Option<Target>,
    /// 会話を始めているか、開き直している途中。済めば中へ入るので、同じくキーを待たせる
    opening: bool,
    held: Vec<KeyEvent>,
    /// 問いが済んでから出す知らせ
    heard: Vec<String>,
    saved: String,
    borrowed: String,
    window: usize,
    /// キーと操作の回数。tmux を読み始めた後に変わっていれば、その答えの居場所は古い
    pub turn: u64,
}

impl App {
    pub fn new(paths: Paths, view: Option<&str>) -> App {
        let mut app = App {
            paths,
            machine: Machine { available, codex_models: || Homes::from_env().codex_models() },
            records: None,
            panes: vec![],
            groups: vec![],
            level: Level::Projects,
            back: Level::Sessions,
            project: None,
            inner: BTreeMap::new(),
            all_ended: false,
            open: BTreeSet::new(),
            plain: false,
            full: false,
            inside: false,
            prefix: "prefix".into(),
            top: 0,
            note_top: 0,
            note_height: 1,
            note_of: None,
            message: String::new(),
            ask: None,
            details: BTreeMap::new(),
            wanted: None,
            warned: vec![],
            todo: vec![],
            moved: true,
            moving: false,
            entering: None,
            opening: false,
            held: vec![],
            heard: vec![],
            saved: String::new(),
            borrowed: String::new(),
            window: 0,
            turn: 0,
        };
        app.recall(view.unwrap_or_default());
        app
    }

    // ---------- 選択の保存 ----------

    fn view(&self) -> String {
        let level = if self.level == Level::Input { self.back } else { self.level };
        let inner: serde_json::Map<String, Value> = self.inner.iter().map(|(k, v)| (k.clone(), v.json())).collect();
        json!({"project": self.project, "level": level.name(), "inner": inner, "all_ended": self.all_ended, "open": self.open, "plain": self.plain}).to_string()
    }

    fn recall(&mut self, view: &str) {
        let Ok(view) = serde_json::from_str::<Value>(view) else { return };
        self.project = view["project"].as_str().map(String::from);
        self.level = if view["level"] == "SESSIONS" { Level::Sessions } else { Level::Projects };
        self.inner = view["inner"].as_object().into_iter().flatten().filter_map(|(k, v)| Some((k.clone(), Key::parse(v)?))).collect();
        self.all_ended = view["all_ended"] == true;
        self.open = view["open"].as_array().into_iter().flatten().filter_map(|id| id.as_str().map(String::from)).collect();
        self.plain = view["plain"] == true;
        self.saved = self.view();
    }

    /// キーが途切れたときに行う。右の切り替えと、選択の保存。続けて移っている間は、最後の行だけを出す。
    pub fn settle(&mut self) {
        if self.records.is_none() {
            return;
        }
        if self.moved && !self.on_the_way() && !matches!(self.ask, Some(Ask::Close { .. })) {
            self.moved = false;
            self.todo.push(Do::Show(self.target()));
        }
        let view = self.view();
        if view != self.saved {
            self.saved = view.clone();
            self.todo.push(Do::SaveView(view));
        }
    }

    pub fn unsettled(&self) -> bool {
        self.moved && !self.on_the_way() || self.view() != self.saved
    }

    /// 右へ入る途中か、これから入る会話を開いている途中。
    fn on_the_way(&self) -> bool {
        self.entering.is_some() || self.opening
    }

    /// 行を移るキーが止まって、しばらく経った。移っている間に変わった分を、本来の並びに直す。
    pub fn rest(&mut self) {
        self.moving = false;
        self.rebuild();
    }

    // ---------- 一覧 ----------

    pub fn group(&self) -> Option<&Group> {
        self.groups.iter().find(|g| Some(&g.name) == self.project.as_ref())
    }

    /// 選んでいる行。右と下段には、この行のものを出す。Project の行に居るときも、その中の1つを指す。
    pub fn current(&self) -> Option<&Row> {
        let group = self.group()?;
        self.inner.get(&group.name).and_then(|key| group.find(key)).or_else(|| group.first())
    }

    fn target(&self) -> Target {
        let Some(row) = self.current() else { return Target::default() };
        Target { agent: row.agent().unwrap_or_default().to_string(), pane: row.pane.clone().unwrap_or_default() }
    }

    fn select(&mut self, group: &str, key: Key) {
        self.project = Some(group.to_string());
        self.inner.insert(group.to_string(), key);
        self.moved = true;
    }

    /// 選んでいるのが、終わった subs を出し入れできる親なら、その ID と、Master かどうか。
    fn owner(&self) -> Option<(&str, bool)> {
        let agent = &self.records.as_ref()?.seen(self.current()?.agent()?)?.agent;
        let master = agent.role == Role::Master;
        // 交代した前の Master の下には、呼び出し先を出していない
        (!master || agent.transferred_to.is_none()).then_some((agent.id.as_str(), master))
    }

    /// 選んでいる行が Master か、その終わった subs を出しているか。下の案内に使う。
    pub fn subs_shown(&self) -> (bool, bool) {
        self.owner().map_or((false, false), |(id, master)| (master, self.open.contains(id)))
    }

    /// 選んでいる親の、終わった subs だけを出し入れする。
    fn toggle_subs(&mut self) {
        let Some((id, master)) = self.owner().map(|(id, master)| (id.to_string(), master)) else {
            self.message = "This row has no subs".into();
            return;
        };
        let shown = !self.open.remove(&id);
        if shown {
            self.open.insert(id);
        }
        self.rebuild();
        self.message = match (master, shown) {
            (false, true) => "Showing all subs of this session".into(),
            (false, false) => "Hiding ended subs of this session".into(),
            (true, true) => "Showing all sessions called by Master".into(),
            (true, false) => format!("Showing the {RECENT_ENDED} most recent ended calls of Master"),
        };
    }

    fn rebuild(&mut self) {
        let Some(records) = &self.records else { return };
        let before = self.current().map(|r| (r.key.clone(), r.ended));
        let keep = before.as_ref().map(|(k, _)| k.clone()).or_else(|| self.project.as_ref().and_then(|p| self.inner.get(p)).cloned());
        let old = std::mem::replace(&mut self.groups, build(records, &self.panes, self.all_ended, &self.open, self.plain, keep.as_ref()));
        if self.moving {
            hold(&mut self.groups, &old);
        }
        if self.group().is_none() {
            let first = self.groups.iter().find(|g| g.name != MASTER).or(self.groups.first());
            (self.project, self.level) = (first.map(|g| g.name.clone()), Level::Projects);
        }
        // 選んでいる行が無いまま出していた行も、ほかの会話が増えたり終わったりしたときに、別の行に替わらないようにする
        if let (Some((key, _)), Some(group)) = (&before, self.group().map(|g| g.name.clone()))
            && self.inner.get(&group).is_none_or(|k| self.group().is_none_or(|g| g.find(k).is_none()))
            && self.group().is_some_and(|g| g.find(key).is_some())
        {
            self.inner.insert(group, key.clone());
        }
        let now = self.current().map(|r| (r.key.clone(), r.ended));
        if now.as_ref().map(|n| &n.0) != before.as_ref().map(|b| &b.0) {
            self.moved = true;
        }
        if let Some(Ask::Close { key, .. }) = &self.ask
            && now != Some((key.clone(), false))
        {
            (self.ask, self.message) = (None, "Cancelled".into());
        }
    }

    pub fn on_records(&mut self, records: Records) {
        // 操作の後に読んだものより前に読み始めた一覧には、いま作った会話が無い
        if self.records.as_ref().is_some_and(|now| records.at < now.at) {
            return;
        }
        let first = self.records.is_none();
        if records.config.warnings != self.warned {
            self.warned = records.config.warnings.clone();
            if let Some(first) = self.warned.first() {
                self.message = first.clone();
            }
        }
        self.records = Some(records);
        self.rebuild();
        if first && self.level == Level::Sessions && self.current().is_none() {
            self.level = Level::Projects;
        }
        self.ask_detail(true);
    }

    pub fn on_detail(&mut self, agent: String, detail: Detail) {
        // 製品の親に届いたものは、右の会話には出ない。下段の経過に出したら、読んだことにする
        let shown = self.full && self.level != Level::Projects && self.current().is_some_and(|r| r.agent() == Some(&agent) && r.product.is_some());
        let unread = shown && self.records.as_ref().and_then(|r| r.seen(&agent)).is_some_and(|s| s.agent.unread > 0);
        let last = detail.talk.iter().flat_map(|t| &t.said).filter_map(|(_, s)| if let Said::Event(e) = s { Some(e.seq) } else { None }).max();
        if let (true, Some(through)) = (unread, last) {
            self.todo.push(Do::Ack { agent: agent.clone(), through });
        }
        self.details.insert(agent, detail);
    }

    pub fn detail(&self) -> Option<&Detail> {
        self.details.get(self.current()?.agent()?)
    }

    /// 下段に要る記録を頼む。again でなければ、対象が替わったときだけ。
    fn ask_detail(&mut self, again: bool) {
        let wanted = (self.level != Level::Projects).then(|| self.current().and_then(Row::agent).map(|a| (a.to_string(), self.full))).flatten();
        if again || wanted != self.wanted {
            self.wanted = wanted.clone();
            if let Some((agent, full)) = wanted {
                self.todo.push(Do::Detail { agent, full });
            }
        }
    }

    /// tmux の配置を読んだ。turn は、読み始めたときの番号。
    pub fn on_layout(&mut self, lay: Layout, turn: u64) {
        if lay.ui.is_empty() {
            return;
        }
        let orphans = lay.orphans();
        if !orphans.is_empty() {
            self.todo.push(Do::Kill(orphans));
        }
        if lay.asked {
            self.todo.push(Do::Requests);
        }
        let (visible, inside, window, lost) = (lay.visible(), lay.inside(), lay.window_width(), lay.lost());
        let borrowed = lay.borrowed().map(|p| p.id.clone()).unwrap_or_default();
        let stray = lay.panes.iter().any(|p| p.session == super::tmux::SESSION && p.id != lay.ui && p.id != lay.slot && !p.borrowed && p.owner.is_empty());
        let (ui, slot) = (lay.ui, lay.slot);
        let panes: Vec<Pane> = lay.panes.into_iter().filter(|p| p.id != ui && p.id != slot).collect();
        if panes != self.panes {
            self.panes = panes;
            self.rebuild();
        }
        // 読んでいる間にキーか操作があれば、居場所は次に見直す
        if turn != self.turn || self.on_the_way() {
            return;
        }
        if lost {
            self.moved = true; // 借りていたペインが、ほかから閉じられた。右の画面を戻す
        }
        if stray {
            self.todo.push(Do::Adopt(self.target()));
        }
        if window != self.window {
            self.window = window;
            self.todo.push(Do::Fit);
        }
        if !visible && !borrowed.is_empty() {
            self.todo.push(Do::Restore); // 見ていない間は、借りたペインを元の場所に置いておく
        } else if visible && borrowed != self.target().pane {
            self.moved = true;
        }
        self.borrowed = borrowed;
        self.set_inside(inside);
    }

    fn set_inside(&mut self, inside: bool) {
        if inside {
            if self.level != Level::Input {
                self.back = self.level; // prefix h/j/k/l やマウスで右へ入った
            }
            if !self.inside {
                self.todo.push(Do::Show(self.target())); // 右の会話へ、利用者が来たことを伝える
            }
            self.level = Level::Input;
        } else if self.level == Level::Input {
            self.level = self.back;
            self.todo.push(Do::Show(self.target()));
        }
        self.inside = inside;
        self.ask_detail(false);
    }

    // ---------- 結果 ----------

    fn tell(&mut self, text: String) {
        // 問いの文を消さない
        if self.ask.is_some() { self.heard.push(text) } else { self.message = text }
    }

    pub fn on_done(&mut self, did: Did) {
        if let Did::Shown { inside, turn } = did {
            if turn == self.turn && !self.on_the_way() {
                self.set_inside(inside);
            }
            return;
        }
        self.turn += 1;
        match did {
            Did::Entered(result) => {
                let held = std::mem::take(&mut self.held);
                let Some(target) = self.entering.take() else { return };
                match result {
                    Ok(_) => {
                        if self.level != Level::Input {
                            self.back = self.level;
                        }
                        if !target.agent.is_empty() {
                            self.todo.push(Do::Select(target.agent.clone()));
                        }
                        (self.level, self.inside, self.moved) = (Level::Input, true, false);
                        let (keys, rest): (Vec<_>, Vec<_>) = held.into_iter().partition(|k| !matches!(k.code, KeyCode::F(_)));
                        if target.pane.is_empty() && !keys.is_empty() {
                            self.todo.push(Do::Type(keys));
                        } else if !keys.is_empty() {
                            // 承認を待っている画面に、見ないまま打ったキーを入れない
                            self.todo.push(Do::Notify("Keys typed while opening were not sent".into()));
                        }
                        rest.into_iter().for_each(|k| self.key(k));
                    }
                    // 空なら、Desktop で開いた
                    Err(why) => self.tell(why),
                }
            }
            Did::NotOpened(why) => {
                // 開くはずだった会話へのキーを、一覧の操作にしない
                self.opening = false;
                self.held.clear();
                self.message.clear();
                self.tell(why);
            }
            Did::Moved { agent, asked, written } => {
                let key = Key::Agent(agent);
                let now = self.groups.iter().find(|g| g.find(&key).is_some()).map(|g| g.name.clone()).unwrap_or_default();
                // 移した行を選んだままにする。その間に行を移っていれば、動かさない
                if !now.is_empty() && self.project.as_ref().is_some_and(|p| self.inner.get(p) == Some(&key)) {
                    self.select(&now, key);
                }
                self.tell(match (written, asked) {
                    (Some(name), _) => format!("Moved to \"{name}\""),
                    (None, Some(name)) => format!("Already in \"{name}\" by its directory. Override removed"),
                    (None, None) => format!("Override removed. Now in {now}"),
                });
            }
            Did::Shown { .. } => {}
            Did::Opened { agent, pane, group, said } => {
                self.opening = false;
                self.message.clear();
                if !said.is_empty() {
                    self.tell(said);
                }
                if !pane.is_empty() {
                    // 次に tmux を読むまで、いま開いたペインを知らないままにしない
                    self.panes.retain(|p| p.agent != agent);
                    self.panes.push(Pane::of(&pane, &agent));
                    self.rebuild();
                }
                let found = self.groups.iter().find(|g| g.find(&Key::Agent(agent.clone())).is_some()).map(|g| g.name.clone());
                if let Some(group) = found.or(group) {
                    self.select(&group, Key::Agent(agent.clone()));
                }
                if self.level == Level::Projects {
                    self.level = Level::Sessions;
                }
                self.enter(Target { agent, pane });
            }
            Did::Requests(asked) => self.on_requests(asked),
            Did::Files { target, folder, top, files } => {
                if self.ask.is_some() {
                    return;
                }
                self.ask = Some(Ask::File { target, folder, top, files, at: 0, inside: self.inside });
                if self.inside {
                    self.todo.push(Do::FocusList);
                    (self.level, self.inside) = (self.back, false);
                }
            }
            Did::Beside(Ok(())) => self.set_inside(true),
            Did::Beside(Err(why)) => {
                if self.inside {
                    self.todo.push(Do::Notify(why.clone()));
                }
                self.tell(why);
            }
            Did::Said(text) => self.tell(text),
        }
        self.ask_detail(false);
    }

    fn on_requests(&mut self, asked: Vec<(char, String)>) {
        let doing = match &self.ask {
            Some(Ask::Close { .. }) => Some("Waiting for y or n to close. Press n"),
            Some(Ask::Start { .. }) => Some("Choosing what to start. Press Esc"),
            Some(Ask::Move { .. }) => Some("Choosing where to move a session. Press Esc"),
            Some(Ask::Model { .. }) => Some("Choosing a model. Press Esc"),
            Some(Ask::Folder { .. }) => Some("Choosing a folder for a new session. Press Esc"),
            Some(Ask::Form(_)) => Some("Editing a project. Press Esc"),
            _ => None,
        };
        if let Some(doing) = doing {
            self.todo.push(Do::Notify(format!("{doing} first")));
            return;
        }
        let Some((key, origin)) = asked.into_iter().next_back() else { return };
        self.ask = None;
        self.message.clear();
        let (target, folder) = (self.target(), self.current().map(|r| r.folder.clone()).unwrap_or_default());
        if target.is_empty() {
            self.message = "No running session to open a pane beside".into();
        } else {
            self.todo.push(Do::Beside { key, origin, target, folder });
        }
    }

    // ---------- キー ----------

    fn enter(&mut self, target: Target) {
        self.entering = Some(target.clone());
        self.todo.push(Do::Enter(target));
    }

    /// 選んでいる行の中へ入る。製品の親で右に出せるペインが無ければ、理由を出す。
    fn go_in(&mut self, row: &Row) {
        let (target, product) = (self.target(), row.product.as_ref());
        if product.is_some_and(|p| p.mismatch) {
            self.message = crate::external::DIFFERENT_CONVERSATION.into();
            return;
        }
        let refused = match product {
            _ if row.ended => Some("Session has ended. Press r to resume".to_string()),
            Some(p) if p.closed => Some("Session is not open. Press r to resume".into()),
            Some(p) if row.pane.is_none() => Some(p.place.as_ref().map_or("This session is not in a tmux pane".into(), |at| format!("This session is in another tmux server ({})", at.socket))),
            _ => None,
        };
        match (product.filter(|p| p.provider == Provider::Codex).and_then(|p| p.conversation.clone()), refused) {
            (Some(conversation), refused) => {
                self.entering = Some(target.clone());
                self.todo.push(Do::Codex { conversation, target, refused });
            }
            (None, Some(why)) => self.message = why,
            (None, None) => self.enter(target),
        }
    }

    /// 会話を開くことを頼む。製品の起動には数秒かかるので、済むまでキーを待たせる。
    fn open(&mut self, todo: Do, product: Option<Provider>) {
        self.message = product.map(|p| format!("Starting {}", label_of(p))).unwrap_or_default();
        self.opening = true;
        self.todo.push(todo);
    }

    fn provider(&self, agent: &str) -> Option<Provider> {
        self.records.as_ref()?.products.get(agent).map(|p| p.provider)
    }

    pub fn paste(&mut self, text: &str) {
        self.turn += 1;
        if let Some(Ask::Form(form)) = &mut self.ask {
            form.paste(text);
        }
    }

    pub fn key(&mut self, key: KeyEvent) {
        if self.on_the_way() {
            self.held.push(key);
            return;
        }
        self.turn += 1;
        self.press(key);
        if self.ask.is_none() && !self.heard.is_empty() {
            self.message = std::mem::take(&mut self.heard).join("; ");
        }
        self.ask_detail(false);
    }

    fn press(&mut self, key: KeyEvent) {
        if key.code == KeyCode::F(10) {
            self.todo.push(Do::Requests);
            return;
        }
        let switch = match key.code {
            KeyCode::F(11) => Some(true),
            KeyCode::F(12) => Some(false),
            _ => None,
        };
        if self.ask.is_some() && !(switch.is_some() && matches!(self.ask, Some(Ask::File { .. }))) {
            self.answer(key);
            return;
        }
        self.ask = None;
        self.message.clear();
        if let Some(next) = switch {
            self.switch_project(next);
            return;
        }
        if self.level == Level::Input {
            // 一覧でキーを押したのだから、右から戻ってきている
            (self.level, self.inside) = (self.back, false);
            self.todo.push(Do::Show(self.target()));
        }
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('d') if control => self.scroll(self.note_height as isize / 2),
            KeyCode::Char('u') if control => self.scroll(-(self.note_height as isize / 2)),
            _ if control => {}
            KeyCode::Char('j') | KeyCode::Down => self.step(1),
            KeyCode::Char('k') | KeyCode::Up => self.step(-1),
            KeyCode::Char('g') => self.step(isize::MIN / 2),
            KeyCode::Char('G') => self.step(isize::MAX / 2),
            KeyCode::Char('J') => self.scroll(1),
            KeyCode::Char('K') => self.scroll(-1),
            KeyCode::Char('h') if self.level == Level::Sessions => self.toggle_subs(),
            KeyCode::Char('h') => {
                self.all_ended = !self.all_ended;
                self.rebuild();
                self.message = if self.all_ended { "Showing all ended sessions".into() } else { format!("Showing the {RECENT_ENDED} most recent ended sessions per project") };
            }
            KeyCode::Char('a') => {
                self.plain = !self.plain;
                self.rebuild();
                self.message = if self.plain { "Showing panes without an agent" } else { "Hiding panes without an agent" }.into();
            }
            KeyCode::Char('p') => self.open_parent(),
            KeyCode::Char('n') => self.start(),
            KeyCode::Char('N') => {
                // 最初の1つは、画面を開いたフォルダを入れておく
                let first = self.records.as_ref().filter(|r| r.config.projects.is_empty()).and_then(|r| r.from.clone());
                let folder = self.current().filter(|r| self.project.as_deref() == Some(OTHER) && !r.folder.is_empty()).map(|r| r.folder.clone()).or(first);
                self.ask = Some(Ask::Form(Form::add(folder.as_deref())));
            }
            _ if self.level == Level::Projects => self.key_projects(key.code),
            KeyCode::Char('q') | KeyCode::Esc => self.level = Level::Projects,
            code => match self.current().cloned() {
                None => self.message = format!("Nothing in {}", self.project.as_deref().unwrap_or_default()),
                Some(row) => self.key_session(code, &row),
            },
        }
    }

    fn scroll(&mut self, by: isize) {
        self.note_top = self.note_top.saturating_add_signed(by); // 下の端は、描くときに止める
    }

    /// j / k / g / G。Project の行も会話の行も区別せず、一覧の行を動く。
    fn step(&mut self, by: isize) {
        let mut lines: Vec<(&str, Option<&Key>)> = vec![];
        for group in &self.groups {
            lines.push((&group.name, None));
            lines.extend(group.rows.iter().filter(|r| r.selectable()).map(|r| (group.name.as_str(), Some(&r.key))));
        }
        if lines.is_empty() {
            return;
        }
        let here = (self.project.as_deref().unwrap_or_default(), if self.level == Level::Projects { None } else { self.current().map(|r| &r.key) });
        let at = lines.iter().position(|l| *l == here).unwrap_or(0);
        let to = at.saturating_add_signed(by).min(lines.len() - 1);
        let (group, key) = (lines[to].0.to_string(), lines[to].1.cloned());
        if to == at {
            self.message = "No more rows".into();
            return;
        }
        self.level = if key.is_some() { Level::Sessions } else { Level::Projects };
        self.project = Some(group.clone());
        if let Some(key) = key {
            self.inner.insert(group, key);
        }
        (self.moved, self.moving) = (true, true);
    }

    /// C-j / C-k。操作している場所を保ったまま、隣の Project の一番上の会話へ移る。
    fn switch_project(&mut self, next: bool) {
        let Some(at) = self.groups.iter().position(|g| Some(&g.name) == self.project.as_ref()) else { return };
        let to = if next { at + 1 } else { at + self.groups.len() - 1 } % self.groups.len();
        let group = &self.groups[to];
        let (name, first) = (group.name.clone(), group.first().map(|r| r.key.clone()));
        self.project = Some(name.clone());
        self.moving = true;
        match first {
            Some(key) => drop(self.inner.insert(name.clone(), key)),
            None => drop(self.inner.remove(&name)),
        }
        let target = self.target();
        if target.is_empty() && self.level == Level::Input {
            (self.level, self.inside) = (Level::Sessions, false);
        }
        if target.is_empty() && self.level == Level::Sessions {
            self.message = format!("Nothing in {name}");
        }
        // 右に居れば、移った先でも右に居る
        if self.level == Level::Input { self.todo.push(Do::Show(target)) } else { self.moved = true }
    }

    fn key_projects(&mut self, code: KeyCode) {
        let Some(group) = self.group() else {
            if matches!(code, KeyCode::Char('q') | KeyCode::Esc) {
                self.todo.push(Do::Leave(None));
            }
            return;
        };
        match code {
            KeyCode::Char('q') | KeyCode::Esc => self.todo.push(Do::Leave(None)),
            KeyCode::Char('i') => match self.current().cloned() {
                Some(row) if row.key == Key::Master => self.open_master(),
                Some(row) if row.product.is_some() => self.go_in(&row),
                Some(_) => self.enter(self.target()),
                None => self.message = "Nothing to open".into(),
            },
            KeyCode::Enter => {
                if group.first().is_some() {
                    self.level = Level::Sessions;
                } else {
                    self.message = format!("No sessions in {}. Press n to start one", group.name);
                }
            }
            KeyCode::Char('e') => match &group.project {
                Some(project) => self.ask = Some(Ask::Form(Form::edit(project))),
                None => self.message = format!("{} has no settings. Press N to add a project", group.name),
            },
            KeyCode::Char(c @ ('x' | 'o' | 'r' | 'm' | 'f' | 'R')) => self.message = format!("Press Enter to open the project, then {c} on a session"),
            _ => {}
        }
    }

    fn key_session(&mut self, code: KeyCode, row: &Row) {
        let agent = row.agent().map(String::from);
        if row.key == Key::Master {
            match code {
                KeyCode::Enter | KeyCode::Char('i') => self.open_master(),
                KeyCode::Char('x' | 'o' | 'e' | 'r' | 'f' | 'R' | 'm') => self.message = "Master is not started. Press Enter to open it".into(),
                _ => {}
            }
            return;
        }
        match (code, agent) {
            (KeyCode::Enter | KeyCode::Char('i'), _) => self.go_in(row),
            (KeyCode::Char('x' | 'o' | 'r' | 'R'), _) if row.product.as_ref().is_some_and(|p| p.mismatch && !row.ended) => {
                self.message = crate::external::DIFFERENT_CONVERSATION.into();
            }
            (KeyCode::Char('x'), _) if row.ended => self.message = "Session has already ended".into(),
            (KeyCode::Char('x'), _) => {
                let busy = if row.state == Some(AgentState::Running) { " (running)" } else { "" };
                let what = match &row.product {
                    Some(p) => format!("{} session", label_of(p.provider)),
                    None => if row.kind == Kind::Pane { "pane" } else { "session" }.into(),
                };
                self.message = format!("Close {what} \"{}\"{busy}? (y/n)", clip(&row.title, 40));
                self.ask = Some(Ask::Close { key: row.key.clone(), title: row.title.clone() });
            }
            (KeyCode::Char('o'), _) => match &row.pane {
                Some(_) => self.todo.push(Do::Leave(Some(self.target()))),
                None => self.message = "This session is not in a tmux pane".into(),
            },
            (KeyCode::Char('e' | 'r' | 'm' | 'f' | 'R'), None) => self.message = "Not an agent session".into(),
            (KeyCode::Char('e'), Some(_)) => self.full = !self.full,
            (KeyCode::Char('r'), Some(agent)) => {
                if row.product.as_ref().map_or(matches!(row.state, Some(AgentState::Stopped | AgentState::Failed | AgentState::Unknown)), |p| p.closed || row.ended) {
                    self.resume(agent);
                } else if row.product.is_some() {
                    self.message = "Only ended sessions can be resumed".into();
                } else {
                    self.message = "Only stopped, failed or unknown sessions can be resumed".into();
                }
            }
            (KeyCode::Char('f'), Some(agent)) if self.master(&agent) => self.message = "There is only one Master, so it cannot be forked. Press R to rotate it".into(),
            (KeyCode::Char('R'), Some(agent)) if row.ended => {
                self.message = match &row.product {
                    _ if self.master(&agent) => "Session has ended. Press r to resume it",
                    Some(_) => "Session has ended. Press r to resume it, or f to fork from its records",
                    None => "Session has ended. Press r to resume it, or f to fork from its history",
                }
                .into();
            }
            (KeyCode::Char('f' | 'R'), Some(_)) if row.product.as_ref().is_some_and(|p| p.closed && !row.ended) => self.message = "Session is not open. Press r to resume".into(),
            (KeyCode::Char('f' | 'R'), Some(agent)) => self.succeed(agent, row, code == KeyCode::Char('R')),
            // Master は、いつも一番上に出す
            (KeyCode::Char('m'), Some(agent)) if self.master(&agent) => self.message = "The Master belongs to no project".into(),
            (KeyCode::Char('m'), Some(agent)) => {
                let projects: Vec<String> = self.records.iter().flat_map(|r| &r.config.projects).map(|p| p.name.clone()).collect();
                if projects.is_empty() {
                    self.message = "No projects. Press N to add one".into();
                } else {
                    self.ask = Some(Ask::Move { agent, projects });
                }
            }
            _ => {}
        }
    }

    fn master(&self, agent: &str) -> bool {
        self.records.as_ref().and_then(|r| r.seen(agent)).is_some_and(|s| s.agent.role == Role::Master)
    }

    fn resume(&mut self, agent: String) {
        let seen = self.records.as_ref().and_then(|r| r.seen(&agent));
        if seen.is_some_and(|s| s.unwatched) {
            self.message = format!("{WAITING} (manager not running)");
            return;
        }
        let next = self.records.as_ref().and_then(|r| Some(r.title(r.seen(&agent)?.agent.transferred_to.as_ref()?)));
        match next {
            Some(title) => self.message = format!("Rotated to \"{}\". It continues there", clip(&title, 40)),
            None => {
                let product = self.provider(&agent);
                self.open(Do::Resume { agent }, product);
            }
        }
    }

    /// f / R。元の会話に続く新しい会話のモデルを選ばせる。
    fn succeed(&mut self, agent: String, row: &Row, rotate: bool) {
        let Some((records, seen)) = self.records.as_ref().and_then(|r| Some((r, r.seen(&agent)?))) else { return };
        // 一覧で別の Project に移してあっても、作業する Project は変わらない。設定から外れた Project の会話も、記録にある場所のまま引き継ぐ
        let here = records.config.projects.iter().find(|p| p.root.as_os_str() == seen.root.as_str());
        let project = here.cloned().unwrap_or_else(|| Project { name: seen.agent.project.clone(), root: seen.root.clone().into(), subdirs: vec![], default_model: String::new(), description: String::new(), skills: vec![] });
        let product = row.product.as_ref().map(|p| p.provider);
        let models = match product {
            Some(provider) => {
                if let Err(why) = (self.machine.available)(provider) {
                    self.message = why.message;
                    return;
                }
                let names = if provider == Provider::Codex { (self.machine.codex_models)() } else { CLAUDE_MODELS.map(String::from).to_vec() };
                // Master はどの Project の仕事もしないので、置き場所の Project のモデルは使わない
                let model = if self.master(&agent) { String::new() } else { registered(&project, provider) };
                let default = (if model.is_empty() { format!("default ({} default)", provider.as_str()) } else { format!("default ({model})") }, model);
                std::iter::once(default).chain(names.into_iter().map(|n| (n.clone(), n))).collect()
            }
            None => {
                let default = records.config.choose_model(&project, None);
                let mut names: Vec<String> = records.config.models.keys().cloned().collect();
                if names.is_empty() {
                    self.message = default.err().map(|e| e.message).unwrap_or_default();
                    return;
                }
                let default = default.unwrap_or_default();
                names.sort_by_key(|m| *m != default);
                names.into_iter().map(|n| (if n == default { format!("{n} (default)") } else { n.clone() }, n)).collect()
            }
        };
        let (title, short) = (row.title.clone(), clip(&row.title, 40));
        let busy = if row.state == Some(AgentState::Running) { " (running)" } else { "" };
        self.message = match (rotate, product) {
            (true, None) => format!("Rotate{busy} = stop it, continue in a new session: \"{short}\""),
            (true, Some(_)) => format!("Rotate{busy} = close it, start fresh from its records: \"{short}\""),
            (false, None) => format!("Fork = new session from its history: \"{short}\""),
            (false, Some(_)) => format!("Fork = new session from its records: \"{short}\""),
        };
        self.ask = Some(Ask::Model { agent, title, rotate, project, models });
    }

    /// まだ無い Master を開く。Project は、cli::open_master と同じく最初のもの。
    fn open_master(&mut self) {
        let Some(config) = self.records.as_ref().map(|r| &r.config) else { return };
        let Some(project) = config.projects.first() else {
            self.message = "Press N to register a project".into();
            return;
        };
        let product = new_master(config, project).provider;
        match product.map(self.machine.available) {
            Some(Err(why)) => self.message = why.message,
            _ => self.open(Do::Master, product),
        }
    }

    fn open_parent(&mut self) {
        let chosen = self.current().filter(|r| self.level == Level::Sessions && r.kind == Kind::Session).cloned();
        let master = self.project.as_deref() == Some(MASTER) && self.current().is_some_and(|r| r.key == Key::Master);
        if master {
            self.open_master();
            return;
        }
        if let Some(row) = chosen {
            match row.agent().filter(|_| row.ended || row.product.as_ref().is_some_and(|p| p.closed)) {
                Some(agent) => self.resume(agent.to_string()),
                None => self.go_in(&row),
            }
            return;
        }
        match self.group().and_then(|g| g.project.clone()) {
            Some(project) => self.open(Do::Parent(project), STARTS[0]),
            None if self.project.as_deref() == Some(MASTER) && self.current().is_some() => self.enter(self.target()),
            None => self.message = "Press N to register a project".into(),
        }
    }

    /// n。新しく始める製品を選ばせる。
    fn start(&mut self) {
        let Some(group) = self.group() else {
            self.message = "No project selected".into();
            return;
        };
        match group.project.clone() {
            Some(project) => self.ask = Some(Ask::Start { project }),
            None => self.message = "Select a project to start a session".into(),
        }
    }

    /// 始めるものが決まった。場所が2つ以上あれば選ばせる。モデルは、現行と同じく聞かず、登録したものを使う。
    fn chosen(&mut self, project: Project, start: Option<Provider>) {
        let ready = match start {
            Some(provider) => (self.machine.available)(provider),
            None => self.records.as_ref().map_or(Ok(()), |r| r.config.choose_model(&project, None).map(drop)),
        };
        if let Err(why) = ready {
            self.message = why.message;
            return;
        }
        let mut dirs = project.folders();
        dirs.truncate(9);
        if dirs.len() == 1 {
            self.create(project.root.clone(), project, start);
        } else {
            self.message.clear();
            self.ask = Some(Ask::Folder { project, start, dirs });
        }
    }

    fn create(&mut self, cwd: std::path::PathBuf, project: Project, start: Option<Provider>) {
        let model = start.map(|provider| registered(&project, provider)).unwrap_or_default();
        self.open(Do::Create { project, start, cwd, model }, start);
    }

    /// 問いの途中のキー。
    fn answer(&mut self, key: KeyEvent) {
        let number = match key.code {
            KeyCode::Char(c) => c.to_digit(10).and_then(|n| (n as usize).checked_sub(1)),
            _ => None,
        };
        let enter = key.code == KeyCode::Enter;
        let Some(ask) = self.ask.take() else { return };
        if let Ask::Form(mut form) = ask {
            let Some(records) = &self.records else { return };
            match form.key(key, &self.paths, &records.config) {
                Step::Going => self.ask = Some(Ask::Form(form)),
                Step::Cancelled => self.message = "Cancelled".into(),
                Step::Saved(project) => self.on_saved(form.old.as_deref(), project),
            }
            return;
        }
        if key.code == KeyCode::Esc || (key.code == KeyCode::Char('q') && matches!(ask, Ask::File { .. })) {
            self.message = "Cancelled".into();
            if let Ask::File { target, inside: true, .. } = ask {
                self.enter(target);
            }
            return;
        }
        match ask {
            Ask::Close { key: row, title } => {
                if key.code != KeyCode::Char('y') || self.current().map(|r| &r.key) != Some(&row) {
                    self.message = "Cancelled".into();
                    return;
                }
                self.message.clear();
                match row {
                    Key::Agent(agent) => self.todo.push(Do::Stop { agent, title }),
                    Key::Pane(pane) => self.todo.push(Do::ClosePane(pane)),
                    Key::Master => {}
                }
            }
            Ask::Start { project } => match if enter { Some(0) } else { number }.and_then(|n| STARTS.get(n)) {
                Some(start) => self.chosen(project, *start),
                None => self.ask = Some(Ask::Start { project }),
            },
            Ask::Model { agent, title, rotate, project, models } => match if enter { Some(0) } else { number }.and_then(|n| models.get(n)).cloned() {
                Some((_, model)) => {
                    let product = self.provider(&agent);
                    self.open(if rotate { Do::Rotate { agent, title, project, model } } else { Do::Fork { agent, title, project, model } }, product);
                }
                None => self.ask = Some(Ask::Model { agent, title, rotate, project, models }),
            },
            Ask::Folder { project, start, dirs } => match number.and_then(|n| dirs.get(n)) {
                Some((_, cwd)) => self.create(cwd.clone(), project, start),
                None => self.ask = Some(Ask::Folder { project, start, dirs }),
            },
            Ask::Move { agent, projects } => {
                let pressed = if let KeyCode::Char(c) = key.code { Some(c) } else { None };
                let to = pressed.and_then(|c| MOVE_KEYS.find(c)).and_then(|at| projects.get(at)).cloned();
                if to.is_some() || pressed == Some('0') {
                    self.todo.push(Do::Move { agent, project: to });
                } else {
                    self.ask = Some(Ask::Move { agent, projects });
                }
            }
            Ask::File { target, folder, top, files, at, inside } => {
                let chosen = if enter { Some(at) } else { number.filter(|n| *n < files.len()) };
                if let Some(chosen) = chosen {
                    self.message.clear();
                    self.todo.push(Do::Vim { target, folder, file: format!("{top}/{}", files[chosen]) });
                    return;
                }
                let at = match key.code {
                    KeyCode::Char('j') | KeyCode::Down => (at + 1).min(files.len() - 1),
                    KeyCode::Char('k') | KeyCode::Up => at.saturating_sub(1),
                    KeyCode::Char('g') => 0,
                    KeyCode::Char('G') => files.len() - 1,
                    _ => at,
                };
                self.ask = Some(Ask::File { target, folder, top, files, at, inside });
            }
            Ask::Form(_) => {}
        }
    }

    fn on_saved(&mut self, old: Option<&str>, project: Project) {
        if let Some(records) = &mut self.records {
            match records.config.projects.iter_mut().find(|p| Some(p.name.as_str()) == old) {
                Some(before) => *before = project.clone(),
                None => records.config.projects.push(project.clone()),
            }
        }
        if let Some(key) = old.and_then(|o| self.inner.remove(o)) {
            self.inner.insert(project.name.clone(), key);
        }
        (self.project, self.level, self.moved) = (Some(project.name.clone()), Level::Projects, true);
        self.rebuild();
        self.message = format!("{} project \"{}\" ({})", if old.is_some() { "Saved" } else { "Added" }, project.name, crate::config::short_path(&project.root));
        self.todo.extend([Do::Rename(project), Do::Refresh]);
    }
}
