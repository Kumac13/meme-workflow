//! tmux の操作。ペインは、名前ではなく ID で指定する。画面が別の場所に借りることがあるため。

use std::path::Path;
use std::process::{Command, Stdio};

use crate::error::{Result, failed};
use crate::{process, product, state};

/// ペインに付ける印。中身は slot の名前。tmux を起動し直すと同じ ID が別のペインに付くので、使う前に確かめる
const MARK: &str = "@mf_slot";
/// server のペインに付ける印。中身は PROJECT/NAME
const SERVER: &str = "@mf_server";
/// server のペインを置く、専用のセッション
pub const SERVERS: &str = "meme-flow-server";

/// tmux に渡さない環境変数。AI が呼んだコマンドから tmux のサーバーが始まると、後で人が開くシェルにも残るため。
fn dropped(names: &[String]) -> impl Iterator<Item = &String> {
    const AI: [&str; 9] = [
        "MGTD_ACTOR",
        "MEME_FLOW_SESSION",
        "MEME_FLOW_SLOT",
        "MEME_WORKFLOW_DISPATCH",
        "MEME_WORKFLOW_GUARD",
        "MEME_WORKFLOW_TOKEN",
        "MEME_WORKFLOW_PARENT_ID",
        "MEME_WORKFLOW_GUIDE",
        "MEME_WORKFLOW_CONTEXT_STATUS",
    ];
    names.iter().filter(|name| AI.contains(&name.as_str()) || product::ALL.iter().any(|p| p.is_mark(name)))
}

fn command() -> Command {
    let mut command = process::command("tmux");
    let names: Vec<_> = std::env::vars_os().filter_map(|(name, _)| name.into_string().ok()).collect();
    dropped(&names).for_each(|name| {
        command.env_remove(name);
    });
    // launchd から始まったときに、その job の名前を、後で開くシェルに残さない。端末から始めたときと同じ値にする
    if std::env::var_os("XPC_SERVICE_NAME").is_some() {
        command.env("XPC_SERVICE_NAME", "0");
    }
    command
}

pub fn ask(args: &[&str]) -> std::result::Result<String, String> {
    let mut command = command();
    // 自分のペインを動かし直すときに、一緒に止められないようにする
    process::detach(&mut command);
    // -u: 文字コードの設定が無い環境(launchd など)でも、日本語を `_` に替えずに出させる
    let output = command.arg("-u").args(args).stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim_end().to_string();
    if output.status.success() { Ok(text(&output.stdout)) } else { Err(text(&output.stderr)) }
}

pub fn run(args: &[&str]) -> Result<String> {
    ask(args).map_err(|e| failed(format!("tmux {} failed: {e}", args[0])))
}

/// すべてのペイン。tmux が動いていなければ空。読めなければ失敗にする。
pub fn panes(format: &str) -> Result<String> {
    process::find("tmux").ok_or_else(|| failed("tmux is not in PATH. Check: mflw doctor"))?;
    match ask(&["list-panes", "-a", "-F", format]) {
        Err(error) if is_not_running(&error) => Ok(String::new()),
        read => read.map_err(|error| failed(format!("Cannot read tmux panes: {error}"))),
    }
}

/// slot のペインを置くセッションの名前。
pub fn session(name: &str) -> String {
    format!("mf-{name}")
}

/// 印のある slot のペイン。サーバーが動いていないときも、無いものとして扱う。
fn marked(name: &str, recorded: Option<&str>) -> Option<String> {
    let panes = ask(&["list-panes", "-a", "-F", &format!("#{{pane_id}} #{{{MARK}}}")]).unwrap_or_default();
    find(&panes, name, recorded).map(str::to_string)
}

/// slot のペインと、残っていればセッションを消す。画面がペインを借りていることがあるので、ペインは必ず印で探す。
pub fn close_slot(name: &str, recorded: Option<&str>) -> Result<()> {
    if let Some(pane) = marked(name, recorded) {
        run(&["kill-pane", "-t", &pane])?;
    }
    let session = format!("={}", session(name));
    match ask(&["has-session", "-t", &session]) {
        Ok(_) => run(&["kill-session", "-t", &session]).map(|_| ()),
        Err(_) => Ok(()),
    }
}

/// slot のペインの ID。無ければ、セッションごと作る。
pub fn pane(name: &str, recorded: Option<&str>, cwd: &Path) -> Result<String> {
    // 作れない理由があれば、作るところで分かる
    if let Some(pane) = marked(name, recorded) {
        return Ok(pane);
    }
    let session = &session(name);
    let hint = format!("printf 'slot: {name}\\nNothing has run here yet.\\n'");
    let target = format!("={session}:");
    let cwd = cwd.to_string_lossy();
    let exists = ask(&["has-session", "-t", &format!("={session}")]).is_ok();
    let mut args = match exists {
        true => vec!["new-window", "-d", "-a", "-t", &target],
        false => vec!["new-session", "-d", "-x", "200", "-y", "50", "-s", session],
    };
    // 印を付けるまで、すぐに終わるものを動かさない
    args.extend(["-P", "-F", "#{pane_id}", "-c", &cwd, "--", "sleep", "60"]);
    let pane = run(&args)?;
    run(&["set-option", "-p", "-t", &pane, "remain-on-exit", "on", ";", "set-option", "-p", "-t", &pane, MARK, name])?;
    silence(&pane);
    run(&["respawn-pane", "-k", "-t", &pane, "-c", &cwd, "--", "sh", "-c", &hint])?;
    Ok(pane)
}

/// 記録した ID のペインに印があれば、それ。無ければ、印のあるもの。
fn find<'a>(panes: &'a str, name: &str, recorded: Option<&str>) -> Option<&'a str> {
    let mine: Vec<_> = panes.lines().filter_map(|line| line.split_once(' ')).filter(|(_, mark)| *mark == name).map(|(id, _)| id).collect();
    mine.iter().find(|id| Some(**id) == recorded).or(mine.first()).copied()
}

/// 終わったことは mflw が書くので、tmux の「Pane is dead」は出さない。この設定の無い古い tmux でも続ける。
pub fn silence(pane: &str) {
    let _ = ask(&["set-option", "-p", "-t", pane, "remain-on-exit-format", ""]);
}

/// ペインの中で、mflw の隠しコマンドを動かす。前の画面は消える。
pub fn respawn(pane: &str, cwd: &Path, args: &[&str]) -> Result<()> {
    silence(pane);
    let program = std::env::current_exe().map_err(|e| failed(format!("Cannot find mflw itself: {e}")))?;
    // tmux のサーバーは、呼んだ側と違う環境で動いていることがある
    let vars = ["PATH", "MEME_FLOW_STATE", "MEME_FLOW_CONFIG"].map(|name| state::env(name).map(|value| format!("{name}={value}")));
    let (program, cwd) = (program.to_string_lossy(), cwd.to_string_lossy());
    let mut list = vec!["respawn-pane", "-k", "-t", pane, "-c", &cwd];
    list.extend(vars.iter().flatten().flat_map(|pair| ["-e", pair.as_str()]));
    list.extend(["--", &program]);
    list.extend(args);
    run(&list).map(|_| ())
}

/// tmux から読んだ、server のペイン。
#[derive(Clone, Debug, PartialEq)]
pub struct ServerPane {
    pub id: String,
    pub pid: i32,
    /// 終わっていれば、終了コード(シグナルなら 128 + 番号)と、その時刻
    pub ended: Option<(i32, i64)>,
    pub started: i64,
    pub stop: Stopped,
    /// 止めても終わらなかったプロセス(PID と開始時刻)
    pub left: Vec<(i32, String)>,
    /// PROJECT/NAME
    pub server: String,
}

/// mflw が止めたか。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Stopped {
    No,
    /// 止めようとしたが、終わるのを見届けていない
    Asked,
    Yes,
}

/// server のペイン。読めなければ失敗にする。止まっているとみなすと、二重に起動するため。
pub fn servers() -> Result<Vec<ServerPane>> {
    const FIELDS: &str = "#{pane_id} #{pane_pid} #{pane_dead} #{pane_dead_status} #{pane_dead_signal} #{pane_dead_time} #{@mf_server_at} #{@mf_server_stopped} #{@mf_server} #{@mf_server_left}";
    panes(FIELDS).map(|text| read_servers(&text))
}

/// tmux のサーバーが動いていないことを伝える文か。
fn is_not_running(error: &str) -> bool {
    error.starts_with("no server running") || (error.starts_with("error connecting to") && (error.contains("(No such file") || error.contains("(Connection refused")))
}

fn read_servers(text: &str) -> Vec<ServerPane> {
    let row = |line: &str| {
        let fields: Vec<_> = line.splitn(10, ' ').collect();
        // 最後の行は、末尾の空白が削られて、left が無いことがある
        let (&[id, pid, dead, status, signal, dead_at, started, stop, server], left) = fields.split_first_chunk()?;
        let number = |text: &str| text.parse::<i64>().unwrap_or(0);
        let code = status.parse().unwrap_or_else(|_| 128 + signal_number(signal));
        (!server.is_empty()).then(|| ServerPane {
            id: id.into(),
            pid: number(pid) as i32,
            ended: (dead == "1").then(|| (code, number(dead_at))),
            started: number(started),
            stop: match stop {
                "asked" => Stopped::Asked,
                "yes" => Stopped::Yes,
                _ => Stopped::No,
            },
            left: left.first().and_then(|left| serde_json::from_str(left).ok()).unwrap_or_default(),
            server: server.into(),
        })
    };
    text.lines().filter_map(row).collect()
}

/// tmux は、シグナルを名前(`TERM`)か番号で出す。分からなければ 0。
fn signal_number(name: &str) -> i32 {
    const NAMES: [(&str, i32); 13] = [
        ("HUP", libc::SIGHUP),
        ("INT", libc::SIGINT),
        ("QUIT", libc::SIGQUIT),
        ("ILL", libc::SIGILL),
        ("TRAP", libc::SIGTRAP),
        ("ABRT", libc::SIGABRT),
        ("BUS", libc::SIGBUS),
        ("FPE", libc::SIGFPE),
        ("KILL", libc::SIGKILL),
        ("SEGV", libc::SIGSEGV),
        ("PIPE", libc::SIGPIPE),
        ("ALRM", libc::SIGALRM),
        ("TERM", libc::SIGTERM),
    ];
    let name = name.to_ascii_uppercase();
    let name = name.strip_prefix("SIG").unwrap_or(&name);
    name.parse().ok().or_else(|| NAMES.iter().find(|(known, _)| *known == name).map(|(_, number)| *number)).unwrap_or(0)
}

/// server のペインを作る。すぐ終わっても残り、キーが届かず、印が付いた状態にしてから返す。
pub fn add_server(server: &str) -> Result<String> {
    let mut args = match ask(&["has-session", "-t", &format!("={SERVERS}")]) {
        Ok(_) => vec!["new-window", "-d", "-a", "-t", "=meme-flow-server:"],
        Err(_) => vec!["new-session", "-d", "-x", "200", "-y", "50", "-s", SERVERS],
    };
    args.extend(["-P", "-F", "#{pane_id}", "--", "sleep", "60"]);
    let pane = run(&args)?;
    silence(&pane);
    let set = ["set-option", "-p", "-t", &pane, "remain-on-exit", "on", ";", "select-pane", "-d", "-t", &pane, ";", "set-option", "-p", "-t", &pane, SERVER, server];
    run(&set).inspect_err(|_| close(&pane))?;
    Ok(pane)
}

pub fn close(pane: &str) {
    let _ = ask(&["kill-pane", "-t", pane]);
}

/// server のペインで、コマンドを動かす。fresh は作ったばかりのペイン。そうでなければ、動いているものがあると tmux が断る。
pub fn start_server(pane: &str, fresh: bool, folder: &Path, command: &[String], now: i64) -> Result<()> {
    let now = now.to_string();
    run(&["set-option", "-p", "-t", pane, "@mf_server_at", &now, ";", "set-option", "-pu", "-t", pane, "@mf_server_stopped", ";", "set-option", "-pu", "-t", pane, "@mf_server_left"])?;
    let folder = folder.to_string_lossy();
    let mut args = vec!["respawn-pane"];
    args.extend(fresh.then_some("-k"));
    args.extend(["-t", pane, "-c", &folder, "--"]);
    args.extend(command.iter().map(String::as_str));
    run(&args).map(|_| ())
}

pub fn mark_stop(pane: &str, stop: Stopped) -> Result<()> {
    let value = match stop {
        Stopped::No => "",
        Stopped::Asked => "asked",
        Stopped::Yes => "yes",
    };
    run(&["set-option", "-p", "-t", pane, "@mf_server_stopped", value]).map(|_| ())
}

pub fn mark_left(pane: &str, left: &[(i32, String)]) -> Result<()> {
    run(&["set-option", "-p", "-t", pane, "@mf_server_left", &serde_json::json!(left).to_string()]).map(|_| ())
}

/// ペインのプロセスが終わったか。ペインが無くなっていれば、終わっている。
pub fn has_ended(pane: &str) -> bool {
    ask(&["display-message", "-p", "-t", pane, "#{pane_dead}"]).map_or(true, |dead| dead != "0")
}

/// ペインの出力の全部。折り返しは戻す。
pub fn output(pane: &str) -> Result<String> {
    run(&["capture-pane", "-p", "-J", "-S", "-", "-t", pane])
}

/// 新しいペインで動くシェル。
pub fn default_shell() -> String {
    let asked = ask(&["start-server", ";", "show-options", "-gv", "default-shell"]).ok().filter(|shell| shell.starts_with('/'));
    asked.or_else(|| state::env("SHELL")).unwrap_or_else(|| "/bin/sh".into())
}

/// 今の端末で、そのペインに入る。離れるまで返らない。tmux の中からなら、切り替えてすぐ返る。
pub fn enter(pane: &str) -> Result<()> {
    let mut command = command();
    let inside = state::env("TMUX");
    let how = match inside.as_deref().and_then(server_of) {
        // tmux の中から開いたエディタなどの端末は、TMUX だけを引き継いでいる。切り替えても、その端末には出ない
        Some((socket, server)) if !process::is_under(&process::table(), std::process::id() as i32, server) => {
            command.env_remove("TMUX").args(["-S", socket]);
            "attach-session"
        }
        _ if inside.is_some() => "switch-client",
        _ => "attach-session",
    };
    let status = command.args([how, "-t", pane]).status().map_err(|e| failed(format!("Cannot run tmux: {e}")))?;
    status.success().then_some(()).ok_or_else(|| failed(format!("tmux {how} failed. Try: tmux attach -t {pane}")))
}

/// 環境変数 TMUX(`ソケット,サーバーの PID,番号`)の、ソケットと PID。
fn server_of(value: &str) -> Option<(&str, i32)> {
    let mut parts = value.rsplitn(3, ',');
    let server = parts.nth(1)?.parse().ok()?;
    Some((parts.next()?, server))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_server_does_not_learn_that_an_ai_called() {
        let names = ["PATH", "MGTD_ACTOR", "MEME_FLOW_SESSION", "MEME_FLOW_SLOT", "MEME_FLOW_STATE", "CLAUDECODE", "TMUX"].map(String::from);
        assert_eq!(dropped(&names).collect::<Vec<_>>(), ["MGTD_ACTOR", "MEME_FLOW_SESSION", "MEME_FLOW_SLOT", "CLAUDECODE"]);
    }

    #[test]
    fn only_a_tmux_that_is_not_running_counts_as_empty() {
        assert!(is_not_running("no server running on /tmp/tmux-0/default"));
        assert!(is_not_running("error connecting to /tmp/tmux-0/default (No such file or directory)"));
        assert!(!is_not_running("error connecting to /tmp/tmux-0/default (Permission denied)"));
        assert!(!is_not_running("No such file or directory (os error 2)"));
        assert_eq!(server_of("/tmp/tmux-501/de,f,123,0"), Some(("/tmp/tmux-501/de,f", 123)));
        assert_eq!(server_of(""), None);
    }

    #[test]
    fn server_panes_are_found_by_their_mark() {
        let panes = read_servers(include_str!("testdata/tmux-servers.txt"));
        let of = |name: &str| panes.iter().find(|p| p.server == name).unwrap();
        assert_eq!(panes.len(), 5, "panes without the mark are not servers");
        assert!(of("app/web").ended.is_none() && of("app/web").pid > 0 && of("app/web").started > 0);
        let ended = |name: &str| (of(name).ended.map(|(code, _)| code), of(name).stop);
        assert_eq!(ended("app/crash"), (Some(3), Stopped::No));
        assert_eq!(ended("app/killed"), (Some(137), Stopped::No));
        assert_eq!(ended("app/日本"), (Some(143), Stopped::Yes));
        assert_eq!((ended("app/stubborn"), of("app/stubborn").left.len()), ((None, Stopped::Asked), 1));
    }

    #[test]
    fn a_pane_is_used_only_with_the_mark_of_the_slot() {
        let panes = include_str!("testdata/tmux-panes.txt");
        assert_eq!(find(panes, "gtd-ios", Some("%12")), Some("%12"));
        // 同じ ID が、別のペインに付いていた
        assert_eq!(find(panes, "gtd-ios", Some("%0")), Some("%12"));
        assert_eq!(find(panes, "gtd", Some("%3")), None);
    }
}
