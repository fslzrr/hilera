use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::PathBuf,
    time::Duration,
};

use serde_json::Value;

use crate::{
    Used,
    events::{self, Event},
    sys,
};

/// The number of earlier runs that an estimate needs.
const MIN_RUNS: usize = 3;
/// Programs that only start another program.
const STARTERS: [&str; 6] = ["bash", "sh", "zsh", "nice", "env", "caffeinate"];

/// The jobs in the event log. Keep this value and call `refresh` again: it then reads only the new
/// lines.
pub struct History {
    log: PathBuf,
    open: Option<Open>,
    jobs: Vec<LoggedJob>,
    /// The place of each job in `jobs`.
    places: HashMap<String, usize>,
    /// Events that came before the "queued" event of their job. A move of old events can cause this.
    early: HashMap<String, Vec<Event>>,
    /// The run times of the successful jobs for each kind of command, from short to long.
    times: HashMap<String, Vec<Duration>>,
}

/// The log file that `refresh` read last. While it is open, no new file can get the same identity.
struct Open {
    file: File,
    id: sys::FileId,
    /// The end of the last complete line that was read.
    read: u64,
}

/// A job with its events. Each time is in seconds since 1970.
#[derive(Debug, Clone, PartialEq)]
pub struct LoggedJob {
    pub id: String,
    pub pid: Option<i32>,
    pub name: String,
    pub low: bool,
    /// No other job runs beside it.
    pub exclusive: bool,
    pub folder: String,
    pub command: Vec<String>,
    /// The T3 Code thread, or an empty text.
    pub thread: String,
    /// The Claude Code session, or an empty text.
    pub session: String,
    pub queued: f64,
    pub started: Option<f64>,
    pub ended: Option<End>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct End {
    pub time: f64,
    pub code: Option<i64>,
    pub stopped: bool,
    /// Older versions of `hilera` did not measure this.
    pub used: Option<Used>,
}

impl History {
    /// This does not read the log yet. `refresh` does that.
    pub fn new(log: impl Into<PathBuf>) -> Self {
        Self {
            log: log.into(),
            open: None,
            jobs: Vec::new(),
            places: HashMap::new(),
            early: HashMap::new(),
            times: HashMap::new(),
        }
    }

    /// Reads the new lines of the log. It returns true if there was something new. If the log is
    /// another file than before, for example after a move of old events, this reads all of it.
    ///
    /// A damaged line is ignored. A log that does not exist or is not a normal file is the same as an
    /// empty log.
    pub fn refresh(&mut self) -> io::Result<bool> {
        let found = match fs::metadata(&self.log) {
            Ok(found) if found.is_file() => found,
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            // The open of a named pipe can wait forever, so this does not open it.
            _ => {
                let changed = self.open.is_some();
                self.clear();
                return Ok(changed);
            }
        };
        let is_same = |open: &Open| open.id == sys::file_id(&found) && open.read <= found.len();
        let mut changed = false;
        if !self.open.as_ref().is_some_and(is_same) {
            let file = File::open(&self.log)?;
            let id = sys::file_id(&file.metadata()?);
            self.clear();
            self.open = Some(Open { file, id, read: 0 });
            changed = true;
        }
        let Some(open) = &mut self.open else {
            return Ok(changed);
        };
        if open.read == found.len() {
            return Ok(changed);
        }
        let mut bytes = Vec::new();
        open.file.seek(SeekFrom::Start(open.read))?;
        open.file.read_to_end(&mut bytes)?;
        let lines = events::complete_lines(&bytes);
        open.read += lines.len() as u64;
        for event in lines.split(|b| *b == b'\n').filter_map(Event::parse) {
            self.add(event);
        }
        Ok(changed || !lines.is_empty())
    }

    /// All jobs in the order in which they came.
    pub fn jobs(&self) -> &[LoggedJob] {
        &self.jobs
    }

    /// The job with this ticket name.
    pub fn job(&self, id: &str) -> Option<&LoggedJob> {
        Some(&self.jobs[*self.places.get(id)?])
    }

    /// The usual run time of a command: the middle value of its earlier runs that were successful.
    /// Two commands are the same kind if they use the same script or tool. Returns `None` if there
    /// are less than 3 such runs.
    ///
    /// This is fast, because `refresh` already sorted the run times.
    pub fn usual(&self, command: &[String]) -> Option<Duration> {
        let times = self.times.get(kind(command)?)?;
        (times.len() >= MIN_RUNS).then(|| times[times.len() / 2])
    }

    fn clear(&mut self) {
        *self = Self::new(std::mem::take(&mut self.log));
    }

    fn add(&mut self, event: Event) {
        if event.fields["event"] == "queued" {
            if self.places.contains_key(&event.id) {
                return;
            }
            let early = self.early.remove(&event.id).unwrap_or_default();
            self.places.insert(event.id.clone(), self.jobs.len());
            self.jobs.push(LoggedJob::queued(event));
            for event in early {
                self.add(event);
            }
            return;
        }
        let Some(place) = self.places.get(&event.id) else {
            let early = self.early.entry(event.id.clone()).or_default();
            early.push(event);
            return;
        };
        let job = &mut self.jobs[*place];
        let had_time = job.run_time().is_some();
        match event.fields["event"].as_str() {
            Some("started") => job.started = Some(event.time),
            Some("ended") => {
                job.ended = Some(End {
                    time: event.time,
                    code: event.fields["code"].as_i64(),
                    stopped: flag(&event.fields["stopped"]),
                    used: used(&event.fields),
                });
            }
            _ => return,
        }
        if !had_time
            && let Some(time) = job.run_time()
            && job.ended.is_some_and(|end| end.code == Some(0))
            && let Some(kind) = kind(&job.command)
        {
            let times = self.times.entry(kind.to_string()).or_default();
            times.insert(times.partition_point(|t| *t < time), time);
        }
    }
}

impl LoggedJob {
    fn queued(event: Event) -> Self {
        let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
        let fields = &event.fields;
        let command = fields["command"].as_array();
        Self {
            pid: events::pid(fields),
            name: text(&fields["name"]),
            low: flag(&fields["low"]),
            exclusive: flag(&fields["exclusive"]),
            folder: text(&fields["cwd"]),
            command: command.into_iter().flatten().map(text).collect(),
            thread: text(&fields["thread"]),
            session: text(&fields["session"]),
            queued: event.time,
            started: None,
            ended: None,
            id: event.id,
        }
    }

    /// The time from the start to the end. A change of the clock can make it impossible to know.
    pub fn run_time(&self) -> Option<Duration> {
        Duration::try_from_secs_f64(self.ended?.time - self.started?).ok()
    }

    pub(crate) fn kind(&self) -> Option<&str> {
        kind(&self.command)
    }
}

/// `None` if a value is missing or not a number.
fn used(fields: &Value) -> Option<Used> {
    Some(Used {
        cpu_time: fields["cpu_time"].as_f64()?,
        peak_memory: fields["peak_memory"].as_u64()?,
    })
}

/// The log has 0 and 1 for false and true.
fn flag(value: &Value) -> bool {
    value.as_bool().unwrap_or(value.as_i64().unwrap_or(0) != 0)
}

/// The script or tool that does the work, to compare a job with earlier jobs.
pub(crate) fn kind(command: &[String]) -> Option<&str> {
    let base = |word: &'_ str| word.rfind('/').map_or(0, |slash| slash + 1);
    let mut words = command
        .iter()
        .map(String::as_str)
        .filter(|word| !word.starts_with('-') && !word.contains('='))
        .peekable();
    let mut word = words.next()?;
    while STARTERS.contains(&&word[base(word)..]) && words.peek().is_some() {
        word = words.next()?;
        // A number is the value of an option, as in "nice -n 10".
        while !word.is_empty() && word.bytes().all(|b| b.is_ascii_digit()) && words.peek().is_some()
        {
            word = words.next()?;
        }
    }
    Some(&word[base(word)..]).filter(|kind| !kind.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{fs::OpenOptions, io::Write, time::Instant};

    struct Log(tempfile::TempDir);

    impl Log {
        fn new() -> Self {
            Self(tempfile::tempdir().unwrap())
        }

        fn path(&self) -> PathBuf {
            self.0.path().join("events.jsonl")
        }

        fn add(&self, text: impl AsRef<[u8]>) {
            let mut options = OpenOptions::new();
            let mut file = options.append(true).create(true).open(self.path()).unwrap();
            file.write_all(text.as_ref()).unwrap();
        }
    }

    fn words(command: &str) -> Vec<String> {
        command.split(' ').map(String::from).collect()
    }

    fn queued(id: &str, command: &str) -> String {
        let event = json!({
            "event": "queued", "id": id, "t": 100.0, "pid": 7, "name": "a job", "low": 1,
            "cwd": "/a", "command": words(command), "thread": "t1", "session": "s1",
        });
        format!("{event}\n")
    }

    fn started(id: &str) -> String {
        format!("{}\n", json!({"event": "started", "id": id, "t": 110.0}))
    }

    fn ended(id: &str, seconds: u32, code: u8) -> String {
        let t = 110.0 + f64::from(seconds);
        let event = json!({"event": "ended", "id": id, "t": t, "code": code, "stopped": 0});
        format!("{event}\n")
    }

    fn run(id: &str, command: &str, seconds: u32, code: u8) -> String {
        queued(id, command) + &started(id) + &ended(id, seconds, code)
    }

    #[test]
    fn a_refresh_reads_the_new_events() {
        let log = Log::new();
        let mut history = History::new(log.path());
        assert!(!history.refresh().unwrap(), "no log yet");

        log.add(queued("a", "make all"));
        assert!(history.refresh().unwrap());
        let mut job = LoggedJob {
            id: "a".into(),
            pid: Some(7),
            name: "a job".into(),
            low: true,
            exclusive: false,
            folder: "/a".into(),
            command: words("make all"),
            thread: "t1".into(),
            session: "s1".into(),
            queued: 100.0,
            started: None,
            ended: None,
        };
        assert_eq!(history.jobs(), [job.clone()]);
        assert!(!history.refresh().unwrap());

        let end = ended("a", 5, 3);
        log.add(started("a") + &end[..9]);
        assert!(history.refresh().unwrap());
        job.started = Some(110.0);
        assert_eq!(history.job("a"), Some(&job));
        assert!(!history.refresh().unwrap(), "the last line is not complete");

        log.add(&end[9..]);
        assert!(history.refresh().unwrap());
        job.ended = Some(End {
            time: 115.0,
            code: Some(3),
            stopped: false,
            used: None,
        });
        assert_eq!(history.jobs(), [job]);
    }

    #[test]
    fn the_end_of_a_job_has_what_it_used() {
        let log = Log::new();
        let fields = [
            "\"cpu_time\":12.5,\"peak_memory\":4000",
            "\"cpu_time\":\"a\",\"peak_memory\":4000",
            "\"cpu_time\":12.5",
        ];
        for (n, fields) in fields.into_iter().enumerate() {
            let id = n.to_string();
            log.add(queued(&id, "make") + &started(&id));
            log.add(ended(&id, 5, 0).replace('}', &format!(",{fields}}}")));
        }
        let mut history = History::new(log.path());
        history.refresh().unwrap();
        let used: Vec<_> = history
            .jobs()
            .iter()
            .map(|j| j.ended.unwrap().used)
            .collect();
        let first = Used {
            cpu_time: 12.5,
            peak_memory: 4000,
        };
        assert_eq!(used, [Some(first), None, None]);
    }

    #[test]
    fn a_damaged_line_does_not_stop_the_reader() {
        let log = Log::new();
        let good = run("a", "make", 5, 0);
        log.add(&good);
        for bad in [
            "{\"event\":\"queued\",\"id\":\"b\n",
            "\n",
            "null\n",
            "[1]\n",
            "{\"event\":\"queued\",\"id\":5,\"t\":1}\n",
            "{\"event\":\"queued\",\"id\":\"b\"}\n",
            "{\"event\":\"other\",\"id\":\"a\",\"t\":1}\n",
            "{\"event\":\"ended\",\"id\":\"a\",\"t\":\"x\"}\n",
            "{\"id\":\"a\",\"t\":1}\n",
        ] {
            log.add(bad);
        }
        log.add(b"\xff\x00\n");
        // A good event with bytes that are not UTF-8, and one with wrong types.
        log.add(b"{\"event\":\"queued\",\"id\":\"c\",\"t\":1,\"name\":\"\xff\"}\n");
        log.add("{\"event\":\"queued\",\"id\":\"d\",\"t\":1,\"name\":[],\"command\":4}\n");
        log.add(run("e", "make", 5, 0));
        let mut history = History::new(log.path());
        history.refresh().unwrap();
        let ids: Vec<_> = history.jobs().iter().map(|job| job.id.as_str()).collect();
        assert_eq!(ids, ["a", "c", "d", "e"]);
        assert_eq!(history.jobs()[0].ended.unwrap().time, 115.0);
        assert_eq!(history.jobs()[1].name, "\u{fffd}");
        assert!(history.jobs()[3].ended.is_some());
    }

    #[test]
    fn a_new_log_file_replaces_the_old_jobs() {
        let log = Log::new();
        log.add(queued("a", "make") + &queued("b", "make"));
        let mut history = History::new(log.path());
        history.refresh().unwrap();

        // The new file is longer than the old one.
        let draft = log.0.path().join("new");
        fs::write(&draft, queued("b", "make") + &run("c", "make", 5, 0)).unwrap();
        fs::rename(draft, log.path()).unwrap();
        assert!(history.refresh().unwrap());
        let ids: Vec<_> = history.jobs().iter().map(|job| job.id.as_str()).collect();
        assert_eq!(ids, ["b", "c"]);
        assert!(history.job("a").is_none());

        fs::write(log.path(), queued("d", "make")).unwrap();
        history.refresh().unwrap();
        assert_eq!(history.jobs().len(), 1, "the file became shorter");

        fs::remove_file(log.path()).unwrap();
        assert!(history.refresh().unwrap());
        assert!(history.jobs().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_named_pipe_as_the_log_does_not_block() {
        let _guard = crate::test_guard::starts_processes();
        let log = Log::new();
        let made = std::process::Command::new("mkfifo")
            .arg(log.path())
            .status();
        assert!(made.unwrap().success());
        let mut history = History::new(log.path());
        let (sender, result) = std::sync::mpsc::channel();
        std::thread::spawn(move || sender.send(history.refresh().unwrap()));
        let changed = result.recv_timeout(Duration::from_secs(10));
        assert!(!changed.expect("the refresh does not wait"));
    }

    #[test]
    fn the_order_of_the_events_of_a_job_does_not_matter() {
        let log = Log::new();
        for id in ["a", "b", "c"] {
            log.add(ended(id, 5, 0) + &started(id) + &queued(id, "make"));
        }
        let mut history = History::new(log.path());
        history.refresh().unwrap();
        assert_eq!(history.usual(&words("make")), Some(Duration::from_secs(5)));
    }

    #[test]
    fn the_usual_time_is_the_middle_of_the_successful_runs() {
        let log = Log::new();
        log.add(run("a", "bash /x/check.sh 1", 30, 0) + &run("b", "check.sh", 10, 0));
        log.add(run("failed", "check.sh", 1, 1) + &run("other", "make", 1, 0));
        log.add(queued("stopped", "check.sh") + &ended("stopped", 1, 0));
        let mut history = History::new(log.path());
        history.refresh().unwrap();
        let usual = |history: &History| history.usual(&words("nice -n 10 ./check.sh --fast"));
        assert_eq!(usual(&history), None, "two runs are not enough");

        log.add(run("c", "check.sh", 20, 0));
        history.refresh().unwrap();
        assert_eq!(usual(&history), Some(Duration::from_secs(20)));
        log.add(run("d", "check.sh", 40, 0));
        history.refresh().unwrap();
        assert_eq!(usual(&history), Some(Duration::from_secs(30)));
        assert_eq!(history.usual(&words("make")), None);
        assert_eq!(history.usual(&[]), None);
    }

    #[test]
    fn the_kind_of_a_command() {
        for (command, expected) in [
            ("make all", Some("make")),
            ("bash /a/b.sh 1", Some("b.sh")),
            ("bash", Some("bash")),
            ("/bin/bash -c", Some("bash")),
            ("env A=1 nice -n 10 5 sh run.sh", Some("run.sh")),
            ("nice -n 10", Some("10")),
            ("10 make", Some("10")),
            ("-x A=1", None),
            ("/a/", None),
            ("", None),
        ] {
            assert_eq!(kind(&words(command)), expected, "{command}");
        }
    }

    #[test]
    fn a_refresh_of_a_large_log_is_fast() {
        const JOBS: usize = 6_500;
        let log = Log::new();
        let command = |n: usize| format!("bash /a/check-{}.sh", n % 40);
        let text: String = (0..JOBS)
            .map(|n| run(&format!("0-{n}"), &command(n), n as u32 % 600, 0))
            .collect();
        log.add(text);
        let mut history = History::new(log.path());
        let began = Instant::now();
        history.refresh().unwrap();
        let first = began.elapsed();
        assert_eq!(history.jobs().len(), JOBS);

        // The fastest of some rounds, because other programs can slow down one round.
        let refresh = (0..20)
            .map(|n| {
                log.add(run(&format!("1-{n}"), &command(n), 5, 0));
                let began = Instant::now();
                assert!(history.refresh().unwrap());
                let rows = history.jobs().iter().rev().take(200);
                assert_eq!(
                    rows.filter_map(|job| history.usual(&job.command)).count(),
                    200
                );
                began.elapsed()
            })
            .min()
            .unwrap();
        println!("{JOBS} jobs: first read {first:?}, refresh with 200 usual times {refresh:?}");
        assert_eq!(history.jobs().len(), JOBS + 20);
        assert!(refresh < Duration::from_millis(10), "{refresh:?}");
    }
}
