//! 設定(config.toml)。知らない項目は、名前を示して断る。書き換えるときは、コメントと並びを残す。

use std::collections::BTreeMap;
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use toml_edit::{DocumentMut, Item, Table, value};

use crate::error::{At, Result, failed, misuse};
use crate::git::{self, Place};
use crate::product::Product;
use crate::state;

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    pub projects: BTreeMap<String, Project>,
    pub parents: BTreeMap<String, Parent>,
    pub sub: Sub,
    /// server の (Project, 名前)。書いてある順
    #[serde(skip)]
    pub servers: Vec<(String, String)>,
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
    #[serde(default)]
    pub servers: BTreeMap<String, Server>,
}

/// 裏で動かしておくもの。
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Server {
    pub command: Vec<String>,
    /// 表示するだけ
    pub port: Option<NonZeroU16>,
    /// root からの相対パス。省くと root
    pub cwd: Option<PathBuf>,
}

impl Project {
    /// server を動かすフォルダ。
    pub fn folder(&self, server: &Server) -> PathBuf {
        server.cwd.as_ref().map_or_else(|| self.root.clone(), |cwd| self.root.join(cwd))
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Parent {
    pub project: String,
    pub product: Option<String>,
    pub model: Option<String>,
    /// 役割の文章。読み込んだ後は絶対パス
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

pub fn parse(text: &str, path: &Path) -> Result<Config> {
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
        for (server, settings) in &project.servers {
            check_server(server)?;
            if settings.command.is_empty() {
                return Err(misuse(format!("{}: projects.{name}.servers.{server}.command is empty", path.display())));
            }
        }
    }
    for (name, parent) in &mut config.parents {
        check_parent(name)?;
        parent.role = parent.role.take().map(|role| path.parent().unwrap_or(Path::new("")).join(role));
        if !config.projects.contains_key(&parent.project) {
            return Err(misuse(format!("{}: parents.{name}.project is not registered: {}", path.display(), parent.project)));
        }
    }
    for product in config.parents.values().map(|p| &p.product).chain([&config.sub.product]).flatten() {
        Product::parse(product).map_err(|e| misuse(format!("{}: {}", path.display(), e.message)))?;
    }
    config.servers = servers_in_order(text);
    Ok(config)
}

/// server の (Project, 名前)。書いてある順。text は、設定として読めたもの。
fn servers_in_order(text: &str) -> Vec<(String, String)> {
    let document: DocumentMut = text.parse().unwrap_or_default();
    let projects = document.get("projects").and_then(Item::as_table_like);
    let names = |(project, item): (&str, &Item)| {
        let servers = item.get("servers").and_then(Item::as_table_like);
        servers.into_iter().flat_map(|all| all.iter()).map(|(name, _)| (project.to_string(), name.to_string())).collect::<Vec<_>>()
    };
    projects.into_iter().flat_map(|all| all.iter()).flat_map(names).collect()
}

/// server の名前。`PROJECT/NAME` の形で使う。
fn check_server(name: &str) -> Result<()> {
    if !state::is_plain_name(name) || name.starts_with('-') {
        return Err(misuse(format!("Server name must use only letters, digits, \"-\", \"_\" and \".\": {name:?}")));
    }
    Ok(())
}

/// Project の名前。`PROJECT/NAME` の形や表で使うため、区切りになる文字を断る。
fn check_name(name: &str) -> Result<()> {
    if name.is_empty() || name.chars().any(|c| c == '/' || c.is_whitespace() || c.is_control()) {
        return Err(misuse(format!("Project name must not be empty or contain \"/\" or spaces: {name:?}. Use --name NAME")));
    }
    Ok(())
}

/// parent の名前。記録のファイルと tmux のセッションの名前になる(tmux は `.` を使えない)。
fn check_parent(name: &str) -> Result<()> {
    if !state::is_plain_name(name) || name.contains('.') {
        return Err(misuse(format!("Parent name must use only letters, digits, \"-\" and \"_\": {name:?}")));
    }
    Ok(())
}

impl Config {
    pub fn parent(&self, name: &str) -> Result<&Parent> {
        self.parents.get(name).ok_or_else(|| misuse(format!("Parent not found: {name}. List: mflw parent list")))
    }

    pub fn project(&self, name: &str) -> Result<&Project> {
        self.projects.get(name).ok_or_else(|| misuse(format!("Project not found: {name}. List: mflw project list")))
    }

    /// 名前の指定があればそれを、無ければ dir から決める。
    pub fn choose<'a>(&'a self, name: Option<&'a str>, dir: &Path, place: Option<&Place>) -> Result<(&'a str, &'a Project)> {
        match name {
            Some(name) => Ok((name, self.project(name)?)),
            None => self.project_at(dir, place).ok_or_else(|| {
                misuse(format!("No project contains {}. Use --project NAME, or register it: mflw project add PATH", dir.display()))
            }),
        }
    }

    /// dir を含む Project。複数あれば一番深いもの。worktree なら、本体の同じ場所で比べる。
    pub fn project_at(&self, dir: &Path, place: Option<&Place>) -> Option<(&str, &Project)> {
        self.containing(dir).or_else(|| {
            let place = place?;
            let inside = dir.strip_prefix(&place.top).ok()?;
            self.containing(&place.main.as_ref()?.join(inside))
        })
    }

    fn containing(&self, dir: &Path) -> Option<(&str, &Project)> {
        let real = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let dir = real(dir);
        let roots = self.projects.iter().map(|(name, project)| (real(&project.root), name, project));
        let best = roots.filter(|(root, ..)| dir.starts_with(root)).max_by_key(|(root, ..)| root.components().count())?;
        Some((best.1, best.2))
    }
}

pub fn add_parent(name: &str, project: &str, product: Option<&str>, model: Option<&str>) -> Result<()> {
    let path = path()?;
    let text = with_parent(&read(&path)?, &path, name, project, product, model)?;
    state::replace(&path, text.as_bytes())
}

/// parent を足した後の、設定の全文。
fn with_parent(text: &str, path: &Path, name: &str, project: &str, product: Option<&str>, model: Option<&str>) -> Result<String> {
    check_parent(name)?;
    let config = parse(text, path)?;
    config.project(project)?;
    if config.parents.contains_key(name) {
        return Err(misuse(format!("Parent already exists: {name}. Show: mflw parent show {name}")));
    }
    product.map(Product::parse).transpose()?;
    let mut parent = Table::new();
    parent["project"] = value(project);
    for (key, chosen) in [("product", product), ("model", model)] {
        if let Some(chosen) = chosen {
            parent[key] = value(chosen);
        }
    }
    inserted(text, path, "parents", name, parent)
}

/// `[section.name]` の表を足した、設定の全文。
fn inserted(text: &str, path: &Path, section: &str, name: &str, table: Table) -> Result<String> {
    let mut document = document(text, path)?;
    section_of(document.as_table_mut(), path, section)?.insert(name, Item::Table(table));
    Ok(document.to_string())
}

fn document(text: &str, path: &Path) -> Result<DocumentMut> {
    text.parse().map_err(|e| misuse(format!("{}: {e}", path.display())))
}

/// `[section.NAME]` の表を並べる所。無ければ作る。
fn section_of<'a>(table: &'a mut Table, path: &Path, section: &str) -> Result<&'a mut Table> {
    let tables = table.entry(section).or_insert_with(|| {
        let mut table = Table::new();
        table.set_implicit(true);
        Item::Table(table)
    });
    tables.as_table_mut().ok_or_else(|| misuse(format!("{}: write {section} as [{section}.NAME] tables", path.display())))
}

pub fn add_server(project: &str, name: &str, server: &Server) -> Result<()> {
    let path = path()?;
    let text = with_server(&read(&path)?, &path, project, name, server)?;
    state::replace(&path, text.as_bytes())
}

/// server を足した後の、設定の全文。
fn with_server(text: &str, path: &Path, project: &str, name: &str, server: &Server) -> Result<String> {
    check_server(name)?;
    let config = parse(text, path)?;
    if config.project(project)?.servers.contains_key(name) {
        return Err(misuse(format!("Server already exists: {project}/{name}. Change it in {}", path.display())));
    }
    let mut table = Table::new();
    fill(&mut table, server)?;
    let mut document = document(text, path)?;
    let projects = section_of(document.as_table_mut(), path, "projects")?;
    section_of(section_of(projects, path, project)?, path, "servers")?.insert(name, Item::Table(table));
    let text = document.to_string();
    parse(&text, path)?;
    Ok(text)
}

pub fn set_server(project: &str, name: &str, server: &Server) -> Result<()> {
    let path = path()?;
    let text = with_changed_server(&read(&path)?, &path, project, name, server)?;
    state::replace(&path, text.as_bytes())
}

/// server の登録を書き換えた後の、設定の全文。
fn with_changed_server(text: &str, path: &Path, project: &str, name: &str, server: &Server) -> Result<String> {
    let mut document = document(text, path)?;
    let projects = section_of(document.as_table_mut(), path, "projects")?;
    let servers = section_of(section_of(projects, path, project)?, path, "servers")?;
    let table = servers.get_mut(name).and_then(Item::as_table_mut).ok_or_else(|| misuse(format!("Server not found: {project}/{name}")))?;
    fill(table, server)?;
    let text = document.to_string();
    parse(&text, path)?;
    Ok(text)
}

/// 変わらない項目には触らない。行の後ろのコメントを残すため。
fn fill(table: &mut Table, server: &Server) -> Result<()> {
    let cwd = server.cwd.as_ref().map(|cwd| cwd.to_str().ok_or_else(|| misuse(format!("Path is not UTF-8: {}", cwd.display())))).transpose()?;
    let wanted: [(&str, Option<toml_edit::Value>); 3] = [
        ("command", Some(server.command.iter().collect::<toml_edit::Array>().into())),
        ("port", server.port.map(|port| i64::from(port.get()).into())),
        ("cwd", cwd.map(Into::into)),
    ];
    for (key, wanted) in wanted {
        let same = |now: &toml_edit::Value, new: &toml_edit::Value| plain(now) == plain(new);
        match (table.get(key).and_then(Item::as_value), wanted) {
            (Some(now), Some(new)) if same(now, &new) => {}
            (_, Some(new)) => table[key] = value(new),
            (_, None) => {
                table.remove(key);
            }
        }
    }
    Ok(())
}

/// 書き方の違いを除いた値。
fn plain(value: &toml_edit::Value) -> Vec<String> {
    let one = |value: &toml_edit::Value| value.as_str().map(str::to_string).or_else(|| value.as_integer().map(|n| n.to_string())).unwrap_or_default();
    value.as_array().map_or_else(|| vec![one(value)], |all| all.iter().map(one).collect())
}

pub fn remove_server(project: &str, name: &str) -> Result<()> {
    let path = path()?;
    let text = without_server(&read(&path)?, &path, project, name)?;
    state::replace(&path, text.as_bytes())
}

/// server を消した後の、設定の全文。
fn without_server(text: &str, path: &Path, project: &str, name: &str) -> Result<String> {
    let mut document = document(text, path)?;
    let projects = section_of(document.as_table_mut(), path, "projects")?;
    section_of(section_of(projects, path, project)?, path, "servers")?.remove(name);
    Ok(document.to_string())
}

pub fn add_project(dir: &Path, name: Option<String>, gtd_project: Option<u64>) -> Result<(String, PathBuf)> {
    let root = dir.canonicalize().map_err(|e| misuse(format!("{}: {e}", dir.display())))?;
    let path = path()?;
    let (name, text) = added(&read(&path)?, &path, &root, git::place(&root).as_ref(), name, gtd_project)?;
    let folder = path.parent().ok_or_else(|| failed("The config path has no folder."))?;
    std::fs::create_dir_all(folder).at(folder)?;
    state::replace(&path, text.as_bytes())?;
    Ok((name, root))
}

/// Project を足した後の、名前と設定の全文。
fn added(text: &str, path: &Path, root: &Path, place: Option<&Place>, name: Option<String>, gtd_project: Option<u64>) -> Result<(String, String)> {
    if !root.is_dir() {
        return Err(misuse(format!("Not a folder: {}", root.display())));
    }
    if let Some(Place { linked: true, main: Some(main), .. }) = place {
        return Err(misuse(format!("{} is a worktree. Register the main checkout: mflw project add {}", root.display(), main.display())));
    }
    let name = name.unwrap_or_else(|| root.file_name().unwrap_or_default().to_string_lossy().into_owned());
    check_name(&name)?;
    let config = parse(text, path)?;
    if config.projects.contains_key(&name) {
        return Err(misuse(format!("Project already exists: {name}. Show: mflw project show {name}")));
    }
    if let Some((other, _)) = config.projects.iter().find(|(_, p)| p.root.canonicalize().is_ok_and(|r| r == root)) {
        return Err(misuse(format!("{} is already registered as {other}. Show: mflw project show {other}", root.display())));
    }

    let shown = match root.strip_prefix(home()?.canonicalize().unwrap_or_default()) {
        Ok(rest) if !rest.as_os_str().is_empty() => Path::new("~").join(rest),
        _ => root.to_path_buf(),
    };
    let shown = shown.to_str().ok_or_else(|| misuse(format!("Path is not UTF-8: {}", root.display())))?;
    let mut project = Table::new();
    project["root"] = value(shown);
    if let Some(id) = gtd_project {
        project["gtd_project"] = value(i64::try_from(id).map_err(|_| misuse("--gtd-project is too large"))?);
    }
    let text = inserted(text, path, "projects", &name, project)?;
    Ok((name, text))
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
        let config = parse("[projects.a]\nroot = \"/a\"\n[parents.p]\nproject = \"a\"\nrole = \"roles/ios.md\"\n", Path::new("/etc/mf/config.toml")).unwrap();
        assert_eq!(config.parents["p"].role, Some("/etc/mf/roles/ios.md".into()));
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

    fn two() -> Config {
        parsed("[projects.a]\nroot = \"/work/app/deep\"\n[projects.z]\nroot = \"/work/app\"\n").unwrap()
    }

    #[test]
    fn the_deepest_project_wins() {
        let config = two();
        let at = |dir: &str| config.project_at(Path::new(dir), None).map(|(name, _)| name);
        assert_eq!([at("/work/app/deep/x"), at("/work/app/other"), at("/work/application")], [Some("a"), Some("z"), None]);
        assert_eq!(config.choose(None, Path::new("/else"), None).unwrap_err().code, 2);
        assert_eq!(config.choose(Some("z"), Path::new("/else"), None).unwrap().0, "z");
    }

    #[test]
    fn a_worktree_belongs_to_the_project_of_the_same_folder_in_the_main_checkout() {
        let config = two();
        let place = Place { top: "/trees/fix".into(), main: Some("/work/app".into()), common: "/work/app/.git".into(), linked: true };
        let at = |dir: &str| config.project_at(Path::new(dir), Some(&place)).map(|(name, _)| name);
        assert_eq!([at("/trees/fix"), at("/trees/fix/deep")], [Some("z"), Some("a")]);
    }

    #[test]
    fn a_parent_is_added_once_to_a_registered_project() {
        let before = "[projects.a]\nroot = \"/a\" # 本体\n";
        let add = |text: &str, name: &str, project: &str| with_parent(text, Path::new("config.toml"), name, project, None, Some("sonnet"));
        let after = add(before, "web", "a").unwrap();
        assert_eq!(after, format!("{before}\n[parents.web]\nproject = \"a\"\nmodel = \"sonnet\"\n"));
        assert!(add(&after, "web", "a").unwrap_err().message.contains("already exists"));
        assert!(add(before, "web", "x").is_err() && add(before, "a.b", "a").is_err() && add(before, "a/b", "a").is_err());
    }

    #[test]
    fn servers_are_added_removed_and_kept_in_the_written_order() {
        let path = Path::new("config.toml");
        let before = "[projects.z]\nroot = \"/z\" # 本体\n\n[projects.z.servers.web] # 画面\ncommand = [\"pnpm\", \"dev\"]\n\n[projects.a]\nroot = \"/a\"\n";
        let server = Server { command: vec!["sh".into(), "-c".into(), "a && b".into()], port: NonZeroU16::new(3100), cwd: Some("packages/mcp".into()) };
        let after = with_server(before, path, "z", "api", &server).unwrap();
        let after = with_server(&after, path, "a", "db", &Server { command: vec!["x".into()], port: None, cwd: None }).unwrap();
        let config = parsed(&after).unwrap();
        let order: Vec<_> = config.servers.iter().map(|(project, name)| format!("{project}/{name}")).collect();
        assert_eq!(order, ["z/web", "z/api", "a/db"]);
        assert_eq!(config.projects["z"].servers["api"], server);
        assert_eq!(config.projects["z"].folder(&server), Path::new("/z/packages/mcp"));
        assert!(with_server(&after, path, "z", "api", &server).unwrap_err().message.contains("already exists"));
        assert!(with_server(before, path, "x", "api", &server).is_err() && with_server(before, path, "z", "a b", &server).is_err());

        let web = Server { command: vec!["pnpm".into(), "dev".into()], port: NonZeroU16::new(5), cwd: None };
        let changed = with_changed_server(&before.replace("\"dev\"]", "\"dev\"] # 開発"), path, "z", "web", &web).unwrap();
        assert!(changed.contains("command = [\"pnpm\", \"dev\"] # 開発\nport = 5\n"), "{changed}");
        let changed = with_changed_server(&changed, path, "z", "web", &Server { command: vec!["x".into()], ..Server { port: None, ..web } }).unwrap();
        assert!(changed.contains("command = [\"x\"]") && !changed.contains("port"), "{changed}");

        let removed = without_server(&without_server(&after, path, "z", "api").unwrap(), path, "a", "db").unwrap();
        assert_eq!(removed, before);
        for wrong in ["command = []", "command = [\"a\"]\nport = 0", "command = [\"a\"]\nport = 70000", "port = 1"] {
            assert_eq!(parsed(&format!("[projects.a]\nroot = \"/a\"\n[projects.a.servers.b]\n{wrong}\n")).unwrap_err().code, 2, "{wrong}");
        }
    }

    #[test]
    fn adding_keeps_comments_and_order() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("app");
        std::fs::create_dir(&root).unwrap();
        let add = |text: &str, place: Option<&Place>, name: Option<&str>| added(text, Path::new("config.toml"), &root, place, name.map(str::to_string), Some(3));
        let before = "# 私の設定\n[sub]\nmodel = \"opus\" # 既定\n\n[projects.old]\nroot = \"/old\"\n";
        let (name, after) = add(before, None, None).unwrap();
        assert_eq!(name, "app");
        assert!(after.starts_with(before) && after.contains("[projects.app]\nroot = ") && after.ends_with("gtd_project = 3\n"), "{after}");
        assert_eq!(parsed(&after).unwrap().projects["app"].root, root);

        // 同じ名前、同じ場所、使えない名前、worktree は断る
        assert!(add(&after, None, None).is_err());
        assert!(add(&after, None, Some("other")).is_err());
        assert!(add("", None, Some("a/b")).is_err());
        let tree = Place { top: root.clone(), main: Some("/main".into()), common: "/main/.git".into(), linked: true };
        assert!(add("", Some(&tree), None).unwrap_err().message.ends_with("mflw project add /main"));
    }
}
