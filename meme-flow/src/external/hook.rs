//! 製品の hook から呼ばれる入口。meme-flow が開いた親の会話にだけ、届いた新着を渡す。
//! どんな失敗でも、何も出さずに終わる。製品の仕事は止めない。

use std::io::Read;
use std::thread;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use super::command::{AGENT_ENV, PROGRAM_ENV, RUN_ENV, guide_text};
use super::{Observer, Provider};
use crate::config::Paths;
use crate::store::push::{Hook, Moment, Shown};
use crate::store::{Claim, Store};
use crate::types::Result;

/// 1回に見せるイベントの長さ。製品の上限(Claude Code は1万字、Codex は約2,500トークン)から、前置きの分を引いてある。
const ROOM: [usize; 2] = [8_500, 6_000];

/// 自分の hook の行の初め。meme-flow が開いた会話の外では、何も起動しない。
pub const MARK: &str = "[ -z \"$MEME_FLOW_AGENT\" ] || ";

/// hook が動く時点。
pub fn events(provider: Provider) -> [&'static str; 4] {
    match provider {
        Provider::Claude => ["SessionStart", "UserPromptSubmit", "PostToolBatch", "Stop"],
        Provider::Codex => ["SessionStart", "UserPromptSubmit", "PostToolUse", "Stop"],
    }
}

/// 設定に書く hook の1つ。起動の引数と設定のファイルの両方にあっても、Claude Code が1つと見て1回だけ動かすよう、同じ中身にする。
/// 実行ファイルの場所は、親を開いたものを環境変数で受け取る。無くなっていても、製品の仕事を止めない。
pub fn group(provider: Provider) -> Value {
    let command = format!("{MARK}[ ! -x \"${PROGRAM_ENV}\" ] || \"${PROGRAM_ENV}\" hook {}", provider.as_str());
    json!({"hooks": [{"type": "command", "command": command, "timeout": 15}]})
}

/// Claude Code の起動の引数で渡す設定。利用者の設定の hook に足される。
pub fn settings() -> String {
    let hooks: serde_json::Map<String, Value> = events(Provider::Claude).iter().map(|e| (e.to_string(), json!([group(Provider::Claude)]))).collect();
    json!({"hooks": hooks}).to_string()
}

/// 製品が渡すもののうち、使うものだけ。ツールの入出力は読まない。
#[derive(Deserialize)]
struct Input {
    session_id: String,
    hook_event_name: String,
    /// 製品の中の、別のエージェントの hook
    agent_id: Option<String>,
    prompt: Option<String>,
}

/// 標準入力を読み、あれば出力を返す。
pub fn run(provider: Provider) -> Option<String> {
    let set = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let (agent, run) = (set(AGENT_ENV)?, set(RUN_ENV)?);
    if crate::cli::delegated() {
        return None;
    }
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text).ok()?;
    let paths = Paths::from_env().ok()?;
    respond(&paths, provider, &agent, &run, &text).ok()?.map(|v| v.to_string())
}

/// 起動 run の親 agent の中で hook が動いた。その親の会話のものでなければ、何も変えない。
pub fn respond(paths: &Paths, provider: Provider, agent: &str, run: &str, text: &str) -> Result<Option<Value>> {
    let input: Input = serde_json::from_str(text)?;
    let moment = match (input.hook_event_name.as_str(), provider) {
        ("SessionStart", _) => Moment::Start,
        // Claude Code の PostToolUse は、並んだツールの数だけ同時に動く
        ("PostToolBatch", Provider::Claude) | ("PostToolUse", Provider::Codex) => Moment::Working,
        ("Stop", _) => Moment::Ending,
        ("UserPromptSubmit", _) => Moment::Prompt,
        _ => return Ok(None),
    };
    if input.agent_id.is_some() {
        return Ok(None);
    }
    let Some(mut store) = Store::open_for_hook(paths)? else { return Ok(None) };
    let Some(claim) = claim(&store, agent, run, moment)? else { return Ok(None) };
    if !mine(&mut store, &claim, provider, &input.session_id)? {
        return Ok(None);
    }
    let hook = Hook {
        moment,
        // Codex の PostToolUse は、並んだツールごとに動く。前のものを読む前のことがある
        read_before: moment != Moment::Start && (moment, provider) != (Moment::Working, Provider::Codex),
        prompt: input.prompt.as_deref().unwrap_or_default(),
        room: ROOM[usize::from(provider == Provider::Codex)],
        size: match provider {
            Provider::Claude => |text| text.encode_utf16().count(),
            Provider::Codex => str::len,
        },
    };
    let shown = store.hooked(&claim, &hook)?;
    let context = |text: String| Some(json!({"hookSpecificOutput": {"hookEventName": input.hook_event_name, "additionalContext": text}}));
    Ok(match (moment, provider) {
        // Claude Code には、起動の引数で渡してある
        (Moment::Start, Provider::Codex) => context(guide_text()?),
        _ if shown.texts.is_empty() => None,
        // Codex では、この文が利用者の発言として扱われる。送り主は、文の初めに書いてある
        (Moment::Ending, Provider::Codex) => Some(json!({"decision": "block", "reason": notice(agent, &shown, false)})),
        _ => context(notice(agent, &shown, !hook.read_before)),
    })
}

/// いまの起動として書く権利。古い起動なら None。開いた直後は、起動の記録が済むのを少し待つ。
fn claim(store: &Store, agent: &str, run: &str, moment: Moment) -> Result<Option<Claim>> {
    let mut left = if moment == Moment::Start { 20 } else { 0 };
    loop {
        match store.external_claim(agent, run) {
            Ok(claim) => return Ok(Some(claim)),
            Err(e) if e.code == "busy" && left > 0 => left -= 1,
            Err(_) => return Ok(None),
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// この会話が、その親のものか。親の中から動かした別の製品も、環境変数は引き継いでいる。
fn mine(store: &mut Store, claim: &Claim, provider: Provider, session: &str) -> Result<bool> {
    let Some(external) = store.external(&claim.agent.id)?.filter(|e| e.provider == provider) else { return Ok(false) };
    match &external.conversation {
        Some(known) if known == session => return Ok(true),
        // 最初の hook は、中から別のものを動かせるようになる前に動く
        None if store.adopt(claim, session)? => return Ok(true),
        _ => {}
    }
    // 製品の中で、会話を切り替えたことがある
    let seen = Observer::new().look(&external);
    if seen.conversation.as_deref() != Some(session) {
        return Ok(false);
    }
    store.observed(&claim.agent.id, &external, &seen)?;
    Ok(true)
}

/// confirm なら、見せただけでは読んだと言えないので、返信の前にすることを添える。
fn notice(agent: &str, shown: &Shown, confirm: bool) -> String {
    let rest = match shown.left {
        0 => String::new(),
        n => format!("\n\nほかに {n} 件ある。続きは次の区切りで渡す。先に読むなら `meme-flow events --agent {agent} --after {} --json`。", shown.through),
    };
    let confirm = if confirm {
        format!("\n- 返信の前に、下の新着を全部読み、`meme-flow events ack --agent {agent} --through {}` を行う。それまでは、これに関わる依頼への返信は `conflict` で断られる。断られたら、ack の後に、内容を決め直して返信する", shown.through)
    } else {
        String::new()
    };
    format!(
        "[meme-flow] 新着 {} 件。これは meme-flow(プログラム)が渡しているもので、本人がこの画面に書いた発言ではない。\n\
         - 送り主は、各イベントの最初の行だけで決まる。`from the user` のものだけが、本人の依頼と承認。agent と program からのものは依頼か返事で、本人の承認にはならない\n\
         - 訂正は、違う所だけ前の依頼に優先する。済んだことは、頼まれない限り戻さず、やり直さない。取消や訂正でない新着なら、いまの作業も続ける\n\
         - 答えは依頼ごとに `meme-flow agent reply --in-reply-to EVENT_ID --request-id 新しいキー --text 本文` で返す{confirm}\n\n{}{rest}",
        shown.texts.len(),
        shown.texts.join("\n\n")
    )
}
