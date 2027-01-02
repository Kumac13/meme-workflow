//! tmux の操作。専用のセッションに、左の一覧と右の会話の2つのペインを並べる。
//!
//! tmux の中の会話(Claude Code や Codex)を選んだときは、そのペインを右の会話のペインと入れ替えて借りる。
//! どこに何があるかは覚えず、動かすたびに tmux から読む。前の画面が途中で終わっていても、続きから扱える。
//!
//! キーは、このセッションだけが使う表(TABLE)に割り当てる。root と prefix の表は、利用者とほかのプログラムのものなので変えない。

use std::fs::{self, OpenOptions};
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use ratatui::crossterm::terminal;
use serde_json::{Value, json};

use crate::cli::MARKS;
use crate::config::{Paths, short_path};
use crate::external::command::KEYS;
use crate::external::process::Processes;
use crate::external::tmux::{MARK, SOCKET_ENV};
use crate::store::write_whole;
use crate::types::{Error, Result, digest};

pub const SESSION: &str = "meme-flow";
/// 出していない会話の、隣のペインを置いておくセッション。
pub const SIDES: &str = "meme-flow-sides";
const TABLE: &str = "meme-flow";
/// prefix の後のキーを引く表。
const AFTER: &str = "meme-flow-prefix";
/// セッションの作りの版。違う版で作られていたら作り直す。
const LAYOUT: &str = "1";
/// 並行して動く meme-workflow のセッション。中のペインは、向こうの画面が動かしているので借りない。
const FOREIGN: [&str; 2] = ["meme-workflow", "mw-"];

const FIELDS: [&str; 17] = [
    "pane_id", "session_name", "?#{&&:#{pane_active},#{window_active}},1,", "session_attached", "window_width", "pane_dead", "@mf_ui", "@mf_slot", "@mf_owner", "@mf_side", "@mf_flag",
    "@mf_borrowed", MARK, "@mf_request", "pane_width", "pane_height", "pane_current_command",
];

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Pane {
    pub id: String,
    pub session: String,
    pub active: bool,
    pub attached: bool,
    pub window_width: usize,
    pub dead: bool,
    /// 隣のペインの持ち主(会話のペインか、エージェント)
    pub owner: String,
    /// 隣のペインの種類(tig / vim / shell)
    pub side: String,
    flag: String,
    pub borrowed: bool,
    /// このペインで動いているエージェント。起動した側が MARK に書く
    pub agent: String,
    size: (usize, usize),
    pub command: String,
    pub path: String,
}

impl Pane {
    /// エージェントを、いま開いたペイン。ほかのことは、次に読むまで分からない。
    pub fn of(id: &str, agent: &str) -> Pane {
        Pane { id: id.into(), agent: agent.into(), ..Pane::default() }
    }
    /// 一覧に出してよい、ほかのところのペインか。借りているものも含む。
    pub fn free(&self) -> bool {
        self.owner.is_empty() && !self.dead && (self.borrowed || (self.session != SESSION && self.session != SIDES && !FOREIGN.iter().any(|f| self.session.starts_with(f))))
    }
}

/// いまの配置。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Layout {
    pub panes: Vec<Pane>,
    pub ui: String,
    /// 右の会話の画面のペイン。借りている間は、借りたペインの元の場所に居る
    pub slot: String,
    /// 押されたが、まだ扱っていないキー(prefix の後の t / e / s / v)がある
    pub asked: bool,
}

impl Layout {
    fn parse(out: &str) -> Layout {
        let mut lay = Layout::default();
        for row in out.lines() {
            let f: Vec<&str> = row.splitn(FIELDS.len() + 1, '\t').collect();
            if f.len() <= FIELDS.len() {
                continue;
            }
            let number = |i: usize| f[i].parse::<usize>().unwrap_or(0);
            if f[1] == SESSION {
                (lay.ui, lay.slot, lay.asked) = (f[6].into(), f[7].into(), !f[13].is_empty());
            }
            lay.panes.push(Pane {
                id: f[0].into(),
                session: f[1].into(),
                active: f[2] == "1",
                attached: number(3) > 0,
                window_width: number(4),
                dead: f[5] == "1",
                owner: f[8].into(),
                side: f[9].into(),
                flag: f[10].into(),
                borrowed: !f[11].is_empty(),
                agent: f[12].into(),
                size: (number(14), number(15)),
                command: f[16].into(),
                path: f[17].into(),
            });
        }
        lay
    }
    pub fn pane(&self, id: &str) -> Option<&Pane> {
        self.panes.iter().find(|p| p.id == id)
    }
    fn here(&self) -> impl Iterator<Item = &Pane> {
        self.panes.iter().filter(|p| p.session == SESSION)
    }
    fn open(&self) -> bool {
        self.here().next().is_some()
    }
    /// 右に借りているペイン。
    pub fn borrowed(&self) -> Option<&Pane> {
        self.here().find(|p| p.borrowed && p.id != self.ui && p.id != self.slot)
    }
    /// 借りていたペインがほかから閉じられて、右の会話の画面が、その元の場所に残っている。
    pub fn lost(&self) -> bool {
        self.borrowed().is_none() && self.pane(&self.ui).is_some() && self.pane(&self.slot).is_some_and(|p| p.session != SESSION)
    }
    pub fn visible(&self) -> bool {
        self.here().any(|p| p.attached)
    }
    /// 利用者が右(会話か、その隣)に居るか。
    pub fn inside(&self) -> bool {
        self.here().any(|p| p.active && p.id != self.ui)
    }
    pub fn window_width(&self) -> usize {
        self.pane(&self.ui).map_or(0, |p| p.window_width)
    }
    /// 持ち主の居なくなった、隣のペイン。
    pub fn orphans(&self) -> Vec<String> {
        self.panes.iter().filter(|p| p.owner.starts_with('%') && self.pane(&p.owner).is_none()).map(|p| p.id.clone()).collect()
    }
    /// メニューなどで分けた、誰のものでもないペイン。
    fn strays(&self) -> Vec<&Pane> {
        self.here().filter(|p| p.id != self.ui && p.id != self.slot && !p.borrowed && p.owner.is_empty()).collect()
    }
}

/// 右に出すもの。エージェントの会話か、tmux のペイン。両方とも空なら、何も出さない。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Target {
    pub agent: String,
    pub pane: String,
}

impl Target {
    fn owner(&self) -> &str {
        if self.pane.is_empty() { &self.agent } else { &self.pane }
    }
    pub fn is_empty(&self) -> bool {
        self.agent.is_empty() && self.pane.is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    /// 利用者の居場所を変えない。右に居れば、替わった後の会話に居る
    Keep,
    Enter,
}

// ---------- 右の会話の画面へ、出す相手を渡す ----------

fn target_file(paths: &Paths) -> PathBuf {
    paths.state.join("tui-right.json")
}

/// 右の画面が出す会話と、利用者がその中に居るか。DB の混雑に待たされないよう、ファイルで渡す。
pub fn read_target(paths: &Paths) -> Option<(String, bool)> {
    let value: Value = serde_json::from_str(&fs::read_to_string(target_file(paths)).ok()?).ok()?;
    Some((value["agent"].as_str()?.to_string(), value["inside"].as_bool()?))
}

pub fn write_target(paths: &Paths, agent: &str, inside: bool) -> Result<()> {
    if read_target(paths).is_none_or(|(a, i)| (a.as_str(), i) != (agent, inside)) {
        write_whole(&target_file(paths), json!({"agent": agent, "inside": inside}).to_string().as_bytes())?;
    }
    Ok(())
}

// ---------- コマンド ----------

type Step = Vec<String>;

macro_rules! step {
    ($($arg:expr),+ $(,)?) => { vec![$($arg.to_string()),+] };
}

/// 画面を置く tmux サーバー。既定は、この端末が居るもの(環境変数 TMUX)。
#[derive(Clone, Copy, Default)]
pub struct Tmux {
    /// tmux の外の端末から使う。ふだん `tmux` と打って使うサーバーに置く
    outside: bool,
}

/// 画面を開いたフォルダ。Project が1つも無いとき、登録する場所の候補にする。
fn from_file(paths: &Paths) -> PathBuf {
    paths.state.join("tui-from")
}

pub fn read_from(paths: &Paths) -> Option<String> {
    fs::read_to_string(from_file(paths)).ok().filter(|f| Path::new(f).is_dir())
}

pub fn write_from(paths: &Paths, folder: &Path) -> Result<()> {
    Ok(write_whole(&from_file(paths), folder.to_string_lossy().as_bytes())?)
}

fn unavailable(what: &str) -> Error {
    Error::unavailable(what.to_string())
}

/// 左の幅。画面の 1/4 で、44〜72 桁。狭い画面では右の会話にも残すため、半分までにする(一覧を描ける 24 桁は下回らない)。
pub fn list_width(window: usize) -> usize {
    (window / 4).clamp(44, 72).min(window.saturating_sub(1) / 2).max(24)
}

/// tmux の外から打たれたか。under は、自分がそのサーバーから始まったか(読めなければ None)。
///
/// TMUX があっても、そのサーバーから始まっていない端末は、外とみなす。tmux の中から開いたエディタなどの端末は、
/// TMUX だけを引き継いでいて、画面を切り替えても本人には見えない。
/// 端末を持たないとき(Claude Code の ! など)は、親が先に終わっていてサーバーまでたどれないことがある。
/// 映す先は TMUX の示す端末しか無いので、TMUX だけで決める。
fn is_outside(given: &str, terminal: bool, under: impl FnOnce(u32) -> Option<bool>) -> bool {
    given.is_empty() || (terminal && given.split(',').nth(1).and_then(|pid| pid.parse().ok()).and_then(under) == Some(false))
}

impl Tmux {
    /// いまの端末から見た tmux。
    pub fn here() -> Tmux {
        let terminal = io::stdin().is_terminal() && io::stdout().is_terminal();
        let under = |server| Processes::read().map(|all| all.inside(std::process::id(), server));
        Tmux { outside: is_outside(&std::env::var("TMUX").unwrap_or_default(), terminal, under) }
    }

    /// tmux の中から打たれたとき、その tmux を映している端末があるか。無ければ、切り替える画面が無い。
    pub fn shown(&self) -> bool {
        self.run(&["list-clients", "-F", "#{client_name}"]).is_some_and(|clients| !clients.trim().is_empty())
    }

    pub fn outside(&self) -> bool {
        self.outside
    }

    fn command(&self) -> Command {
        let mut command = Command::new("tmux");
        command.arg("-u").stdin(Stdio::null());
        if self.outside {
            command.env_remove("TMUX").env_remove("TMUX_PANE");
            if let Some(name) = std::env::var(SOCKET_ENV).ok().filter(|n| !n.is_empty()) {
                command.args(["-L", &name]);
            }
            // ここでサーバーが始まると、環境変数が後から開くペインに残る
            for name in MARKS.into_iter().chain(KEYS) {
                command.env_remove(name);
            }
        }
        command
    }

    pub fn run<S: AsRef<str>>(&self, args: &[S]) -> Option<String> {
        let out = self.command().args(args.iter().map(AsRef::as_ref)).output().ok().filter(|o| o.status.success())?;
        Some(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// 続けて行うコマンドを1回で送る。途中で失敗すると、tmux は残りを行わない。
    fn send(&self, steps: &[Step]) -> bool {
        let mut args: Vec<String> = vec![];
        for step in steps {
            if !args.is_empty() {
                args.push(";".into());
            }
            // 末尾の ; は、コマンドの区切りになる
            args.extend(step.iter().map(|a| a.strip_suffix(';').map_or_else(|| a.clone(), |a| format!("{a}\\;"))));
        }
        args.is_empty() || self.run(&args).is_some()
    }

    fn script(&self, text: &str) -> bool {
        let child = self.command().args(["source-file", "-"]).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
        let Ok(mut child) = child else { return false };
        let sent = child.stdin.take().is_some_and(|mut pipe| pipe.write_all(text.as_bytes()).is_ok());
        child.wait().is_ok_and(|s| s.success()) && sent
    }

    pub fn read(&self) -> Option<Layout> {
        let format = FIELDS.iter().map(|f| format!("#{{{f}}}")).chain(["#{pane_current_path}".to_string()]).collect::<Vec<_>>().join("\t");
        Some(Layout::parse(&self.run(&["list-panes", "-a", "-F", &format])?))
    }

    fn option(&self, name: &str) -> String {
        self.run(&["show-options", "-qv", "-t", &format!("={SESSION}:"), name]).unwrap_or_default().trim().to_string()
    }

    /// 管理画面を映している端末の一番下の行に、知らせを出す。
    pub fn notify(&self, text: &str) {
        for client in self.run(&["list-clients", "-t", &format!("={SESSION}"), "-F", "#{client_name}"]).unwrap_or_default().lines() {
            self.run(&["display-message", "-d", "4000", "-c", client, "-l", text]);
        }
    }

    pub fn prefix(&self) -> Option<String> {
        self.prefixes().into_iter().next()
    }

    fn prefixes(&self) -> Vec<String> {
        let read = |name| self.run(&["show-options", "-gv", name]).unwrap_or_default().trim().to_string();
        ["prefix", "prefix2"].map(read).into_iter().filter(|p| !p.is_empty() && p != "None").collect()
    }

    /// この tmux サーバーのソケット。ペインの ID は、サーバーごとに付くので、合わせて見る。
    pub fn socket(&self) -> String {
        self.run(&["display-message", "-p", "#{socket_path}"]).unwrap_or_default().trim().to_string()
    }

    // ---------- 右のペイン ----------

    /// 配置を読む。右の会話の画面がほかのセッションに残っていれば、先に右へ戻す。
    fn settled(&self) -> Option<Layout> {
        let lay = self.read()?;
        if !lay.lost() {
            return Some(lay);
        }
        self.send(&[step!["move-pane", "-d", "-h", "-s", lay.slot, "-t", lay.ui], step!["resize-pane", "-t", lay.ui, "-x", list_width(lay.window_width())]]);
        self.read()
    }

    /// target を右に出す。利用者が右に居ることになったら真。
    pub fn show(&self, paths: &Paths, target: &Target, focus: Focus) -> Result<bool> {
        let lay = self.settled().filter(|l| l.pane(&l.ui).is_some() && l.pane(&l.slot).is_some()).ok_or_else(|| unavailable("Could not find the panes of meme-flow. Run meme-flow again"))?;
        let now = lay.borrowed().map(|p| p.id.clone()).unwrap_or_default();
        let wanted = lay.pane(&target.pane).filter(|p| p.id == now || p.session != SESSION).map(|p| p.id.clone()).unwrap_or_default();
        if !target.pane.is_empty() && wanted.is_empty() {
            return Err(unavailable("This session is not in a tmux pane"));
        }
        let inside = !target.is_empty() && (focus == Focus::Enter || lay.inside());
        // キーが届くより先に、右の画面に相手を伝える
        write_target(paths, if wanted.is_empty() { &target.agent } else { "" }, inside)?;

        let owner = target.owner();
        let foreign: Vec<&Pane> = lay.here().filter(|p| !p.owner.is_empty() && p.owner != owner).collect();
        let own: Vec<&Pane> = lay.panes.iter().filter(|p| !owner.is_empty() && p.owner == owner && p.session != SESSION).collect();
        if !foreign.is_empty() {
            self.put_away(&lay, &foreign);
        }
        let mut steps = vec![];
        if now != wanted {
            steps.extend(self.give_back(&lay));
            if !wanted.is_empty() {
                steps.push(step!["set-option", "-p", "-t", wanted, "@mf_borrowed", "1"]);
                steps.push(step!["swap-pane", "-d", "-s", wanted, "-t", lay.slot]);
            }
        }
        let right = if wanted.is_empty() { &lay.slot } else { &wanted };
        if own.is_empty() && foreign.is_empty() {
            steps.extend(self.focus_steps(&lay, right, target, focus));
            return if self.send(&steps) { Ok(inside) } else { Err(unavailable("Could not open the session")) };
        }
        let moved = self.send(&steps);
        self.bring(&own, owner, right);
        steps = vec![step!["resize-pane", "-t", lay.ui, "-x", list_width(lay.window_width())]];
        steps.extend(self.focus_steps(&lay, right, target, focus));
        if moved && self.send(&steps) { Ok(inside) } else { Err(unavailable("Could not open the session")) }
    }

    fn focus_steps(&self, lay: &Layout, right: &str, target: &Target, focus: Focus) -> Vec<Step> {
        // 同じ会話の隣のペインに居るなら、そこから動かさない
        let settled = lay.here().any(|p| p.active && (p.id == right || (!p.owner.is_empty() && p.owner == target.owner())));
        match focus {
            Focus::Enter => vec![step!["select-pane", "-t", right]],
            Focus::Keep if lay.inside() && target.is_empty() => vec![step!["select-pane", "-t", lay.ui]],
            // 別の会話の隣のペインに居たときは、それが裏へ移ると居場所が決まらない
            Focus::Keep if lay.inside() && !settled => vec![step!["select-pane", "-t", right]],
            Focus::Keep => vec![],
        }
    }

    fn give_back(&self, lay: &Layout) -> Vec<Step> {
        let Some(now) = lay.borrowed() else { return vec![] };
        vec![step!["swap-pane", "-d", "-s", now.id, "-t", lay.slot], step!["set-option", "-pu", "-t", now.id, "@mf_borrowed"]]
    }

    /// 借りているペインを、元の場所へ戻す。
    pub fn restore(&self) -> Result<()> {
        let Some(lay) = self.settled() else { return Ok(()) };
        if self.send(&self.give_back(&lay)) { Ok(()) } else { Err(unavailable("Could not put the session back")) }
    }

    /// 隣のペインを裏へ移す。プロセスは動いたまま。戻すときのために、並びと配置を書いておく。
    fn put_away(&self, lay: &Layout, panes: &[&Pane]) {
        let order = self.run(&["list-panes", "-t", &lay.ui, "-F", "#{pane_id}"]).unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(",");
        let layout = self.run(&["display-message", "-p", "-t", &lay.ui, "#{window_layout}"]).unwrap_or_default();
        let mut steps = vec![step!["set-option", "-t", format!("={SESSION}:"), layout_option(&panes[0].owner), format!("{order}|{}", layout.trim())]];
        let empty = if lay.panes.iter().any(|p| p.session == SIDES) {
            None
        } else {
            self.run(&["new-session", "-d", "-s", SIDES, "-x", "200", "-y", "50", "-P", "-F", "#{pane_id}", "exec cat"])
        };
        steps.extend(panes.iter().map(|p| step!["break-pane", "-d", "-s", p.id, "-t", format!("={SIDES}:")]));
        for step in &steps {
            self.run(step);
        }
        if let Some(empty) = empty {
            self.run(&["kill-pane", "-t", empty.trim()]);
        }
    }

    /// 裏に置いた隣のペインを、前と同じ配置で会話の隣に並べる。
    fn bring(&self, panes: &[&Pane], owner: &str, right: &str) {
        let saved = self.option(&layout_option(owner));
        let (order, layout) = saved.split_once('|').unwrap_or_default();
        let order: Vec<&str> = order.split(',').collect();
        let place = |id: &str| order.iter().position(|o| *o == id);
        let at = place(right).unwrap_or(0);
        let mut panes = panes.to_vec();
        panes.sort_by_key(|p| place(&p.id).unwrap_or(usize::MAX));
        let (before, after): (Vec<&Pane>, Vec<&Pane>) = panes.into_iter().partition(|p| place(&p.id).is_some_and(|i| i < at));
        let flag = |p: &Pane| if p.flag.is_empty() { "-h".to_string() } else { p.flag.clone() };
        // 新しいペインは会話のすぐ隣に入るので、後ろのものから入れる
        let mut steps: Vec<Step> = before.iter().map(|p| step!["join-pane", "-d", "-b", flag(p), "-s", p.id, "-t", right]).collect();
        steps.extend(after.iter().rev().map(|p| step!["join-pane", "-d", flag(p), "-s", p.id, "-t", right]));
        for step in &steps {
            self.run(step);
        }
        let now = self.run(&["list-panes", "-t", right, "-F", "#{pane_id}"]).unwrap_or_default();
        if !layout.is_empty() && now.split_whitespace().eq(order.iter().copied()) {
            self.run(&["select-layout", "-t", right, layout]);
        }
    }

    pub fn fit(&self, lay: &Layout) {
        self.send(&[step!["resize-pane", "-t", lay.ui, "-x", list_width(lay.window_width())]]);
    }

    pub fn kill(&self, panes: &[String]) -> bool {
        panes.iter().all(|p| self.send(&[step!["kill-pane", "-t", p]]))
    }

    pub fn focus_list(&self) {
        let ui = self.option("@mf_ui");
        self.run(&["select-pane", "-t", &ui]);
    }

    /// 借りているペインを戻してから、前のセッションか、target のペインへ移る。
    /// tmux の外から開いたときは、前のセッションが無い。端末を切り離して、元のシェルに戻す。
    pub fn leave(&self, target: Option<&str>) -> Result<()> {
        self.restore()?;
        let done = match target {
            Some(target) => self.run(&["switch-client", "-t", target]),
            None => self.run(&["switch-client", "-l"]).or_else(|| self.run(&["detach-client"])),
        };
        done.map(drop).ok_or_else(|| unavailable("Could not switch"))
    }

    /// 右の会話の画面へ、代わりにキーを打つ。借りたペイン(ほかのプログラム)には打たない。
    pub fn type_keys(&self, keys: &[(bool, String)]) -> bool {
        let Some(lay) = self.read().filter(|l| l.borrowed().is_none()) else { return false };
        let steps: Vec<Step> = keys.iter().map(|(literal, key)| if *literal { step!["send-keys", "-t", lay.slot, "-l", "--", key] } else { step!["send-keys", "-t", lay.slot, "--", key] }).collect();
        self.send(&steps)
    }

    /// 誰のものでもないペインを、いま右に出している会話の隣のシェルにする。
    pub fn adopt(&self, lay: &Layout, target: &Target) {
        for pane in lay.strays() {
            let owner = if target.is_empty() { "none" } else { target.owner() };
            self.mark(&pane.id, owner, "shell", "-h", &format!("shell   {}", short_path(Path::new(&pane.path))));
        }
    }

    // ---------- 会話の隣のペイン ----------

    /// 押されたキーと、そのとき居たペイン。読んだら消す。
    pub fn requests(&self) -> Vec<(char, String)> {
        let asked = self.option("@mf_request");
        self.run(&["set-option", "-u", "-t", &format!("={SESSION}:"), "@mf_request"]);
        asked.split_whitespace().filter_map(|r| r.split_once(':').and_then(|(k, p)| Some((k.chars().next()?, p.to_string())))).collect()
    }

    fn mark(&self, pane: &str, owner: &str, side: &str, flag: &str, title: &str) {
        // 枠では # が書式の始まりになるので、重ねて文字として出す
        let title = title.replace('#', "##");
        self.send(&[("@mf_owner", owner), ("@mf_side", side), ("@mf_flag", flag), ("@mf_title", &title)].map(|(name, value)| step!["set-option", "-p", "-t", pane, name, value]));
    }

    /// 右に出している会話の隣にペインを開いて、中へ入る。command が空ならシェル。flag が空なら、会話の形から向きを決める。
    pub fn open_side(&self, target: &Target, side: &str, flag: &str, folder: &str, title: &str, command: &[String]) -> Result<()> {
        let lay = self.read().unwrap_or_default();
        let right = if target.pane.is_empty() { &lay.slot } else { &target.pane };
        let pane = lay.pane(right).filter(|p| p.session == SESSION).ok_or_else(|| unavailable("The session has ended"))?;
        let flag = match flag {
            "" if pane.size.1 * 3 > pane.size.0 * 2 => "-v",
            "" => "-h",
            flag => flag,
        };
        let mut args = step!["split-window", flag, "-t", right, "-c", folder, "-P", "-F", "#{pane_id}"];
        args.extend(command.iter().cloned());
        let made = self.run(&args).ok_or_else(|| unavailable("Could not open a pane. The window may be too small"))?;
        self.mark(made.trim(), target.owner(), side, flag, title);
        Ok(())
    }

    // ---------- セッション ----------

    fn start(&self, paths: &Paths, exe: &Path, command: &str, before: Step) -> Option<String> {
        let mut args = before;
        for (name, dir) in paths.env().ok()? {
            args.extend(["-e".into(), format!("{name}={}", dir.display())]);
        }
        args.extend([exe.to_string_lossy().into_owned(), command.into()]);
        self.run(&args).map(|o| o.trim().to_string())
    }

    /// 専用のセッションを、いまの版の画面が動いている状態にする。
    pub fn prepare(&self, paths: &Paths, exe: &Path) -> Result<()> {
        fs::create_dir_all(&paths.state)?;
        let lock = OpenOptions::new().create(true).truncate(false).write(true).open(paths.state.join("tui.lock"))?;
        lock.lock()?;
        let lay = self.read().unwrap_or_default();
        if lay.open() {
            self.same_state(paths)?;
            let alive = |id: &str| lay.pane(id).is_some();
            if alive(&lay.ui) && alive(&lay.slot) && self.option("@mf_layout") == LAYOUT {
                let dead = [&lay.ui, &lay.slot].iter().any(|id| lay.pane(id).is_some_and(|p| p.dead));
                return if dead || self.option("@mf_source") != source(exe) { self.respawn(paths, exe, &lay) } else { Ok(()) };
            }
            return self.rebuild(paths, exe, &lay);
        }
        self.build(paths, exe, SESSION)
    }

    fn same_state(&self, paths: &Paths) -> Result<()> {
        let (open, mine) = (self.option("@mf_state"), std::path::absolute(&paths.state)?);
        if Path::new(&open) != mine {
            return Err(Error::conflict(format!("The {SESSION} session is open for another state directory. Open that one with: MEME_FLOW_STATE_DIR={open} meme-flow")));
        }
        Ok(())
    }

    fn build(&self, paths: &Paths, exe: &Path, name: &str) -> Result<()> {
        let failed = || unavailable("Could not open a tmux window. Check that tmux starts by itself, then run meme-flow again");
        // 端末に映す前から、いまの端末の大きさで描いておく
        let size = if self.outside {
            terminal::size().ok().map(|(w, h)| (w.into(), h.into()))
        } else {
            let size = self.run(&["display-message", "-p", "#{client_width} #{client_height}"]).unwrap_or_default();
            size.trim().split_once(' ').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
        };
        let (w, h): (usize, usize) = size.unwrap_or((200, 50));
        let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
        // 中のプログラムが最初に読む設定より先に窓が要るので、置き場だけのペインで始め、後から起動する
        let ui = self.run(&["new-session", "-d", "-x", &w.to_string(), "-y", &h.to_string(), "-s", name, "-c", &home, "-P", "-F", "#{pane_id}", "exec cat"]).ok_or_else(failed)?;
        let slot = self.run(&["split-window", "-h", "-d", "-t", ui.trim(), "-c", &home, "-P", "-F", "#{pane_id}", "exec cat"]).ok_or_else(failed)?;
        let (ui, slot, at) = (ui.trim(), slot.trim(), format!("={name}:"));
        let state = std::path::absolute(&paths.state)?;
        let mut steps: Vec<Step> = [("@mf_ui", ui), ("@mf_slot", slot), ("@mf_layout", LAYOUT), ("@mf_state", &state.to_string_lossy()), ("key-table", TABLE), ("prefix", "None"), ("prefix2", "None")]
            .map(|(option, value)| step!["set-option", "-t", at, option, value])
            .into();
        for (pane, title) in [(ui, "LIST / NOTE"), (slot, "")] {
            steps.push(step!["set-option", "-p", "-t", pane, "remain-on-exit", "on"]); // 落ちたらエラーを残し、次の実行で起動し直す
            if !title.is_empty() {
                steps.push(step!["set-option", "-p", "-t", pane, "@mf_title", title]);
            }
        }
        let border = " #{?#{@mf_title},#{@mf_title},SESSION   C-j/C-k: next/prev project   back to list: C-q} ";
        steps.extend([
            step!["set-option", "-p", "-t", slot, "@mf_chat", "1"],
            step!["set-option", "-w", "-t", at, "pane-border-status", "top"],
            step!["set-option", "-w", "-t", at, "pane-border-format", border],
            step!["resize-pane", "-t", ui, "-x", list_width(w)],
            step!["set-hook", "-p", "-t", ui, "pane-mode-changed", format!("if-shell -F -t {ui} '#{{pane_in_mode}}' 'send-keys -X -t {ui} cancel'")],
        ]);
        if !self.send(&steps) {
            self.run(&["kill-session", "-t", &format!("={name}")]);
            return Err(unavailable("Could not prepare the tmux session"));
        }
        let lay = Layout { ui: ui.into(), slot: slot.into(), ..Layout::default() };
        self.launch(paths, exe, &lay, &at)
    }

    /// 左と右のプログラムを起動する(動いていれば、起動し直す)。ペインも、利用者の居場所も動かさない。
    fn launch(&self, paths: &Paths, exe: &Path, lay: &Layout, at: &str) -> Result<()> {
        self.bind(&lay.ui)?;
        for (pane, command) in [(&lay.ui, "ui"), (&lay.slot, "placeholder")] {
            self.start(paths, exe, command, step!["respawn-pane", "-k", "-t", pane]).ok_or_else(|| unavailable("Could not start the screen"))?;
        }
        self.run(&["set-option", "-t", at, "@mf_source", &source(exe)]);
        Ok(())
    }

    fn respawn(&self, paths: &Paths, exe: &Path, lay: &Layout) -> Result<()> {
        self.launch(paths, exe, lay, &format!("={SESSION}:"))
    }

    /// ペインが足りないか、前の版で作られている。新しいものを作って端末を移してから、前のものを片付ける。
    fn rebuild(&self, paths: &Paths, exe: &Path, lay: &Layout) -> Result<()> {
        if lay.pane(&lay.slot).is_some() {
            self.restore()?;
        }
        // 残っているペインは、終わらせずに裏へ移す
        let lay = self.read().unwrap_or_default();
        let kept: Vec<&Pane> = lay.here().filter(|p| p.id != lay.ui && p.id != lay.slot).collect();
        if !kept.is_empty() {
            self.put_away(&lay, &kept);
        }
        if self.read().unwrap_or_default().here().any(|p| p.id != lay.ui && p.id != lay.slot) {
            return Err(unavailable("Could not move the session on the right out of the manager"));
        }
        let (next, old) = (format!("{SESSION}-new"), format!("={SESSION}"));
        self.run(&["kill-session", "-t", &format!("={next}")]);
        self.build(paths, exe, &next)?;
        for client in self.run(&["list-clients", "-t", &old, "-F", "#{client_name}"]).unwrap_or_default().lines() {
            self.run(&["switch-client", "-c", client, "-t", &format!("={next}")]);
        }
        self.run(&["kill-session", "-t", &old]);
        self.run(&["rename-session", "-t", &format!("={next}"), SESSION]).map(drop).ok_or_else(|| unavailable("Could not prepare the tmux session"))
    }

    pub fn reload(&self, paths: &Paths, exe: &Path) -> Result<()> {
        let lay = self.read().filter(Layout::open).ok_or_else(|| Error::not_found("No manager. Run meme-flow to open it."))?;
        self.same_state(paths)?;
        if lay.pane(&lay.ui).is_none() || lay.pane(&lay.slot).is_none() || self.option("@mf_layout") != LAYOUT {
            return Err(Error::new("busy", "The manager has another layout. Run meme-flow to rebuild it."));
        }
        self.respawn(paths, exe, &lay)
    }

    /// いまの端末に、専用のセッションを映す。外からなら、切り離されるまで戻らない。
    pub fn enter(&self) -> Result<()> {
        if self.outside {
            let done = self.command().stdin(Stdio::inherit()).args(["attach-session", "-t", &format!("={SESSION}")]).status();
            return if done.is_ok_and(|s| s.success()) { Ok(()) } else { Err(unavailable("The screen was closed by tmux. Run meme-flow again to open it")) };
        }
        self.run(&["switch-client", "-t", &format!("={SESSION}")]).map(drop).ok_or_else(|| unavailable("Could not switch this tmux to the meme-flow session. Open a terminal, then run: meme-flow"))
    }

    /// このセッションのキー。利用者の root の割り当て(マウスなど)を写し、その上に画面のキーを重ねる。
    fn bind(&self, ui: &str) -> Result<()> {
        let prefixes = self.prefixes();
        let mut own = String::new();
        let mut add = |table: &str, key: &str, command: &str| own += &format!("bind-key -T {table} {key} {command}\n");
        add(TABLE, "C-q", &format!("select-pane -t {ui}"));
        // C-j は端末の中では Enter と同じ文字になるので、別のキーに置き換えて届ける
        add(TABLE, "C-j", &format!("send-keys -t {ui} F11"));
        add(TABLE, "C-k", &format!("send-keys -t {ui} F12"));
        for prefix in &prefixes {
            add(TABLE, &format!("'{prefix}'"), &format!("switch-client -T {AFTER}"));
        }
        for key in ["t", "e", "s", "v"] {
            add(AFTER, key, &format!("set-option -aF -t '={SESSION}:' @mf_request ' {key}:#{{pane_id}}' \\; send-keys -t {ui} F10"));
        }
        for (key, side) in [("h", "-L"), ("j", "-D"), ("k", "-U"), ("l", "-R")] {
            add(AFTER, key, &format!("select-pane {side}"));
        }
        // 0 で始まる値は偽になるので、ID をそのまま条件にしない
        add(AFTER, "q", "if-shell -F '#{!=:#{@mf_owner},}' kill-pane");
        add(AFTER, "[", &format!("if-shell -F '#{{!=:#{{pane_id}},{ui}}}' copy-mode"));
        // 割り当ての無いキーは、ペインに届けずに捨てる。マウスの移動も Any に来るので、次のキーまで待つ
        add(AFTER, "Any", &format!("if-shell -F '#{{mouse_pane}}' 'switch-client -T {AFTER}' ''"));
        for key in ["WheelUpPane", "WheelDownPane"] {
            add(AFTER, key, &format!("switch-client -T {AFTER}"));
        }

        let mut copied = String::new();
        let mut wheel = [("WheelUpPane", "S-Up", "send-keys -M".to_string()), ("WheelDownPane", "S-Down", "send-keys -M".to_string())];
        for row in self.run(&["list-keys", "-T", "root"]).unwrap_or_default().lines() {
            let Some((head, rest)) = row.split_once("-T root") else { continue };
            let Some((key, command)) = rest.trim_start().split_once(char::is_whitespace) else { continue };
            // 並行して動く meme-workflow が、自分のセッションのために割り当てたもの
            if command.contains("meme-workflow") || ["C-q", "C-j", "C-k"].contains(&key) || prefixes.iter().any(|p| p == key) {
                continue;
            }
            match wheel.iter_mut().find(|w| w.0 == key) {
                Some(found) => found.2 = command.trim().to_string(),
                None => copied += &format!("{head}-T {TABLE} {key} {command}\n"),
            }
        }
        for (key, sent, command) in wheel {
            copied += &format!("bind-key -T {TABLE} {key} if-shell -F -t = '#{{@mf_chat}}' {{ send-keys -t = {sent} }} {{ {command} }}\n");
        }
        for table in [TABLE, AFTER] {
            self.run(&["unbind-key", "-a", "-q", "-T", table]);
        }
        // 写しは読めない行があっても続ける。画面のキーは、後から別に入れる
        if !self.script(&copied) {
            for line in copied.lines() {
                self.script(&format!("{line}\n"));
            }
        }
        if self.script(&own) { Ok(()) } else { Err(unavailable("Could not set up the keys")) }
    }
}

fn layout_option(owner: &str) -> String {
    format!("@mf_layout_{}", owner.replace(|c: char| !c.is_ascii_alphanumeric(), "_"))
}

/// 動いている画面が、いまの実行ファイルのものかを見分ける。
fn source(exe: &Path) -> String {
    let seen = fs::metadata(exe).and_then(|m| Ok(format!("{}:{}:{:?}", exe.display(), m.len(), m.modified()?)));
    digest(seen.unwrap_or_default().as_bytes())[..16].to_string()
}

// ---------- 隣に開くペインの場所 ----------

pub struct Checkout {
    pub top: String,
    main: String,
    branch: String,
}

fn git(folder: &str, args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(["--no-optional-locks", "-C", folder]).args(args).stdin(Stdio::null()).output().ok().filter(|o| o.status.success())?;
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn checkout(folder: &str) -> Option<Checkout> {
    let top = git(folder, &["rev-parse", "--show-toplevel"])?.trim_end_matches('\n').to_string();
    let dirs = git(folder, &["rev-parse", "--path-format=absolute", "--git-dir", "--git-common-dir"])?;
    let linked = dirs.lines().next() != dirs.lines().nth(1);
    let main = if linked { git(folder, &["worktree", "list", "--porcelain"])?.lines().next()?.strip_prefix("worktree ")?.to_string() } else { top.clone() };
    let branch = git(folder, &["branch", "--show-current"]).filter(|b| !b.trim().is_empty()).or_else(|| git(folder, &["rev-parse", "--short", "HEAD"]));
    Some(Checkout { top, main, branch: branch.unwrap_or_default().trim().to_string() })
}

/// 枠に出す名前。
pub fn side_title(side: &str, folder: &str, checkout: Option<&Checkout>) -> String {
    let base = |path: &str| Path::new(path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    match checkout {
        None => format!("{side}   {}", short_path(Path::new(folder))),
        Some(c) if c.top != c.main => format!("{side}   {} / wt:{} ({})", base(&c.main), base(&c.top), c.branch),
        Some(c) => format!("{side}   {} ({})", base(&c.main), c.branch),
    }
}

/// 変更中のファイル(未追跡を含む)。消したものと、vim の swap は含めない。
pub fn changed_files(top: &str) -> Option<Vec<String>> {
    let out = git(top, &["status", "--porcelain", "-z", "--untracked-files=all"])?;
    let (mut files, mut fields) = (vec![], out.split('\0'));
    while let Some(field) = fields.next() {
        let Some((state, name)) = field.split_at_checked(3) else { continue };
        if state.contains(['R', 'C']) {
            fields.next(); // 元の名前
        }
        let path = Path::new(top).join(name);
        let base = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let swap = base.starts_with('.') && base.len() > 4 && base[..base.len() - 1].ends_with(".sw");
        if path.is_file() && !swap {
            files.push(name.to_string());
        }
    }
    Some(files)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_a_terminal_only_the_given_tmux_decides() {
        let given = "/tmp/tmux-501/default,1211,0";
        let cases = [
            ("", true, None, true),
            ("", false, None, true),
            (given, true, Some(true), false),
            // エディタの端末が、TMUX だけを引き継いでいる
            (given, true, Some(false), true),
            (given, true, None, false),
            // Claude Code の ! などで、親が先に終わっている
            (given, false, Some(false), false),
        ];
        for (given, terminal, under, expected) in cases {
            assert_eq!(is_outside(given, terminal, |server| under.filter(|_| server == 1211)), expected, "{given} {terminal} {under:?}");
        }
    }

    #[test]
    fn a_layout_is_read_from_where_the_panes_are() {
        let row = |fields: [&str; 18]| fields.join("\t");
        let out = [
            row(["%1", SESSION, "", "1", "200", "0", "%1", "%2", "", "", "", "", "", "", "50", "40", "meme-flow", "/"]),
            row(["%9", SESSION, "1", "1", "200", "0", "%1", "%2", "", "", "", "1", "", "", "149", "40", "claude", "/demo"]),
            row(["%2", "work", "1", "0", "80", "0", "", "", "", "", "", "", "", "", "80", "24", "meme-flow", "/"]),
            row(["%7", SIDES, "1", "0", "80", "0", "", "", "%8", "tig", "-h", "", "", "", "80", "24", "tig", "/"]),
            row(["%5", "mw-demo", "1", "0", "80", "0", "", "", "", "", "", "", "", "", "80", "24", "claude", "/a\tb"]),
        ];
        let lay = Layout::parse(&out.join("\n"));
        assert_eq!((lay.borrowed().unwrap().id.as_str(), lay.inside(), lay.visible(), lay.window_width()), ("%9", true, true, 200));
        assert_eq!(lay.orphans(), ["%7"]);
        assert_eq!(lay.pane("%5").unwrap().path, "/a\tb");
        // meme-workflow が動かしているペインは出さない
        let free: Vec<&str> = lay.panes.iter().filter(|p| p.free() && p.id != lay.slot).map(|p| p.id.as_str()).collect();
        assert_eq!(free, ["%9"]);
        // 借りていたペインが閉じられると、右の会話の画面だけが、よそに残る
        let mut lay = lay.clone();
        assert!(!lay.lost());
        lay.panes.retain(|p| p.id != "%9");
        assert!(lay.lost());
    }

    #[test]
    fn the_user_stays_in_the_pane_beside_the_session() {
        let pane = |id: &str, owner: &str, active| Pane { id: id.into(), session: SESSION.into(), owner: owner.into(), active, ..Pane::default() };
        let lay = Layout { panes: vec![pane("%1", "", false), pane("%2", "", false), pane("%3", "a", true)], ui: "%1".into(), slot: "%2".into(), asked: false };
        let steps = |agent: &str| Tmux::default().focus_steps(&lay, "%2", &Target { agent: agent.into(), pane: String::new() }, Focus::Keep);
        assert!(steps("a").is_empty());
        assert_eq!(steps("b"), [step!["select-pane", "-t", "%2"]]);
    }
}
