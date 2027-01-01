//! 担当(Sub)。外部の製品の CLI に1つの依頼を任せ、終わりを見届けて、結果を親に返す。
//!
//! 試行ごとに、見届けるプロセス(run::supervise)を切り離して動かす。管理プロセスが止まっていても、終わりまで動く。
//! 製品の出力はファイルに直接書かせるので、見届けるプロセスが落ちても製品は動き続け、後から reconcile が結果を拾う。

mod environment;
mod inspect;
pub(crate) mod process;
pub mod providers;
pub mod run;
#[cfg(test)]
mod tests;
pub mod task;
mod text;
mod worktree;

use std::collections::HashMap;
use std::fs::{self, DirBuilder, File};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::CommandExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use crate::config::{Config, Paths, Project, expand, normalize};
use crate::external::command::KEYS;
use crate::store::worker::{Dispatch, DispatchState, Ending, Owner, ParentRun, Pending, Reservation, STOPPED, call_key};
use crate::store::{Call, Claim, Sent, Store};
use crate::types::*;
use process::Seen;
use providers::Provider;
use task::{Completion, Reading};

pub const MODES: [&str; 4] = ["read-only", "inspect", "edit", "task"];
/// 担当に渡す資格。report と ask は、この2つで試行を確かめる。
pub const DISPATCH_ENV: &str = "MEME_FLOW_DISPATCH";
pub const TOKEN_ENV: &str = "MEME_FLOW_TOKEN";
/// 作業は fable や astra にさせない(親のためのモデル)。名前にこれを含むモデルの担当は起動しない。
const PARENT_ONLY_MODELS: [&str; 2] = ["fable", "astra"];
/// 1つの親が同時に動かせる担当の数。config.json の一番上の階層の worker.max_parallel で変えられる。
const MAX_PARALLEL: i64 = 5;
/// 待つ秒数。試験では短くする。
#[derive(Clone)]
struct Patience {
    /// 見届けるプロセスが試行を引き受けるまで。過ぎたら、始まらなかったとみなす
    starting: i64,
    /// 確かめられない状態が続いて、親に知らせるまで
    unknown: i64,
    /// 使った親が全部止まってから、worktree を片付けるまで
    stopped: i64,
}

const PATIENCE: Patience = Patience { starting: 30, unknown: 15, stopped: 60 };

/// 失敗したときに、親が次に何をすればよいか。
pub fn hint(error: &str) -> Option<&'static str> {
    Some(match error {
        "authentication" => {
            "担当の CLI が認証できなかった。ふだん認証用のコマンドを前に付けて起動しているなら、config.json の worker.command_prefix に同じものを書く\
             (例: {\"claude\": [\"wrapper\", \"--\"]})。付けていないなら、その CLI のログインが切れている。直した後、新しい request-id で worker start する。"
        }
        "limit" => "利用上限に達している。回復を待つか、許された別の model / provider で新しく worker start する。",
        "resume_failed" => "前の会話を再開できない。worker result で前の結果を読み、要点を添えて新しく worker start する。",
        "launch_failed" => {
            "担当の CLI を起動できなかった。CLI の場所と、config.json の worker.command_prefix を確かめる。Task の担当なら、meme-gtd の MCP の登録も確かめる。"
        }
        "task_evidence_expired" => "起動前に Task の照合が失効した。編集が必要なら、現在の親のセッションで Task の状態を確かめ、新しい request-id で頼む。",
        "runner_lost" => "担当を見届けるプロセスが途中で消え、担当も結果を残さずに終わった。変更が途中で残っていないかを担当に確かめさせてから、同じ依頼を出し直す。",
        _ => return None,
    })
}

/// 呼んだ主体と、その主体が誰の親として動くか。所有者の確認は、すべてここを通す。
#[derive(Debug, Clone)]
pub struct Caller {
    principal: Principal,
    /// 分からなければ None。分からないものどうしは、同じ所有者とはみなさない
    owner: Option<Owner>,
    /// 担当の中から呼ばれた
    nested: bool,
}

impl Caller {
    /// principal は、入口が接続元で確かめたもの。meme-flow の親になるのは Principal::Agent だけ。
    /// explicit(--parent-session)は、本人がどの親のために頼むかを選ぶもの。それ以外の主体では、自分と違えば断る。
    pub fn from_env(store: &Store, principal: Principal, explicit: Option<&str>) -> Result<Caller> {
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        let mut caller = Self::new(store, principal, explicit, &var)?;
        // 環境変数を外して呼んでも、先祖に担当を見届けるプロセスがいれば、担当の中
        let watchers: Vec<i64> = store.active_dispatches()?.iter().filter_map(|(d, _)| d.pid).collect();
        caller.nested |= !watchers.is_empty() && process::ancestors().iter().any(|pid| watchers.contains(pid));
        Ok(caller)
    }

    fn new(store: &Store, principal: Principal, explicit: Option<&str>, var: &dyn Fn(&str) -> Option<String>) -> Result<Caller> {
        // Codex は、実行するコマンドに根元の会話といまの会話を渡す。違えば、製品のサブエージェントの中
        let (codex, thread) = (var("CODEX_SESSION_ID"), var("CODEX_THREAD_ID"));
        let nested = var(DISPATCH_ENV).is_some() || (codex.is_some() && thread.is_some() && codex != thread);
        let explicit = explicit.filter(|s| !s.is_empty());
        let valid = |s: &str| s.len() >= 8 && s.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
        if explicit.is_some_and(|s| !valid(s)) {
            return Err(Error::new("invalid", "Invalid parent session ID"));
        }
        let owner = match &principal {
            Principal::Human => match explicit {
                Some(id) if store.is_parent(id)? => Some(Owner::Agent(id.into())),
                explicit => explicit.map(|id| Owner::Session(id.into())),
            },
            Principal::Agent { id } => Some(Owner::Agent(id.clone())),
            // 製品が渡す会話の ID。同じ利用者のプログラムなら書き換えられるので、外の会話どうしを分けるためにだけ使う
            Principal::Program => var("CLAUDE_CODE_SESSION_ID").or(codex).or(thread).filter(|s| valid(s)).map(Owner::Session),
        };
        if explicit.is_some() && explicit != owner.as_ref().map(Owner::id) {
            return Err(Error::forbidden("--parent-session must be the calling session. Only the user can name another one"));
        }
        Ok(Caller { principal, owner, nested })
    }

    /// 管理プロセスの中で動いている親(native)。
    pub fn agent(id: &str) -> Caller {
        Caller { principal: Principal::Agent { id: id.into() }, owner: Some(Owner::Agent(id.into())), nested: false }
    }

    /// 依頼キーを分ける単位。外の会話は、会話ごとに分ける。
    fn sender(&self) -> String {
        match &self.owner {
            Some(Owner::Session(id)) if self.principal == Principal::Program => format!("program:{id}"),
            _ => self.principal.key(),
        }
    }

    /// この親の担当か。
    fn is_parent_of(&self, d: &Dispatch) -> bool {
        !self.nested && self.principal != Principal::Human && self.owner.is_some() && self.owner == d.worker.owner
    }
}

/// 読む前に、実際の接続元にだけ、その Task の照合用の値を発行する。
pub fn task_start(store: &mut Store, caller: &Caller, task: i64, claim: Option<&Claim>, conversation: Option<&str>) -> Result<Value> {
    if task < 1 {
        return Err(Error::invalid("Expected a positive Task number"));
    }
    let owner = caller.owner.as_ref().filter(|_| !caller.nested && caller.principal != Principal::Human)
        .ok_or_else(|| Error::forbidden("Run worker task-start from the parent session that will read the Task"))?;
    if let Owner::Agent(id) = owner
        && !store.is_parent(id)?
    {
        return Err(Error::forbidden("Only a parent can issue a Task start ticket"));
    }
    let ticket = store.issue_task_start(owner, task, claim, conversation)?;
    Ok(json!({"task": task, "ticket": ticket}))
}

/// 親または本人が、外部の Task で done を確かめた結果を受け取る。
pub fn task_finished(store: &mut Store, caller: &Caller, report: &str) -> Result<Value> {
    if caller.nested || (caller.owner.is_none() && caller.principal != Principal::Human) {
        return Err(Error::forbidden("Only an identified parent session or the user can report Task completion"));
    }
    if let Some(Owner::Agent(id)) = &caller.owner
        && !store.is_parent(id)?
    {
        return Err(Error::forbidden("Only a parent can report Task completion"));
    }
    record_task_finished(store, report)
}

fn record_task_finished(store: &mut Store, report: &str) -> Result<Value> {
    let completion = Completion::parse(report)?;
    store.record_task_completion(&completion)?;
    Ok(json!({"task": completion.task, "recorded": true}))
}

/// worker start か worker send の入力。worker_id があれば send で、担当の場所・製品・モデル・mode を引き継ぐ。
#[derive(Debug, Clone, Default)]
pub struct Order {
    pub worker_id: Option<String>,
    /// 作業フォルダ。Project も、ここから決める
    pub cwd: String,
    /// cwd のリポジトリから、この名前の worktree を作って(もうあれば、それを使って)、その中で動かす
    pub worktree: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub mode: String,
    pub request_id: String,
    pub prompt: String,
    pub title: Option<String>,
    /// 親の、どのイベントか依頼のためか
    pub for_id: Option<String>,
    /// 関連する Task
    pub tasks: Vec<i64>,
    /// edit の前に確かめた Task と、その結果(task::SHAPE)
    pub task_next: Vec<i64>,
    pub task_report: Vec<String>,
    /// 製品の中から CLI を呼んだとき、実際に開いている会話
    pub(crate) task_conversation: Option<String>,
    /// 担当に届いているもので続けるとき、その依頼。Workers::resume_pending だけが使う
    pub(crate) pending: Option<String>,
    /// 親が頼むとき、予約の時点でも有効でなければならない実行
    pub(crate) parent_run: Option<ParentRun>,
}

impl Order {
    /// 止められた担当への依頼を保存するときの、内容の照合。
    fn saved_digest(&self) -> String {
        digest(json!([self.worker_id, self.prompt, self.for_id, self.tasks, self.task_next, self.task_report]).to_string().as_bytes())
    }

    /// 関連するすべての Task と、番号の合う照合。
    fn checked_tasks(&self, mode: &str) -> Result<(Vec<i64>, Vec<Reading>)> {
        let tasks = [&self.tasks[..], &self.task_next].concat();
        if tasks.iter().any(|n| *n < 1) {
            return Err(Error::new("invalid", "Expected positive task numbers"));
        }
        if !self.task_next.is_empty() && mode != "edit" {
            return Err(Error::conflict("--task-next is for --mode edit. Use --task for related Tasks"));
        }
        let readings = self.task_report.iter().map(|text| Reading::parse(text)).collect::<Result<Vec<_>>>()?;
        let (mut wanted, mut given) = (self.task_next.clone(), readings.iter().map(|r| r.task).collect::<Vec<_>>());
        wanted.sort_unstable();
        given.sort_unstable();
        if wanted != given {
            return Err(Error::conflict("Each --task-next needs one --task-report of the same Task"));
        }
        Ok((tasks, readings))
    }
}

/// 担当の操作。CLI も、native の親のツールも、ここを使う。
#[derive(Clone)]
pub struct Workers {
    paths: Paths,
    /// この meme-flow。見届けるプロセスも、これで動かす
    program: PathBuf,
    patience: Patience,
    /// フォルダの中を使っているプロセス
    opened: fn(&Path) -> Result<Vec<String>>,
}

/// 確かめ終わった依頼。まだ何も記録していない。
struct Plan {
    provider: &'static Provider,
    model: String,
    mode: String,
    owner: Option<Owner>,
    project: Project,
    limit: i64,
    cwd: PathBuf,
    checkout: PathBuf,
    sender: String,
    digest: String,
    tasks: Vec<i64>,
    readings: Vec<Reading>,
    /// 予約を書くまで、作業場所の worktree が片付かないようにするロック
    _tree: Option<File>,
}

enum Planned {
    /// 同じ依頼を、もう受け付けている
    Before(Box<Dispatch>),
    New(Box<Plan>),
}

impl Workers {
    pub fn new(paths: &Paths) -> Result<Workers> {
        Ok(Workers { paths: paths.clone(), program: std::env::current_exe()?, patience: PATIENCE, opened: worktree::opened })
    }

    /// 新しい担当か、同じ担当への続きを始める。同じキー・同じ内容なら、前に始めた試行を返す。
    /// 予約だけが残っていれば、その試行の起動を引き受ける。
    /// 手動で止められている担当への続きは、保存だけして、そのことを返す。
    pub fn start(&self, store: &mut Store, caller: &Caller, order: &Order) -> Result<Value> {
        self.start_with_launch(store, caller, order, |d| self.launch(d))
    }

    fn start_with_launch(&self, store: &mut Store, caller: &Caller, order: &Order, launch: impl FnOnce(&Dispatch) -> Result<()>) -> Result<Value> {
        if let Some(run) = &order.parent_run {
            store.check_worker_order(run, order.for_id.as_deref(), order.worker_id.as_deref())?;
        }
        if order.worker_id.is_some()
            && let Some(sent) = store.saved_for_worker(&caller.principal, &order.request_id, &order.saved_digest())?
        {
            return Ok(kept(&sent));
        }
        let (d, _) = match self.reserve(store, caller, order) {
            Err(e) if e.code == STOPPED => return save(store, caller, order),
            reserved => reserved?,
        };
        Self::launch_or_end(store, &d, launch)?;
        self.receive(store, caller, &d.id)?; // 起動の失敗などは、この応答で伝わる
        Ok(started(&store.dispatch(&d.id)?))
    }

    fn launch_or_end(store: &mut Store, d: &Dispatch, launch: impl FnOnce(&Dispatch) -> Result<()>) -> Result<()> {
        if d.state != DispatchState::Starting || !d.launch_pending || !store.begin_dispatch_launch(&d.id)? {
            return Ok(());
        }
        if launch(d).is_err() {
            let failed = Ending { error: Some("launch_failed".into()), ..ending(d, &Default::default(), None) };
            store.end_dispatch(&d.id, None, &failed)?;
        }
        Ok(())
    }

    /// 予約を保存した後、起動を試す前に管理プロセスが止まった試行を引き継ぐ。
    pub(crate) fn recover_reserved(&self, store: &mut Store) -> Result<()> {
        Self::recover_reserved_with(store, |d| self.launch(d))
    }

    fn recover_reserved_with(store: &mut Store, mut launch: impl FnMut(&Dispatch) -> Result<()>) -> Result<()> {
        let mut failed = Ok(());
        for d in store.reserved_dispatches()? {
            failed = failed.and(attempt(|| Self::launch_or_end(store, &d, &mut launch)));
        }
        failed
    }

    /// 質問への返事・訂正・新しい依頼が届いている担当を、それを入力にして続ける。管理プロセスが定期的に呼ぶ。
    /// 条件は worker send と同じ。続けられないものは、依頼を失敗として親に返す。いまは空いていないだけなら、次の回に任せる。
    pub fn resume_pending(&self, store: &mut Store) -> Result<()> {
        let mut failed = Ok(());
        for p in store.pending_workers()? {
            let one = || -> Result<()> {
                let (caller, order) = continuation(store, &p)?;
                match self.reserve(store, &caller, &order) {
                    Ok((d, _)) => Self::launch_or_end(store, &d, |d| self.launch(d)),
                    Err(e) => not_continued(store, &p, &e),
                }
            };
            failed = failed.and(attempt(one));
        }
        failed
    }

    /// 親のツールを1つ行う。始める操作は、同じ呼び出しでは1回だけ。
    pub fn call(&self, store: &mut Store, claim: &Claim, call: &Call) -> Result<Value> {
        let parent = &claim.agent.id;
        let caller = Caller::agent(parent);
        match call.name.as_str() {
            "worker_start" | "worker_send" => {
                let order = order_of(store, claim, call)?;
                self.start(store, &caller, &order)
            }
            "worker_task_start" => {
                let task = call.input["task"].as_i64().ok_or_else(|| Error::invalid("Expected a positive Task number"))?;
                task_start(store, &caller, task, Some(claim), None)
            }
            "worker_task_finished" => task_finished(store, &caller, &call.input["task_report"].to_string()),
            "worktree_add" => self.call_tree(store, parent, call),
            "worker_stop" => self.stop(store, &caller, &needed(call, "dispatch_id")?),
            "worker_result" => self.result(store, &caller, &needed(call, "dispatch_id")?),
            other => Err(Error::new("invalid", format!("Unknown tool: {other}"))),
        }
    }

    /// 結果を残す前に途切れたツールが、どうなったかを記録から確かめる。担当の起動はやり直さない。確かめられなければ None。
    /// 始める操作は、予約が1つのトランザクションなので、予約が無ければ何も始まっていない。
    pub fn settle(&self, store: &mut Store, call: &Call) -> Option<std::result::Result<String, String>> {
        match call.name.as_str() {
            // 作りかけは tidy が終わらせる。同じ依頼では1つしか作らないので、もう一度頼んでよい
            "worktree_add" => Some(Err("Not finished: the run stopped. Call worktree_add again for the same request; it returns the worktree if it was made".into())),
            "worker_start" | "worker_send" => Some(match store.begun_by_call(call.seq).ok()? {
                (Some(d), _) => Ok(started(&d).to_string()),
                (None, Some(event)) => Ok(json!({"event_id": event.id, "state": "saved"}).to_string()),
                (None, None) => Err("Not started: the run stopped before the worker was reserved".into()),
            }),
            "worker_stop" => {
                let d = match store.dispatch(call.input["dispatch_id"].as_str().unwrap_or_default()) {
                    Ok(d) => d,
                    Err(e) if e.code == "not_found" => return Some(Err(e.message)),
                    Err(_) => return None,
                };
                let asked = d.stop_requested_at.is_some() || !d.state.active();
                Some(if asked { Ok(Value::Object(public(&d)).to_string()) } else { Err("Not stopped: the run stopped before asking".into()) })
            }
            "worker_result" => Some(Err("Not finished: the run stopped. Reading changes nothing, so it can be done again".into())),
            "worker_task_start" => Some(Err("Get a new ticket with worker_task_start before reading the Task".into())),
            // 実行開始済みの呼び出しに done の観測が残っている。再読せず、同じ観測を記録する。
            "worker_task_finished" => Some(record_task_finished(store, &call.input["task_report"].to_string())
                .map(|out| out.to_string()).map_err(|e| format!("{}. Submit the same task_report again if it was confirmed", e.message))),
            _ => None,
        }
    }

    fn reserve(&self, store: &mut Store, caller: &Caller, order: &Order) -> Result<(Dispatch, bool)> {
        self.reserve_with_probe(store, caller, order, usable)
    }

    fn reserve_with_probe(&self, store: &mut Store, caller: &Caller, order: &Order, probe: impl FnOnce(&Plan, bool) -> Result<()>) -> Result<(Dispatch, bool)> {
        match self.plan(store, caller, order)? {
            Planned::Before(d) => Ok((*d, false)),
            Planned::New(plan) => {
                // 製品を動かして確かめるのは、空きがあるときだけ。空きを待つ間、管理プロセスは毎秒ここを通る
                let (booked, _) = self.book(store, caller, order, &plan, false)?;
                probe(&plan, booked.worker.provider_id.is_some())?;
                self.book(store, caller, order, &plan, true)
            }
        }
    }

    /// 依頼が規則に合うかを、記録と設定とファイルから確かめる。製品の CLI は動かさない。
    fn plan(&self, store: &mut Store, caller: &Caller, order: &Order) -> Result<Planned> {
        let invalid = |message: &str| Error::new("invalid", message);
        if caller.nested {
            return Err(Error::forbidden("Nested workers are not supported"));
        }
        if order.request_id.trim().is_empty() {
            return Err(invalid("Empty request ID"));
        }
        if order.prompt.trim().is_empty() {
            return Err(invalid("Empty input"));
        }
        let worker = order.worker_id.as_deref().map(|id| store.worker(id)).transpose()?;
        let (provider, model, mode, path) = match &worker {
            Some(w) => (Some(w.provider.as_str()), Some(w.model.as_str()), &w.mode, &w.cwd),
            None => (order.provider.as_deref(), order.model.as_deref(), &order.mode, &order.cwd),
        };
        let owner = match &worker {
            None => caller.owner.as_ref(),
            // 続きを頼めるのは、所有する親と本人だけ。本人が頼んでも、担当の親は替わらない
            Some(w) => {
                let allowed = match &caller.owner {
                    None => caller.principal == Principal::Human,
                    mine => *mine == w.owner,
                };
                if !allowed {
                    return Err(Error::forbidden("Only the parent of this worker, or the user, can continue it"));
                }
                w.owner.as_ref()
            }
        };
        // 続きの所有者は担当から決まる。親が交代しても、送り直しは前の依頼と同じものとみなす
        let asker = owner.filter(|_| worker.is_none()).map(Owner::id);
        let mut key = json!([
            order.worker_id, order.prompt, provider, model, mode, std::path::absolute(expand(path))?, asker,
            order.for_id, order.tasks, order.task_next, order.task_report,
        ]);
        if let (Some(name), Some(key)) = (&order.worktree, key.as_array_mut()) {
            key.push(json!({"worktree": name})); // 指定の無いものの照合は、前の版と変えない
        }
        let (sender, digest) = (caller.sender(), digest(key.to_string().as_bytes()));
        if let Some(previous) = store.same_request(&sender, &order.request_id, &digest)? {
            return Ok(Planned::Before(Box::new(previous)));
        }

        let (tasks, readings) = order.checked_tasks(mode)?;
        let (project, settings) = match &worker {
            Some(w) => project(&self.paths, &store.project_root(&w.project_id)?)?,
            None => {
                let outside = || invalid("Working directory outside every project or missing");
                project(&self.paths, &Config::load(&self.paths).project_at(&normalize(path)).ok_or_else(outside)?.root.to_string_lossy())?
            }
        };
        // 片付けてあれば、ここで戻る
        let mut tree = self.hold_tree(store, path)?;
        let (mut cwd, mut checkout) = check_directory(&project, path)?;
        match &order.worktree {
            Some(_) if mode != "edit" => return Err(Error::conflict("--worktree is for --mode edit")),
            None if mode == "edit" => check_editable(&checkout)?,
            _ => {}
        }
        let default = settings.provider.as_deref().unwrap_or("claude");
        let name = provider.unwrap_or(default);
        let found = providers::find(name).ok_or_else(|| invalid("Invalid provider or max_parallel"))?;
        let model = model.filter(|m| !m.is_empty()).or(settings.model.as_deref().filter(|_| name == default)).unwrap_or(found.default_model);
        if PARENT_ONLY_MODELS.iter().any(|word| model.to_lowercase().contains(word)) {
            return Err(invalid("Workers do not run on fable or astra. Choose another model"));
        }
        if settings.max_parallel < 1 {
            return Err(invalid("Invalid provider or max_parallel"));
        }
        if model.starts_with('-') {
            return Err(invalid("Invalid model"));
        }
        settings.command_prefix(name)?;
        if !found.modes().contains(&mode.as_str()) {
            return Err(Error::new("unsupported", format!("{name} does not support --mode {mode}. Choose from: {}", found.modes().join(", "))));
        }
        if let Some(name) = &order.worktree {
            // この後で断られても、同じ依頼でやり直せば、同じものを使う
            let Some(Owner::Agent(parent)) = owner else { return Err(invalid("--worktree is for workers of a meme-flow parent. Pass the path of a worktree to --cwd")) };
            let request = store.request_for_worker(&caller.principal, parent, order.for_id.as_deref())?;
            drop(tree.take()); // 同じ worktree のロックを、2つ取らない
            let (lock, made) = self.add_tree(store, parent, &project, &cwd, request.as_deref(), name)?;
            (cwd, checkout, tree) = (made.path.clone().into(), made.path.into(), Some(lock));
        }
        Ok(Planned::New(Box::new(Plan {
            provider: found,
            model: model.into(),
            mode: mode.clone(),
            owner: owner.cloned(),
            project,
            limit: settings.max_parallel,
            cwd,
            checkout,
            sender,
            digest,
            tasks,
            readings,
            _tree: tree,
        })))
    }

    /// 確かめ終わった依頼を予約する。keep が偽なら、予約できるかを試すだけで、何も残さない。
    fn book(&self, store: &mut Store, caller: &Caller, order: &Order, plan: &Plan, keep: bool) -> Result<(Dispatch, bool)> {
        self.reconcile(store)?;
        let project_id = store.project_id(&plan.project)?;
        let title = text::headline(order.title.as_deref(), &order.prompt);
        let reservation = Reservation {
            by: &caller.principal,
            parent_run: order.parent_run.as_ref(),
            task_conversation: order.task_conversation.as_deref(),
            sender: &plan.sender,
            owner: plan.owner.as_ref(),
            project_id: &project_id,
            worker: order.worker_id.as_deref(),
            provider: plan.provider.name,
            model: &plan.model,
            mode: &plan.mode,
            cwd: &plan.cwd.to_string_lossy(),
            checkout: &plan.checkout.to_string_lossy(),
            request_id: &order.request_id,
            digest: &plan.digest,
            prompt: &order.prompt,
            title: title.as_deref(),
            for_id: order.for_id.as_deref(),
            pending: order.pending.as_deref(),
            tasks: &plan.tasks,
            readings: &plan.readings,
            limit: plan.limit,
        };
        store.reserve(&reservation, keep)
    }

    /// 見届けるプロセスを、呼んだ側から切り離して起動する。起動の権利を得た側が、1回だけ呼ぶ。
    fn launch(&self, d: &Dispatch) -> Result<()> {
        let mut command = self.supervisor(d)?;
        // SAFETY: fork の後に呼んでよい setsid だけを使う
        unsafe {
            command.pre_exec(|| if libc::setsid() < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) });
        }
        let mut child = command.spawn()?;
        thread::spawn(move || child.wait()); // 呼んだ側が長く動くとき、終わったプロセスを残さない
        Ok(())
    }

    /// 見届けるプロセスのコマンド。
    fn supervisor(&self, d: &Dispatch) -> Result<Command> {
        let folder = self.folder(&d.id);
        DirBuilder::new().recursive(true).mode(0o700).create(&folder)?;
        let log = process::private(&folder.join("supervisor.log"))?;
        let mut command = Command::new(&self.program);
        command.args(["worker", "supervise", &d.id]).current_dir("/").stdin(Stdio::null()).stdout(log.try_clone()?).stderr(log);
        command.envs(self.paths.env()?);
        for name in KEYS {
            command.env_remove(name);
        }
        Ok(command)
    }

    fn folder(&self, dispatch: &str) -> PathBuf {
        folder(&self.paths, dispatch)
    }

    /// 担当の一覧。Project の名前か、親の ID で絞る。どちらも無ければ、呼んだ親の担当。
    /// 担当ごとに、最後の試行と、それまでの試行を返す。
    pub fn list(&self, store: &mut Store, caller: &Caller, project: Option<&str>, parent: Option<&str>) -> Result<Value> {
        let project = project.map(|name| store.project_id(Config::load(&self.paths).project(name)?)).transpose()?;
        let own = caller.owner.as_ref().filter(|_| project.is_none()).map(Owner::id);
        let parent = parent.or(own);
        if project.is_none() && parent.is_none() {
            return Err(Error::new("invalid", "Give --project or --parent-session"));
        }
        self.reconcile(store)?;
        let all = store.dispatches(project.as_deref(), parent)?;
        let last: HashMap<&str, &str> = all.iter().map(|d| (d.worker.id.as_str(), d.id.as_str())).collect();
        let workers = all.iter().filter(|d| last[d.worker.id.as_str()] == d.id).map(|d| {
            let mut out = public(d);
            out.insert("id".into(), json!(d.worker.id));
            out.insert("role".into(), json!("worker"));
            let attempts = all.iter().filter(|a| a.worker.id == d.worker.id);
            let attempts = attempts.map(|a| json!({"dispatch_id": a.id, "state": a.state.as_str(), "title": a.title, "created_at": a.created_at}));
            out.insert("attempts".into(), attempts.collect());
            Value::Object(out)
        });
        Ok(json!({"workers": workers.collect::<Vec<_>>()}))
    }

    /// 1つの試行の結果。古い試行も、ほかの親の担当も読める。受領になるのは、所有する親が読んだときだけ。
    pub fn result(&self, store: &mut Store, caller: &Caller, dispatch: &str) -> Result<Value> {
        store.dispatch(dispatch)?;
        self.reconcile(store)?;
        self.receive(store, caller, dispatch)?;
        let d = store.dispatch(dispatch)?;
        let mut out = public(&d);
        out.insert("result".into(), json!(d.result));
        out.insert("question".into(), json!(d.question));
        out.insert("exit_code".into(), json!(d.exit_code));
        out.insert("artifacts".into(), store.artifacts(dispatch)?);
        out.insert("handled_at".into(), json!(store.end_handled_at(&d)?));
        Ok(Value::Object(out))
    }

    fn receive(&self, store: &mut Store, caller: &Caller, dispatch: &str) -> Result<()> {
        if caller.is_parent_of(&store.dispatch(dispatch)?) { store.receive_dispatch(dispatch) } else { Ok(()) }
    }

    /// どれかが終わるまで待つ。events なら、親に届いたものがあるときも返る。
    pub fn wait(&self, store: &mut Store, caller: &Caller, dispatches: &[String], timeout: f64, events: bool) -> Result<Value> {
        let limit = Duration::try_from_secs_f64(timeout).map_err(|_| Error::new("invalid", "Expected finite non-negative timeout"))?;
        let parent = match &caller.principal {
            Principal::Agent { id } if events && !caller.nested => Some(id.as_str()),
            _ if events => return Err(Error::new("invalid", "--include-events works only when a meme-flow parent runs it")),
            _ => None,
        };
        let mut ids: Vec<&String> = vec![];
        for id in dispatches {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        let started = Instant::now();
        let mut checked: Option<Instant> = None;
        loop {
            let rows = ids.iter().map(|id| store.dispatch(id)).collect::<Result<Vec<_>>>()?;
            let done = rows.iter().find(|d| !d.state.active());
            let answer = |d: &Dispatch, timed_out: bool| {
                let mut out = public(d);
                out.insert("timed_out".into(), json!(timed_out));
                // まだ受け取っていない担当。続けて待つ相手。同時に終わったものも含める
                if rows.len() > 1 {
                    let waiting = rows.iter().filter(|d| done.is_none_or(|done| done.id != d.id));
                    out.insert("waiting".into(), waiting.map(|d| json!(d.id)).collect());
                }
                out
            };
            if let Some(done) = done {
                self.receive(store, caller, &done.id)?;
                return Ok(Value::Object(answer(&store.dispatch(&done.id)?, false)));
            }
            let Some(first) = rows.first() else { return Err(Error::invalid("Give at least one dispatch ID")) };
            if let Some(parent) = parent {
                let events = store.arrivals(parent)?;
                if !events.is_empty() {
                    let mut out = answer(first, false);
                    out.insert("events".into(), json!(events));
                    return Ok(Value::Object(out));
                }
            }
            let left = limit.saturating_sub(started.elapsed());
            if left.is_zero() {
                return Ok(Value::Object(answer(first, true)));
            }
            if checked.is_none_or(|at| at.elapsed() >= Duration::from_secs(2)) {
                self.reconcile(store)?;
                checked = Some(Instant::now());
            }
            thread::sleep(left.min(Duration::from_millis(100)));
        }
    }

    /// 止めるよう頼む。返るのは頼んだ時点の状態で、終わったことは ended_at に別に残る。
    pub fn stop(&self, store: &mut Store, caller: &Caller, dispatch: &str) -> Result<Value> {
        let d = store.dispatch(dispatch)?;
        let human = caller.principal == Principal::Human && !caller.nested;
        if !human && !caller.is_parent_of(&d) {
            return Err(Error::forbidden("Only the parent of this worker, or the user, can stop it"));
        }
        let watched = d.pid.is_none() || process::holder(&self.folder(&d.id).join("lock")) == Seen::Alive;
        if d.state == DispatchState::Unknown || (matches!(d.state, DispatchState::Starting | DispatchState::Running) && !watched) {
            return Err(Error::new("unknown", "Cannot verify the process that watches this attempt"));
        }
        Ok(Value::Object(public(&store.stop_dispatch(dispatch, human)?)))
    }

    /// 終わっていない試行を、実際のプロセスと突き合わせる。見届けるプロセスが落ちていれば、残された出力から終わりを記録する。
    /// 起動し直すことは無い。管理プロセスが定期的に呼んでよい。確かめられないものがあっても、残りは確かめる。
    pub fn reconcile(&self, store: &mut Store) -> Result<()> {
        let mut failed = Ok(());
        for (d, age) in store.active_dispatches()? {
            failed = failed.and(attempt(|| self.reconcile_one(store, &d, age)));
        }
        failed
    }

    fn reconcile_one(&self, store: &mut Store, d: &Dispatch, age: i64) -> Result<()> {
        let folder = self.folder(&d.id);
        if d.pid.is_none() {
            // 未起動と分かる予約は、再送または管理プロセスが引き継げるよう残す。
            if !(d.state == DispatchState::Starting && d.launch_pending) && age >= self.patience.starting {
                let lost = Ending { error: Some("runner_lost".into()), ..ending(d, &Default::default(), None) };
                store.end_dispatch(&d.id, None, &lost)?;
            }
            return Ok(());
        }
        match process::holder(&folder.join("lock")) {
            Seen::Alive => store.observe_dispatch(d, true, self.patience.unknown),
            Seen::Unclear => store.observe_dispatch(d, false, self.patience.unknown),
            Seen::Gone => {
                // 読んで、記録して、消すまでを、1つのプロセスだけが行う。ほかが回収していれば任せる
                let Some(_lock) = process::hold(&folder.join("lock"), Duration::ZERO)? else { return Ok(()) };
                if !store.dispatch(&d.id)?.state.active() {
                    return Ok(());
                }
                match run::recover(&folder, d) {
                    Some((response, code)) => {
                        // 読んでいる間に届いた報告も入れる
                        let now = store.dispatch(&d.id)?;
                        if store.end_dispatch(&d.id, d.pid, &ending(&now, &response, code))? {
                            run::clean(&folder);
                        }
                        Ok(())
                    }
                    // 製品はまだ動いている。終わるまで、場所の予約を残す
                    None => store.observe_dispatch(d, false, self.patience.unknown),
                }
            }
        }
    }
}

/// この環境の製品の CLI で動かせるか。製品を `--help` などで動かして確かめる。モデルは呼ばない。
fn usable(plan: &Plan, resumes: bool) -> Result<()> {
    let unavailable = |err: std::io::Error| Error::unavailable(err.to_string());
    let sandbox = inspect::Sandbox::for_worker(plan.provider.name, &plan.mode, &plan.project.root, &plan.checkout).map_err(unavailable)?;
    let probe = if let Some(sandbox) = sandbox {
        sandbox.check().map_err(unavailable)?;
        plan.provider.probe_with(|path, args| process::command_output(sandbox.command(path).args(args)))
    } else {
        plan.provider.probe()
    };
    if probe.path.is_none() {
        return Err(Error::unavailable(format!("Install {}", plan.provider.name)));
    }
    if plan.mode == "task" {
        plan.provider.check_task_server(&plan.cwd).map_err(Error::unavailable)?;
    }
    if !probe.modes.contains(&plan.mode.as_str()) || (resumes && !probe.resume) {
        return Err(Error::new("unsupported", "CLI does not advertise required execution or permission flags"));
    }
    Ok(())
}

/// 本人が止めた担当への依頼を、保存だけする。
fn save(store: &mut Store, caller: &Caller, order: &Order) -> Result<Value> {
    let worker = order.worker_id.as_deref().unwrap_or_default();
    let tasks = order.checked_tasks(&store.worker(worker)?.mode)?.0;
    let sent = store.save_for_worker(
        &caller.principal, worker, &order.request_id, &order.saved_digest(), &order.prompt, &tasks, order.for_id.as_deref(), order.parent_run.as_ref(),
    )?;
    Ok(kept(&sent))
}

/// 担当に届いたもので続ける依頼。頼むのは、担当の親のため。
fn continuation(store: &Store, p: &Pending) -> Result<(Caller, Order)> {
    let caller = Caller { principal: Principal::Program, owner: store.worker(&p.worker)?.owner, nested: false };
    let order = Order {
        worker_id: Some(p.worker.clone()),
        request_id: p.key.clone(),
        prompt: text::GO_ON.into(),
        title: text::headline(None, &p.text),
        pending: Some(p.request.clone()),
        ..Order::default()
    };
    Ok((caller, order))
}

/// 届いたもので続けられなかった。いまは空いていないだけなら、次の回に任せる。
fn not_continued(store: &mut Store, p: &Pending, e: &Error) -> Result<()> {
    if e.retryable || e.code == STOPPED { Ok(()) } else { store.refuse_pending(p, &e.message) }
}

fn given(call: &Call, key: &str) -> Option<String> {
    call.input[key].as_str().filter(|s| !s.is_empty()).map(String::from)
}

fn needed(call: &Call, key: &str) -> Result<String> {
    given(call, key).ok_or_else(|| Error::new("invalid", format!("Missing \"{key}\"")))
}

/// 親のツール worker_start と worker_send の入力。
fn order_of(store: &Store, claim: &Claim, call: &Call) -> Result<Order> {
    let parent = &claim.agent.id;
    let numbers = |key: &str| call.input[key].as_array().into_iter().flatten().filter_map(Value::as_i64).collect::<Vec<_>>();
    let worker_id = if call.name == "worker_send" { Some(needed(call, "worker_id")?) } else { None };
    let base = store.agent(parent)?.cwd;
    Ok(Order {
        cwd: given(call, "cwd").map_or(base.clone(), |cwd| Path::new(&base).join(expand(&cwd)).to_string_lossy().into_owned()),
        provider: given(call, "provider"),
        model: given(call, "model"),
        mode: given(call, "mode").unwrap_or("read-only".into()),
        request_id: call_key(call.seq),
        prompt: needed(call, "prompt")?,
        title: given(call, "title"),
        for_id: store.request_of_call(parent, given(call, "request_id").as_deref(), worker_id.as_deref())?,
        tasks: numbers("tasks"),
        task_next: numbers("task_next"),
        task_report: call.input["task_report"].as_array().into_iter().flatten().map(Value::to_string).collect(),
        worker_id,
        parent_run: Some(ParentRun::Native(claim.clone())),
        ..Order::default()
    })
}

/// 1件の失敗で、ほかの担当を止めないように、panic もエラーにする。
fn attempt(one: impl FnOnce() -> Result<()>) -> Result<()> {
    catch_unwind(AssertUnwindSafe(one)).unwrap_or_else(|_| Err(Error::unavailable("Panicked while checking a worker")))
}

/// 始めた試行の応答。途中の推論には割り込めないので、依頼は担当の次の入力になる。
fn started(d: &Dispatch) -> Value {
    let mut out = public(d);
    out.insert("applies".into(), json!(Applies::NextInput));
    Value::Object(out)
}

/// 保存だけした依頼の応答。
fn kept(sent: &Sent) -> Value {
    json!({"dispatch_id": null, "worker_id": sent.event.to_agent, "event_id": sent.event.id, "state": "saved", "applies": sent.applies})
}

/// 担当からの報告か質問。dispatch と token は、担当の環境変数の値。
pub fn say(store: &mut Store, dispatch: &str, token: &str, question: bool, body: &str) -> Result<Value> {
    if body.trim().is_empty() {
        return Err(Error::new("invalid", "Empty input"));
    }
    store.worker_says(dispatch, token, question, body)?;
    Ok(json!({"dispatch_id": dispatch, "recorded": true}))
}

/// 担当に届いたものが、いつ入力になるか。動いている途中には入らず、次の worker send で入る。
/// 止まった・失敗した・確かめられない担当は、親が続けると決めるまで入らない。
pub fn applies(state: DispatchState, resumable: bool) -> Applies {
    match state {
        DispatchState::Starting | DispatchState::Running => Applies::NextInput,
        DispatchState::Succeeded | DispatchState::WaitingInput if resumable => Applies::NextInput,
        _ => Applies::WaitingResume,
    }
}

/// 現行の形から、話題のもの(context_id と history_seq)を除いた形。pane は使わないので、いつも null。
/// parent_agent から後ろは meme-flow で足したもの。
fn public(d: &Dispatch) -> Map<String, Value> {
    let owner = d.worker.owner.as_ref();
    let agent = owner.filter(|o| matches!(o, Owner::Agent(_)));
    let out = json!({
        "dispatch_id": d.id, "worker_id": d.worker.id, "project_id": d.worker.project_id, "provider": d.worker.provider,
        "provider_id": d.worker.provider_id, "state": d.state.as_str(), "mode": d.worker.mode, "cwd": d.worker.cwd, "model": d.worker.model,
        "pane": null, "pid": d.pid, "error": d.error, "parent_session": owner.map(Owner::id), "title": d.title,
        "created_at": d.created_at, "updated_at": d.updated_at, "parent_agent": agent.map(Owner::id), "tasks": d.tasks,
        "event_id": d.request_event, "for_event": d.for_event, "for_request": d.for_request, "stop_requested_at": d.stop_requested_at,
        "ended_at": d.ended_at, "received_at": d.received_at, "applies": applies(d.state, d.worker.provider_id.is_some()),
    });
    let Value::Object(mut out) = out else { return Map::new() };
    if let Some(hint) = d.error.as_deref().and_then(hint) {
        out.insert("hint".into(), json!(hint));
    }
    out
}

/// 製品が返したものと、途中の報告から、終わりの記録を作る。
fn ending(d: &Dispatch, response: &providers::Response, code: Option<i64>) -> Ending {
    let data = text::structured(d.report.as_deref().or(response.text.as_deref()));
    let text = |key: &str| data[key].as_str().filter(|t| !t.trim().is_empty()).map(String::from);
    let artifact = |a: &Value| {
        let version = match &a["version"] {
            Value::Null => String::new(),
            Value::String(version) => version.clone(),
            other => other.to_string(),
        };
        Some((a["ref"].as_str()?.to_string(), version))
    };
    Ending {
        conversation: response.conversation.clone(),
        result: text("result"),
        question: text("question"),
        artifacts: data["artifacts"].as_array().into_iter().flatten().filter_map(artifact).collect(),
        error: response.error.clone(),
        complete: response.complete,
        code,
    }
}

fn folder(paths: &Paths, dispatch: &str) -> PathBuf {
    paths.state.join("dispatches").join(dispatch)
}

/// config.json の worker の設定。Project のものが、一番上の階層のものより優先する。
struct Settings {
    provider: Option<String>,
    model: Option<String>,
    max_parallel: i64,
    prefixes: Value,
}

impl Settings {
    /// 担当の CLI の前に付けるコマンド。シェルの関数を通らない担当に、認証などのラッパーを付けるための設定。
    fn command_prefix(&self, name: &str) -> Result<Vec<String>> {
        let bad = || Error::new("invalid", "worker.command_prefix must look like {\"claude\": [\"wrapper\", \"--\"]}");
        let value = match &self.prefixes {
            Value::Null => return Ok(vec![]),
            Value::Object(all) => all.get(name).cloned().unwrap_or(json!([])),
            _ => return Err(bad()),
        };
        let mut prefix: Vec<String> = serde_json::from_value(value).map_err(|_| bad())?;
        if prefix.iter().any(String::is_empty) {
            return Err(bad());
        }
        if let Some(first) = prefix.first_mut() {
            let path = expand(first).to_string_lossy().into_owned();
            if process::which(&path).is_none() {
                return Err(Error::unavailable(format!("worker.command_prefix not found: {first}")));
            }
            *first = path;
        }
        Ok(prefix)
    }
}

fn project(paths: &Paths, root: &str) -> Result<(Project, Settings)> {
    let gone = || Error::not_found("Project is no longer configured");
    let project = Config::load(paths).projects.into_iter().find(|p| p.root == Path::new(root)).ok_or_else(gone)?;
    let raw: Value = serde_json::from_str(&fs::read_to_string(paths.config_file())?)?;
    let entry = raw["projects"].as_array().into_iter().flatten().find(|e| e["root"].as_str().is_some_and(|r| normalize(r.trim()) == project.root));
    let entry = entry.unwrap_or(&Value::Null);
    let setting = |key: &str| if entry["worker"][key].is_null() { raw["worker"][key].clone() } else { entry["worker"][key].clone() };
    let text = |v: Value| v.as_str().filter(|t| !t.is_empty()).map(String::from);
    let settings = Settings {
        provider: text(setting("provider")).or_else(|| text(entry["orchestrator"]["provider"].clone())),
        model: text(setting("model")),
        // 親ごとの上限なので、Project では変えられない
        max_parallel: if raw["worker"]["max_parallel"].is_null() { MAX_PARALLEL } else { raw["worker"]["max_parallel"].as_i64().unwrap_or(0) },
        prefixes: setting("command_prefix"),
    };
    Ok((project, settings))
}

/// 作業フォルダが Project の中にあるか。リンクを解決した場所と、その checkout を返す。
fn check_directory(project: &Project, path: &str) -> Result<(PathBuf, PathBuf)> {
    let cwd = normalize(path);
    let scope: Vec<PathBuf> = project.scope().iter().map(|p| normalize(&p.to_string_lossy())).collect();
    let base = scope.iter().find(|base| cwd.starts_with(base)).filter(|_| cwd.is_dir());
    let base = base.ok_or_else(|| Error::new("invalid", "Working directory outside project or missing"))?;
    let checkout = cwd.ancestors().find(|p| p.join(".git").exists()).unwrap_or(base).to_path_buf();
    Ok((cwd, checkout))
}

/// ファイルを変える担当は、git の本体の checkout では動かさない。git 管理外のフォルダは対象にしない。
fn check_editable(checkout: &Path) -> Result<()> {
    if !checkout.join(".git").exists() || linked_worktree(checkout) {
        return Ok(());
    }
    let shown = checkout.display();
    let here = text::quote(&checkout.to_string_lossy());
    Err(Error::new(
        "invalid",
        format!("Edit workers do not run in the main checkout ({shown}). Add --worktree NAME, or create a worktree and pass it to --cwd: git -C {here} worktree add -b NAME .claude/worktrees/NAME"),
    ))
}

/// リンク worktree の .git は、本体の側の置き場を指すファイルで、その置き場に commondir がある。
fn linked_worktree(checkout: &Path) -> bool {
    let Ok(text) = fs::read_to_string(checkout.join(".git")) else { return false };
    text.split_once("gitdir:").is_some_and(|(_, folder)| checkout.join(folder.trim()).join("commondir").is_file())
}
