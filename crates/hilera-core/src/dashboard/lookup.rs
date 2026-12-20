//! Facts that are not in the queue files: thread titles, branches and the places of a process. Each
//! search takes time, so this keeps the answers.

use std::{
    collections::HashMap,
    fs::{self, File},
    hash::Hash,
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Deserializer, Value};

use super::Thread;
use crate::sys::{self, OpenFiles};

/// How long an answer about an active or waiting job is good.
pub const LIVE: Duration = Duration::from_secs(30);
/// How long the title of a finished job is good. The history has many threads.
pub const FINISHED: Duration = Duration::from_secs(10 * 60);
/// No answer stays longer than this.
const MAX_AGE: Duration = Duration::from_secs(60 * 60);
/// Session files are large, so a search for the title reads only the end.
const SESSION_END: u64 = 2_000_000;

pub struct Lookup {
    home: PathBuf,
    threads: Cache<(String, String), Option<Thread>>,
    branches: Cache<String, Option<String>>,
    places: Cache<(i32, String), Places>,
}

/// What a process tells about its job. This is for a process that the log does not know.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Places {
    pub folder: String,
    /// The Claude Code session, or an empty text.
    pub session: String,
}

impl Lookup {
    pub fn new(home: PathBuf) -> Self {
        Self {
            home,
            threads: Cache::new(),
            branches: Cache::new(),
            places: Cache::new(),
        }
    }

    /// Replaces the home folder with "~".
    pub fn short(&self, text: &str) -> String {
        let home = self.home.to_string_lossy();
        // In a container, the home folder can be "/".
        if home.len() > 1 {
            text.replace(&*home, "~")
        } else {
            text.to_string()
        }
    }

    /// Finds the title of a T3 Code thread, or else of a Claude Code session.
    pub fn thread(&mut self, thread: &str, session: &str, max_age: Duration) -> Option<Thread> {
        if thread.is_empty() && session.is_empty() {
            return None;
        }
        let key = (thread.to_string(), session.to_string());
        let home = &self.home;
        // A locked database gives no title either, so an empty answer gets a new search soon.
        let max_age = |found: &Option<Thread>| match found {
            Some(_) => max_age,
            None => max_age.min(LIVE),
        };
        self.threads.get(key, max_age, || {
            let found = |title: Option<String>, app| title.map(|title| Thread { title, app });
            found(t3_title(home, thread), "T3 Code")
                .or_else(|| found(claude_title(home, session), "Claude Code"))
        })
    }

    pub fn branch(&mut self, folder: &str) -> Option<String> {
        self.branches.get(
            folder.to_string(),
            |_| LIVE,
            || {
                if !Path::new(folder).is_dir() {
                    return None;
                }
                let mut git = Command::new("git");
                git.args(["-C", folder, "branch", "--show-current"]);
                let (_, branch) = sys::output(&mut git).ok()?;
                Some(branch.trim().to_string()).filter(|branch| !branch.is_empty())
            },
        )
    }

    /// `name` is the name or the command of the process. The system can give the number of a process
    /// to another process later, and the name then tells them apart.
    pub fn places(&mut self, pid: i32, name: &str) -> Places {
        self.places.get(
            (pid, name.to_string()),
            |_| MAX_AGE,
            || {
                let OpenFiles { folder, outputs } = sys::open_files(pid);
                let session = [&folder].into_iter().chain(&outputs);
                let session = session.filter_map(|path| session_in(path)).next_back();
                Places {
                    session: session.unwrap_or_default().to_string(),
                    folder,
                }
            },
        )
    }
}

/// The Claude Code session in the path of a temporary file: ".../claude-501/<project>/<session>/...".
fn session_in(path: &str) -> Option<&str> {
    let parts: Vec<_> = path.split('/').collect();
    parts.windows(4).find_map(|part| {
        let user = part[0].strip_prefix("claude-")?;
        let is_session =
            part[2].len() == 36 && part[2].bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
        let is_user = !user.is_empty() && user.bytes().all(|b| b.is_ascii_digit());
        (is_user && is_session).then_some(part[2])
    })
}

fn t3_title(home: &Path, thread: &str) -> Option<String> {
    if thread.is_empty() {
        return None;
    }
    let path = home.join(".t3/userdata/statev2.sqlite");
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    db.busy_timeout(Duration::from_secs(1)).ok()?;
    let query = "select title from orchestration_v2_projection_threads where thread_id = ?";
    let title = db.query_row(query, [thread], |row| row.get::<_, Option<String>>(0));
    title.optional().ok()??.filter(|title| !title.is_empty())
}

fn claude_title(home: &Path, session: &str) -> Option<String> {
    if session.is_empty() || session.contains('/') {
        return None;
    }
    let projects = fs::read_dir(home.join(".claude/projects")).ok()?;
    projects
        .flatten()
        .filter_map(|project| read_end(&project.path().join(format!("{session}.jsonl"))).ok())
        .find_map(|text| last_title(&text))
}

fn read_end(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let length = file.metadata()?.len();
    file.seek(SeekFrom::Start(length.saturating_sub(SESSION_END)))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// The last title in a session file. A title from the user comes before a title from the model.
fn last_title(text: &str) -> Option<String> {
    [
        r#""type":"custom-title","customTitle":"#,
        r#""type":"ai-title","aiTitle":"#,
    ]
    .iter()
    .find_map(|key| {
        text.rmatch_indices(key).find_map(|(at, _)| {
            let rest = &text[at + key.len()..];
            let value = Deserializer::from_str(rest).into_iter::<Value>().next()?;
            let title = value.ok()?.as_str()?.to_string();
            (!title.is_empty()).then_some(title)
        })
    })
}

/// Answers with the time of the search.
struct Cache<K, V>(HashMap<K, (Instant, V)>);

impl<K: Hash + Eq, V: Clone> Cache<K, V> {
    fn new() -> Self {
        Self(HashMap::new())
    }

    /// Gives the known answer, or finds a new one. `max_age` tells how long an answer is good.
    fn get(&mut self, key: K, max_age: impl Fn(&V) -> Duration, find: impl FnOnce() -> V) -> V {
        if let Some((found, value)) = self.0.get(&key)
            && found.elapsed() < max_age(value)
        {
            return value.clone();
        }
        let value = find();
        self.0.retain(|_, (found, _)| found.elapsed() < MAX_AGE);
        self.0.insert(key, (Instant::now(), value.clone()));
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = "53d607ca-4485-4ca3-9306-19574d1310de";

    #[test]
    fn the_title_of_a_t3_thread_comes_first() {
        let home = tempfile::tempdir().unwrap();
        let data = home.path().join(".t3/userdata");
        let project = home.path().join(".claude/projects/a");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&project).unwrap();
        let db = Connection::open(data.join("statev2.sqlite")).unwrap();
        db.execute_batch(
            "create table orchestration_v2_projection_threads (thread_id text, title text);
             insert into orchestration_v2_projection_threads values ('t1', 'From T3');",
        )
        .unwrap();
        let line = r#"{"type":"ai-title","aiTitle":"From \"Claude\"","sessionId":"s"}"#;
        fs::write(project.join(format!("{SESSION}.jsonl")), line).unwrap();

        let mut lookup = Lookup::new(home.path().into());
        let mut title = |thread, session| {
            let found = lookup.thread(thread, session, LIVE)?;
            Some((found.title, found.app))
        };
        assert_eq!(title("t1", SESSION), Some(("From T3".into(), "T3 Code")));
        let claude = Some(("From \"Claude\"".into(), "Claude Code"));
        assert_eq!(title("unknown", SESSION), claude);
        assert_eq!(title("", SESSION), claude);
        assert_eq!(title("unknown", "unknown"), None);
        assert_eq!(title("", ""), None);
    }

    #[test]
    fn the_last_title_wins_and_the_title_of_the_user_comes_first() {
        let ai = |title: &str| format!("{{\"type\":\"ai-title\",\"aiTitle\":\"{title}\"}}\n");
        let text = ai("one") + &ai("two");
        assert_eq!(last_title(&text).unwrap(), "two");
        // The app writes the last line at this moment.
        let cut = format!("{text}{{\"type\":\"ai-title\",\"aiTitle\":\"thr");
        assert_eq!(last_title(&cut).unwrap(), "two");
        let custom = "{\"type\":\"custom-title\",\"customTitle\":\"mine\"}\n";
        assert_eq!(last_title(&(custom.to_string() + &text)).unwrap(), "mine");
        assert_eq!(last_title("{}"), None);
    }

    #[test]
    fn the_session_in_a_path() {
        let path = format!("/private/tmp/claude-501/-Users-a/{SESSION}/tasks/b.output");
        assert_eq!(session_in(&path), Some(SESSION));
        for other in [
            format!("/tmp/claude-501/{SESSION}/tasks"),
            format!("/tmp/claude-x/-Users-a/{SESSION}/tasks"),
            format!("/tmp/claude-501/-Users-a/{SESSION}"),
            "/dev/null".into(),
        ] {
            assert_eq!(session_in(&other), None, "{other}");
        }
    }

    #[test]
    fn the_branch_of_a_folder() {
        let _guard = crate::test_guard::starts_processes();
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().to_str().unwrap();
        let mut lookup = Lookup::new("/".into());
        assert_eq!(lookup.branch("/does/not/exist"), None);
        let mut git = Command::new("git");
        git.args(["init", "-q", "-b", "a-branch", folder]);
        assert!(git.status().unwrap().success());
        assert_eq!(lookup.branch(folder).as_deref(), Some("a-branch"));
    }

    #[test]
    fn the_home_folder_is_a_tilde() {
        let lookup = Lookup::new("/Users/a".into());
        assert_eq!(lookup.short("sh /Users/a/x /Users/a/y"), "sh ~/x ~/y");
        assert_eq!(Lookup::new("/".into()).short("/a/b"), "/a/b");
    }

    #[test]
    fn an_old_answer_is_not_used() {
        let mut cache = Cache::new();
        assert_eq!(cache.get("a", |_| LIVE, || 1), 1);
        assert_eq!(cache.get("a", |_| LIVE, || 2), 1);
        assert_eq!(cache.get("a", |_| Duration::ZERO, || 3), 3);
    }

    #[test]
    fn a_search_without_a_title_is_repeated_soon() {
        let home = tempfile::tempdir().unwrap();
        let mut lookup = Lookup::new(home.path().into());
        assert_eq!(lookup.thread("", SESSION, FINISHED), None);
        let project = home.path().join(".claude/projects/a");
        fs::create_dir_all(&project).unwrap();
        let line = r#"{"type":"ai-title","aiTitle":"new"}"#;
        fs::write(project.join(format!("{SESSION}.jsonl")), line).unwrap();
        let mut title_after = |age: Duration| {
            for (found, _) in lookup.threads.0.values_mut() {
                *found = Instant::now().checked_sub(age).unwrap();
            }
            let thread = lookup.thread("", SESSION, FINISHED);
            thread.map(|thread| thread.title)
        };
        assert_eq!(title_after(LIVE / 2), None);
        assert_eq!(title_after(LIVE).as_deref(), Some("new"));
        fs::remove_dir_all(&project).unwrap();
        assert_eq!(title_after(LIVE).as_deref(), Some("new"), "a title stays");
        assert_eq!(title_after(FINISHED), None);
    }
}
