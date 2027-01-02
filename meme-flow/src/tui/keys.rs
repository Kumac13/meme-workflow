//! キーから操作への対応。操作は、同じことをする mflw のコマンドを動かす。

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::borrow::Target;
use super::model::{Key, Row};

/// キーを押した後にすること。
#[derive(Debug, PartialEq)]
pub enum Act {
    Nothing,
    Move(isize),
    /// 隣の Project へ移る
    Project(isize),
    /// 右のペインに入る
    Enter,
    Leave,
    Ask(Prompt),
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
    Sure(Job),
    SlotName { project: String },
    Task { slot: String },
    ProjectPath,
}

/// 別のプロセスで動かす mflw。画面を閉じても、最後まで進む。
#[derive(Clone, Debug, PartialEq)]
pub struct Job {
    pub args: Vec<String>,
    /// 操作する slot か server。同じものには、続けて動かさない
    pub on: String,
    pub then: Then,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Then {
    Say(String),
    /// 始まった slot の対話に入る
    Talk,
}

fn job(args: &[&str], on: &str, then: Then) -> Job {
    Job { args: args.iter().map(|arg| arg.to_string()).collect(), on: on.into(), then }
}

fn say(text: impl Into<String>) -> Then {
    Then::Say(text.into())
}

fn ask(question: impl Into<String>, next: Next) -> Act {
    Act::Ask(Prompt { question: question.into(), text: String::new(), next })
}

fn sure(question: String, job: Job) -> Act {
    ask(format!("{question} (y/n)"), Next::Sure(job))
}

/// 一覧にいるときのキー。
pub fn press(key: KeyEvent, row: Option<&Row>) -> Act {
    if key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) {
        return match key.code {
            KeyCode::Char('j') if key.modifiers == KeyModifiers::CONTROL => Act::Project(1),
            KeyCode::Char('k') if key.modifiers == KeyModifiers::CONTROL => Act::Project(-1),
            _ => Act::Nothing,
        };
    }
    match key.code {
        KeyCode::Char('j') | KeyCode::Down => Act::Move(1),
        KeyCode::Char('k') | KeyCode::Up => Act::Move(-1),
        KeyCode::Char('q') => Act::Leave,
        KeyCode::Char('N') => ask("Project folder (absolute path or ~/...)", Next::ProjectPath),
        KeyCode::Enter => row.map_or(Act::Nothing, |row| on_row('i', row)),
        KeyCode::Char(letter) => row.map_or(Act::Nothing, |row| on_row(letter, row)),
        _ => Act::Nothing,
    }
}

fn on_row(letter: char, row: &Row) -> Act {
    match (letter, &row.key) {
        ('n', _) if row.project.is_empty() => Act::Say("Select a project first".into()),
        ('n', _) => ask(format!("Name of the new slot in {}", row.project), Next::SlotName { project: row.project.clone() }),
        (_, Key::Slot(name)) => on_slot(letter, name, row),
        (_, Key::Server(title)) => on_server(letter, title, row),
        _ => Act::Nothing,
    }
}

fn on_slot(letter: char, name: &str, row: &Row) -> Act {
    let renew = || job(&["slot", "renew", name], name, say(format!("Started a new conversation in {name}")));
    match letter {
        'i' if row.live && row.target != Target::Nothing => Act::Enter,
        'i' => Act::Run(job(&["slot", "open", name, "--json"], name, Then::Talk)),
        'r' | 'R' if row.live => sure(format!("End the conversation of {name} and start a new one?"), renew()),
        'r' | 'R' => Act::Run(renew()),
        't' => {
            let restart = if row.live { ". The conversation starts anew" } else { "" };
            ask(format!("Task ID for {name} (0: none){restart}"), Next::Task { slot: name.into() })
        }
        'x' if row.live => sure(format!("Stop the conversation of {name}?"), job(&["slot", "stop", name], name, say(format!("Stopped {name}")))),
        'x' => Act::Say("Not running".into()),
        'D' => sure(format!("Remove the slot {name}? Its records and worktree stay."), job(&["slot", "close", name], name, say(format!("Removed {name}")))),
        _ => Act::Nothing,
    }
}

fn on_server(letter: char, title: &str, row: &Row) -> Act {
    match letter {
        'i' if row.target == Target::Nothing => Act::Say("No output yet. Start it with r".into()),
        'i' => Act::Enter,
        'r' if row.live => Act::Say("Already running. Restart it with R".into()),
        'r' => Act::Run(job(&["server", "start", title], title, say(format!("Started {title}")))),
        'R' => sure(format!("Restart {title}?"), job(&["server", "restart", title], title, say(format!("Restarted {title}")))),
        'x' if row.live => sure(format!("Stop {title}?"), job(&["server", "stop", title], title, say(format!("Stopped {title}")))),
        'x' => Act::Say("Not running".into()),
        _ => Act::Nothing,
    }
}

/// 質問に答えているときのキー。Ask を返したら、質問を続ける。
pub fn answer(key: KeyEvent, mut prompt: Prompt) -> Act {
    let held = key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
    if let Next::Sure(job) = prompt.next {
        return if key.code == KeyCode::Char('y') && !held { Act::Run(job) } else { Act::Say("Cancelled".into()) };
    }
    match key.code {
        KeyCode::Esc => return Act::Say("Cancelled".into()),
        KeyCode::Char('c') if held => return Act::Say("Cancelled".into()),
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

fn answered(prompt: Prompt) -> Act {
    let text = prompt.text.trim();
    if text.is_empty() {
        return Act::Say("Cancelled".into());
    }
    match &prompt.next {
        // `--` の後ろに置いて、`-` で始まる答えを、引数の名前と読ませない
        Next::SlotName { project } => Act::Run(job(&["slot", "new", "--json", "--project", project, "--", text], text, Then::Talk)),
        Next::Task { slot } => match text.trim_start_matches('#').parse::<u64>() {
            Ok(id) => {
                let done = if id == 0 { format!("{slot} has no Task now") } else { format!("{slot} is on Task {id}") };
                Act::Run(job(&["slot", "task", slot, &id.to_string()], slot, say(done)))
            }
            // 読めないときは、書いたものを残して聞き直す
            Err(_) => Act::Ask(prompt),
        },
        Next::ProjectPath => Act::Run(job(&["project", "add", "--", text], text, say("Added the project. Set its model in the config before you make a slot"))),
        Next::Sure(_) => Act::Nothing,
    }
}

/// 一番下に出す、その行で使えるキー。
pub fn help(key: Option<&Key>) -> Vec<&'static str> {
    let own: &[&str] = match key {
        Some(Key::Slot(_)) => &["Enter: talk", "r: new talk", "t: Task", "x: stop", "D: remove", "n: new slot"],
        Some(Key::Server(_)) => &["Enter: read output", "r: start", "R: restart", "x: stop", "n: new slot"],
        Some(Key::Project(_)) => &["n: new slot"],
        _ => &[],
    };
    own.iter().copied().chain(["N: add project", "C-j/C-k: next/prev project", "C-q: back to list", "q: leave"]).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock;
    use crate::tui::model::{rows, tests as model};

    fn key(letter: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(letter), KeyModifiers::NONE)
    }

    fn row(wanted: Key) -> Row {
        rows(&model::sample(), clock::parse(model::NOW).unwrap()).into_iter().find(|r| r.key == wanted).unwrap()
    }

    /// web は動いている。api は動いていない。
    fn slot(name: &str) -> Row {
        row(Key::Slot(name.into()))
    }

    fn server() -> Row {
        row(Key::Server("app/web".into()))
    }

    /// 文字を続けて押す。`\n` は Enter。
    fn typed(row: &Row, letter: char, text: &str) -> Act {
        text.chars().fold(press(key(letter), Some(row)), |act, letter| {
            let Act::Ask(prompt) = act else { panic!("no question is open: {act:?}") };
            answer(if letter == '\n' { KeyCode::Enter.into() } else { key(letter) }, prompt)
        })
    }

    fn command(act: Act) -> String {
        let Act::Run(job) = act else { panic!("{act:?}") };
        job.args.join(" ")
    }

    #[test]
    fn a_key_runs_the_same_command_a_person_would_type() {
        let on = |row: Row, letter, text| command(typed(&row, letter, text));
        assert_eq!(on(slot("api"), 'i', ""), "slot open api --json");
        assert_eq!(on(slot("api"), 'n', "db\n"), "slot new --json --project app -- db");
        assert_eq!(on(slot("api"), 't', "#12\n"), "slot task api 12");
        assert_eq!(on(slot("web"), 'D', "y"), "slot close web");
        assert_eq!(on(server(), 'r', ""), "server start app/web");
        assert_eq!(on(server(), 'R', "y"), "server restart app/web");
        assert_eq!(on(slot("api"), 'N', "~/work/x\n"), "project add -- ~/work/x");
    }

    #[test]
    fn a_running_conversation_is_entered_and_never_ended_without_a_yes() {
        let web = slot("web");
        assert_eq!(typed(&web, 'i', ""), Act::Enter);
        for letter in ['r', 'R', 'x', 'D'] {
            assert!(matches!(typed(&web, letter, "n"), Act::Say(_)) && matches!(typed(&web, letter, "\n"), Act::Say(_)), "{letter}");
        }
        assert_eq!([command(typed(&web, 'r', "y")), command(typed(&web, 'x', "y"))], ["slot renew web", "slot stop web"]);
        // 動いていなければ、聞かずに始める
        assert_eq!(command(typed(&slot("api"), 'r', "")), "slot renew api");
        assert!(matches!(typed(&slot("api"), 'x', ""), Act::Say(_)));
    }

    #[test]
    fn an_answer_that_cannot_be_used_is_asked_again_or_dropped() {
        assert!(matches!(typed(&slot("api"), 't', "x\n"), Act::Ask(Prompt { text, .. }) if text == "x"));
        assert!(matches!(typed(&slot("api"), 't', "\n"), Act::Say(_)) && matches!(typed(&row(Key::Servers), 'n', ""), Act::Say(_)));
    }

    #[test]
    fn control_j_and_k_move_between_projects() {
        let held = |letter| press(KeyEvent::new(KeyCode::Char(letter), KeyModifiers::CONTROL), None);
        assert_eq!([held('j'), held('k'), held('n')], [Act::Project(1), Act::Project(-1), Act::Nothing]);
    }
}
