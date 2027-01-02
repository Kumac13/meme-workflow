//! 止める合図(SIGINT、SIGTERM、SIGHUP)を受け取り、後から読めるようにする。

use std::sync::atomic::{AtomicI32, Ordering};

static RECEIVED: AtomicI32 = AtomicI32::new(0);

extern "C" fn note(signal: libc::c_int) {
    RECEIVED.store(signal, Ordering::SeqCst);
}

/// 受け取りを始める。子のプロセスを起動する前に呼ぶ。
pub fn watch() {
    for signal in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        let handler: extern "C" fn(libc::c_int) = note;
        // SAFETY: note は、シグナルの中で呼んでよいこと(atomic への書き込み)しかしない
        unsafe {
            let previous = libc::signal(signal, handler as libc::sighandler_t);
            // nohup などで無視されているものは、無視したままにする
            if previous == libc::SIG_IGN {
                libc::signal(signal, libc::SIG_IGN);
            }
        }
    }
}

pub fn received() -> Option<i32> {
    match RECEIVED.load(Ordering::SeqCst) {
        0 => None,
        signal => Some(signal),
    }
}
