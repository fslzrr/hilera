//! A job as the dashboard shows it.

use std::{borrow::Cow, sync::LazyLock};

use regex_lite::Regex;

use super::duration;
use crate::End;

/// A job of any state, with the facts that the log does not have.
#[derive(Debug, Clone, PartialEq)]
pub struct JobView {
    /// The name of the ticket. It is different for each job.
    pub id: String,
    pub pid: Option<i32>,
    pub name: String,
    pub low: bool,
    /// No other job runs beside it.
    pub exclusive: bool,
    pub job_type: JobType,
    /// The folder of the job. The home folder is "~".
    pub folder: String,
    /// The command with its arguments. The home folder is "~".
    pub command: String,
    /// The folder with its full path, for the clipboard.
    pub full_folder: String,
    /// The command with the full paths, for the clipboard. Its arguments have quotes where a shell
    /// needs them.
    pub shell_command: String,
    /// The Git branch of the folder. The dashboard looks for it only for active and waiting jobs.
    pub branch: Option<String>,
    pub thread: Option<Thread>,
    /// Each time is in seconds since 1970.
    pub queued: f64,
    pub started: Option<f64>,
    pub ended: Option<End>,
    /// The expected run time in seconds. Only active and waiting jobs have it.
    pub expected: Option<f64>,
}

/// The conversation that started a job.
#[derive(Debug, Clone, PartialEq)]
pub struct Thread {
    pub title: String,
    pub app: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Passed,
    Failed(Option<i64>),
    Stopped,
    CanceledBeforeStart,
    /// The log has no end for the job, and its process is gone.
    Lost,
}

impl Outcome {
    pub fn is_bad(self) -> bool {
        matches!(self, Self::Failed(_) | Self::Lost)
    }

    pub fn text(self) -> String {
        match self {
            Self::Passed => "Passed".into(),
            Self::Failed(Some(code)) => format!("Failed (exit {code})"),
            Self::Failed(None) => "Failed".into(),
            Self::Stopped => "Stopped".into(),
            Self::CanceledBeforeStart => "Canceled before start".into(),
            Self::Lost => "Lost: killed or computer restarted".into(),
        }
    }
}

/// The type of a job. It comes from the name of the job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobType {
    Release,
    Art,
    Review,
    FullCheck,
    Check,
    Probe,
    Test,
    Other,
}

/// The first rule that fits wins. The name is in lower case.
static RULES: LazyLock<[(JobType, Regex); 7]> = LazyLock::new(|| {
    [
        (JobType::Release, r"testflight|app store"),
        (JobType::Art, r"\bart\b|render"),
        (JobType::Review, r"^(fer-\d+ )?review\b"),
        (JobType::FullCheck, r"^(fer-\d+ )?full check"),
        (
            JobType::Check,
            r"check before push|then the (full )?check|the new check|^fer-\d+ check\b",
        ),
        (
            JobType::Probe,
            r"probe|sample|record|reproduce|find |map |measure|show the|start \d+ of|scroll|repeat|proof|starts? of",
        ),
        (JobType::Test, r"test|audit|snapshot"),
    ]
    .map(|(job_type, rule)| (job_type, Regex::new(rule).expect("the rule is valid")))
});

impl JobType {
    pub fn of(name: &str, command: &str) -> Self {
        let name = name.to_lowercase();
        match RULES.iter().find(|(_, rule)| rule.is_match(&name)) {
            Some((job_type, _)) => *job_type,
            None if command.contains("check-before-push") => Self::Check,
            None => Self::Other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Release => "TestFlight",
            Self::Art => "Art",
            Self::Review => "Review",
            Self::FullCheck => "Full check",
            Self::Check => "Check",
            Self::Probe => "Probe",
            Self::Test => "Tests",
            Self::Other => "Other",
        }
    }
}

static TICKET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^FER-\d+").unwrap());
static TIME_NOTE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s*\([^()]*\bmin\)").unwrap());
static REVIEW: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^review( of)? PR").unwrap());
static CODE_NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z]+[A-Z_]").unwrap());

impl JobView {
    /// The Linear issue at the start of the name, or an empty text.
    pub fn ticket(&self) -> &str {
        TICKET.find(&self.name).map_or("", |found| found.as_str())
    }

    /// The name without the issue, the type and the time note, because the window shows these in
    /// other places.
    pub fn title(&self) -> String {
        let rest = self.name[self.ticket().len()..].trim();
        let rest = TIME_NOTE.replace(rest, "");
        let rest = rest.strip_prefix("art: ").unwrap_or(&rest);
        let rest = REVIEW.replace(rest, "PR");
        let mut chars = rest.chars();
        match chars.next() {
            None => self.name.clone(),
            // The name of a function or a file stays as it is.
            Some(_) if CODE_NAME.is_match(&rest) => rest.into_owned(),
            Some(first) => first.to_uppercase().chain(chars).collect(),
        }
    }

    /// The priority, "Exclusive", the issue and the thread in one line.
    pub fn subtitle(&self) -> String {
        let ticket = self.ticket();
        let thread = self.thread.as_ref().map(|thread| {
            if ticket.is_empty() {
                thread.title.clone()
            } else {
                thread.title.replacen(&format!("{ticket} "), "", 1)
            }
        });
        let parts = [
            self.low.then(|| "Low priority".to_string()),
            self.exclusive.then(|| "Exclusive".to_string()),
            Some(ticket.to_string()),
            thread,
        ];
        let parts: Vec<_> = parts
            .into_iter()
            .flatten()
            .filter(|part| !part.is_empty())
            .collect();
        if parts.is_empty() {
            "Thread not known".into()
        } else {
            parts.join(" · ")
        }
    }

    /// The thread with the name of its app.
    pub fn thread_text(&self) -> String {
        thread_text(self.thread.as_ref())
    }

    /// The result of a job that does not wait or run.
    pub fn outcome(&self) -> Outcome {
        match self.ended {
            None => Outcome::Lost,
            Some(_) if self.started.is_none() => Outcome::CanceledBeforeStart,
            Some(end) if end.stopped => Outcome::Stopped,
            Some(End { code: Some(0), .. }) => Outcome::Passed,
            Some(end) => Outcome::Failed(end.code),
        }
    }

    /// The time that the active job still needs, for example "about 5 min left".
    pub fn time_left(&self, now: f64) -> String {
        let ran = now - self.started.unwrap_or(now);
        match self.expected.map(|time| time - ran) {
            None => "usual time not known".into(),
            Some(left) if left > 0.0 => format!("about {} left", duration(left)),
            Some(_) => "longer than usual".into(),
        }
    }

    /// The time from the start to the end, in seconds.
    pub fn run_time(&self) -> Option<f64> {
        Some(self.ended?.time - self.started?)
    }

    /// The time that the list of finished jobs uses for the order.
    pub(super) fn last_time(&self) -> f64 {
        self.ended
            .map(|end| end.time)
            .or(self.started)
            .unwrap_or(self.queued)
    }
}

/// Words that bash or zsh do not read as a program at the start of a command. With quotes, they do.
const KEYWORDS: [&str; 21] = [
    "case",
    "coproc",
    "do",
    "done",
    "elif",
    "else",
    "end",
    "esac",
    "fi",
    "for",
    "foreach",
    "function",
    "if",
    "in",
    "nocorrect",
    "repeat",
    "select",
    "then",
    "time",
    "until",
    "while",
];

/// Joins the arguments, so that a shell reads the same arguments again.
pub(super) fn shell_command(arguments: &[String]) -> String {
    let mut words: Vec<_> = arguments.iter().map(|word| quoted(word)).collect();
    if let Some(program) = words.first_mut()
        && KEYWORDS.contains(&&**program)
    {
        *program = format!("'{program}'").into();
    }
    words.join(" ")
}

fn quoted(word: &str) -> Cow<'_, str> {
    // "=" can start an expansion in zsh, or an assignment, but not in an option.
    let is_option = word.starts_with('-');
    let is_plain =
        |c: char| c.is_ascii_alphanumeric() || "_-./:@%+,".contains(c) || (c == '=' && is_option);
    if !word.is_empty() && word.chars().all(is_plain) {
        word.into()
    } else {
        format!("'{}'", word.replace('\'', r"'\''")).into()
    }
}

pub(super) fn thread_text(thread: Option<&Thread>) -> String {
    thread.map_or("Thread not known".into(), |thread| {
        format!("{} ({})", thread.title, thread.app)
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn view(name: &str) -> JobView {
        JobView {
            id: name.into(),
            pid: None,
            name: name.into(),
            low: false,
            exclusive: false,
            job_type: JobType::of(name, ""),
            folder: String::new(),
            command: String::new(),
            full_folder: String::new(),
            shell_command: String::new(),
            branch: None,
            thread: None,
            queued: 0.0,
            started: None,
            ended: None,
            expected: None,
        }
    }

    #[test]
    fn a_shell_reads_the_same_arguments_again() {
        let words = |words: &[&str]| words.iter().map(|w| w.to_string()).collect::<Vec<_>>();
        let plain = words(&["sh", "/Users/a/run.sh", "--only=a,b"]);
        assert_eq!(shell_command(&plain), "sh /Users/a/run.sh --only=a,b");
        let script = words(&["sh", "-c", "echo a; b"]);
        assert_eq!(shell_command(&script), "sh -c 'echo a; b'");
        // The program, and not the keyword of the shell.
        let time = words(&["time", "-l", "time"]);
        assert_eq!(shell_command(&time), "'time' -l time");
        // zsh would replace this with the path of "ls".
        assert_eq!(shell_command(&words(&["echo", "=ls"])), "echo '=ls'");

        let hard = words(&[
            "", "it's", "a  b", "$HOME", "~", "a\nb", "A=b", "é", r"\", "*",
        ]);
        let program = words(&["printf", "%s\\0"]);
        let command = shell_command(&[program, hard.clone()].concat());
        let output = std::process::Command::new("sh")
            .args(["-c", &command])
            .output()
            .unwrap();
        let output = String::from_utf8(output.stdout).unwrap();
        let read: Vec<_> = output.split_terminator('\0').collect();
        assert_eq!(read, hard, "{command}");
    }

    #[test]
    fn a_shell_reads_a_keyword_as_a_program() {
        let keywords = [
            "case", "do", "done", "elif", "else", "esac", "fi", "for", "if", "in", "then", "until",
            "while", "{", "}", "!",
        ];
        for keyword in keywords {
            let command = shell_command(&[keyword.to_string()]);
            let output = std::process::Command::new("/bin/sh")
                .args(["-c", &command])
                .env("PATH", "/does/not/exist")
                .output()
                .unwrap();
            // The shell looked for a program. A keyword gives a syntax error.
            assert_eq!(output.status.code(), Some(127), "{command}: {output:?}");
        }
    }

    #[test]
    fn the_type_comes_from_the_name() {
        let cases = [
            ("FER-1 TestFlight build", JobType::Release),
            ("FER-245 art: knee_back", JobType::Art),
            ("FER-2 start of the app", JobType::Probe),
            ("FER-1 review of PR 5", JobType::Review),
            ("Preview tests", JobType::Test),
            ("FER-1 full check", JobType::FullCheck),
            ("full check", JobType::FullCheck),
            ("FER-1 check the build", JobType::Check),
            ("Unit tests", JobType::Test),
            ("FER-255 build", JobType::Other),
        ];
        for (name, job_type) in cases {
            assert_eq!(JobType::of(name, ""), job_type, "{name}");
        }
        assert_eq!(
            JobType::of("FER-1 push", "bash check-before-push.sh"),
            JobType::Check
        );
    }

    #[test]
    fn the_title_leaves_out_what_the_window_shows_elsewhere() {
        let cases = [
            ("FER-245 art: knee_back", "knee_back"),
            ("FER-1 review of PR 5", "PR 5"),
            ("FER-1 review the plan", "Review the plan"),
            ("FER-1 unit tests (about 4 min)", "Unit tests"),
            ("FER-1 tests (2 runs)", "Tests (2 runs)"),
            ("FER-1", "FER-1"),
            ("écran", "Écran"),
            ("", ""),
        ];
        for (name, title) in cases {
            assert_eq!(view(name).title(), title, "{name}");
        }
    }

    #[test]
    fn the_subtitle_has_the_priority_the_issue_and_the_thread() {
        let mut job = view("FER-1 tests");
        assert_eq!(job.subtitle(), "FER-1");
        job.low = true;
        job.thread = Some(Thread {
            title: "FER-1 Fix the list".into(),
            app: "T3 Code",
        });
        assert_eq!(job.subtitle(), "Low priority · FER-1 · Fix the list");
        job.low = false;
        job.exclusive = true;
        assert_eq!(job.subtitle(), "Exclusive · FER-1 · Fix the list");
        assert_eq!(job.thread_text(), "FER-1 Fix the list (T3 Code)");
        assert_eq!(view("tests").subtitle(), "Thread not known");
    }

    #[test]
    fn outcomes() {
        let outcome = |started, ended: Option<(Option<i64>, bool)>| {
            let mut job = view("a job");
            job.started = started;
            job.ended = ended.map(|(code, stopped)| End {
                time: 9.0,
                code,
                stopped,
                used: None,
            });
            job.outcome()
        };
        assert_eq!(outcome(Some(1.0), None), Outcome::Lost);
        let canceled = outcome(None, Some((Some(143), true)));
        assert_eq!(canceled, Outcome::CanceledBeforeStart);
        assert_eq!(
            outcome(Some(1.0), Some((Some(143), true))),
            Outcome::Stopped
        );
        assert_eq!(outcome(Some(1.0), Some((Some(0), false))), Outcome::Passed);
        let failed = outcome(Some(1.0), Some((Some(2), false)));
        assert_eq!(failed, Outcome::Failed(Some(2)));
        assert_eq!(failed.text(), "Failed (exit 2)");
        assert!(failed.is_bad() && !canceled.is_bad());
    }
}
