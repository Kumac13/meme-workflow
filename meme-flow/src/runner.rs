//! run コマンド。出力をファイルに保存し、長ければ要点と場所だけを返す。

use std::collections::{BTreeMap, VecDeque};
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, ExitStatus, Stdio};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::json;

use crate::error::{At, Result, failed, misuse};
use crate::process::Ending;
use crate::state::{self, State};
use crate::{clock, config, git, process, signals, slot};

/// これより長い出力は退避する(文字数)
const WHOLE: usize = 2000;
const ERROR_LINES: usize = 8;
const ERROR_WIDTH: usize = 160;
const TAIL_WIDTH: usize = 300;
/// 1行のうち、メモリに載せて調べる長さ(バイト)
const LINE_BYTES: usize = 64 * 1024;
const ERRORS: &str = "(?i)error|fatal|fail(ed|ure|s)|exception|traceback|panic|undefined reference|no such file|not found|permission denied|cannot|unable to|assert|timed out";
/// 止める合図を送ってから、強制終了するまで
const GRACE: Duration = Duration::from_secs(5);
const TICK: Duration = Duration::from_millis(50);

pub fn run(name: Option<&str>, project: Option<&str>, args: &[String], json: bool) -> Result<i32> {
    let plan = match name {
        Some(name) => {
            let here = std::env::current_dir().map_err(|e| failed(format!("Cannot read the current folder: {e}")))?;
            let config = config::load()?;
            let (project_name, project) = config.choose(project, &here, git::place(&here).as_ref())?;
            registered(name, project_name, &project.run, args)?
        }
        None => given(args)?,
    };
    let outputs = State::locate()?.outputs(state::env("MEME_FLOW_SESSION").as_deref())?;
    let path = outputs.join(format!("{}.txt", state::stamp()));
    let file = state::create_private(&path).at(&path)?;

    let mut command = process::command(&plan.program);
    // 追記で開いた同じファイルを両方に渡すので、書いた順に並ぶ
    command.args(&plan.args).stdin(Stdio::null()).stdout(file.try_clone().at(&path)?).stderr(file);
    process::detach(&mut command);
    signals::watch();
    let started = Instant::now();
    let child = command.spawn().map_err(|e| {
        let _ = fs::remove_file(&path);
        failed(format!("Cannot run {}: {e}", plan.label))
    })?;
    drop(command);
    let code = process::exit_code(wait(child)?);
    let digest = digest(&path, code).at(&path)?;
    if let Digest::Whole { .. } = digest {
        fs::remove_file(&path).at(&path)?;
    }
    print!("{}", render(&digest, &plan.label, code, started.elapsed(), &path, json));
    slot::warn_about_main();
    Ok(code)
}

/// 動かすもの。label は、結果の1行目に出す名前。
#[derive(Debug, PartialEq)]
struct Plan {
    label: String,
    program: String,
    args: Vec<String>,
}

/// 書かれたコマンドを、そのまま動かす。
fn given(args: &[String]) -> Result<Plan> {
    let (program, rest) = args.split_first().ok_or_else(|| misuse("Nothing to run. Use: mflw run NAME, or mflw run -- COMMAND"))?;
    Ok(Plan { label: clip(&args.join(" ").replace('\n', " "), 80), program: program.clone(), args: rest.to_vec() })
}

/// 登録したコマンドを、追加の引数を付けて、シェルで動かす。
fn registered(name: &str, project: &str, known: &BTreeMap<String, String>, args: &[String]) -> Result<Plan> {
    let script = known.get(name).ok_or_else(|| {
        let names: Vec<_> = known.keys().map(String::as_str).collect();
        let names = if names.is_empty() { "none".to_string() } else { names.join(", ") };
        misuse(format!("No command named {name} in project {project}. Available: {names}. To run a command as is: mflw run -- COMMAND"))
    })?;
    let quoted = args.iter().map(|arg| format!(" '{}'", arg.replace('\'', r"'\''")));
    let script = script.trim_end().to_string() + &quoted.collect::<String>();
    Ok(Plan { label: name.into(), program: "sh".into(), args: vec!["-c".into(), script] })
}

/// 終わるのを待つ。止める合図を受けたら、子のプロセスグループごと止める。
fn wait(mut child: Child) -> Result<ExitStatus> {
    let group = child.id() as i32;
    let (send, done) = channel();
    std::thread::spawn(move || send.send(child.wait()));
    let result = loop {
        if let Ok(result) = done.recv_timeout(TICK) {
            break result;
        }
        if let Some(signal) = signals::received() {
            process::signal_group(group, signal);
            end_group(group);
            break done.recv().unwrap_or_else(|e| Err(std::io::Error::other(e)));
        }
    };
    result.map_err(|e| failed(format!("Cannot wait for the command: {e}")))
}

fn end_group(group: i32) {
    let since = Instant::now();
    loop {
        match process::ending(process::signal_group(group, 0), since.elapsed(), GRACE) {
            Ending::Wait => process::pause(TICK),
            Ending::Kill => {
                process::signal_group(group, libc::SIGKILL);
                return;
            }
            Ending::Done => return,
        }
    }
}

#[derive(Debug, Default)]
struct Scan {
    lines: usize,
    bytes: u64,
    errors: Vec<(usize, String)>,
    error_count: usize,
    tail: VecDeque<String>,
}

/// 全体をメモリに載せずに読む。
fn scan(path: &Path, tail: usize, errors: Option<&Regex>) -> std::io::Result<Scan> {
    let mut reader = BufReader::new(File::open(path)?);
    let mut scan = Scan::default();
    let mut line = Vec::new();
    while next_line(&mut reader, &mut line, &mut scan.bytes)? {
        scan.lines += 1;
        let text = String::from_utf8_lossy(&line);
        let text = text.trim_end_matches('\r');
        if let Some(found) = errors.and_then(|e| e.find(text)) {
            scan.error_count += 1;
            if scan.errors.len() < ERROR_LINES {
                scan.errors.push((scan.lines, around(text, found.start(), found.end())));
            }
        }
        if scan.tail.len() == tail {
            scan.tail.pop_front();
        }
        scan.tail.push_back(clip(text, TAIL_WIDTH));
    }
    Ok(scan)
}

/// 1行を読む。LINE_BYTES を超えた分は数えるだけで捨てる。終わりなら false。
fn next_line(reader: &mut impl BufRead, line: &mut Vec<u8>, bytes: &mut u64) -> std::io::Result<bool> {
    line.clear();
    let mut any = false;
    loop {
        let buffer = reader.fill_buf()?;
        if buffer.is_empty() {
            return Ok(any);
        }
        any = true;
        let end = buffer.iter().position(|b| *b == b'\n');
        let part = &buffer[..end.unwrap_or(buffer.len())];
        line.extend_from_slice(&part[..part.len().min(LINE_BYTES - line.len())]);
        let used = end.map_or(buffer.len(), |at| at + 1);
        *bytes += used as u64;
        reader.consume(used);
        if end.is_some() {
            return Ok(true);
        }
    }
}

fn clip(text: &str, width: usize) -> String {
    match text.char_indices().nth(width) {
        None => text.to_string(),
        // 省いた印を含めて width 文字
        Some(_) => text.chars().take(width - 3).chain("...".chars()).collect(),
    }
}

/// 当たった所が見えるように切る。普通は行の先頭から。
fn around(text: &str, start: usize, end: usize) -> String {
    if text[..end].chars().count() <= ERROR_WIDTH - 3 {
        return clip(text, ERROR_WIDTH);
    }
    let from = text[..start].char_indices().rev().nth(39).map_or(0, |(at, _)| at);
    format!("...{}", clip(&text[from..], ERROR_WIDTH - 3))
}

/// 会話に返すもの。
#[derive(Debug)]
enum Digest {
    Whole { text: String, bytes: u64 },
    Key(Scan),
}

fn digest(path: &Path, code: i32) -> std::io::Result<Digest> {
    let bytes = fs::metadata(path)?.len();
    // 1文字は4バイトまで。それより長ければ、数えるまでもなく超えている
    if bytes <= 4 * WHOLE as u64 {
        let text = String::from_utf8_lossy(&fs::read(path)?).into_owned();
        if text.chars().count() <= WHOLE {
            return Ok(Digest::Whole { text, bytes });
        }
    }
    let errors = (code != 0).then(|| Regex::new(ERRORS).expect("valid pattern"));
    Ok(Digest::Key(scan(path, if code == 0 { 5 } else { 15 }, errors.as_ref())?))
}

fn render(digest: &Digest, label: &str, code: i32, took: Duration, path: &Path, json: bool) -> String {
    let seconds = took.as_secs();
    let span = clock::span(took);
    match digest {
        Digest::Whole { text, bytes } if json => {
            let lines = text.lines().count();
            format!("{}\n", json!({"name": label, "exit_code": code, "seconds": seconds, "lines": lines, "bytes": bytes, "output": text}))
        }
        Digest::Whole { text, .. } if text.is_empty() => format!("exit {code} | {span} | no output | {label}\n"),
        Digest::Whole { text, .. } if text.ends_with('\n') => text.clone(),
        Digest::Whole { text, .. } => format!("{text}\n"),
        Digest::Key(scan) if json => {
            let errors: Vec<_> = scan.errors.iter().map(|(line, text)| json!({"line": line, "text": text})).collect();
            let value = json!({"name": label, "exit_code": code, "seconds": seconds, "lines": scan.lines, "bytes": scan.bytes,
                "error_count": scan.error_count, "errors": errors, "tail": scan.tail, "full_output": path});
            format!("{value}\n")
        }
        Digest::Key(scan) => {
            let mut lines = vec![format!("exit {code} | {span} | {} lines, {} bytes | {label}", scan.lines, scan.bytes)];
            if !scan.errors.is_empty() {
                lines.push(format!("--- error lines ({} of {})", scan.errors.len(), scan.error_count));
            }
            lines.extend(scan.errors.iter().map(|(line, text)| format!("{line}: {text}")));
            lines.push(format!("--- last {} lines", scan.tail.len()));
            lines.extend(scan.tail.iter().cloned());
            lines.push(format!("full output: {}", path.display()));
            lines.push("Use grep or read a range when you need a detail. Do not guess.\n".into());
            lines.join("\n")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 出力をファイルに置き、会話に返す文章を作る。
    fn shown(output: &[u8], code: i32) -> String {
        let file = tempfile::NamedTempFile::new().unwrap();
        fs::write(file.path(), output).unwrap();
        render(&digest(file.path(), code).unwrap(), "test", code, Duration::from_secs(48), Path::new("/o.txt"), false)
    }

    #[test]
    fn output_up_to_2000_characters_is_shown_whole() {
        assert_eq!(shown(b"out\nerr", 3), "out\nerr\n");
        assert_eq!(shown(b"a\xffb\n", 0), "a\u{fffd}b\n");
        assert_eq!(shown(b"", 0), "exit 0 | 48s | no output | test\n");
        // バイト数ではなく、文字数で決める
        assert_eq!(shown("あ".repeat(2000).as_bytes(), 0).trim_end().chars().count(), 2000);
        assert!(shown("あ".repeat(2001).as_bytes(), 0).starts_with("exit 0 | 48s | 1 lines, 6003 bytes | test\n"));
    }

    #[test]
    fn a_long_failure_shows_error_lines_and_the_tail() {
        let line = |n: usize| if n.is_multiple_of(100) { format!("ERROR at {n}\n") } else { format!("line {n}\n") };
        let output: String = (1..=1000).map(line).collect();
        let failed = shown(output.as_bytes(), 1);
        assert!(failed.contains("--- error lines (8 of 10)\n100: ERROR at 100\n200: ERROR at 200\n"), "{failed}");
        assert!(failed.contains("--- last 15 lines\nline 986\n"));
        assert!(failed.contains("full output: /o.txt\n"));
        let passed = shown(output.as_bytes(), 0);
        assert!(!passed.contains("error lines") && passed.contains("--- last 5 lines\nline 996\n"));
    }

    #[test]
    fn one_huge_line_stays_small_and_shows_the_error() {
        let output = format!("{}error: here{}", "あ".repeat(5000), "x".repeat(5_000_000));
        let text = shown(output.as_bytes(), 1);
        assert!(text.contains("error: here") && text.contains(&format!("1 lines, {} bytes", output.len())));
        assert!(text.chars().count() < 800);
        assert!(text.lines().all(|line| line.chars().count() <= TAIL_WIDTH));
    }

    #[test]
    fn extra_arguments_are_quoted() {
        let known = BTreeMap::from([("test".to_string(), "pnpm test\n".to_string())]);
        let plan = registered("test", "app", &known, &["a b".into(), "it's".into(), "$HOME".into()]).unwrap();
        assert_eq!(plan.args[1], r"pnpm test 'a b' 'it'\''s' '$HOME'");
        let unknown = registered("nope", "app", &known, &[]).unwrap_err();
        assert!(unknown.code == 2 && unknown.message.contains("Available: test"));
        assert_eq!(given(&[]).unwrap_err().code, 2);
    }
}
