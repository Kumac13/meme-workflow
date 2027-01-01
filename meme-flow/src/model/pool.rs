//! 実行をまたいで会話を続けるために、接続をエージェントごとに預かる所。管理プロセスが1つ持つ。
//!
//! 預かるのは、ふつうに終わった実行の次の実行に渡すためだけ。記録と同じ会話かは、使うたびに接続が確かめる。

use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use super::{Connect, Failure, Model, ToolSpec};
use crate::config::ModelConfig;
use crate::store::Claim;

/// 待たせておく数の上限。待つ間もプロセスがメモリを使うので、超えたら古いものから閉じる。
const KEPT: usize = 4;
/// 待たせておく時間。これより後は、製品の側の入力のキャッシュも残っておらず、開いたままにする得が小さい。
const IDLE: Duration = Duration::from_secs(60 * 60);

/// 1つの実行が使っている接続。捨てると、プロセスも終わる。
pub struct Lease {
    pub model: Box<dyn Model>,
    agent: String,
    generation: i64,
    setup: String,
}

struct Kept {
    lease: Lease,
    since: Instant,
}

#[derive(Default)]
struct Waiting {
    closed: bool,
    kept: Vec<Kept>,
}

pub struct Pool {
    connect: Arc<Connect>,
    waiting: Mutex<Waiting>,
}

impl Pool {
    pub fn new(connect: Arc<Connect>) -> Pool {
        Pool { connect, waiting: Mutex::default() }
    }

    fn waiting(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// この実行で使う接続。すぐ前の実行が残したもので、モデル・指示・ツールが同じときだけ、それを使う。
    pub fn take(&self, claim: &Claim, config: &ModelConfig, system: &[String], tools: &[ToolSpec]) -> Result<Lease, Failure> {
        let (agent, generation) = (claim.agent.id.clone(), claim.agent.generation);
        let setup = serde_json::json!([config.kind, config.model, system, tools]).to_string();
        let kept: Vec<Kept> = self.waiting().kept.extract_if(.., |k| k.lease.agent == agent).collect();
        let (mut same, other): (Vec<Kept>, Vec<Kept>) = kept.into_iter().partition(|k| k.lease.generation + 1 == generation && k.lease.setup == setup);
        discard(other);
        let model = match same.pop() {
            Some(kept) => kept.lease.model,
            None => (self.connect)(config)?,
        };
        Ok(Lease { model, agent, generation, setup })
    }

    /// ふつうに終わった実行の接続を、次の実行まで預かる。
    pub fn keep(&self, lease: Lease) {
        let mut waiting = self.waiting();
        let mut out: Vec<Kept> = waiting.kept.extract_if(.., |k| k.lease.agent == lease.agent).collect();
        let kept = Kept { lease, since: Instant::now() };
        if waiting.closed {
            out.push(kept);
        } else {
            waiting.kept.push(kept);
            let over = waiting.kept.len().saturating_sub(KEPT);
            out.extend(waiting.kept.drain(..over));
        }
        drop(waiting);
        discard(out);
    }

    /// 長く待ったものと、次の実行に渡せなくなったものを閉じる。usable には (エージェント, 世代) を渡す。
    pub fn sweep(&self, usable: impl Fn(&str, i64) -> bool) {
        let out = self.waiting().kept.extract_if(.., |k| k.since.elapsed() > IDLE || !usable(&k.lease.agent, k.lease.generation)).collect();
        discard(out);
    }

    /// 全部を閉じ、終わるまで待つ。この後に返されたものは、預からずに閉じる。
    pub fn close(&self) {
        let kept = {
            let mut waiting = self.waiting();
            waiting.closed = true;
            std::mem::take(&mut waiting.kept)
        };
        thread::scope(|scope| {
            for kept in kept {
                scope.spawn(move || drop(kept));
            }
        });
    }
}

/// プロセスの終わりを待つことがあるので、別のスレッドで閉じる。
fn discard(out: Vec<Kept>) {
    if !out.is_empty() {
        thread::spawn(move || drop(out));
    }
}
