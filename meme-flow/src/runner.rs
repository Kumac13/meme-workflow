//! run コマンド。出力をファイルに保存し、長ければ要点と場所だけを返す。

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::json;

use crate::error::{At, Result, failed, misuse};
use crate::state::{self, State};
use crate::{clock, config, signals};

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

pub fn run(name: Option<&str>, project: Option<&str>, args: &[String], json: bool) -> Result<i32> {
    let (label, mut command) = prepare(name, project, args)?;
    let outputs = State::locate()?.outputs()?;
    let path = outputs.join(format!("{}.txt", state::stamp()));
    let file = state::create_private(&path).at(&path)?;

    // 追記で開いた同じファイルを両方に渡すので、書いた順に並ぶ
    command.stdin(Stdio::null()).stdout(file.try_clone().at(&path)?).stderr(file);
    // SAFETY: setsid は、fork の後に呼んでよい。端末から離れるので、/dev/tty での質問もできなくなる
    unsafe {
        command.pre_exec(|| if libc::setsid() < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) });
    }
    signals::watch();
    let started = Instant::now();
    let child = command.spawn().map_err(|e| {
        let _ = fs::remove_file(&path);
        failed(format!("Cannot run {label}: {e}"))
    })?;
    drop(command);
    let status = wait(child)?;
    let code = status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(0));
    report(&label, code, started.elapsed(), &path, json)?;
    Ok(code)
}

fn prepare(name: Option<&str>, project: Option<&str>, args: &[String]) -> Result<(String, Command)> {
    let Some(name) = name else {
        let Some((program, rest)) = args.split_first() else {
            return Err(misuse("Nothing to run. Use: mflw run NAME, or mflw run -- COMMAND"));
        };
        let mut command = Command::new(program);
        command.args(rest);
        return Ok((clip(&args.join(" ").replace('\n', " "), 80), command));
    };
    let config = config::load()?;
    let here = std::env::current_dir().map_err(|e| failed(format!("Cannot read the current folder: {e}")))?;
    let (project_name, project) = config.choose(project, &here)?;
    let Some(script) = project.run.get(name) else {
        let names: Vec<_> = project.run.keys().map(String::as_str).collect();
        let names = if names.is_empty() { "none".to_string() } else { names.join(", ") };
        return Err(misuse(format!("No command named {name} in project {project_name}. Available: {names}. To run a command as is: mflw run -- COMMAND")));
    };
    let mut script = script.trim_end().to_string();
    for arg in args {
        script.push(' ');
        script.push_str(&quote(arg));
    }
    let mut command = Command::new("sh");
    command.arg("-c").arg(script);
    Ok((name.to_string(), command))
}

fn quote(arg: &str) -> String {
    format!("'{}'", arg.replace('\'', r"'\''"))
}

/// 終わるのを待つ。止める合図を受けたら、子のプロセスグループごと止める。
fn wait(mut child: Child) -> Result<ExitStatus> {
    let group = child.id() as i32;
    let (send, done) = channel();
    std::thread::spawn(move || send.send(child.wait()));
    let mut stopping: Option<Instant> = None;
    let status = loop {
        match done.recv_timeout(Duration::from_millis(50)) {
            Ok(status) => break status.map_err(|e| failed(format!("Cannot wait for the command: {e}")))?,
            Err(RecvTimeoutError::Disconnected) => return Err(failed("Cannot wait for the command.")),
            Err(RecvTimeoutError::Timeout) => {}
        }
        match (stopping, signals::received()) {
            (None, Some(signal)) => {
                signal_group(group, signal);
                stopping = Some(Instant::now());
            }
            (Some(since), _) if since.elapsed() > GRACE => {
                signal_group(group, libc::SIGKILL);
            }
            _ => {}
        }
    };
    // 先頭のプロセスが終わっても、残りがいれば待ち、終わらなければ強制終了する
    if let Some(since) = stopping {
        while signal_group(group, 0) && since.elapsed() < GRACE {
            std::thread::sleep(Duration::from_millis(50));
        }
        signal_group(group, libc::SIGKILL);
    }
    Ok(status)
}

/// 送れたら true。signal が 0 なら、残っているかを調べるだけ。
fn signal_group(group: i32, signal: i32) -> bool {
    // SAFETY: 自分が setsid で作ったグループにだけ送る
    unsafe { libc::killpg(group, signal) == 0 }
}

#[derive(Default)]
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

fn report(label: &str, code: i32, took: Duration, path: &Path, json: bool) -> Result<()> {
    let size = fs::metadata(path).at(path)?.len();
    // 1文字は4バイトまで。それより長ければ、数えるまでもなく超えている
    let whole = if size <= 4 * WHOLE as u64 { Some(String::from_utf8_lossy(&fs::read(path).at(path)?).into_owned()) } else { None };
    if let Some(text) = whole.filter(|text| text.chars().count() <= WHOLE) {
        fs::remove_file(path).at(path)?;
        if json {
            println!("{}", json!({"name": label, "exit_code": code, "seconds": took.as_secs(), "lines": text.lines().count(), "bytes": size, "output": text}));
        } else if text.is_empty() {
            println!("exit {code} | {} | no output | {label}", clock::span(took));
        } else {
            print!("{text}{}", if text.ends_with('\n') { "" } else { "\n" });
        }
        return Ok(());
    }

    let errors = (code != 0).then(|| Regex::new(ERRORS).expect("valid pattern"));
    let scan = scan(path, if code == 0 { 5 } else { 15 }, errors.as_ref()).at(path)?;
    if json {
        let errors: Vec<_> = scan.errors.iter().map(|(line, text)| json!({"line": line, "text": text})).collect();
        println!(
            "{}",
            json!({"name": label, "exit_code": code, "seconds": took.as_secs(), "lines": scan.lines, "bytes": scan.bytes,
                "error_count": scan.error_count, "errors": errors, "tail": scan.tail, "full_output": path})
        );
        return Ok(());
    }
    println!("exit {code} | {} | {} lines, {} bytes | {label}", clock::span(took), scan.lines, scan.bytes);
    if !scan.errors.is_empty() {
        println!("--- error lines ({} of {})", scan.errors.len(), scan.error_count);
    }
    for (line, text) in &scan.errors {
        println!("{line}: {text}");
    }
    println!("--- last {} lines", scan.tail.len());
    for line in &scan.tail {
        println!("{line}");
    }
    println!("full output: {}\nUse grep or read a range when you need a detail. Do not guess.", path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipped_text_keeps_the_width() {
        assert_eq!(clip("あいう", 3), "あいう");
        assert_eq!(clip("あいうえおか", 5), "あい...");
    }

    #[test]
    fn a_late_match_stays_visible() {
        let text = format!("{}error: here{}", "あ".repeat(500), "x".repeat(500));
        let at = text.find("error").unwrap();
        let shown = around(&text, at, at + 5);
        assert!(shown.contains("error: here"));
        assert_eq!(shown.chars().count(), ERROR_WIDTH);
    }
}
