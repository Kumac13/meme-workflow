//! キーから操作への対応。操作は、同じことをする mflw のコマンドを動かす。

use std::path::PathBuf;

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::model::{Key, Row};

/// キーを押した後にすること。
#[derive(Debug, PartialEq)]
pub enum Act {
    Nothing,
    Move(isize),
    Top,
    Bottom,
    /// 左の下段を送る
    Scroll(isize),
    /// 終わった sub を、出さない / 出す
    Hide,
    /// 右のペインに入る
    Enter,
    Leave,
    Ask(Prompt),
    Write(Draft),
    Run(Job),
    Say(String),
}

/// 左の下に出す、1行の質問。
#[derive(Debug, PartialEq)]
pub struct Prompt {
    pub question: String,
    pub text: String,
    next: Next,
}

/// 答えを受けた後の続き。
#[derive(Clone, Debug, PartialEq)]
enum Next {
    /// y なら動かす
    Sure(Box<Next>),
    Run(Job),
    /// Task の番号。Enter だけなら前回のもの
    Task { what: What, name: String, last: Option<u64> },
    ParentName { project: String },
    ProjectPath,
    ProjectId { path: String },
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum What {
    Talk,
    Renew,
    Request,
}

/// エディタで書くもの。
#[derive(Clone, Debug, PartialEq)]
pub enum Draft {
    Request { name: String, task: Option<u64> },
    NewServer { project: String },
    EditServer { title: String },
}

/// 別のプロセスで動かす mflw。画面を閉じても、最後まで進む。
#[derive(Clone, Debug, PartialEq)]
pub struct Job {
    pub args: Vec<String>,
    pub then: Then,
    /// 渡した下書き。うまくいったら消す。失敗したら、次に同じものを書くときに残っている
    pub draft: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Then {
    Say(String),
    /// 出力をページャで見る
    Page,
    /// 始まった対話に入る
    Talk(String),
}

pub fn job(args: &[&str], then: Then) -> Job {
    Job { args: args.iter().map(|arg| arg.to_string()).collect(), then, draft: None }
}

fn say(text: impl Into<String>) -> Then {
    Then::Say(text.into())
}

fn ask(question: impl Into<String>, next: Next) -> Act {
    Act::Ask(Prompt { question: question.into(), text: String::new(), next })
}

fn sure(question: String, next: Next) -> Act {
    ask(format!("{question} (y/n)"), Next::Sure(Box::new(next)))
}

fn ask_task(what: What, name: &str, last: Option<u64>) -> Act {
    let question = match last {
        Some(id) => format!("Task の番号(Enter だけなら {id}、0 なら Task なし)"),
        None => "Task の番号(Enter だけなら Task なし)".into(),
    };
    ask(question, Next::Task { what, name: name.into(), last })
}

/// 一覧にいるときのキー。
pub fn press(key: KeyEvent, row: Option<&Row>) -> Act {
    if key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
        return Act::Nothing;
    }
    match key.code {
        KeyCode::Char('j') | KeyCode::Down => Act::Move(1),
        KeyCode::Char('k') | KeyCode::Up => Act::Move(-1),
        KeyCode::Char('g') => Act::Top,
        KeyCode::Char('G') => Act::Bottom,
        KeyCode::Char('J') => Act::Scroll(1),
        KeyCode::Char('K') => Act::Scroll(-1),
        KeyCode::Char('h') => Act::Hide,
        KeyCode::Char('q') => Act::Leave,
        KeyCode::Char('N') => ask("Project のフォルダ(絶対パスか ~/ から)", Next::ProjectPath),
        KeyCode::Enter => row.map_or(Act::Nothing, |row| on_row('i', row)),
        KeyCode::Char(letter) => row.map_or(Act::Nothing, |row| on_row(letter, row)),
        _ => Act::Nothing,
    }
}

fn on_row(letter: char, row: &Row) -> Act {
    match (letter, &row.key) {
        ('n', _) if !row.project.is_empty() => ask(format!("{} に足す parent の名前", row.project), Next::ParentName { project: row.project.clone() }),
        ('S', _) if !row.project.is_empty() => Act::Write(Draft::NewServer { project: row.project.clone() }),
        ('n' | 'S', _) => Act::Say("先に Project の行を選ぶ".into()),
        ('i', Key::Parent(_) | Key::Sub(_) | Key::Server(_)) => Act::Enter,
        (_, Key::Parent(name)) => on_parent(letter, name, row),
        ('e', Key::Sub(id)) => Act::Run(job(&["sub", "show", id], Then::Page)),
        ('x', Key::Sub(id)) if row.live => sure(format!("sub「{}」を止める?", row.name), Next::Run(job(&["sub", "stop", id], say("止めた")))),
        (_, Key::Server(title)) => on_server(letter, title, row),
        ('x', Key::Sub(_)) => Act::Say("もう終わっている".into()),
        _ => Act::Nothing,
    }
}

fn on_parent(letter: char, name: &str, row: &Row) -> Act {
    let talking = row.status.starts_with("talking");
    match letter {
        // 動いている対話があれば、そこに入る
        'p' if talking => Act::Enter,
        'p' | 'R' if row.live && !talking => Act::Say(format!("{name} は依頼の作業中。終わるのを待つか、x で止める")),
        'p' => ask_task(What::Talk, name, row.task),
        'R' => sure(format!("{name} の会話を終わらせて、新しく始める?"), Next::Task { what: What::Renew, name: name.into(), last: row.task }),
        's' => ask_task(What::Request, name, row.task),
        'e' => Act::Run(job(&["parent", "show", name], Then::Page)),
        'c' => Act::Run(job(&["context", "show", name], Then::Page)),
        'x' if row.live => sure(format!("{name} を止める?"), Next::Run(job(&["parent", "stop", name], say(format!("{name} を止めた"))))),
        'x' => Act::Say("動いていない".into()),
        _ => Act::Nothing,
    }
}

fn on_server(letter: char, title: &str, row: &Row) -> Act {
    if row.status.contains("stopping") && matches!(letter, 'r' | 'R' | 'x') {
        return Act::Say(format!("{title} が終わるのを待っている"));
    }
    match letter {
        'r' if row.live => Act::Say("もう動いている。起動し直すなら R".into()),
        'r' => Act::Run(job(&["server", "start", title], say(format!("{title} を起動した")))),
        'R' => sure(format!("{title} を起動し直す?"), Next::Run(job(&["server", "restart", title], say(format!("{title} を起動し直した"))))),
        'x' if row.live => sure(format!("{title} を止める?"), Next::Run(job(&["server", "stop", title], say(format!("{title} を止めた"))))),
        'x' => Act::Say("動いていない".into()),
        'e' => Act::Write(Draft::EditServer { title: title.into() }),
        _ => Act::Nothing,
    }
}

/// 質問に答えているときのキー。Ask を返したら、質問を続ける。
pub fn answer(key: KeyEvent, mut prompt: Prompt) -> Act {
    let held = key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
    if let Next::Sure(next) = &prompt.next {
        return match key.code {
            KeyCode::Char('y') if !held => go_on(next.as_ref().clone()),
            _ => Act::Say("やめた".into()),
        };
    }
    match key.code {
        KeyCode::Esc => return Act::Say("やめた".into()),
        KeyCode::Char('c') if held => return Act::Say("やめた".into()),
        KeyCode::Char('u') if held => prompt.text.clear(),
        KeyCode::Char(letter) if !held => prompt.text.push(letter),
        KeyCode::Backspace => {
            prompt.text.pop();
        }
        KeyCode::Enter => return answered(prompt),
        _ => {}
    }
    Act::Ask(prompt)
}

fn go_on(next: Next) -> Act {
    match next {
        Next::Run(job) => Act::Run(job),
        Next::Task { what, name, last } => ask_task(what, &name, last),
        _ => Act::Nothing,
    }
}

fn answered(prompt: Prompt) -> Act {
    let text = prompt.text.trim();
    match &prompt.next {
        Next::Task { what, name, last } => {
            let task = match text {
                "" => *last,
                "0" => None,
                // 読めないときは、書いたものを残して聞き直す
                _ => match text.trim_start_matches('#').parse() {
                    Ok(id) => Some(id),
                    Err(_) => return Act::Ask(prompt),
                },
            };
            with_task(*what, name, task)
        }
        _ if text.is_empty() && !matches!(prompt.next, Next::ProjectId { .. }) => Act::Say("やめた".into()),
        Next::ParentName { project } => Act::Run(job(&["parent", "add", text, "--project", project], say(format!("parent {text} を足した")))),
        Next::ProjectPath => ask("meme-gtd の Project ID(無ければ Enter)", Next::ProjectId { path: text.into() }),
        Next::ProjectId { path } => {
            let mut args = vec!["project", "add", path];
            args.extend((!text.is_empty()).then_some(["--gtd-project", text]).into_iter().flatten());
            Act::Run(job(&args, say("Project を足した")))
        }
        Next::Sure(_) | Next::Run(_) => Act::Nothing,
    }
}

fn with_task(what: What, name: &str, task: Option<u64>) -> Act {
    let id = task.map(|id| id.to_string());
    let run = |command: &str, then| {
        let mut args = vec!["parent", command, name];
        args.extend(id.iter().flat_map(|id| ["--task", id]));
        args.push("--json");
        Act::Run(job(&args, then))
    };
    match what {
        What::Talk => run("open", Then::Talk(name.into())),
        What::Renew => run("new", say(format!("{name} の会話を新しく始めた"))),
        What::Request => Act::Write(Draft::Request { name: name.into(), task }),
    }
}

/// 下段の一番下に出す、その行で使えるキー。
pub fn help(key: Option<&Key>) -> Vec<&'static str> {
    let own: &[&str] = match key {
        Some(Key::Parent(_)) => &["Enter 入る", "p 対話", "s 依頼", "e 報告", "c 渡す文章", "R 入れ替え", "x 止める"],
        Some(Key::Sub(_)) => &["Enter 入る", "e 報告", "x 止める"],
        Some(Key::Server(_)) => &["Enter 出力を読む", "r 起動", "R 起動し直す", "x 止める", "e 登録を直す"],
        Some(Key::Project(_)) => &["n parent を足す", "S server を足す"],
        _ => &[],
    };
    own.iter().copied().chain(["N Project を足す", "h 終わった sub", "J/K 下段を送る", "q 離れる"]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock;
    use crate::tui::model::{rows, tests as model};

    fn key(letter: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(letter), KeyModifiers::NONE)
    }

    fn row(name: &str) -> Row {
        rows(&model::sample(), false, clock::parse(model::NOW).unwrap()).into_iter().find(|r| r.name == name).unwrap()
    }

    /// 文字を続けて押す。`\n` は Enter。
    fn typed(mut act: Act, text: &str) -> Act {
        for letter in text.chars() {
            let Act::Ask(prompt) = act else { panic!("no question is open: {act:?}") };
            act = answer(if letter == '\n' { KeyCode::Enter.into() } else { key(letter) }, prompt);
        }
        act
    }

    fn command(act: Act) -> String {
        let Act::Run(job) = act else { panic!("{act:?}") };
        job.args.join(" ")
    }

    #[test]
    fn a_key_runs_the_same_command_a_person_would_type() {
        let on = |name: &str, letter, text| command(typed(press(key(letter), Some(&row(name))), text));
        assert_eq!(on("api", 'p', "\n"), "parent open api --task 2377 --json");
        assert_eq!(on("api", 'p', "0\n"), "parent open api --json");
        assert_eq!(on("api", 'R', "y12\n"), "parent new api --task 12 --json");
        assert_eq!(on("api", 'e', ""), "parent show api");
        assert_eq!(on("api", 'n', "db\n"), "parent add db --project app");
        assert_eq!(on("app/web", 'r', ""), "server start app/web");
        assert_eq!(on("app/web", 'R', "y"), "server restart app/web");
        assert_eq!(on("app", 'N', "~/work/x\n3\n"), "project add ~/work/x --gtd-project 3");
        assert_eq!(typed(press(key('s'), Some(&row("api"))), "7\n"), Act::Write(Draft::Request { name: "api".into(), task: Some(7) }));
    }

    #[test]
    fn nothing_is_stopped_without_a_yes() {
        let live = Row { live: true, ..row("app/web") };
        assert!(matches!(typed(press(key('x'), Some(&live)), "n"), Act::Say(_)));
        assert!(matches!(typed(press(key('x'), Some(&live)), "\n"), Act::Say(_)));
        assert_eq!(command(typed(press(key('x'), Some(&live)), "y")), "server stop app/web");
        assert!(matches!(press(key('x'), Some(&row("api"))), Act::Say(_)), "nothing is running");
    }

    #[test]
    fn a_running_parent_is_not_talked_to() {
        let running = Row { live: true, status: "running  4m".into(), ..row("api") };
        assert!(matches!(press(key('p'), Some(&running)), Act::Say(_)));
        let talking = Row { status: "talking  4m".into(), ..running };
        assert_eq!(press(key('p'), Some(&talking)), Act::Enter);
        // 読めない番号は、聞き直す
        assert!(matches!(typed(press(key('p'), Some(&row("api"))), "x\n"), Act::Ask(Prompt { text, .. }) if text == "x"));
    }
}
