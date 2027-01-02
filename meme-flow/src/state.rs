//! 記録の置き場。フォルダは 0700、ファイルは 0600。

use std::collections::HashMap;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::error::{At, Result, failed, misuse};
use crate::{clock, config};

pub struct State {
    pub root: PathBuf,
}

impl State {
    pub fn locate() -> Result<State> {
        let root = match std::env::var_os("MEME_FLOW_STATE").filter(|v| !v.is_empty()) {
            Some(dir) => std::path::absolute(&dir).at(Path::new(&dir))?,
            None => config::home()?.join(".local/state/meme-flow"),
        };
        Ok(State { root })
    }

    /// 置き場の中のフォルダを、無ければ作って返す。
    pub fn dir(&self, inside: impl AsRef<Path>) -> Result<PathBuf> {
        if let Some(parent) = self.root.parent() {
            fs::create_dir_all(parent).at(parent)?;
        }
        let dir = self.root.join(inside);
        DirBuilder::new().recursive(true).mode(0o700).create(&dir).at(&dir)?;
        Ok(dir)
    }

    /// 置き場の中のファイルで排他する。返したものを捨てると外れる。
    pub fn lock(&self, name: &str) -> Result<File> {
        let path = self.dir("")?.join(name);
        let file = OpenOptions::new().create(true).append(true).mode(0o600).open(&path).at(&path)?;
        file.lock().at(&path)?;
        Ok(file)
    }

    /// 退避した出力の置き場。セッションの中なら、そのセッションの下。
    pub fn outputs(&self, session: Option<&str>) -> Result<PathBuf> {
        match session {
            Some(id) if is_plain_name(id) => self.dir(Path::new("sessions").join(id).join("outputs")),
            Some(id) => Err(misuse(format!("MEME_FLOW_SESSION is not a session ID: {id:?}"))),
            None => self.dir("outputs"),
        }
    }
}

/// 読んだファイルの中身。変わったときだけ読み直す。
pub struct Fresh<T>(HashMap<PathBuf, (Stamp, Option<T>)>);

/// 置き換えて書いたファイルは、時刻が同じでも番号が変わる。
type Stamp = (SystemTime, u64, u64);

impl<T> Default for Fresh<T> {
    fn default() -> Self {
        Fresh(HashMap::new())
    }
}

impl<T> Fresh<T> {
    /// 読めなければ None。読めなかったことも、次に変わるまで覚えておく。
    pub fn get(&mut self, path: &Path, read: impl FnOnce(&[u8]) -> Option<T>) -> Option<&T> {
        let Some(stamp) = fs::metadata(path).ok().and_then(|m| Some((m.modified().ok()?, m.ino(), m.len()))) else {
            self.0.remove(path);
            return None;
        };
        if self.0.get(path).is_none_or(|(known, _)| *known != stamp) {
            self.0.insert(path.into(), (stamp, fs::read(path).ok().and_then(|bytes| read(&bytes))));
        }
        self.0.get(path)?.1.as_ref()
    }
}

/// 環境変数。空なら、無いものとして扱う。
pub fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// どんな名前でも、ほかと重ならないファイル名にする。
pub fn file_name(name: &str) -> String {
    let safe = |b: u8| if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' { (b as char).to_string() } else { format!("%{b:02X}") };
    name.bytes().map(safe).collect()
}

/// フォルダの外を指さない、1つの名前か。
pub fn is_plain_name(name: &str) -> bool {
    !name.is_empty() && !name.starts_with('.') && name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

/// 開始時刻と乱数4文字。`20270102-153012-4f2a`
pub fn stamp() -> String {
    format!("{}-{}", clock::compact(clock::now()), &uuid::Uuid::new_v4().simple().to_string()[..4])
}

/// 自分だけが読めるファイルを新しく作る。同じ名前があれば失敗する。
pub fn create_private(path: &Path) -> std::io::Result<File> {
    OpenOptions::new().append(true).read(true).create_new(true).mode(0o600).open(path)
}

/// 同じフォルダの一時ファイルに書いてから置き換える。既にあるファイルの権限は保つ。
pub fn replace(path: &Path, bytes: &[u8]) -> Result<()> {
    // リンクなら、リンクではなく、指している先を置き換える
    let target = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let name = target.file_name().ok_or_else(|| failed(format!("Not a file: {}", path.display())))?;
    let temporary = target.with_file_name(format!(".{}.{}", name.to_string_lossy(), uuid::Uuid::new_v4().simple()));
    let written = (|| {
        let mut file = create_private(&temporary)?;
        file.write_all(bytes)?;
        if let Ok(old) = fs::metadata(&target) {
            file.set_permissions(fs::Permissions::from_mode(old.permissions().mode() & 0o777))?;
        }
        file.sync_all()?;
        fs::rename(&temporary, &target)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written.at(&target)
}

/// フォルダの中の、ファイルの数と大きさの合計。
pub fn usage(dir: &Path) -> (u64, u64) {
    let (mut files, mut bytes) = (0, 0);
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        match entry.metadata() {
            Ok(meta) if meta.is_dir() => {
                let (f, b) = usage(&entry.path());
                files += f;
                bytes += b;
            }
            Ok(meta) => {
                files += 1;
                bytes += meta.len();
            }
            Err(_) => {}
        }
    }
    (files, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn records_are_private_and_stay_inside_the_state_folder() {
        let dir = tempfile::tempdir().unwrap();
        let state = State { root: dir.path().join("new/state") };
        assert_eq!(state.outputs(None).unwrap(), state.root.join("outputs"));
        let inside = state.outputs(Some("s-1")).unwrap();
        assert_eq!(inside, state.root.join("sessions/s-1/outputs"));
        assert_eq!((mode(&state.root), mode(&inside)), (0o700, 0o700));
        assert_eq!(state.outputs(Some("../x")).unwrap_err().code, 2);
    }

    #[test]
    fn a_file_is_read_again_only_after_it_changed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a");
        let mut seen = Fresh::default();
        let mut reads = 0;
        let mut get = |bytes: Option<&[u8]>| {
            bytes.iter().for_each(|bytes| replace(&path, bytes).unwrap());
            let text = seen.get(&path, |bytes| (reads += 1, String::from_utf8(bytes.to_vec()).ok()).1).cloned();
            (text, reads)
        };
        assert_eq!(get(None), (None, 0));
        assert_eq!([get(Some(b"a")), get(None)], [(Some("a".into()), 1), (Some("a".into()), 1)]);
        assert_eq!([get(Some(b"b")), get(Some(b"\xff")), get(None)], [(Some("b".into()), 2), (None, 3), (None, 3)]);
    }

    #[test]
    fn replacing_keeps_the_mode_and_the_link() {
        let dir = tempfile::tempdir().unwrap();
        let (real, link) = (dir.path().join("real"), dir.path().join("link"));
        replace(&real, b"a").unwrap();
        assert_eq!(mode(&real), 0o600);
        fs::set_permissions(&real, fs::Permissions::from_mode(0o644)).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        replace(&link, b"b").unwrap();
        assert!(link.is_symlink());
        assert_eq!((fs::read(&real).unwrap(), mode(&real)), (b"b".to_vec(), 0o644));
        assert_eq!(usage(dir.path()).0, 2);
    }
}
