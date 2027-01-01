//! Project を足す・直す入力欄と、config.json への書き込み。

use std::fs;
use std::path::{Path, PathBuf};

use ratatui::buffer::Buffer;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde_json::{Value, json};

use super::canvas::{BOLD, DIM, PLAIN, REVERSE, put};
use super::list::{MASTER, OTHER};
use super::text::{graphemes, pad, tail, width};
use crate::config::{Config, Paths, Project, expand, normalize, short_path};
use crate::store::write_whole;

const PATH: usize = 0;
const NAME: usize = 1;
const DESCRIPTION: usize = 2;
const MODEL: usize = 3;
/// ここから後ろは、Project に含めるフォルダを1行に1つずつ。最後の行はいつも空
const DIRS: usize = 4;
/// (名前, 空のときに出す案内)
const FIELDS: [(&str, &str); DIRS] = [("", "Folder path"), ("Name", "Defaults to the folder name"), ("Description", "Optional"), ("Model", "Optional, used by n")];

#[derive(Debug, Clone)]
pub struct Form {
    field: usize,
    values: Vec<String>,
    /// 名前を打ったか。打つまではフォルダの名前を入れておく
    named: bool,
    /// 直している Project の名前。新しく足すときは None
    pub old: Option<String>,
    pub message: String,
}

pub enum Step {
    Going,
    Cancelled,
    Saved(Project),
}

fn plain(text: &str) -> Vec<String> {
    vec![text.to_string(), String::new(), String::new(), String::new(), String::new()]
}

impl Form {
    pub fn add(folder: Option<&str>) -> Form {
        let folder = folder.filter(|f| !f.is_empty() && normalize(f) != normalize("~")).map(|f| short_path(Path::new(f)));
        let mut form = Form { field: PATH, values: plain(&folder.unwrap_or_else(|| "~/".into())), named: false, old: None, message: String::new() };
        form.fill_name();
        form
    }

    pub fn edit(project: &Project) -> Form {
        let mut values = vec![short_path(&project.root), project.name.clone(), project.description.clone(), project.default_model.clone()];
        values.extend(project.subdirs.iter().cloned());
        values.push(String::new());
        Form { field: NAME, values, named: true, old: Some(project.name.clone()), message: String::new() }
    }

    /// 画面に並べる順。名前、メインフォルダ、サブフォルダ、説明、モデル。
    fn order(&self) -> Vec<usize> {
        [NAME, PATH].into_iter().chain(DIRS..self.values.len()).chain([DESCRIPTION, MODEL]).collect()
    }

    fn fill_name(&mut self) {
        if !self.named {
            let folder = typed(&self.values[PATH]).filter(|p| p.is_dir()).map(|p| normalize(&p.to_string_lossy()));
            self.values[NAME] = folder.as_deref().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        }
    }

    fn set(&mut self, text: String) {
        self.values[self.field] = text;
        self.named |= self.field == NAME;
        if self.values.last().is_some_and(|v| !v.trim().is_empty()) {
            self.values.push(String::new());
        }
        self.fill_name();
    }

    pub fn paste(&mut self, text: &str) {
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        self.set(self.values[self.field].clone() + &text);
    }

    pub fn key(&mut self, key: KeyEvent, paths: &Paths, config: &Config) -> Step {
        let (order, last) = (self.order(), self.values.len() - 1);
        let at = order.iter().position(|f| *f == self.field).unwrap_or(0);
        let text = self.values[self.field].clone();
        self.message.clear();
        match (key.code, key.modifiers.contains(KeyModifiers::CONTROL)) {
            (KeyCode::Esc, _) => return Step::Cancelled,
            (KeyCode::Enter, _) if self.field == last => match save(paths, config, self.old.as_deref(), &self.values) {
                Ok(project) => return Step::Saved(project),
                Err((field, message)) => (self.field, self.message) = (field.unwrap_or(self.field), message),
            },
            (KeyCode::Enter, _) => self.field = order.get(at + 1).copied().unwrap_or(last),
            (KeyCode::Down, _) => self.field = order[(at + 1).min(order.len() - 1)],
            (KeyCode::Up, _) => self.field = order[at.saturating_sub(1)],
            (KeyCode::Backspace, _) => {
                let kept: Vec<&str> = graphemes(&text).map(|(g, _)| g).collect();
                self.set(kept[..kept.len().saturating_sub(1)].concat());
            }
            (KeyCode::Char('u'), true) => self.set(String::new()),
            (KeyCode::Tab, _) => self.complete(&text),
            (KeyCode::Char(c), false) => self.set(text + &c.to_string()),
            _ => {}
        }
        Step::Going
    }

    fn complete(&mut self, text: &str) {
        let (done, names) = if self.field == PATH {
            complete_dir(text)
        } else if self.field >= DIRS {
            match typed(&self.values[PATH]).filter(|p| p.is_dir()) {
                Some(root) => complete_subdir(text, &normalize(&root.to_string_lossy())),
                None => {
                    self.message = "Set the Primary folder first".into();
                    return;
                }
            }
        } else {
            return;
        };
        self.set(done);
        self.message = match names.len() {
            0 => "No matching directory".into(),
            1 => String::new(),
            n => names[..n.min(8)].join("  ") + if n > 8 { "  …" } else { "" },
        };
    }

    pub fn draw(&self, buf: &mut Buffer) {
        let (height, room) = (buf.area.height as usize, buf.area.width as usize - 2);
        let title = if self.old.is_some() { "Edit project" } else { "Create project" };
        put(buf, 0, 1, &pad(title, room), REVERSE.patch(BOLD));
        let mut rows = vec![];
        let entry = |i: usize, label: &str, hint: &str| {
            let (value, active) = (&self.values[i], i == self.field);
            let shown = tail(value, room.saturating_sub(width(label) + 1).max(1));
            let (shown, style) = match (active, value.is_empty()) {
                (true, true) => (format!("_ {hint}"), REVERSE.patch(BOLD)),
                (true, false) => (shown + "_", REVERSE.patch(BOLD)),
                (false, true) => (hint.to_string(), DIM),
                (false, false) => (shown, PLAIN),
            };
            (Some(i), pad(&format!("{label}{shown}"), room), style)
        };
        let blank = || (None, String::new(), PLAIN);
        for i in self.order() {
            match i {
                PATH => {
                    rows.extend([blank(), (None, "Primary folder (one required)".into(), BOLD), entry(i, "  ", FIELDS[i].1), blank()]);
                    rows.push((None, "Additional folders (optional)".into(), BOLD));
                    rows.push((None, "One per row, absolute or from Primary".into(), DIM));
                }
                0..DIRS => rows.push(entry(i, &pad(FIELDS[i].0, 13), FIELDS[i].1)),
                _ if i < self.values.len() - 1 => rows.push(entry(i, &format!(" {:>2}  ", i - DIRS + 1), "Clear to remove")),
                _ => rows.extend([entry(i, "  + ", "Add folder"), blank()]),
            }
        }
        let start = if height >= 18 { 2 } else { 1 };
        let next = format!("Enter: {}  Esc: cancel", if self.field == self.values.len() - 1 { "save" } else { "next" });
        let mut hints = vec!["Enter on the blank folder row: save".to_string(), "Up/Down: move  Tab: complete  C-u: clear".into(), next];
        if height < 15 {
            hints.drain(..2);
        }
        let end = height - hints.len() - 1;
        let focus = rows.iter().position(|(i, ..)| *i == Some(self.field)).unwrap_or(0);
        let top = (focus + 1).saturating_sub(end - start);
        for (y, (_, text, style)) in rows.iter().skip(top).take(end - start).enumerate() {
            put(buf, start + y, 1, text, *style);
        }
        put(buf, end, 1, &self.message, BOLD);
        for (i, hint) in hints.iter().enumerate() {
            put(buf, end + 1 + i, 1, hint, if i == 0 { BOLD } else { PLAIN });
        }
    }
}

/// 打ち込まれたパス。/ と ~ で始まらないものは、ホームからの相対として扱う。
fn typed(text: &str) -> Option<PathBuf> {
    let text = text.trim();
    (!text.is_empty()).then(|| if text.starts_with(['/', '~']) { expand(text) } else { expand(&format!("~/{text}")) })
}

/// 打ち込み途中のパスを、フォルダの名前で補う。(補った文, 候補)。
fn complete_dir(text: &str) -> (String, Vec<String>) {
    if text.trim() == "~" {
        return ("~/".into(), vec![]);
    }
    let (head, prefix) = text.rsplit_once('/').unwrap_or(("~", text));
    let base = if head.is_empty() { Some(PathBuf::from("/")) } else { typed(&format!("{head}/")) };
    let entries = base.and_then(|b| fs::read_dir(b).ok());
    let mut names: Vec<String> = entries
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(prefix) && (prefix.starts_with('.') || !n.starts_with('.')))
        .collect();
    names.sort();
    let Some(first) = names.first() else { return (text.to_string(), names) };
    if names.len() == 1 {
        return (format!("{head}/{first}/"), names);
    }
    let same = |n: usize| names.iter().all(|name| name.chars().take(n).eq(first.chars().take(n)));
    let common: String = first.chars().take((0..=first.chars().count()).rev().find(|n| same(*n)).unwrap_or(0)).collect();
    (format!("{head}/{common}"), names)
}

fn complete_subdir(text: &str, root: &Path) -> (String, Vec<String>) {
    if text.trim_start().starts_with(['/', '~']) {
        return complete_dir(text.trim_start());
    }
    let base = format!("{}/", root.display());
    let (done, names) = complete_dir(&format!("{base}{}", text.trim_start()));
    match done.strip_prefix(&base) {
        Some(rest) if !names.is_empty() => (rest.to_string(), names),
        _ => (text.to_string(), vec![]),
    }
}

/// config.json に書く。書けなければ、(直す項目, 理由)。書いていないほかの項目は残す。
fn save(paths: &Paths, config: &Config, old: Option<&str>, values: &[String]) -> Result<Project, (Option<usize>, String)> {
    let Some(root) = typed(&values[PATH]).filter(|p| p.is_dir()) else {
        let given = values[PATH].trim();
        return Err((Some(PATH), format!("Not a directory: {}", if given.is_empty() { "(empty)" } else { given })));
    };
    let root = normalize(&root.to_string_lossy());
    if let Some(taken) = config.projects.iter().find(|p| p.root == root && Some(p.name.as_str()) != old) {
        return Err((Some(PATH), format!("Already registered as \"{}\"", taken.name)));
    }
    let mut subdirs: Vec<String> = vec![];
    for (i, row) in values.iter().enumerate().skip(DIRS) {
        for part in row.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            let outside = part.starts_with(['/', '~']);
            let sub = if outside { part.trim_end_matches('/') } else { part.trim_matches('/') };
            let sub = if sub.is_empty() { "/" } else { sub };
            if !root.join(expand(sub)).is_dir() {
                return Err((Some(i), format!("Not a directory: {sub}")));
            }
            if !subdirs.iter().any(|s| s == sub) {
                subdirs.push(sub.to_string());
            }
        }
    }
    let folder = || root.file_name().map_or_else(|| root.display().to_string(), |n| n.to_string_lossy().into_owned());
    let name = Some(values[NAME].trim().to_string()).filter(|n| !n.is_empty()).unwrap_or_else(folder);
    let refuse = |why: String| (Some(NAME), format!("Could not {}: {why}", if old.is_none() { "add" } else { "save" }));
    if [MASTER, OTHER].contains(&name.as_str()) {
        return Err(refuse(format!("\"{name}\" cannot be used as a project name")));
    }
    if config.projects.iter().any(|p| p.name == name && Some(p.name.as_str()) != old) {
        return Err(refuse(format!("a project named \"{name}\" already exists")));
    }

    let file = paths.config_file();
    let broken = || refuse(format!("{} cannot be read as JSON; fix it first", file.display()));
    let mut raw = match fs::read_to_string(&file) {
        Ok(text) => serde_json::from_str::<Value>(&text).map_err(|_| broken())?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({"version": 1, "projects": []}),
        Err(_) => return Err(broken()),
    };
    let entries = raw.as_object_mut().ok_or_else(broken)?.entry("projects").or_insert_with(|| json!([])).as_array_mut().ok_or_else(broken)?;
    let entry = match old {
        None => {
            entries.push(json!({}));
            entries.last_mut()
        }
        Some(old) => entries.iter_mut().find(|e| match e["name"].as_str().map(str::trim).filter(|n| !n.is_empty()) {
            Some(name) => name == old,
            None => normalize(e["root"].as_str().unwrap_or_default()).file_name().is_some_and(|n| n.to_string_lossy() == old),
        }),
    };
    let entry = entry.and_then(Value::as_object_mut).ok_or_else(|| refuse(format!("no project named \"{}\"", old.unwrap_or_default())))?;
    let (description, model) = (values[DESCRIPTION].trim(), values[MODEL].trim());
    entry.insert("name".into(), json!(name));
    entry.insert("root".into(), json!(short_path(&root)));
    for (key, value, empty) in [("description", json!(description), description.is_empty()), ("subdirs", json!(subdirs), subdirs.is_empty()), ("default_model", json!(model), model.is_empty())] {
        if empty {
            entry.shift_remove(key);
        } else {
            entry.insert(key.into(), value);
        }
    }
    let text = serde_json::to_string_pretty(&raw).unwrap_or_default() + "\n";
    let written = fs::create_dir_all(&paths.config).and_then(|()| write_whole(&file, text.as_bytes()));
    written.map_err(|e| (None, format!("Could not write config.json ({e})")))?;
    Config::load(paths).projects.into_iter().find(|p| p.root == root).ok_or_else(broken)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(form: &mut Form, code: KeyCode, paths: &Paths) -> Step {
        form.key(KeyEvent::new(code, KeyModifiers::NONE), paths, &Config::load(paths))
    }

    #[test]
    fn saving_keeps_what_the_form_does_not_show() {
        let temp = tempfile::tempdir().unwrap();
        let paths = Paths { state: temp.path().join("state"), config: temp.path().join("config") };
        let root = temp.path().canonicalize().unwrap().join("架空");
        fs::create_dir_all(root.join("client")).unwrap();
        fs::create_dir_all(&paths.config).unwrap();
        fs::write(paths.config_file(), json!({"models": {"m": 1}, "projects": [{"name": "main", "root": root, "skills": ["a"], "default_model": "m"}]}).to_string()).unwrap();

        let config = Config::load(&paths);
        let mut form = Form::edit(&config.projects[0]);
        form.paste("2");
        for _ in 0..2 {
            press(&mut form, KeyCode::Enter, &paths);
        }
        "cli".chars().for_each(|c| drop(press(&mut form, KeyCode::Char(c), &paths)));
        press(&mut form, KeyCode::Tab, &paths);
        press(&mut form, KeyCode::Down, &paths);
        assert!(matches!(press(&mut form, KeyCode::Enter, &paths), Step::Saved(p) if p.name == "main2" && p.subdirs == ["client"]));
        let raw: Value = serde_json::from_str(&fs::read_to_string(paths.config_file()).unwrap()).unwrap();
        assert_eq!(raw["models"]["m"], 1);
        assert_eq!((&raw["projects"][0]["skills"][0], &raw["projects"][0]["default_model"]), (&json!("a"), &json!("m")));

        // 同じフォルダは2つ登録できず、直す項目に戻る
        let mut form = Form::add(Some(&root.to_string_lossy()));
        assert_eq!(form.values[NAME], "架空");
        form.field = DIRS;
        assert!(matches!(press(&mut form, KeyCode::Enter, &paths), Step::Going));
        assert_eq!((form.field, form.message.as_str()), (PATH, "Already registered as \"main2\""));
    }
}
