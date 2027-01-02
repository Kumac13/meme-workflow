//! 画面の置き場と、ペインの借り方。専用の tmux セッションの、左に一覧、右に空のペインを置く。
//! parent や server を選んだら、そのペインを右の空のペインと入れ替えて借りる。
//!
//! どこに何があるかは覚えず、動かす前に tmux から読む。前の画面が途中で落ちていても、続きから返せる。
//! ペインは必ず ID で指定する。

use crate::error::{Result, failed};
use crate::{config, state, tmux};

const SESSION: &str = "meme-flow";
const HERE: &str = "=meme-flow:";
/// 左と右のペインに付ける印。中身は LIST か BLANK
const MARK: &str = "@mf_ui";
const LIST: &str = "list";
const BLANK: &str = "blank";
/// このセッションだけが使うキーの表。root の表は、利用者とほかのプログラムのものなので変えない
const KEYS: &str = "meme-flow";
const SHARE: &str = "25%";

#[derive(Clone, Debug, Default, PartialEq)]
struct Pane {
    id: String,
    /// この画面のセッションの中にあるか
    here: bool,
    dead: bool,
    active: bool,
    /// 中をさかのぼって読んでいるか
    scrolled: bool,
    ui: String,
    /// 一覧を動かしている実行ファイルと、その設定の場所
    source: String,
    parent: String,
    server: String,
    attached: bool,
    attached_at: i64,
}

/// いまの並び。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Layout(Vec<Pane>);

/// 並びが崩れているところ。
#[derive(Debug, PartialEq)]
enum Broken {
    /// 借りたペインが閉じられて、空のペインが元の場所に残っている
    Away(String),
    /// 空のペインが無い
    NoBlank,
    /// 空のペインが無く、借りたペインの戻り先も無い
    Homeless { pane: String, home: String },
}

/// 右に出すもの。
#[derive(Clone, Debug, PartialEq)]
pub enum Target {
    Nothing,
    Pane(String),
    /// sub にはペインが無いので、右の空のペインで `mflw sub watch` を動かす
    Watch(String),
}

impl Layout {
    fn parse(text: &str) -> Layout {
        let row = |line: &str| {
            let fields: Vec<_> = line.splitn(11, ' ').collect();
            let [id, dead, active, scrolled, ui, source, parent, server, attached, attached_at, session] = fields[..] else { return None };
            Some(Pane {
                id: id.into(),
                here: session == SESSION,
                dead: dead == "1",
                active: active == "1",
                scrolled: scrolled == "1",
                ui: ui.into(),
                source: source.into(),
                parent: parent.into(),
                server: server.into(),
                attached: attached != "0",
                attached_at: attached_at.parse().unwrap_or(0),
            })
        };
        Layout(text.lines().filter_map(row).collect())
    }

    pub fn read() -> Result<Layout> {
        const FIELDS: &str = "#{pane_id} #{pane_dead} #{&&:#{pane_active},#{window_active}} #{pane_in_mode} #{@mf_ui} #{@mf_source} #{@mf_parent} #{@mf_server} #{session_attached} #{session_last_attached} #{session_name}";
        tmux::panes(FIELDS).map(|text| Layout::parse(&text))
    }

    fn here(&self) -> impl Iterator<Item = &Pane> {
        self.0.iter().filter(|p| p.here)
    }

    fn list(&self) -> Option<&Pane> {
        self.here().find(|p| p.ui == LIST)
    }

    fn blank(&self) -> Option<&Pane> {
        self.0.iter().find(|p| p.ui == BLANK)
    }

    /// 借りているペイン。
    fn borrowed(&self) -> Option<&Pane> {
        self.here().find(|p| p.ui.is_empty() && !(p.parent.is_empty() && p.server.is_empty()))
    }

    /// 画面を映している端末があるか。
    pub fn is_shown(&self) -> bool {
        self.list().is_some_and(|p| p.attached)
    }

    /// 最後に端末が映し始めた時刻。
    pub fn attached_at(&self) -> i64 {
        self.list().map_or(0, |p| p.attached_at)
    }

    /// 人が、左の一覧にいるか。
    pub fn is_on_list(&self) -> bool {
        self.list().is_none_or(|p| p.active)
    }

    /// 右をさかのぼったままにしているペイン。
    pub fn scrolled(&self) -> Option<&str> {
        self.borrowed().filter(|p| p.scrolled).map(|p| p.id.as_str())
    }

    /// parent のペイン。tmux を起動し直すと、記録にある ID が別のペインに付くので、印で探す。
    pub fn of_parent(&self, name: &str) -> Option<&str> {
        self.0.iter().find(|p| p.parent == name).map(|p| p.id.as_str())
    }

    pub fn has(&self, pane: &str) -> bool {
        self.0.iter().any(|p| p.id == pane)
    }

    fn broken(&self) -> Option<Broken> {
        match (self.blank(), self.borrowed()) {
            (Some(blank), None) if !blank.here => Some(Broken::Away(blank.id.clone())),
            (None, None) => Some(Broken::NoBlank),
            (None, Some(pane)) => {
                let home = if pane.server.is_empty() { format!("mf-{}", pane.parent) } else { tmux::SERVERS.into() };
                Some(Broken::Homeless { pane: pane.id.clone(), home })
            }
            _ => None,
        }
    }

    /// 借りているものを返し、want を借りる。入れ替える (ペイン, 空のペイン) の並び。
    fn swaps(&self, want: Option<&str>) -> Vec<(String, String)> {
        let (Some(blank), now) = (self.blank(), self.borrowed()) else { return Vec::new() };
        let now = now.map(|p| p.id.as_str());
        if now == want {
            return Vec::new();
        }
        now.into_iter().chain(want).map(|pane| (pane.to_string(), blank.id.clone())).collect()
    }
}

/// 続けて行う tmux のコマンドを、1回で送る。途中で失敗したら、残りは行われない。
fn send(steps: &[Vec<&str>]) -> Result<()> {
    let args: Vec<_> = steps.join(&";");
    if args.is_empty() { Ok(()) } else { tmux::run(&args).map(|_| ()) }
}

/// 並びを読み、崩れていれば直す。
fn settled() -> Result<Layout> {
    for _ in 0..3 {
        let layout = Layout::read()?;
        let list = layout.list().map(|p| p.id.clone()).ok_or_else(|| failed("The list is gone. Open it again: mflw"))?;
        match layout.broken() {
            None => return Ok(layout),
            Some(Broken::Away(blank)) => send(&[vec!["move-pane", "-d", "-h", "-s", &blank, "-t", &list], vec!["resize-pane", "-t", &list, "-x", SHARE]])?,
            Some(Broken::NoBlank) => {
                make(&["split-window", "-d", "-h", "-l", "75%", "-t", &list], BLANK)?;
            }
            Some(Broken::Homeless { pane, home }) => {
                let blank = make(&["new-session", "-d", "-x", "200", "-y", "50", "-s", &home], BLANK)?;
                send(&[vec!["swap-pane", "-d", "-s", &pane, "-t", &blank]])?;
            }
        }
    }
    Err(failed("Cannot put the panes of the screen in order. Close the tmux session meme-flow and run mflw again."))
}

/// 印の付いたペインを作る。終わっても残る。
fn make(how: &[&str], mark: &str) -> Result<String> {
    let mut args = how.to_vec();
    args.extend(["-P", "-F", "#{pane_id}", "--", "sleep", "60"]);
    let pane = tmux::run(&args)?;
    send(&[
        vec!["set-option", "-p", "-t", &pane, "remain-on-exit", "on"],
        vec!["set-option", "-p", "-t", &pane, MARK, mark],
    ])?;
    tmux::silence(&pane);
    Ok(pane)
}

/// 右に出すものを替える。前に借りていたペインは、先に元へ戻す。
pub fn show(target: &Target) -> Result<()> {
    let layout = settled()?;
    let want = match target {
        Target::Pane(pane) => Some(pane.as_str()).filter(|pane| layout.has(pane)),
        _ => None,
    };
    let swaps = layout.swaps(want);
    // 1つずつ送る。返せた後で、次を借りられないことがある
    swaps.iter().try_for_each(|(pane, blank)| send(&[vec!["swap-pane", "-d", "-s", pane, "-t", blank]]))?;
    let Some(blank) = layout.blank().map(|p| p.id.as_str()) else { return Ok(()) };
    // 空のペインは、借りている間は元の場所にいる。そこを開いた人に、行き先を伝える
    let text = match want {
        Some(_) => "This pane is on the screen of mflw now. Open it: mflw",
        None => "",
    };
    match target {
        Target::Watch(id) => {
            tmux::ask(&["clear-history", "-t", blank]).ok();
            tmux::respawn(blank, &config::home()?, &["sub", "watch", id])
        }
        _ => send(&[vec!["clear-history", "-t", blank], vec!["respawn-pane", "-k", "-t", blank, "--", "printf", "%s", text]]),
    }
}

/// 右のペインに入る。read なら、さかのぼって読める状態にする。
pub fn focus(read: bool) -> Result<()> {
    let layout = settled()?;
    let right = layout.borrowed().or(layout.blank()).map(|p| p.id.as_str()).unwrap_or_default();
    let mut steps = vec![vec!["select-pane", "-t", right]];
    steps.extend(read.then(|| vec!["copy-mode", "-t", right]));
    send(&steps)
}

/// 一覧に戻る。
pub fn back() -> Result<()> {
    let list = state::env("TMUX_PANE").unwrap_or_default();
    send(&[vec!["select-pane", "-t", &list]])
}

/// さかのぼるのをやめて、今の出力に戻す。
pub fn unscroll(pane: &str) {
    let _ = tmux::ask(&["send-keys", "-X", "-t", pane, "cancel"]);
}

/// 借りているペインを返してから、元の tmux セッションに戻る。tmux の外から開いたときは、元のシェルに戻る。
pub fn leave() -> Result<()> {
    show(&Target::Nothing)?;
    tmux::ask(&["switch-client", "-l"]).or_else(|_| tmux::ask(&["detach-client"])).map(|_| ()).map_err(|e| failed(format!("Cannot leave the screen: {e}")))
}

/// 一覧のペインを、窓いっぱいに広げる(エディタとページャのため)か、戻す。
pub fn zoom(on: bool) {
    let Some(pane) = state::env("TMUX_PANE") else { return };
    let (yes, no) = if on { ("", "resize-pane -Z") } else { ("resize-pane -Z", "") };
    let _ = tmux::ask(&["if-shell", "-F", "-t", &pane, "#{window_zoomed_flag}", yes, no]);
}

/// 画面のセッションを、一覧が動いている状態にして、一覧のペインの ID を返す。
pub fn prepare(size: (u16, u16)) -> Result<String> {
    let (layout, source) = (Layout::read()?, source()?);
    let (list, running) = match layout.list() {
        Some(pane) => (pane.id.clone(), !pane.dead && pane.source == source),
        None if layout.here().next().is_some() => (make(&["split-window", "-d", "-h", "-b", "-l", SHARE, "-t", HERE], LIST)?, false),
        None => (make(&["new-session", "-d", "-x", &size.0.to_string(), "-y", &size.1.to_string(), "-s", SESSION], LIST)?, false),
    };
    bind(&list)?;
    settled()?;
    if !running {
        tmux::respawn(&list, &config::home()?, &["screen"])?;
        send(&[vec!["set-option", "-p", "-t", &list, "@mf_source", &source]])?;
    }
    Ok(list)
}

/// 実行ファイルか、設定と記録の場所が変わったら、一覧を動かし直す。
fn source() -> Result<String> {
    let program = std::env::current_exe().map_err(|e| failed(format!("Cannot find mflw itself: {e}")))?;
    let at = program.metadata().and_then(|m| m.modified()).ok().and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok()).unwrap_or_default();
    let text = format!("{}:{}:{}:{}", program.display(), at.as_millis(), config::path()?.display(), state::State::locate()?.root.display());
    Ok(state::file_name(&text))
}

/// 幅の割合を保つことと、Ctrl-q で一覧に戻り、Ctrl-j と Ctrl-k で隣の Project へ移ることを、このセッションだけに決める。
fn bind(list: &str) -> Result<()> {
    let fit = format!("if-shell -F -t {list} '#{{window_zoomed_flag}}' '' 'resize-pane -t {list} -x {SHARE}'");
    send(&[vec!["set-hook", "-t", HERE, "window-resized", &fit]])?;
    // 表を替えると root の表のキー(マウスなど)が効かなくなるので、写しておく。写せなくても、続ける
    let root = tmux::ask(&["list-keys", "-T", "root"]).unwrap_or_default();
    let _ = tmux::ask(&["unbind-key", "-a", "-T", KEYS]);
    let copy = state::State::locate()?.dir("screen")?.join("keys.conf");
    state::replace(&copy, copied(&root).as_bytes())?;
    let _ = tmux::ask(&["source-file", &copy.to_string_lossy()]);
    // 右の中で押しても、一覧に届ける
    send(&["C-j", "C-k"].map(|key| vec!["bind-key", "-T", KEYS, key, "send-keys", "-t", list, key]))?;
    send(&[vec!["bind-key", "-T", KEYS, "C-q", "select-pane", "-t", list], vec!["set-option", "-t", HERE, "key-table", KEYS]])
}

/// root の表の束縛を、この画面の表のものに書き換える。
fn copied(root: &str) -> String {
    root.lines().filter(|line| line.starts_with("bind-key")).map(|line| line.replacen("-T root", &format!("-T {KEYS}"), 1) + "\n").collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 実物の tmux から採った、parent を借りている間の並び。
    fn sample() -> Layout {
        Layout::parse(include_str!("../testdata/tmux-screen.txt"))
    }

    fn without(layout: &Layout, gone: &str) -> Layout {
        Layout(layout.0.iter().filter(|p| p.id != gone).cloned().collect())
    }

    fn ids(layout: &Layout) -> [String; 3] {
        [layout.list(), layout.blank(), layout.borrowed()].map(|p| p.unwrap().id.clone())
    }

    #[test]
    fn a_borrowed_pane_goes_back_before_the_next_one_comes() {
        let layout = sample();
        let [_, blank, borrowed] = ids(&layout);
        let other = layout.0.iter().find(|p| !p.here && !p.server.is_empty()).unwrap().id.clone();
        let swap = |pane: &str| (pane.to_string(), blank.clone());
        assert_eq!(layout.swaps(Some(&other)), [swap(&borrowed), swap(&other)]);
        assert_eq!(layout.swaps(None), [swap(&borrowed)]);
        assert_eq!(layout.swaps(Some(&borrowed)), []);
        assert!(layout.broken().is_none() && layout.is_on_list());
        assert_eq!([layout.of_parent("web"), layout.of_parent("gone")], [Some(borrowed.as_str()), None]);
    }

    #[test]
    fn a_broken_arrangement_is_recognized() {
        let layout = sample();
        let [list, blank, borrowed] = ids(&layout);
        assert_eq!(without(&layout, &borrowed).broken(), Some(Broken::Away(blank.clone())));
        assert_eq!(without(&layout, &blank).broken(), Some(Broken::Homeless { pane: borrowed.clone(), home: "mf-web".into() }));
        assert_eq!(without(&without(&layout, &blank), &borrowed).broken(), Some(Broken::NoBlank));
        assert!(without(&layout, &list).list().is_none());
    }

    #[test]
    fn keys_of_the_user_are_copied_to_the_table_of_the_screen() {
        let root = "bind-key    -T root MouseDown1Pane select-pane -t =\nbind-key -r -T root C-a run-shell \"tmux bind -T root x\"\n";
        assert_eq!(copied(root), "bind-key    -T meme-flow MouseDown1Pane select-pane -t =\nbind-key -r -T meme-flow C-a run-shell \"tmux bind -T root x\"\n");
    }
}
