//! 子プロセスを作り、待ち、止める唯一の場所。テストの中で呼ばれたら panic する。

use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::PathBuf;
use std::process::{Command, ExitStatus};
use std::time::Duration;

fn refuse_in_tests() {
    if cfg!(test) {
        panic!("tests must not touch other processes or wait");
    }
}

#[allow(clippy::disallowed_methods)]
pub fn command(program: &str) -> Command {
    refuse_in_tests();
    Command::new(program)
}

#[allow(clippy::disallowed_methods)]
pub fn pause(time: Duration) {
    refuse_in_tests();
    std::thread::sleep(time);
}

/// 端末から切り離し、自分を先頭とする新しいグループで動かす。/dev/tty での質問もできなくなる。
pub fn detach(command: &mut Command) {
    // SAFETY: setsid は、fork の後に呼んでよい
    unsafe {
        command.pre_exec(|| if libc::setsid() < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) });
    }
}

/// detach で作ったグループに送る。送れたら true。signal が 0 なら、残っているかを調べるだけ。
pub fn signal_group(group: i32, signal: i32) -> bool {
    refuse_in_tests();
    // SAFETY: killpg はメモリに触れない
    group > 1 && unsafe { libc::killpg(group, signal) == 0 }
}

/// 止めている途中で、次にすること。
#[derive(Debug, PartialEq)]
pub enum Ending {
    Wait,
    Kill,
    Done,
}

/// waited は、止める合図を送ってからの時間。remaining は、まだ残っているか。
pub fn ending(remaining: bool, waited: Duration, grace: Duration) -> Ending {
    match remaining {
        false => Ending::Done,
        true if waited < grace => Ending::Wait,
        true => Ending::Kill,
    }
}

/// 呼んだ側に返す終了コード。シグナルで終わったときは 128 + 番号。
pub fn exit_code(status: ExitStatus) -> i32 {
    status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
}

/// PATH からコマンドを探す。
pub fn find(tool: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(tool))
        .find(|file| file.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[should_panic(expected = "tests must not")]
    fn tests_cannot_start_programs() {
        command("true");
    }

    #[test]
    fn what_remains_is_killed_only_after_the_grace() {
        let grace = Duration::from_secs(5);
        assert_eq!(ending(true, Duration::from_secs(1), grace), Ending::Wait);
        assert_eq!(ending(true, grace, grace), Ending::Kill);
        assert_eq!(ending(false, grace, grace), Ending::Done);
    }

    #[test]
    fn a_signal_becomes_128_plus_its_number() {
        assert_eq!(exit_code(ExitStatus::from_raw(3 << 8)), 3);
        assert_eq!(exit_code(ExitStatus::from_raw(libc::SIGKILL)), 137);
    }
}
