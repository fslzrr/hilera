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

use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension};
use serde_json::{Deserializer, Value};

use super::Thread;
use crate::sys::{self, OpenFiles};

/// How long an answer about an active or waiting job is good.
pub const LIVE: Duration = Duration::from_secs(30);
/// How long the title of a finished job is good. The history has many threads.
pub const FINISHED: Duration = Duration::from_secs(10 * 60);
/// No answer stays longer than this.
const MAX_AGE: Duration = Duration::from_secs(60 * 60);
/// If another program locks the T3 Code database, nothing asks it again for this time. Each question
/// waits up to one second, and the history has many threads.
const T3_PAUSE: Duration = Duration::from_secs(10);
/// Session files are large, so a search for the title reads only the end.
const SESSION_END: u64 = 2_000_000;

pub struct Lookup {
    home: PathBuf,
    threads: Cache<(String, String), Title>,
    /// When the T3 Code database was locked.
    t3_locked: Option<Instant>,
    branches: Cache<String, Option<String>>,
    places: Cache<(i32, String), Places>,
}

#[derive(Clone)]
struct Title {
    thread: Option<Thread>,
    /// False if the T3 Code database did not answer. It can know a better title.
    is_sure: bool,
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
            t3_locked: None,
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

    /// Tells if somebody works in this folder. Apps and services do not run in such a folder: their
    /// folder is the main folder, the home folder, or a folder of the system or of their own data.
    pub fn is_work_folder(&self, folder: &str) -> bool {
        let folder = Path::new(folder);
        let is_of_system = ["/System", "/Library", "/Applications", "/usr", "/var/lib"]
            .iter()
            .any(|system| folder.starts_with(system));
        let library = self.home.join("Library");
        folder.parent().is_some()
            && folder != self.home
            && !is_of_system
            && !folder.starts_with(library)
    }

    /// Finds the title of a T3 Code thread, or else of a Claude Code session.
    pub fn thread(&mut self, thread: &str, session: &str, max_age: Duration) -> Option<Thread> {
        if thread.is_empty() && session.is_empty() {
            return None;
        }
        let key = (thread.to_string(), session.to_string());
        let home = &self.home;
        let locked = &mut self.t3_locked;
        let max_age = |title: &Title| {
            if title.is_sure && title.thread.is_some() {
                max_age
            } else {
                max_age.min(LIVE)
            }
        };
        let find = || {
            let t3 = if locked.is_some_and(|since| since.elapsed() < T3_PAUSE) {
                Err(Locked)
            } else {
                let title = t3_title(home, thread);
                *locked = title.is_err().then(Instant::now);
                title
            };
            let is_sure = t3.is_ok();
            let found = |title: Option<String>, app| title.map(|title| Thread { title, app });
            let thread = found(t3.unwrap_or_default(), "T3 Code")
                .or_else(|| found(claude_title(home, session), "Claude Code"));
            Title { thread, is_sure }
        };
        self.threads.get(key, max_age, find).thread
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
                // A Git hook can start the app. Its variables would select the wrong repository.
                for name in [
                    "GIT_DIR",
                    "GIT_WORK_TREE",
                    "GIT_COMMON_DIR",
                    "GIT_INDEX_FILE",
                ] {
                    git.env_remove(name);
                }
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
            // "lsof" can fail. It then gives no folder.
            |places| {
                if places.folder.is_empty() {
                    LIVE
                } else {
                    MAX_AGE
                }
            },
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

/// Another program locks the T3 Code database.
#[derive(Debug)]
struct Locked;

fn t3_title(home: &Path, thread: &str) -> Result<Option<String>, Locked> {
    if thread.is_empty() {
        return Ok(None);
    }
    match ask_t3(home, thread) {
        Ok(title) => Ok(title.filter(|title| !title.is_empty())),
        Err(error) if error.sqlite_error_code() == Some(ErrorCode::DatabaseBusy) => Err(Locked),
        // For example, this computer does not have T3 Code.
        Err(_) => Ok(None),
    }
}

fn ask_t3(home: &Path, thread: &str) -> rusqlite::Result<Option<String>> {
    let path = home.join(".t3/userdata/statev2.sqlite");
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(Duration::from_secs(1))?;
    let query = "select title from orchestration_v2_projection_threads where thread_id = ?";
    let title = db.query_row(query, [thread], |row| row.get::<_, Option<String>>(0));
    Ok(title.optional()?.flatten())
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
    fn apps_and_services_do_not_run_in_a_work_folder() {
        let lookup = Lookup::new("/Users/a".into());
        for folder in ["/Users/a/app", "/private/tmp/render", "/Users/b"] {
            assert!(lookup.is_work_folder(folder), "{folder}");
        }
        let containers = "/Users/a/Library/Containers/com.apple.photoanalysisd/Data";
        for folder in ["", "/", "/Users/a", containers, "/System/Library/A.xpc"] {
            assert!(!lookup.is_work_folder(folder), "{folder}");
        }
    }

    #[test]
    fn an_old_answer_is_not_used() {
        let mut cache = Cache::new();
        assert_eq!(cache.get("a", |_| LIVE, || 1), 1);
        assert_eq!(cache.get("a", |_| LIVE, || 2), 1);
        assert_eq!(cache.get("a", |_| Duration::ZERO, || 3), 3);
    }

    /// Makes all answers older.
    fn age<K, V>(cache: &mut Cache<K, V>, age: Duration) {
        for (found, _) in cache.0.values_mut() {
            *found = Instant::now().checked_sub(age).unwrap();
        }
    }

    #[test]
    fn a_locked_t3_database_is_asked_only_once() {
        let home = tempfile::tempdir().unwrap();
        let data = home.path().join(".t3/userdata");
        let project = home.path().join(".claude/projects/a");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&project).unwrap();
        let line = r#"{"type":"ai-title","aiTitle":"session"}"#;
        fs::write(project.join(format!("{SESSION}.jsonl")), line).unwrap();
        let db = Connection::open(data.join("statev2.sqlite")).unwrap();
        db.execute_batch(
            "create table orchestration_v2_projection_threads (thread_id text, title text);
             insert into orchestration_v2_projection_threads values ('t1', 'one'), ('t2', 'two');
             begin exclusive;",
        )
        .unwrap();
        let mut lookup = Lookup::new(home.path().into());
        let title = |lookup: &mut Lookup, thread, session| {
            let thread = lookup.thread(thread, session, FINISHED);
            thread.map(|thread| thread.title)
        };
        assert_eq!(title(&mut lookup, "t1", ""), None);
        db.execute_batch("commit").unwrap();
        // The database is free again, so an answer would show that the lookup asked it.
        let session = Some("session".to_string());
        assert_eq!(title(&mut lookup, "t2", SESSION), session);
        lookup.t3_locked = Instant::now().checked_sub(T3_PAUSE);
        age(&mut lookup.threads, LIVE);
        assert_eq!(title(&mut lookup, "t1", "").as_deref(), Some("one"));
        assert_eq!(title(&mut lookup, "t2", SESSION).as_deref(), Some("two"));
    }

    #[test]
    fn a_search_without_a_folder_is_repeated_soon() {
        let _guard = crate::test_guard::starts_processes();
        let mut lookup = Lookup::new("/".into());
        let pid = std::process::id() as i32;
        // "lsof" failed for the first process.
        for (name, folder) in [("failed", ""), ("good", "/known")] {
            let places = Places {
                folder: folder.into(),
                ..Places::default()
            };
            let answer = (Instant::now(), places);
            lookup.places.0.insert((pid, name.into()), answer);
        }
        assert_eq!(lookup.places(pid, "failed").folder, "");
        age(&mut lookup.places, LIVE);
        assert_ne!(lookup.places(pid, "failed").folder, "");
        assert_eq!(lookup.places(pid, "good").folder, "/known");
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
        let mut title_after = |time: Duration| {
            age(&mut lookup.threads, time);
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
