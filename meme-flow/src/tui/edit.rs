//! エディタで書くもの。依頼と、server の登録。失敗したら、書いたものを残す。

use std::num::NonZeroU16;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::keys::{Draft, Job, Then, job};
use crate::config::{self, Config, Server};
use crate::error::{At, Result, misuse};
use crate::state;

const NEW: &str = r#"# Save and close to add it. Nothing happens if name or command is empty.
name = ""
command = []              # ["pnpm", "dev"]. For pipes or &&: ["sh", "-c", "..."]
# port = 3000             # only shown in the list
# cwd = "packages/web"    # relative to the main checkout
"#;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Form {
    #[serde(default)]
    name: String,
    command: Vec<String>,
    port: Option<NonZeroU16>,
    cwd: Option<PathBuf>,
}

/// 下書きのファイルを用意する。前に失敗したものがあれば、その続き。(場所, 開く前の中身)
pub fn open(folder: &Path, draft: &Draft, config: &Config) -> Result<(PathBuf, String)> {
    let (name, first) = match draft {
        Draft::Request { name, .. } => (format!("request-{name}.md"), String::new()),
        Draft::NewServer { project } => (format!("server-{}.toml", state::file_name(project)), NEW.into()),
        Draft::EditServer { title } => {
            let server = registered(config, title)?;
            let path = folder.join(format!("edit-{}.toml", state::file_name(title)));
            // 登録の今の中身から始める。前の書きかけは使わない
            let _ = std::fs::remove_file(&path);
            (path.to_string_lossy().into_owned(), form(server))
        }
    };
    let path = folder.join(name);
    if !path.exists() {
        state::replace(&path, first.as_bytes())?;
    }
    Ok((path, first))
}

fn registered<'a>(config: &'a Config, title: &str) -> Result<&'a Server> {
    let (project, name) = title.split_once('/').unwrap_or_default();
    config.project(project)?.servers.get(name).ok_or_else(|| misuse(format!("Server not found: {title}")))
}

/// 登録を、書き直せる形にする。
fn form(server: &Server) -> String {
    let words = server.command.iter().collect::<toml_edit::Array>();
    let port = server.port.map_or("# port = 3000".into(), |port| format!("port = {port}"));
    let cwd = server.cwd.as_ref().map_or("# cwd = \"packages/web\"".into(), |cwd| format!("cwd = {}", toml_edit::Value::from(cwd.to_string_lossy().into_owned())));
    format!("command = {words}\n{port}\n{cwd}\n")
}

/// 書き終わった後にすること。
pub enum Written {
    /// 何も書かれていないか、変わっていない
    Nothing,
    /// 設定を書き換えた
    Saved,
    Run(Job),
}

/// 書いたものから、することを決める。
pub fn written(draft: &Draft, path: &Path, before: &str, config: &Config) -> Result<Written> {
    let text = std::fs::read_to_string(path).at(path)?;
    if text.trim().is_empty() || (text == before && !matches!(draft, Draft::Request { .. })) {
        let _ = std::fs::remove_file(path);
        return Ok(Written::Nothing);
    }
    match draft {
        Draft::Request { name, task } => Ok(Written::Run(Job { draft: Some(path.into()), ..request(name, *task, path) })),
        Draft::NewServer { project } => {
            let form = read(&text)?;
            let root = &config.project(project)?.root;
            Ok(added(project, &form, root).map_or(Written::Nothing, |job| Written::Run(Job { draft: Some(path.into()), ..job })))
        }
        Draft::EditServer { title } => {
            let Form { command, port, cwd, .. } = read(&text)?;
            let (project, name) = title.split_once('/').unwrap_or_default();
            config::set_server(project, name, &Server { command, port, cwd })?;
            let _ = std::fs::remove_file(path);
            Ok(Written::Saved)
        }
    }
}

fn request(name: &str, task: Option<u64>, path: &Path) -> Job {
    let (path, id) = (path.to_string_lossy(), task.map(|id| id.to_string()));
    let mut args = vec!["parent", "run", name, "--file", &path];
    args.extend(id.iter().flat_map(|id| ["--task", id]));
    job(&args, Then::Say(format!("Queued for {name}")))
}

fn read(text: &str) -> Result<Form> {
    toml_edit::de::from_str(text).map_err(|e| misuse(format!("Cannot read what you wrote: {}", e.message().replace('\n', " "))))
}

fn added(project: &str, form: &Form, root: &Path) -> Option<Job> {
    if form.name.trim().is_empty() || form.command.is_empty() {
        return None;
    }
    let title = format!("{project}/{}", form.name.trim());
    let (cwd, port) = (form.cwd.as_ref().map(|cwd| root.join(cwd).to_string_lossy().into_owned()), form.port.map(|port| port.to_string()));
    let mut args = vec!["server", "add", &title];
    args.extend(cwd.iter().flat_map(|cwd| ["--cwd", cwd]));
    args.extend(port.iter().flat_map(|port| ["--port", port]));
    args.push("--");
    args.extend(form.command.iter().map(String::as_str));
    Some(job(&args, Then::Say(format!("Added {title}. Start it with r"))))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::model::tests::sample;

    fn after(draft: &Draft, text: Option<&str>) -> Result<Option<String>> {
        let (dir, config) = (tempfile::tempdir().unwrap(), sample().config);
        let (path, before) = open(dir.path(), draft, &config).unwrap();
        text.iter().for_each(|text| std::fs::write(&path, text).unwrap());
        let Written::Run(job) = written(draft, &path, &before, &config)? else { return Ok(None) };
        Ok(Some(job.args.join(" ").replace(&*dir.path().to_string_lossy(), "")))
    }

    #[test]
    fn an_empty_request_is_not_sent() {
        let draft = Draft::Request { name: "api".into(), task: Some(7) };
        assert_eq!([after(&draft, None).unwrap(), after(&draft, Some(" \n")).unwrap()], [None, None]);
        assert_eq!(after(&draft, Some("直して")).unwrap().unwrap(), "parent run api --file /request-api.md --task 7");
    }

    #[test]
    fn a_server_is_written_as_one_entry_of_the_config() {
        let draft = Draft::NewServer { project: "app".into() };
        assert_eq!(after(&draft, None).unwrap(), None);
        let text = "name = \"db\"\ncommand = [\"a\", \"--json\"]\nport = 1\ncwd = \"x\"\n";
        assert_eq!(after(&draft, Some(text)).unwrap().unwrap(), "server add app/db --cwd /app/x --port 1 -- a --json");
        assert!(after(&draft, Some("name = \"db\"\ncommand = 1\n")).is_err());
        // 今の登録は、そのまま読み直せる形で開く
        let server = Server { command: vec!["a".into(), "b \"c\"".into()], port: None, cwd: Some("x y".into()) };
        let form = read(&form(&server)).unwrap();
        assert_eq!(Server { command: form.command, port: form.port, cwd: form.cwd }, server);
    }
}
