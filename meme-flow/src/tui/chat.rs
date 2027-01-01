//! 右の会話の画面。選んだエージェントの会話を出し、本人の依頼・返信・訂正・取消と、承認を受け取る。
//!
//! DB には触らず、してほしいこと(Do)を並べて、結果を受け取る。届いたものは会話の側だけを書き直し、入力欄には触らない。

use std::collections::HashMap;

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::style::Style;
use serde_json::{Value, json};

use super::canvas::{BOLD, DIM, PLAIN, canvas, put};
use super::draw::{WAITING, kind_name, sender};
use super::list::Product;
use super::text::{clean, clip, clock, graphemes, line, pack, reveal, tail, width, wrap};
use crate::store::view::{Said, Seen, Talk};
use crate::store::{Approval, Event, Question, Request};
use crate::types::{AgentState, CallState, EventKind, Origin, new_id};

/// 一度に読む会話の数。先頭まで戻ったら、倍に増やす。
const PAGE: i64 = 100;

/// 送るものの種類。届いたものに合わせて勝手に変えない。変えるのは、本人か、会話に入ったときと送った後だけ。
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Mode {
    #[default]
    Request,
    Reply(String),
    Correct(String),
    /// 依頼の ID
    Cancel(String),
}

/// Tab で回る先。
#[derive(Clone)]
enum Stop {
    Mode(Mode),
    Review(Approval),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Do {
    Load { agent: String, limit: i64 },
    Send { agent: String, key: String, mode: Mode, text: String },
    /// event は、本人が見ていた、承認を求めるイベント
    Approve { agent: String, key: String, event: String, granted: bool },
    SaveDraft { agent: String, draft: String },
    /// 本人が読んだ位置
    Ack { agent: String, through: i64 },
}

/// 1つの会話の、いまの中身。
#[derive(Debug, Clone)]
pub struct Feed {
    pub agent: String,
    pub seen: Option<Seen>,
    pub titles: HashMap<String, String>,
    pub talk: Talk,
    pub questions: Vec<Question>,
    pub approvals: Vec<Approval>,
    /// 終わっていない依頼。新しい順
    pub open: Vec<Request>,
    /// 訂正できる、本人の依頼。新しい順
    pub own: Vec<Event>,
    pub manager: bool,
    /// 製品の CLI で動く親なら、いま見えた様子
    pub product: Option<Product>,
    /// 前に残した下書き。最初に読んだときだけ使う
    pub draft: Option<String>,
    pub limit: i64,
    pub at: i64,
}

#[derive(Debug, Clone, Default)]
struct Draft {
    text: String,
    /// text の中の位置(バイト)
    at: usize,
    mode: Mode,
    /// 同じ内容を送り直しても、1回だけ受け付けられるようにするキー
    key: String,
    /// 前に残したものを読み終えたか
    loaded: bool,
}

impl Draft {
    fn json(&self) -> String {
        if self.text.is_empty() {
            return String::new();
        }
        let (kind, event) = match &self.mode {
            Mode::Request => ("request", ""),
            Mode::Reply(event) => ("reply", event.as_str()),
            Mode::Correct(event) => ("correction", event.as_str()),
            Mode::Cancel(request) => ("cancel", request.as_str()),
        };
        json!({"text": self.text, "kind": kind, "event": event, "key": self.key}).to_string()
    }
    fn restore(&mut self, saved: &str) {
        let Ok(saved) = serde_json::from_str::<Value>(saved) else { return };
        let text = |key: &str| saved[key].as_str().unwrap_or_default().to_string();
        (self.text, self.key) = (text("text"), text("key"));
        self.at = self.text.len();
        self.mode = match text("kind").as_str() {
            "reply" => Mode::Reply(text("event")),
            "correction" => Mode::Correct(text("event")),
            "cancel" => Mode::Cancel(text("event")),
            _ => Mode::Request,
        };
    }
    fn insert(&mut self, text: &str) {
        self.text.insert_str(self.at, text);
        self.at += text.len();
        self.key.clear();
    }
    fn remove(&mut self, from: usize, to: usize) {
        self.text.replace_range(from..to, "");
        self.at = from;
        self.key.clear();
    }
    fn before(&self) -> usize {
        graphemes(&self.text[..self.at]).next_back().map_or(0, |(g, _)| self.at - g.len())
    }
    fn after(&self) -> usize {
        graphemes(&self.text[self.at..]).next().map_or(self.at, |(g, _)| self.at + g.len())
    }
    fn line_start(&self) -> usize {
        self.text[..self.at].rfind('\n').map_or(0, |i| i + 1)
    }
    fn line_end(&self) -> usize {
        self.text[self.at..].find('\n').map_or(self.text.len(), |i| self.at + i)
    }
    /// 折り返した行と、その始まりの位置。
    fn rows(&self, room: usize) -> Vec<(usize, String)> {
        let (mut rows, mut at) = (vec![], 0);
        for text in self.text.split('\n') {
            let start = at;
            let mut inner = start;
            for row in wrap(text, room) {
                let size = row.len();
                rows.push((inner, row));
                inner += size;
            }
            // 行の端まで打ったら、次の文字が入る行にカーソルを置く
            if rows.last().is_some_and(|(_, r)| width(r) >= room) {
                rows.push((inner, String::new()));
            }
            at = start + text.len() + 1;
        }
        rows
    }
    /// カーソルの (行, 桁)。
    fn cursor(&self, rows: &[(usize, String)]) -> (usize, usize) {
        let y = rows.iter().rposition(|(start, _)| *start <= self.at).unwrap_or(0);
        (y, width(&self.text[rows[y].0..self.at]))
    }
    fn vertical(&mut self, by: isize, room: usize) {
        let rows = self.rows(room);
        let (y, x) = self.cursor(&rows);
        let Some((start, row)) = y.checked_add_signed(by).and_then(|y| rows.get(y)) else { return };
        let (mut at, mut used) = (*start, 0);
        for (g, w) in graphemes(row) {
            if used + w > x {
                break;
            }
            at += g.len();
            used += w;
        }
        self.at = at;
    }
}

/// 承認を求められた操作の画面。開いたときの写しを持ち、着信で中身も相手も替えない。
struct Review {
    approval: Approval,
    top: usize,
    shown: bool,
    /// 最後の行まで画面に出した。見ていないものは承認させない
    read: bool,
    /// 送り直しても、1回だけ受け付けられるようにするキー
    key: String,
    sending: bool,
}

pub struct Chat {
    pub agent: String,
    inside: bool,
    feed: Option<Feed>,
    drafts: HashMap<String, Draft>,
    /// 送っている途中の相手と、その間に打たれたキー
    sending: HashMap<String, Vec<KeyEvent>>,
    review: Option<Review>,
    message: String,
    /// 下の端から、何行上を見ているか。0 なら、新しいものに付いていく
    up: usize,
    lines: Vec<(String, Style)>,
    limit: i64,
    page: usize,
    room: usize,
    acked: HashMap<String, i64>,
    saved: HashMap<String, String>,
    pub todo: Vec<Do>,
}

impl Default for Chat {
    fn default() -> Chat {
        Chat {
            agent: String::new(),
            inside: false,
            feed: None,
            drafts: HashMap::new(),
            sending: HashMap::new(),
            review: None,
            message: String::new(),
            up: 0,
            lines: vec![],
            limit: PAGE,
            page: 10,
            room: 40,
            acked: HashMap::new(),
            saved: HashMap::new(),
            todo: vec![],
        }
    }
}

impl Chat {
    /// 出す相手が決まった。キーを扱う前にも呼び、前の相手にキーが入らないようにする。
    pub fn aim(&mut self, agent: &str, inside: bool) {
        let entered = inside && !self.inside;
        self.inside = inside;
        if agent != self.agent {
            self.keep();
            self.agent = agent.to_string();
            (self.feed, self.up, self.limit, self.lines, self.message) = (None, 0, PAGE, vec![], String::new());
            self.review = None;
            if !agent.is_empty() {
                self.todo.push(Do::Load { agent: agent.to_string(), limit: PAGE });
            }
        } else if entered {
            self.choose();
        }
        self.ack();
    }

    /// 下書きが空なら、送るものの種類を決め直す。答えを待っている質問があれば、その返信にする。
    fn choose(&mut self) {
        let Some(feed) = &self.feed else { return };
        let first = feed.questions.first().map(|q| Mode::Reply(q.event_id.clone())).unwrap_or_default();
        let draft = self.drafts.entry(self.agent.clone()).or_default();
        if draft.text.is_empty() {
            draft.mode = first;
        }
    }

    pub fn on_feed(&mut self, feed: Feed) {
        // 相手を変える前に頼んだものが、遅れて届いた
        if feed.agent != self.agent {
            return;
        }
        let first = self.feed.is_none();
        let grown = feed.limit != self.feed.as_ref().map_or(feed.limit, |f| f.limit);
        let draft = self.drafts.entry(self.agent.clone()).or_default();
        if !draft.loaded {
            draft.loaded = true;
            if let Some(saved) = feed.draft.as_deref().filter(|_| draft.text.is_empty()) {
                draft.restore(saved);
                self.saved.insert(self.agent.clone(), saved.to_string());
            }
        }
        self.feed = Some(feed);
        if first {
            self.choose();
        }
        let before = self.lines.len();
        self.render();
        // 前のほうを読んでいる間に増えても、見ている行を動かさない
        if self.up > 0 && !grown {
            self.up = (self.up + self.lines.len()).saturating_sub(before);
        }
        self.ack();
    }

    /// 利用者が会話の中に居て、新しいものまで見えていれば、読んだことにする。
    fn ack(&mut self) {
        let Some(feed) = self.feed.as_ref().filter(|_| self.inside && self.up == 0) else { return };
        let through = feed.talk.said.iter().filter_map(|(_, s)| if let Said::Event(e) = s { Some(e.seq) } else { None }).max().unwrap_or(0);
        if through > self.acked.get(&self.agent).copied().unwrap_or(0) {
            self.acked.insert(self.agent.clone(), through);
            self.todo.push(Do::Ack { agent: self.agent.clone(), through });
        }
    }

    /// 下書きを残す。打つのが途切れたときと、相手が替わるときに呼ぶ。
    pub fn keep(&mut self) {
        let Some(draft) = self.drafts.get(&self.agent).filter(|d| d.loaded || !d.text.is_empty()) else { return };
        let json = draft.json();
        if self.saved.get(&self.agent).map_or("", String::as_str) != json {
            self.saved.insert(self.agent.clone(), json.clone());
            self.todo.push(Do::SaveDraft { agent: self.agent.clone(), draft: json });
        }
    }

    /// 承認か拒否が済んだ。下書きには触らない。次の承認を待つものがあっても、自動では開かない。
    pub fn on_answered(&mut self, event: &str, result: Result<String, String>) {
        let Some(review) = self.review.as_mut().filter(|r| r.approval.event_id == event) else { return };
        review.sending = false;
        if result.is_ok() {
            self.review = None;
        }
        self.message = result.unwrap_or_else(|why| why);
    }

    pub fn on_sent(&mut self, agent: &str, result: Result<String, String>) {
        let held = self.sending.remove(agent).unwrap_or_default();
        let ok = result.is_ok();
        if let (true, Some(draft)) = (ok, self.drafts.get_mut(agent)) {
            *draft = Draft { loaded: true, ..Draft::default() };
        }
        if agent == self.agent {
            (self.up, self.message) = (if ok { 0 } else { self.up }, result.unwrap_or_else(|why| why));
            if ok {
                self.choose();
            }
        }
        self.keep();
        for key in held {
            // 送れなかったときは、続きを打ち込むだけにする。送り直すかは本人が決める
            if agent == self.agent && (ok || key.code != KeyCode::Enter) {
                self.key(key);
            }
        }
    }

    pub fn paste(&mut self, text: &str) {
        if !self.agent.is_empty() && self.review.is_none() && !self.sending.contains_key(&self.agent) {
            self.draft().insert(&clean(text));
        }
    }

    fn draft(&mut self) -> &mut Draft {
        self.drafts.entry(self.agent.clone()).or_default()
    }

    pub fn key(&mut self, key: KeyEvent) {
        if self.agent.is_empty() {
            return;
        }
        let (control, alt) = (key.modifiers.contains(KeyModifiers::CONTROL), key.modifiers.contains(KeyModifiers::ALT));
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        if self.review.is_some() {
            if !control && !alt {
                self.key_review(key.code);
            }
            return;
        }
        match key.code {
            KeyCode::PageUp => return self.scroll(self.page as isize),
            KeyCode::PageDown => return self.scroll(-(self.page as isize)),
            KeyCode::Up if shift => return self.scroll(3),
            KeyCode::Down if shift => return self.scroll(-3),
            _ => {}
        }
        if let Some(held) = self.sending.get_mut(&self.agent) {
            held.push(key);
            return;
        }
        self.message.clear();
        let room = self.room;
        let draft = self.draft();
        match key.code {
            KeyCode::Enter if !alt && !shift => self.send(),
            KeyCode::Enter => draft.insert("\n"),
            KeyCode::Char('j') if control => draft.insert("\n"),
            KeyCode::Char('a') if control => draft.at = draft.line_start(),
            KeyCode::Char('e') if control => draft.at = draft.line_end(),
            KeyCode::Char('u') if control => draft.remove(draft.line_start(), draft.at),
            KeyCode::Char('w') if control => {
                let kept = draft.text[..draft.at].trim_end();
                let from = kept.rfind(char::is_whitespace).map_or(0, |i| i + kept[i..].chars().next().map_or(1, char::len_utf8));
                draft.remove(from, draft.at);
            }
            KeyCode::Char(c) if !control && !alt => draft.insert(c.encode_utf8(&mut [0; 4])),
            KeyCode::Backspace => draft.remove(draft.before(), draft.at),
            KeyCode::Delete => {
                let (from, to) = (draft.at, draft.after());
                draft.remove(from, to);
            }
            KeyCode::Left => draft.at = draft.before(),
            KeyCode::Right => draft.at = draft.after(),
            KeyCode::Home => draft.at = draft.line_start(),
            KeyCode::End => draft.at = draft.line_end(),
            KeyCode::Up => draft.vertical(-1, room),
            KeyCode::Down => draft.vertical(1, room),
            KeyCode::Tab => self.turn_mode(),
            KeyCode::Esc => (draft.mode, draft.key) = (Mode::Request, String::new()),
            _ => {}
        }
    }

    /// Tab。依頼、承認(古い順)、質問への返信(古い順)、依頼の訂正(新しい順)、依頼の取消(新しい順)を回る。
    fn turn_mode(&mut self) {
        let Some(feed) = &self.feed else { return };
        let mut stops = vec![Stop::Mode(Mode::Request)];
        stops.extend(feed.approvals.iter().cloned().map(Stop::Review));
        stops.extend(feed.questions.iter().map(|q| Stop::Mode(Mode::Reply(q.event_id.clone()))));
        stops.extend(feed.own.iter().map(|e| Stop::Mode(Mode::Correct(e.id.clone()))));
        stops.extend(feed.open.iter().map(|r| Stop::Mode(Mode::Cancel(r.id.clone()))));
        let (review, mode) = (self.review.take(), self.draft().mode.clone());
        let here = |s: &Stop| match (s, &review) {
            (Stop::Review(a), Some(r)) => a.event_id == r.approval.event_id,
            (Stop::Mode(m), None) => *m == mode,
            _ => false,
        };
        let at = stops.iter().position(here).map_or(0, |i| (i + 1) % stops.len());
        match stops.swap_remove(at) {
            Stop::Mode(mode) => {
                let draft = self.draft();
                (draft.mode, draft.key) = (mode, String::new());
            }
            Stop::Review(approval) => self.review = Some(Review { approval, top: 0, shown: false, read: false, key: String::new(), sending: false }),
        }
    }

    /// 承認の画面のキー。送るのは、いま画面に出している写しのイベントだけ。
    fn key_review(&mut self, code: KeyCode) {
        let page = self.page;
        let open = self.still_open();
        let Some(review) = self.review.as_mut().filter(|r| !r.sending) else { return };
        self.message.clear();
        match code {
            KeyCode::Tab => self.turn_mode(),
            KeyCode::Esc => self.review = None,
            KeyCode::PageUp => review.top = review.top.saturating_sub(page),
            KeyCode::PageDown => review.top += page, // 下の端は、描くときに止める
            KeyCode::Up => review.top = review.top.saturating_sub(1),
            KeyCode::Down => review.top += 1,
            KeyCode::Char('y' | 'n') if !open => self.message = "No longer open. Press Esc".into(),
            KeyCode::Char('y' | 'n') if !review.shown => {} // 描く前に打たれた、別の画面に向けたキー
            KeyCode::Char('y') if !review.read => self.message = "Read to the end first (PageDown)".into(),
            KeyCode::Char(c @ ('y' | 'n')) => {
                if review.key.is_empty() {
                    review.key = new_id();
                }
                review.sending = true;
                // 承認と拒否は別の内容なので、キーも分ける
                let todo = Do::Approve { agent: self.agent.clone(), key: format!("{}:{c}", review.key), event: review.approval.event_id.clone(), granted: c == 'y' };
                self.todo.push(todo);
            }
            _ => {}
        }
    }

    /// 出している承認が、まだ答えを待っているか。
    fn still_open(&self) -> bool {
        let (Some(review), Some(feed)) = (&self.review, &self.feed) else { return false };
        feed.approvals.iter().any(|a| a.event_id == review.approval.event_id)
    }

    fn scroll(&mut self, by: isize) {
        let most = self.lines.len().saturating_sub(self.page + 1);
        if by > 0 && self.up >= most && self.feed.as_ref().is_some_and(|f| f.talk.older && f.limit == self.limit) {
            self.limit *= 2;
            self.todo.push(Do::Load { agent: self.agent.clone(), limit: self.limit });
        }
        self.up = self.up.saturating_add_signed(by).min(most);
        self.ack();
    }

    fn send(&mut self) {
        let agent = self.agent.clone();
        let draft = self.draft();
        if draft.text.trim().is_empty() {
            if matches!(draft.mode, Mode::Cancel(_)) {
                self.message = "Write why, then press Enter to cancel the request".into();
            }
            return;
        }
        if draft.key.is_empty() {
            draft.key = new_id();
        }
        let todo = Do::Send { agent: agent.clone(), key: draft.key.clone(), mode: draft.mode.clone(), text: draft.text.clone() };
        self.todo.push(todo);
        self.sending.insert(agent, vec![]);
    }

    // ---------- 描画 ----------

    fn render(&mut self) {
        self.lines = self.feed.as_ref().map(|f| lines_of(f, self.room)).unwrap_or_default();
    }

    /// 送るものの種類と、その相手の文。
    fn heading(&self) -> String {
        let Some(feed) = &self.feed else { return kind_name(EventKind::Request).into() };
        let mode = self.drafts.get(&self.agent).map(|d| d.mode.clone()).unwrap_or_default();
        match mode {
            Mode::Request => kind_name(EventKind::Request).into(),
            Mode::Reply(id) => {
                let body = feed.questions.iter().find(|q| q.event_id == id).map(|q| line(&q.body));
                format!("{}: {}", kind_name(EventKind::Reply), body.unwrap_or_else(|| "(no longer open)".into()))
            }
            Mode::Correct(id) => {
                let body = feed.own.iter().find(|e| e.id == id).map(|e| line(&e.body));
                format!("{}: {}", kind_name(EventKind::Correction), body.unwrap_or(id))
            }
            Mode::Cancel(id) => {
                let body = feed.open.iter().find(|r| r.id == id).map(|r| line(&r.body));
                format!("{}: {}", kind_name(EventKind::Cancel), body.unwrap_or_else(|| "(no longer open)".into()))
            }
        }
    }

    /// 承認の画面。操作・対象・版と、求められた中身を全部出す。
    fn draw_review(&mut self, mut buf: Buffer, room: usize) -> Buffer {
        let open = self.still_open();
        let (w, h) = (buf.area.width as usize, buf.area.height as usize);
        let Some(review) = &mut self.review else { return buf };
        let a = &review.approval;
        let head = [("操作", &a.action), ("対象", &a.target), ("版", &a.version)].map(|(k, v)| format!("{k}  {}", reveal(v).replace('\n', "<U+000A>")));
        let lines: Vec<String> = head.iter().map(String::as_str).chain(["", reveal(&a.body).as_str()]).flat_map(|t| wrap(t, room)).collect();
        let layout = |read: bool| {
            let hints: &[&str] = match (open, read) {
                (false, _) => &["Esc: back"],
                (true, true) => &["y: approve", "n: refuse", "Esc: back", "PageUp/PageDown: scroll", "Tab: next"],
                (true, false) => &["PageDown: read to the end to approve", "n: refuse", "Esc: back", "Tab: next"],
            };
            let keys = pack(hints, room);
            (h.saturating_sub(2 + keys.len()).max(1), keys)
        };
        let (mut body, mut keys) = layout(true);
        if !review.read && review.top + body < lines.len() {
            (body, keys) = layout(false);
        }
        self.page = body.saturating_sub(1).max(1);
        review.top = review.top.min(lines.len().saturating_sub(body));
        let end = (review.top + body).min(lines.len());
        for (y, text) in lines[review.top..end].iter().enumerate() {
            put(&mut buf, y, 1, text, if review.top + y < head.len() { BOLD } else { PLAIN });
        }
        review.shown = true;
        review.read |= end == lines.len();
        let note = if !open { "  (no longer open)" } else if review.sending { "  (sending)" } else { "" };
        let place = format!(" {}-{end}/{} ─", review.top + 1, lines.len());
        let title = clip(&format!("── {}{note}: {} {} ", kind_name(EventKind::Approval), line(&a.action), line(&a.target)), room.saturating_sub(width(&place)));
        let fill = (w - 1).saturating_sub(width(&title) + width(&place));
        put(&mut buf, body, 0, &(title + &"─".repeat(fill) + &place), BOLD);
        put(&mut buf, body + 1, 1, &self.message, BOLD);
        for (i, hint) in keys.iter().enumerate() {
            put(&mut buf, body + 2 + i, 1, hint, BOLD);
        }
        buf
    }

    /// 格子と、カーソルの位置。
    pub fn draw(&mut self, columns: u16, rows: u16) -> (Buffer, Option<(u16, u16)>) {
        let mut buf = canvas(columns, rows);
        let (w, h) = (columns as usize, rows as usize);
        if self.agent.is_empty() {
            for (y, text) in ["", " meme-flow", "", " The pane that belongs here is shown in the meme-flow session,", " or no session is selected."].iter().enumerate() {
                put(&mut buf, y, 1, text, PLAIN);
            }
            return (buf, None);
        }
        if h < 6 || w < 20 {
            put(&mut buf, 0, 0, "Window too small", PLAIN);
            return (buf, None);
        }
        let room = w - 3;
        if room != self.room {
            self.room = room;
            self.render();
        }
        if self.review.is_some() {
            return (self.draw_review(buf, room), None);
        }
        let empty = Draft::default();
        let draft = self.drafts.get(&self.agent).unwrap_or(&empty);
        let text = draft.rows(room);
        let (cy, cx) = draft.cursor(&text);
        let mut hints = vec!["Enter: send", "M-Enter: new line", "Tab: request / approve / reply / correct / cancel", "PageUp/PageDown: scroll"];
        let (waiting, asked) = self.feed.as_ref().map_or((0, 0), |f| (f.questions.len(), f.approvals.len()));
        let question = super::list::plural(waiting as i64, "question");
        if waiting > 0 && !matches!(draft.mode, Mode::Reply(_)) {
            hints.insert(0, &question);
        }
        let approval = format!("Tab: review {}", super::list::plural(asked as i64, "approval"));
        if asked > 0 {
            hints.insert(0, &approval);
        }
        let keys = pack(&hints, room);
        let typed = text.len().min((h / 3).max(1));
        let foot = 2 + typed + keys.len();
        let body = h.saturating_sub(foot).max(1);
        if body != self.page + 1 {
            self.page = body.saturating_sub(1).max(1);
        }

        self.up = self.up.min(self.lines.len().saturating_sub(body));
        let end = self.lines.len() - self.up;
        let shown = &self.lines[end.saturating_sub(body)..end];
        for (y, (text, style)) in shown.iter().enumerate() {
            put(&mut buf, y, 1, text, *style);
        }

        let sending = if self.sending.contains_key(&self.agent) { "  (sending)" } else { "" };
        let more = if self.up > 0 { format!(" {} more below ─", self.up) } else { String::new() };
        let head = clip(&format!("── {}{sending} ", self.heading()), room.saturating_sub(width(&more)));
        let fill = (w - 1).saturating_sub(width(&head) + width(&more));
        put(&mut buf, body, 0, &(head + &"─".repeat(fill) + &more), BOLD);
        let first = (cy + 1).saturating_sub(typed);
        for (i, (_, row)) in text.iter().skip(first).take(typed).enumerate() {
            put(&mut buf, body + 1 + i, 1, row, PLAIN);
        }
        let y = body + 1 + typed;
        put(&mut buf, y, 1, &self.message, BOLD);
        for (i, hint) in keys.iter().enumerate() {
            put(&mut buf, y + 1 + i, 1, hint, DIM);
        }
        (buf, Some(((1 + cx) as u16, (body + 1 + cy - first) as u16)))
    }
}

/// 製品の親が、まだ読んでいないものの印。
fn pending(product: &Product) -> &'static str {
    match product.waiting.first() {
        Some(&"resume") => "  保存済み・再開待ち",
        _ => "  保存済み", // 開いていても、自動では渡らない
    }
}

/// 会話を、画面の行にする。
fn lines_of(feed: &Feed, room: usize) -> Vec<(String, Style)> {
    let mut out: Vec<(String, Style)> = vec![];
    let mut spaced = true;
    let name = |id: &str| feed.titles.get(id).cloned().unwrap_or_else(|| id.chars().take(8).collect());
    let state = feed.seen.as_ref().map(|s| s.agent.state);
    let unwatched = feed.seen.as_ref().is_some_and(|s| s.unwatched);
    let gap = |out: &mut Vec<(String, Style)>, spaced: &mut bool| {
        if !*spaced {
            out.push((String::new(), PLAIN));
            *spaced = true;
        }
    };
    let text = |out: &mut Vec<(String, Style)>, text: &str| out.extend(wrap(clean(text).trim_matches('\n'), room).into_iter().map(|l| (l, PLAIN)));
    if feed.talk.older {
        out.push(("PageUp: older".into(), DIM));
        spaced = false;
    }
    for (at, said) in &feed.talk.said {
        match said {
            Said::Event(event) => {
                gap(&mut out, &mut spaced);
                let mut head = format!("── {}", kind_name(event.kind));
                let mine = event.from_agent.as_deref() == Some(feed.agent.as_str());
                if !mine {
                    head += &format!("  {}", clip(&line(&sender(event, name)), 24));
                } else if let Some(to) = &event.to_agent {
                    head += &format!("  → {}", clip(&line(&name(to)), 24));
                }
                head += &format!("  {}", clock(*at, feed.at));
                event.tasks.iter().for_each(|t| head += &format!("  #{t}"));
                if event.delivery.as_ref().is_some_and(|d| d.agent_id == feed.agent && d.presented_at.is_none()) {
                    head += match state {
                        _ if feed.product.is_some() => feed.product.as_ref().map_or("", pending),
                        Some(AgentState::Stopped | AgentState::Failed | AgentState::Unknown) if !unwatched => "  保存済み・再開待ち",
                        _ if !feed.manager => "  保存済み・実行待ち",
                        _ => "  保存済み",
                    };
                }
                let head = clip(&(head + " "), room);
                let fill = room.min(60).saturating_sub(width(&head));
                let bad = event.origin == Origin::Program && matches!(event.kind, EventKind::Monitor | EventKind::Failed);
                out.push((head + &"─".repeat(fill), if bad { super::draw::ink(super::list::Tone::Bad) } else { BOLD }));
                text(&mut out, &event.body);
                spaced = false;
                gap(&mut out, &mut spaced);
            }
            Said::Text(said) => {
                gap(&mut out, &mut spaced);
                text(&mut out, said);
                spaced = false;
                gap(&mut out, &mut spaced);
            }
            Said::Call { name, input, state } => {
                let path = || line(input["path"].as_str().unwrap_or_default());
                let (kind, what) = match name.as_str() {
                    "read_file" => ("読む", path()),
                    "list_files" => ("探す", path()),
                    "write_file" => ("変更", path()),
                    other => ("ツール", line(other)),
                };
                let note = match state {
                    CallState::Failed => "失敗  ",
                    CallState::Held => "保留  ",
                    CallState::Unknown => "結果不明  ",
                    CallState::Reconciled => "本人が照合  ",
                    CallState::Started => "実行中  ",
                    CallState::Planned | CallState::Succeeded => "",
                };
                let head = format!("{}  {note}{kind}  ", clock(*at, feed.at));
                let what = tail(&what, room.saturating_sub(width(&head)).clamp(1, 70));
                out.push((head + &what, PLAIN));
                spaced = false;
            }
        }
    }
    if !feed.talk.partial.trim().is_empty() {
        gap(&mut out, &mut spaced);
        text(&mut out, &feed.talk.partial);
        spaced = false;
    }
    match state {
        Some(AgentState::Running) => {
            gap(&mut out, &mut spaced);
            out.push(("作業中".into(), DIM));
        }
        // 製品の親は、管理プロセスが居なくても進む
        _ if feed.product.is_some() => {}
        _ if unwatched || (state == Some(AgentState::Runnable) && !feed.manager) => {
            gap(&mut out, &mut spaced);
            out.push((format!("{WAITING} (manager not running)"), BOLD));
        }
        _ => {}
    }
    out
}
