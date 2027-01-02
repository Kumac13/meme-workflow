//! meme-gtd を mgtd で読む。いつも AI として呼ぶので、Memo は返らない。

use std::process::Stdio;

use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::config::Project;
use crate::error::{Result, failed};
use crate::process;

/// 題を並べる Article の数
const TITLES: &str = "100";
const PLACE: &str = "現在地";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Task {
    pub id: u64,
    pub title: String,
    pub status: String,
    pub body_md: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub id: u64,
    pub created_by: String,
    updated_at: String,
    pub first_line: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TaskView {
    task: Task,
    comment_index: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Comment {
    body_md: String,
}

#[derive(Deserialize)]
struct CommentView {
    comment: Comment,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Article {
    pub id: u64,
    pub title: Option<String>,
    #[serde(default)]
    pub body_md: String,
}

#[derive(Deserialize)]
struct ArticleView {
    article: Article,
}

#[derive(Default, Deserialize)]
pub struct Articles {
    pub data: Vec<Article>,
    pub total: usize,
}

/// コンテクストに入れる Task。
pub struct Work {
    pub task: Task,
    /// 現在地の Comment の番号と本文
    pub place: Option<(u64, String)>,
    /// 現在地のほかの Comment
    pub others: Vec<Entry>,
}

/// コンテクストに入れる Article。
#[derive(Default)]
pub struct Premises {
    pub full: Vec<Article>,
    /// Project の Article の題
    pub listed: Articles,
}

fn ask<T: DeserializeOwned>(args: &[&str]) -> Result<T> {
    let called = format!("mgtd {}", args.join(" "));
    let mut command = process::command("mgtd");
    let output = command.args(args).arg("--json").env("MGTD_ACTOR", "ai").stdin(Stdio::null()).output();
    let output = output.map_err(|e| failed(format!("Cannot run {called}: {e}. Check: mflw doctor")))?;
    if !output.status.success() {
        let text = String::from_utf8_lossy(&output.stderr).into_owned();
        let reason = text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or("no reason given");
        return Err(failed(format!("{called} failed: {reason}")));
    }
    read(&output.stdout).map_err(|e| failed(format!("Cannot read the output of {called}: {e}")))
}

fn read<T: DeserializeOwned>(bytes: &[u8]) -> serde_json::Result<T> {
    serde_json::from_slice(bytes)
}

pub fn work(task: u64) -> Result<Work> {
    let view: TaskView = ask(&["task", "view", &task.to_string()])?;
    let (place, others) = split(view.comment_index);
    let text = |entry: Entry| ask::<CommentView>(&["task", "comment", "view", &entry.id.to_string()]).map(|view| (entry.id, unheaded(&view.comment.body_md)));
    Ok(Work { task: view.task, place: place.map(text).transpose()?, others })
}

/// 現在地と、ほかの Comment に分ける。現在地が2件あれば、更新の新しいほう。人が書いたものは、現在地とみなさない。
fn split(mut index: Vec<Entry>) -> (Option<Entry>, Vec<Entry>) {
    let places = index.iter().enumerate().filter(|(_, e)| e.created_by == "ai" && e.first_line == PLACE);
    let at = places.max_by(|(_, a), (_, b)| a.updated_at.cmp(&b.updated_at)).map(|(at, _)| at);
    (at.map(|at| index.remove(at)), index)
}

/// 最初の見出しを除いた本文。
fn unheaded(body: &str) -> String {
    let body = body.trim();
    let rest = body.split_once('\n').filter(|(first, _)| first.trim_start_matches('#').trim() == PLACE);
    rest.map_or(body, |(_, rest)| rest.trim()).to_string()
}

pub fn premises(project: &Project) -> Result<Premises> {
    let view = |id: &u64| ask::<ArticleView>(&["article", "view", &id.to_string()]).map(|view| view.article);
    let full = project.articles.iter().map(view).collect::<Result<_>>()?;
    let list = |id: u64| ask(&["article", "list", "--project", &id.to_string(), "--limit", TITLES]);
    Ok(Premises { full, listed: project.gtd_project.map(list).transpose()?.unwrap_or_default() })
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// 実物の mgtd の出力から作った Task と Article。
    pub fn sample() -> (Work, Premises) {
        let view: TaskView = read(include_bytes!("testdata/mgtd/task.json")).unwrap();
        let comment: CommentView = read(include_bytes!("testdata/mgtd/comment.json")).unwrap();
        let article: ArticleView = read(include_bytes!("testdata/mgtd/article.json")).unwrap();
        let (place, others) = split(view.comment_index);
        let place = place.map(|entry| (entry.id, unheaded(&comment.comment.body_md)));
        let listed = read(include_bytes!("testdata/mgtd/articles.json")).unwrap();
        (Work { task: view.task, place, others }, Premises { full: vec![article.article], listed })
    }

    #[test]
    fn the_place_is_the_newest_one_written_by_ai() {
        let (work, premises) = sample();
        assert_eq!((work.task.id, work.task.status.as_str()), (1, "inbox"));
        assert_eq!(work.place, Some((2, "方針はA\n残りは調査".to_string())));
        assert_eq!(work.others.iter().map(|e| e.id).collect::<Vec<_>>(), [1]);
        assert_eq!((premises.full[0].id, premises.listed.total), (3, 2));

        let entry = |id, by: &str, at: &str| Entry { id, created_by: by.into(), updated_at: at.into(), first_line: PLACE.into() };
        let (place, others) = split(vec![entry(1, "ai", "2027-01-02"), entry(2, "ai", "2027-01-01"), entry(3, "human", "2027-01-03")]);
        assert_eq!((place.unwrap().id, others.len()), (1, 2));
        assert_eq!(unheaded("見出しの無い本文\n続き"), "見出しの無い本文\n続き");
    }
}
