//! 置き場と設定。meme-workflow の置き場・設定・環境変数は読まない。

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::store::write_whole;
use crate::types::{Error, Result};

#[derive(Debug, Clone)]
pub struct Paths {
    pub state: PathBuf,
    pub config: PathBuf,
}

const STATE_ENV: &str = "MEME_FLOW_STATE_DIR";
const CONFIG_ENV: &str = "MEME_FLOW_CONFIG_DIR";

impl Paths {
    /// 環境変数があれば、それを使う。
    pub fn from_env() -> Result<Self> {
        let place = |name: &str, default: &str| match env::var_os(name).filter(|v| !v.is_empty()) {
            Some(dir) => Ok(PathBuf::from(dir)),
            None => home().map(|h| h.join(default)).ok_or_else(|| Error::unavailable("HOME is not set")),
        };
        Ok(Paths { state: place(STATE_ENV, ".local/state/meme-flow")?, config: place(CONFIG_ENV, ".config/meme-flow")? })
    }
    /// ほかのプロセスに、同じ置き場を使わせる環境変数。
    pub fn env(&self) -> std::io::Result<[(&'static str, PathBuf); 2]> {
        Ok([(STATE_ENV, std::path::absolute(&self.state)?), (CONFIG_ENV, std::path::absolute(&self.config)?)])
    }
    pub fn db(&self) -> PathBuf {
        self.state.join("flow.db")
    }
    pub fn lock(&self) -> PathBuf {
        self.state.join("manager.lock")
    }
    pub fn log(&self) -> PathBuf {
        self.state.join("manager.log")
    }
    pub fn config_file(&self) -> PathBuf {
        self.config.join("config.json")
    }
}

fn home() -> Option<PathBuf> {
    env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from)
}

pub fn expand(path: &str) -> PathBuf {
    match (path.strip_prefix('~'), home()) {
        (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with('/') => home.join(rest.trim_start_matches('/')),
        _ => PathBuf::from(path),
    }
}

/// `~` を展開し、シンボリックリンクを解決した絶対パス。無いフォルダは、展開だけする。
pub fn normalize(path: &str) -> PathBuf {
    let path = expand(path);
    path.canonicalize().unwrap_or_else(|_| std::path::absolute(&path).unwrap_or(path))
}

pub fn short_path(path: &Path) -> String {
    let home = home().map(|h| h.canonicalize().unwrap_or(h));
    match home.as_deref().and_then(|h| path.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Project {
    pub name: String,
    pub root: PathBuf,
    pub subdirs: Vec<String>,
    pub default_model: String,
    pub description: String,
    /// 毎回の入力に入れる指示のファイル(SKILL.md など)
    pub skills: Vec<String>,
}

impl Project {
    /// 会話を始める場所の候補。メインと、その中のサブフォルダ。
    pub fn folders(&self) -> Vec<(String, PathBuf)> {
        let inside = self.subdirs.iter().map(|s| (s.clone(), self.resolve(s)));
        std::iter::once((". (root)".to_string(), self.root.clone()))
            .chain(inside.filter(|(_, p)| p.starts_with(&self.root) && *p != self.root && p.is_dir()))
            .collect()
    }
    /// 読み書きしてよいフォルダ。メインと、その外に登録したもの。
    pub fn scope(&self) -> Vec<PathBuf> {
        let outside = self.subdirs.iter().map(|s| self.resolve(s)).filter(|p| !p.starts_with(&self.root));
        std::iter::once(self.root.clone()).chain(outside).collect()
    }
    fn resolve(&self, sub: &str) -> PathBuf {
        normalize(&self.root.join(expand(sub)).to_string_lossy())
    }
}

/// モデルの接続先。認証情報そのものは書かず、どこから取るかだけを書く。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelConfig {
    pub kind: String,
    pub model: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default = "max_tokens")]
    pub max_tokens: u32,
    pub auth: Auth,
}

fn max_tokens() -> u32 {
    16000
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Auth {
    /// この名前の環境変数
    Env(String),
    /// このコマンドの標準出力
    Command(Vec<String>),
}

#[derive(Debug, Clone, Default)]
pub struct Config {
    pub projects: Vec<Project>,
    pub models: BTreeMap<String, ModelConfig>,
    pub default_model: String,
    pub warnings: Vec<String>,
}

impl Config {
    /// 壊れていても止めず、読めたものと警告を返す。
    pub fn load(paths: &Paths) -> Config {
        let mut config = Config::default();
        let text = match fs::read_to_string(paths.config_file()) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return config,
            Err(e) => {
                config.warnings.push(format!("config.json: cannot read ({e})"));
                return config;
            }
        };
        let Ok(raw) = serde_json::from_str::<Value>(&text) else {
            config.warnings.push("config.json: invalid JSON, ignored".into());
            return config;
        };
        config.default_model = text_of(&raw, "default_model");
        for (name, value) in raw["models"].as_object().into_iter().flatten() {
            match serde_json::from_value(value.clone()) {
                Ok(model) => drop(config.models.insert(name.clone(), model)),
                Err(e) => config.warnings.push(format!("config.json: model \"{name}\" skipped ({e})")),
            }
        }
        for (i, entry) in raw["projects"].as_array().into_iter().flatten().enumerate() {
            let root = text_of(entry, "root");
            if root.is_empty() {
                config.warnings.push(format!("config.json: entry {} has no root, skipped", i + 1));
                continue;
            }
            let root = normalize(&root);
            let name = Some(text_of(entry, "name")).filter(|n| !n.is_empty()).unwrap_or_else(|| folder_name(&root));
            if config.projects.iter().any(|p| p.name == name || p.root == root) {
                config.warnings.push(format!("config.json: duplicate project \"{name}\", skipped"));
                continue;
            }
            if !root.is_dir() {
                config.warnings.push(format!("config.json: root of \"{name}\" not found: {}", short_path(&root)));
            }
            config.projects.push(Project {
                name,
                root,
                subdirs: list_of(entry, "subdirs"),
                default_model: text_of(entry, "default_model"),
                description: text_of(entry, "description"),
                skills: list_of(entry, "skills"),
            });
        }
        config
    }

    pub fn project(&self, name: &str) -> Result<&Project> {
        self.projects.iter().find(|p| p.name == name).ok_or_else(|| Error::not_found("Unknown project. Choose one with project list"))
    }

    /// cwd が入る Project。一致したフォルダが一番長いもの。
    pub fn project_at(&self, cwd: &Path) -> Option<&Project> {
        let length = |p: &Project| p.scope().iter().filter(|d| cwd.starts_with(d)).map(|d| d.components().count()).max();
        self.projects.iter().rev().filter_map(|p| length(p).map(|n| (n, p))).max_by_key(|(n, _)| *n).map(|(_, p)| p)
    }

    /// 使うモデルの名前。指定、Project の既定、全体の既定の順。
    pub fn choose_model(&self, project: &Project, asked: Option<&str>) -> Result<String> {
        let name = asked.filter(|m| !m.is_empty()).unwrap_or(if project.default_model.is_empty() { &self.default_model } else { &project.default_model });
        if self.models.contains_key(name) {
            return Ok(name.to_string());
        }
        Err(Error::unavailable(match name {
            "" => "No model is configured. Set default_model and models in config.json".to_string(),
            name => format!("Model \"{name}\" is not in models of config.json"),
        }))
    }
}

fn text_of(value: &Value, key: &str) -> String {
    value[key].as_str().unwrap_or("").trim().to_string()
}

fn list_of(value: &Value, key: &str) -> Vec<String> {
    value[key].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect()
}

fn folder_name(root: &Path) -> String {
    root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| root.display().to_string())
}

/// config.json に Project を足す。ほかの項目は変えない。
pub fn add_project(paths: &Paths, path: &str, name: Option<&str>) -> Result<Project> {
    let root = normalize(path);
    if !root.is_dir() {
        return Err(Error::unavailable(format!("not a directory: {path}")));
    }
    fs::create_dir_all(&paths.config)?;
    // 同時に足しても、片方が消えないようにする。閉じれば外れる
    let lock = fs::File::open(&paths.config)?;
    lock.lock()?;
    // リンクなら、リンクを残して元のファイルを書き換える
    let file = paths.config_file();
    let file = file.canonicalize().unwrap_or(file);
    let broken = || Error::unavailable(format!("{} cannot be read as JSON; fix it first", file.display()));
    let mut raw = match fs::read_to_string(&file) {
        Ok(text) => serde_json::from_str::<Value>(&text).map_err(|_| broken())?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({"version": 1, "projects": []}),
        Err(_) => return Err(broken()),
    };
    let name = name.map(str::trim).filter(|n| !n.is_empty()).map(String::from).unwrap_or_else(|| folder_name(&root));
    let entries = raw.as_object_mut().ok_or_else(broken)?.entry("projects").or_insert_with(|| json!([]));
    let entries = entries.as_array_mut().ok_or_else(broken)?;
    for entry in entries.iter() {
        if text_of(entry, "name") == name {
            return Err(Error::unavailable(format!("a project named \"{name}\" already exists")));
        }
        if normalize(&text_of(entry, "root")) == root {
            return Err(Error::unavailable(format!("{} is already registered as \"{}\"", short_path(&root), text_of(entry, "name"))));
        }
    }
    entries.push(json!({"name": name, "root": short_path(&root)}));
    write_whole(&file, (serde_json::to_string_pretty(&raw)? + "\n").as_bytes())?;
    Ok(Project { name, root, subdirs: vec![], default_model: String::new(), description: String::new(), skills: vec![] })
}
