//! 設定(config.toml)。知らない項目は、名前を示して断る。書き換えるときは、コメントと並びを残す。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use toml_edit::{DocumentMut, Item, Table, value};

use crate::error::{At, Result, failed, misuse};
use crate::product::Product;
use crate::{git, state};

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    pub projects: BTreeMap<String, Project>,
    pub parents: BTreeMap<String, Parent>,
    pub sub: Sub,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Project {
    pub root: PathBuf,
    pub gtd_project: Option<u64>,
    #[serde(default)]
    pub articles: Vec<u64>,
    #[serde(default)]
    pub run: BTreeMap<String, String>,
}

/// F4 で使う。今は、書き方の誤りだけを確かめる。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[allow(dead_code)]
pub struct Parent {
    pub project: String,
    pub product: Option<String>,
    pub model: Option<String>,
    pub role: Option<PathBuf>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Sub {
    pub product: Option<String>,
    pub model: Option<String>,
}

pub fn home() -> Result<PathBuf> {
    std::env::home_dir().filter(|h| h.is_absolute()).ok_or_else(|| misuse("HOME is not set."))
}

pub fn path() -> Result<PathBuf> {
    match std::env::var_os("MEME_FLOW_CONFIG").filter(|v| !v.is_empty()) {
        Some(file) => std::path::absolute(&file).at(Path::new(&file)),
        None => Ok(home()?.join(".config/meme-flow/config.toml")),
    }
}

/// 無いファイルは、空の設定として扱う。
fn read(path: &Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(misuse(format!("{}: {e}", path.display()))),
        Ok(text) => Ok(text),
    }
}

pub fn load() -> Result<Config> {
    let path = path()?;
    parse(&read(&path)?, &path)
}

fn parse(text: &str, path: &Path) -> Result<Config> {
    let mut config: Config = toml_edit::de::from_str(text).map_err(|e| {
        let line = e.span().map_or(1, |span| text[..span.start.min(text.len())].matches('\n').count() + 1);
        misuse(format!("{}:{line}: {}", path.display(), e.message().replace('\n', " ")))
    })?;
    for (name, project) in &mut config.projects {
        check_name(name)?;
        if let Ok(rest) = project.root.strip_prefix("~") {
            project.root = home()?.join(rest);
        }
        if !project.root.is_absolute() {
            return Err(misuse(format!("{}: projects.{name}.root must be an absolute path or start with ~/", path.display())));
        }
    }
    for (name, parent) in &config.parents {
        if !config.projects.contains_key(&parent.project) {
            return Err(misuse(format!("{}: parents.{name}.project is not registered: {}", path.display(), parent.project)));
        }
    }
    for product in config.parents.values().map(|p| &p.product).chain([&config.sub.product]).flatten() {
        Product::parse(product).map_err(|e| misuse(format!("{}: {}", path.display(), e.message)))?;
    }
    Ok(config)
}

/// Project の名前。`PROJECT/NAME` の形や表で使うため、区切りになる文字を断る。
fn check_name(name: &str) -> Result<()> {
    if name.is_empty() || name.chars().any(|c| c == '/' || c.is_whitespace() || c.is_control()) {
        return Err(misuse(format!("Project name must not be empty or contain \"/\" or spaces: {name:?}. Use --name NAME")));
    }
    Ok(())
}

impl Config {
    pub fn project(&self, name: &str) -> Result<&Project> {
        self.projects.get(name).ok_or_else(|| misuse(format!("Project not found: {name}. List: mflw project list")))
    }

    /// 名前の指定があればそれを、無ければ dir から決める。
    pub fn choose<'a>(&'a self, name: Option<&'a str>, dir: &Path) -> Result<(&'a str, &'a Project)> {
        match name {
            Some(name) => Ok((name, self.project(name)?)),
            None => self.project_at(dir).ok_or_else(|| {
                misuse(format!("No project contains {}. Use --project NAME, or register it: mflw project add PATH", dir.display()))
            }),
        }
    }

    /// dir を含む Project。複数あれば一番深いもの。worktree なら、本体の同じ場所で比べる。
    pub fn project_at(&self, dir: &Path) -> Option<(&str, &Project)> {
        let dir = dir.canonicalize().ok()?;
        self.containing(&dir).or_else(|| {
            let place = git::place(&dir)?;
            let inside = dir.strip_prefix(place.top.canonicalize().ok()?).ok()?;
            self.containing(&place.main?.canonicalize().ok()?.join(inside))
        })
    }

    fn containing(&self, dir: &Path) -> Option<(&str, &Project)> {
        let roots = self.projects.iter().filter_map(|(name, project)| Some((project.root.canonicalize().ok()?, name, project)));
        let best = roots.filter(|(root, ..)| dir.starts_with(root)).max_by_key(|(root, ..)| root.components().count())?;
        Some((best.1, best.2))
    }
}

pub fn add_project(dir: &Path, name: Option<String>, gtd_project: Option<u64>) -> Result<(String, PathBuf)> {
    let root = dir.canonicalize().map_err(|e| misuse(format!("{}: {e}", dir.display())))?;
    if !root.is_dir() {
        return Err(misuse(format!("Not a folder: {}", root.display())));
    }
    if let Some(git::Place { linked: true, main: Some(main), .. }) = git::place(&root) {
        return Err(misuse(format!("{} is a worktree. Register the main checkout: mflw project add {}", root.display(), main.display())));
    }
    let name = name.unwrap_or_else(|| root.file_name().unwrap_or_default().to_string_lossy().into_owned());
    check_name(&name)?;

    let path = path()?;
    let text = read(&path)?;
    let config = parse(&text, &path)?;
    if config.projects.contains_key(&name) {
        return Err(misuse(format!("Project already exists: {name}. Show: mflw project show {name}")));
    }
    if let Some((other, _)) = config.projects.iter().find(|(_, p)| p.root.canonicalize().is_ok_and(|r| r == root)) {
        return Err(misuse(format!("{} is already registered as {other}. Show: mflw project show {other}", root.display())));
    }

    let mut document: DocumentMut = text.parse().map_err(|e| misuse(format!("{}: {e}", path.display())))?;
    let projects = document.entry("projects").or_insert_with(|| {
        let mut table = Table::new();
        table.set_implicit(true);
        Item::Table(table)
    });
    let projects = projects.as_table_mut().ok_or_else(|| misuse(format!("{}: write projects as [projects.NAME] tables", path.display())))?;
    let shown = match root.strip_prefix(home()?.canonicalize().unwrap_or_default()) {
        Ok(rest) if !rest.as_os_str().is_empty() => Path::new("~").join(rest),
        _ => root.clone(),
    };
    let shown = shown.to_str().ok_or_else(|| misuse(format!("Path is not UTF-8: {}", root.display())))?;
    let mut project = Table::new();
    project["root"] = value(shown);
    if let Some(id) = gtd_project {
        project["gtd_project"] = value(i64::try_from(id).map_err(|_| misuse("--gtd-project is too large"))?);
    }
    projects.insert(&name, Item::Table(project));

    let folder = path.parent().ok_or_else(|| failed("The config path has no folder."))?;
    std::fs::create_dir_all(folder).at(folder)?;
    state::replace(&path, document.to_string().as_bytes())?;
    Ok((name, root))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(text: &str) -> Result<Config> {
        parse(text, Path::new("config.toml"))
    }

    #[test]
    fn the_documented_example_is_accepted() {
        let config = parsed(
            r#"
            [projects.meme-gtd]
            root = "~/work/meme-gtd"
            gtd_project = 3
            articles = [2377]
            [projects.meme-gtd.run]
            test = "pnpm test"
            [parents.gtd-ios]
            project = "meme-gtd"
            product = "claude"
            model = "opus"
            role = "roles/ios.md"
            [sub]
            product = "claude"
            model = "opus"
            "#,
        )
        .unwrap();
        assert_eq!(config.projects["meme-gtd"].root, home().unwrap().join("work/meme-gtd"));
    }

    #[test]
    fn unknown_fields_are_named_with_their_line() {
        let error = parsed("[projects.a]\nroot = \"/a\"\ncolour = 1\n").unwrap_err();
        assert_eq!(error.code, 2);
        assert!(error.message.starts_with("config.toml:3: unknown field `colour`"), "{}", error.message);
    }

    #[test]
    fn relative_roots_and_unknown_projects_are_refused() {
        assert!(parsed("[projects.a]\nroot = \"a\"\n").unwrap_err().message.contains("projects.a.root"));
        assert!(parsed("[parents.p]\nproject = \"x\"\n").unwrap_err().message.contains("not registered: x"));
    }
}
