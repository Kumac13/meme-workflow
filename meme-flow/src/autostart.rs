//! ログインしたときに、「動かしておくもの」の server を1回だけ起動する(macOS の LaunchAgent)。見張りも再起動もしない。

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

use serde_json::json;

use crate::error::{At, Result, failed};
use crate::state::{self, State};
use crate::{clock, config, server, tmux};

const LABEL: &str = "meme-flow.server-autostart";

fn place() -> Result<PathBuf> {
    if !cfg!(target_os = "macos") {
        return Err(failed("server autostart needs macOS."));
    }
    Ok(config::home()?.join("Library/LaunchAgents").join(format!("{LABEL}.plist")))
}

fn log() -> Result<PathBuf> {
    Ok(State::locate()?.dir("")?.join("autostart.log"))
}

pub fn install(json: bool) -> Result<()> {
    let (path, log) = (place()?, log()?);
    let program = std::env::current_exe().map_err(|e| failed(format!("Cannot find mflw itself: {e}")))?;
    let command = [&program.to_string_lossy(), "server", "start", "--all", "--login"].map(str::to_string);
    let folder = path.parent().ok_or_else(|| failed("The LaunchAgents path has no folder."))?;
    std::fs::create_dir_all(folder).at(folder)?;
    state::replace(&path, agent(&server::through_shell(&tmux::default_shell(), &command), &log.to_string_lossy()).as_bytes())?;
    if json {
        println!("{}", json!({"path": path, "log": log}));
    } else {
        println!("Installed {}. It takes effect at the next login.\nResults: {}", path.display(), log.display());
    }
    Ok(())
}

pub fn remove(json: bool) -> Result<()> {
    let path = place()?;
    if !path.exists() {
        return Err(failed("server autostart is not installed."));
    }
    std::fs::remove_file(&path).at(&path)?;
    if json {
        println!("{}", json!({"removed": path}));
    } else {
        println!("Removed {}", path.display());
    }
    Ok(())
}

/// 結果を1行足す。
pub fn note(text: &str) -> Result<()> {
    let path = log()?;
    let mut file = std::fs::OpenOptions::new().create(true).append(true).mode(0o600).open(&path).at(&path)?;
    writeln!(file, "{} {}", clock::minute(clock::now()), text.replace('\n', " ")).at(&path)
}

/// LaunchAgent の中身。launchd の環境には PATH なども無いので、利用者の設定を読むシェルから動かす。
fn agent(command: &[String], log: &str) -> String {
    let escaped = |text: &str| text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let words: String = command.iter().map(|word| format!("    <string>{}</string>\n", escaped(word))).collect();
    // ProcessType が無いと、ここから始まった tmux の優先度が下がる。AbandonProcessGroup が無いと、この job と一緒に終わらされる
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{LABEL}</string>
  <key>ProgramArguments</key>
  <array>
{words}  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>ProcessType</key>
  <string>Interactive</string>
  <key>AbandonProcessGroup</key>
  <true/>
  <key>StandardErrorPath</key>
  <string>{}</string>
</dict>
</plist>
"#,
        escaped(log)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_reaches_launchd_as_it_is() {
        let text = agent(&["/bin/zsh".into(), "'/a & b/mflw' <x>".into()], "/log");
        assert!(text.contains("    <string>/bin/zsh</string>\n    <string>'/a &amp; b/mflw' &lt;x&gt;</string>\n  </array>"));
    }
}
