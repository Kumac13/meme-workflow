//! Claude Code と Codex が自分で書く記録から、会話の名前・モデル・コンテキスト量を読む。読めないものは空にして、画面は止めない。

use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::Value;

use crate::external::Provider;
use crate::external::product::Homes;

/// 会話の記録の末尾から、まずこれだけ読む。
pub(super) const TAIL: u64 = 128 * 1024;
/// コンテキスト量が見つからないときに広げる上限。
pub(super) const TAIL_MAX: u64 = 2 * 1024 * 1024;
const FAMILIES: [&str; 5] = ["fable", "mythos", "opus", "sonnet", "haiku"];

/// 1つの会話について、記録から分かったこと。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Info {
    pub name: String,
    /// モデルの短い名前
    pub model: String,
    /// 直近のコンテキスト量(トークン数)
    pub tokens: u64,
}

/// 会話の記録から読むもの。1行から取れるものも、末尾を読んだ結果も、この形にする。
#[derive(Debug, Clone, Default)]
struct Scan {
    model: String,
    tokens: u64,
    /// ユーザが付けた題
    custom: String,
    /// 自動で付いた題
    ai: String,
}

/// 記録を読む。変わっていない記録は読み直さない。
pub struct Reader {
    homes: Homes,
    claude: HashMap<String, PathBuf>,
    scans: HashMap<PathBuf, ((SystemTime, u64), Scan)>,
}

impl Reader {
    pub fn new(homes: Homes) -> Reader {
        Reader { homes, claude: HashMap::new(), scans: HashMap::new() }
    }

    pub fn read(&mut self, provider: Provider, id: &str) -> Info {
        match provider {
            Provider::Claude => {
                let live = one_line(&self.homes.claude_name(id).unwrap_or_default());
                let scan = self.claude_path(id).map(|p| self.scan(&p, claude_line)).unwrap_or_default();
                // 閉じた会話の名前は、会話の記録に残った題から取る
                let name = [live, scan.custom, scan.ai].into_iter().find(|n| !n.is_empty()).unwrap_or_default();
                Info { name, model: scan.model, tokens: scan.tokens }
            }
            Provider::Codex => {
                let Some((name, model, path)) = self.homes.codex_thread(id) else { return Info::default() };
                let scan = path.map(|p| self.scan(&p, codex_line)).unwrap_or_default();
                Info { name: one_line(&name), model: model_short(&model), tokens: scan.tokens }
            }
        }
    }

    /// 見つけた場所は覚えておく。全部のフォルダを毎回は探さない。
    fn claude_path(&mut self, id: &str) -> Option<PathBuf> {
        if let Some(path) = self.claude.get(id) {
            return Some(path.clone());
        }
        let path = self.homes.transcript(Provider::Claude, id)?;
        self.claude.insert(id.to_string(), path.clone());
        Some(path)
    }

    /// 更新時刻と大きさが前と同じなら、前の結果を返す。
    fn scan(&mut self, path: &Path, read: fn(&[u8]) -> Scan) -> Scan {
        let Some(stamp) = path.metadata().ok().and_then(|m| Some((m.modified().ok()?, m.len()))) else { return Scan::default() };
        let before = self.scans.get(path);
        if let Some((_, scan)) = before.filter(|(at, _)| *at == stamp) {
            return scan.clone();
        }
        let Ok(scan) = scan_tail(path, stamp.1, read) else { return before.map(|(_, scan)| scan.clone()).unwrap_or_default() };
        self.scans.insert(path.to_path_buf(), (stamp, scan.clone()));
        scan
    }
}

/// 末尾の limit バイトにある、切れていない行。
pub(super) fn tail_lines(path: &Path, size: u64, limit: u64) -> std::io::Result<Vec<u8>> {
    let start = size.saturating_sub(limit);
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(start))?;
    let mut tail = vec![];
    file.take(limit).read_to_end(&mut tail)?;
    // 途中から読んだときの最初の行は、切れている
    let whole = if start == 0 { 0 } else { tail.iter().position(|b| *b == b'\n').map_or(tail.len(), |at| at + 1) };
    Ok(tail.split_off(whole))
}

/// 末尾から逆順に見て、直近のものを取る。末尾に無ければ(大きな道具の結果が続いたとき)、読む範囲を広げる。
fn scan_tail(path: &Path, size: u64, read: fn(&[u8]) -> Scan) -> std::io::Result<Scan> {
    let mut limit = TAIL;
    loop {
        let mut out = Scan::default();
        for raw in tail_lines(path, size, limit)?.rsplit(|b| *b == b'\n') {
            let line = read(raw);
            if out.model.is_empty() {
                out.model = line.model;
            }
            if out.tokens == 0 {
                out.tokens = line.tokens;
            }
            if out.custom.is_empty() {
                out.custom = line.custom;
            }
            if out.ai.is_empty() {
                out.ai = line.ai;
            }
        }
        if out.tokens > 0 || limit >= size || limit >= TAIL_MAX {
            return Ok(out);
        }
        limit = (limit * 4).min(TAIL_MAX);
    }
}

fn holds(raw: &[u8], word: &[u8]) -> bool {
    raw.windows(word.len()).any(|w| w == word)
}

/// 本体の assistant の行と、題の行だけを読む。サブエージェントの行(isSidechain)は数えない。
fn claude_line(raw: &[u8]) -> Scan {
    if holds(raw, b"-title\"") {
        let line: Value = serde_json::from_slice(raw).unwrap_or_default();
        let text = |key: &str| one_line(line[key].as_str().unwrap_or_default());
        match line["type"].as_str() {
            Some("custom-title") => return Scan { custom: text("customTitle"), ..Scan::default() },
            Some("ai-title") => return Scan { ai: text("aiTitle"), ..Scan::default() },
            _ => {}
        }
    }
    if !holds(raw, b"\"assistant\"") {
        return Scan::default();
    }
    let line: Value = serde_json::from_slice(raw).unwrap_or_default();
    if line["type"] != "assistant" || line["isSidechain"] == true {
        return Scan::default();
    }
    let usage = &line["message"]["usage"];
    let tokens = ["input_tokens", "cache_creation_input_tokens", "cache_read_input_tokens"].iter().filter_map(|k| usage[*k].as_u64()).fold(0, u64::saturating_add);
    Scan { model: model_short(line["message"]["model"].as_str().unwrap_or_default()), tokens, ..Scan::default() }
}

/// モデルは Codex の DB にあるので読まない。input_tokens は、キャッシュから読んだ分を含む。
fn codex_line(raw: &[u8]) -> Scan {
    if !holds(raw, b"\"token_count\"") {
        return Scan::default();
    }
    let line: Value = serde_json::from_slice(raw).unwrap_or_default();
    let payload = &line["payload"];
    let tokens = if payload["type"] == "token_count" { payload["info"]["last_token_usage"]["input_tokens"].as_u64() } else { None };
    Scan { tokens: tokens.unwrap_or(0), ..Scan::default() }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// claude-opus-5-5 なら opus、gpt-6.2-sol なら sol。系統の名前が無い gpt-5.5 はそのまま。分からなければ空。
fn model_short(model: &str) -> String {
    let text = model.to_lowercase();
    if let Some(name) = FAMILIES.iter().find(|f| text.contains(**f)) {
        return name.to_string();
    }
    let word = |rest: &str| rest.chars().take_while(char::is_ascii_lowercase).collect::<String>();
    if let Some(rest) = text.strip_prefix("claude-") {
        return word(rest);
    }
    let Some(rest) = text.strip_prefix("gpt-") else { return String::new() };
    let version: String = rest.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
    if version.is_empty() {
        return String::new();
    }
    let name = rest[version.len()..].strip_prefix('-').map(word).unwrap_or_default();
    if name.is_empty() { format!("gpt-{version}") } else { name }
}

/// コンテキスト量の短い表記(44k / 214k / 1.2M)。0 なら空。
pub fn format_tokens(tokens: u64) -> String {
    match tokens {
        0 => String::new(),
        1..1000 => tokens.to_string(),
        1000..999_500 => format!("{}k", (tokens + 500) / 1000),
        _ => format!("{:.1}M", tokens as f64 / 1_000_000.0),
    }
}
