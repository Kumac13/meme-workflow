//! tmux の操作。ペインは、名前ではなく ID で指定する。画面が別の場所に借りることがあるため。

use std::path::Path;
use std::process::{Command, Stdio};

use crate::error::{Result, failed};
use crate::{process, product, state};

/// ペインに付ける印。中身は parent の名前。tmux を起動し直すと同じ ID が別のペインに付くので、使う前に確かめる
const MARK: &str = "@mf_parent";

/// tmux に渡さない環境変数。AI が呼んだコマンドから tmux のサーバーが始まると、後で人が開くシェルにも残るため。
fn dropped(names: &[String]) -> impl Iterator<Item = &String> {
    const AI: [&str; 9] = [
        "MGTD_ACTOR",
        "MEME_FLOW_SESSION",
        "MEME_FLOW_PARENT",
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
    command
}

fn ask(args: &[&str]) -> std::result::Result<String, String> {
    let mut command = command();
    // 自分のペインを動かし直すときに、一緒に止められないようにする
    process::detach(&mut command);
    let output = command.args(args).stdin(Stdio::null()).output().map_err(|e| e.to_string())?;
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim_end().to_string();
    if output.status.success() { Ok(text(&output.stdout)) } else { Err(text(&output.stderr)) }
}

fn run(args: &[&str]) -> Result<String> {
    ask(args).map_err(|e| failed(format!("tmux {} failed: {e}", args[0])))
}

/// parent のペインの ID。無ければ、セッションごと作る。
pub fn pane(name: &str, session: &str, recorded: Option<&str>, cwd: &Path) -> Result<String> {
    // サーバーが動いていないときも失敗するが、そのときは作ればよい。ほかの失敗なら、作るところで分かる
    let panes = ask(&["list-panes", "-a", "-F", &format!("#{{pane_id}} #{{{MARK}}}")]).unwrap_or_default();
    if let Some(pane) = find(&panes, name, recorded) {
        return Ok(pane.to_string());
    }
    let hint = format!("printf 'parent: {name}\\nNothing has run here yet.\\n'");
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
    run(&["respawn-pane", "-k", "-t", &pane, "-c", &cwd, "--", "sh", "-c", &hint])?;
    Ok(pane)
}

/// 記録した ID のペインに印があれば、それ。無ければ、印のあるもの。
fn find<'a>(panes: &'a str, name: &str, recorded: Option<&str>) -> Option<&'a str> {
    let mine: Vec<_> = panes.lines().filter_map(|line| line.split_once(' ')).filter(|(_, mark)| *mark == name).map(|(id, _)| id).collect();
    mine.iter().find(|id| Some(**id) == recorded).or(mine.first()).copied()
}

/// ペインの中で、mflw の隠しコマンドを動かす。前の画面は消える。
pub fn respawn(pane: &str, cwd: &Path, args: &[&str]) -> Result<()> {
    // 終わったことは mflw が書くので、tmux の「Pane is dead」は出さない。この設定の無い古い tmux でも続ける
    let _ = ask(&["set-option", "-p", "-t", pane, "remain-on-exit-format", ""]);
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

/// 今の端末で、そのペインに入る。離れるまで返らない。tmux の中からなら、切り替えてすぐ返る。
pub fn enter(pane: &str) -> Result<()> {
    let how = if state::env("TMUX").is_some() { "switch-client" } else { "attach-session" };
    let status = command().args([how, "-t", pane]).status().map_err(|e| failed(format!("Cannot run tmux: {e}")))?;
    status.success().then_some(()).ok_or_else(|| failed(format!("tmux {how} failed. Try: tmux attach -t {pane}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_server_does_not_learn_that_an_ai_called() {
        let names = ["PATH", "MGTD_ACTOR", "MEME_FLOW_SESSION", "MEME_FLOW_PARENT", "MEME_FLOW_STATE", "CLAUDECODE", "TMUX"].map(String::from);
        assert_eq!(dropped(&names).collect::<Vec<_>>(), ["MGTD_ACTOR", "MEME_FLOW_SESSION", "MEME_FLOW_PARENT", "CLAUDECODE"]);
    }

    #[test]
    fn a_pane_is_used_only_with_the_mark_of_the_parent() {
        let panes = include_str!("testdata/tmux-panes.txt");
        assert_eq!(find(panes, "gtd-ios", Some("%12")), Some("%12"));
        // 同じ ID が、別のペインに付いていた
        assert_eq!(find(panes, "gtd-ios", Some("%0")), Some("%12"));
        assert_eq!(find(panes, "gtd", Some("%3")), None);
    }
}
