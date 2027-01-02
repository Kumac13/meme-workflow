//! 記録の置き場。フォルダは 0700、ファイルは 0600。

use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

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
    pub fn outputs(&self) -> Result<PathBuf> {
        match std::env::var("MEME_FLOW_SESSION").ok().filter(|id| !id.is_empty()) {
            Some(id) if is_plain_name(&id) => self.dir(Path::new("sessions").join(id).join("outputs")),
            Some(id) => Err(misuse(format!("MEME_FLOW_SESSION is not a session ID: {id:?}"))),
            None => self.dir("outputs"),
        }
    }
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
