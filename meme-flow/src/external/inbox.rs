//! Claude Code の会話が、ほかの会話からのメッセージを受け取る socket。
//! 場所と、送る JSON の形は、製品の文書に無い。版が変われば変わりうるので、製品の記録の読み方も含めて、ここだけに置く。

use std::fs;
use std::io::{Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};

use super::process::Processes;
use super::product::Homes;

/// 発言を待っている状態。shell は、裏の Bash だけが残っているとき。承認や質問の画面は、別の名前になる。
const WAITING: [&str; 2] = ["idle", "shell"];

pub struct Inbox {
    /// 発言を待っていると確かめられた
    pub waiting: bool,
    /// 自分の利用者の socket
    pub path: Option<PathBuf>,
}

/// この会話の受け口。発言を待っていると確かめられなければ None。
pub fn waiting(homes: &Homes, processes: &Processes, root: u32, conversation: &str) -> Option<PathBuf> {
    find(homes, processes, root, conversation).filter(|i| i.waiting)?.path
}

/// root のプロセスの中で動いている、この会話。1つに決まらなければ None。
pub fn find(homes: &Homes, processes: &Processes, root: u32, conversation: &str) -> Option<Inbox> {
    let files = fs::read_dir(homes.claude.join("sessions")).ok()?;
    let sessions = files.flatten().filter_map(|f| serde_json::from_str::<Value>(&fs::read_to_string(f.path()).ok()?).ok());
    let mut mine = sessions.filter(|s| {
        let pid = s["pid"].as_u64().and_then(|p| u32::try_from(p).ok());
        s["sessionId"] == conversation && s["kind"].as_str().is_none_or(|k| k == "interactive") && pid.is_some_and(|p| processes.get(p).is_some() && processes.inside(p, root))
    });
    let (found, more) = (mine.next()?, mine.next());
    if more.is_some() {
        return None;
    }
    // SAFETY: 自分の利用者の番号を読むだけ
    let me = unsafe { libc::getuid() };
    let ours = |path: &PathBuf| path.is_absolute() && fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket() && m.uid() == me);
    Some(Inbox {
        waiting: found["status"].as_str().is_some_and(|s| WAITING.contains(&s)),
        path: found["messagingSocketPath"].as_str().map(PathBuf::from).filter(ours),
    })
}

/// つなぐ。会話が閉じていれば None。
pub fn connect(path: &Path) -> Option<UnixStream> {
    let peer = UnixStream::connect(path).ok()?;
    let limit = Some(Duration::from_secs(5));
    peer.set_read_timeout(limit).and_then(|()| peer.set_write_timeout(limit)).ok()?;
    Some(peer)
}

/// 送る。届いたかどうかは、ここでは分からない。
pub fn send(mut peer: UnixStream, text: &str) {
    let _ = peer.write_all(&line(text)).and_then(|()| peer.shutdown(Shutdown::Write)).and_then(|()| peer.read(&mut [0]));
}

/// 別の会話からのメッセージの形。画面には、送り手の名前と本文だけが出る。
fn line(text: &str) -> Vec<u8> {
    let content = format!("<cross-session-message from-name=\"meme-flow\">\n{text}\n</cross-session-message>");
    let mut line = json!({"type": "user", "message": {"role": "user", "content": content}}).to_string().into_bytes();
    line.push(b'\n');
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::net::UnixListener;

    /// 受け口は、この試験が作ったもの。製品の会話にはつながない。
    #[test]
    fn finds_the_inbox_and_writes_one_line() {
        let temp = tempfile::tempdir().unwrap();
        let homes = Homes { claude: temp.path().into(), codex: temp.path().into() };
        let (processes, me) = (Processes::read().unwrap(), std::process::id());
        let path = temp.path().join("s");
        let listener = UnixListener::bind(&path).unwrap();
        fs::create_dir(temp.path().join("sessions")).unwrap();
        let record = |conversation: &str, status: &str, kind: &str, socket: &Path| {
            let value = json!({"pid": me, "sessionId": conversation, "status": status, "kind": kind, "messagingSocketPath": socket});
            fs::write(temp.path().join("sessions/1.json"), value.to_string()).unwrap();
            waiting(&homes, &processes, me, "c")
        };
        for status in ["idle", "shell"] {
            assert_eq!(record("c", status, "interactive", &path), Some(path.clone()));
        }
        // 動作中・承認待ち・知らない状態・別の会話・画面の無い会話・socket でないもの
        for status in ["busy", "waiting", "new"] {
            assert_eq!(record("c", status, "interactive", &path), None);
        }
        assert_eq!((record("d", "idle", "interactive", &path), record("c", "idle", "bg", &path)), (None, None));
        assert_eq!(record("c", "idle", "interactive", &temp.path().join("sessions/1.json")), None);

        let sender = std::thread::spawn(move || send(connect(&path).unwrap(), "知らせ"));
        let mut got = String::new();
        listener.accept().unwrap().0.read_to_string(&mut got).unwrap();
        sender.join().unwrap();
        let value: Value = serde_json::from_str(got.strip_suffix('\n').unwrap()).unwrap();
        assert_eq!((&value["type"], &value["message"]["role"]), (&json!("user"), &json!("user")));
        assert_eq!(value["message"]["content"], "<cross-session-message from-name=\"meme-flow\">\n知らせ\n</cross-session-message>");
    }
}
