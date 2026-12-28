//! The facts that the window of the app shows: the jobs, the use of the computer and the heavy work
//! outside the queue. This only reads. It has no code for a window.

mod computer;
mod estimate;
mod heavy;
mod job;
mod lookup;
mod text;

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    env, fs, io,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, UNIX_EPOCH},
};

pub use computer::{ComputerPoint, SPAN as COMPUTER_SPAN, describe as describe_computer};
pub use estimate::Schedule;
pub use heavy::SPAN as HEAVY_SPAN;
#[cfg(test)]
pub(crate) use job::tests::view as sample_job;
pub use job::{JobType, JobView, Outcome, Thread};
pub use text::{clock, duration};

use crate::{
    ComputerMeter, History, LoggedJob, Paths, Queue,
    events::now,
    queue::{ActiveJob, Place, ticket_pid, ticket_start},
    reason,
    sys::{self, Process},
    usage::Meter,
};
use heavy::HeavyMeter;
use lookup::{FINISHED, LIVE, Lookup, Places};

/// How long the list keeps a finished job, in seconds.
const KEEP: f64 = 7.0 * 86_400.0;
/// `update_jobs` reads all facts again after this time, also if no file changed. The title of a
/// thread and the branch of a folder can change without a change of the queue.
const MAX_AGE: Duration = Duration::from_secs(60);

/// The program of a build that must run in the queue. It gives a warning at once, also if it does
/// not use many cores yet.
const BUILD: &str = "xcodebuild";

/// Collects the facts. Keep this value, because it has the log, the titles and the use of
/// the computer.
pub struct Dashboard {
    queue: Queue,
    history: History,
    lookup: Lookup,
    /// The state of the queue files that `snapshot` shows, and the time when it read them.
    shown: Option<(State, Instant)>,
    /// The folder of each active job. The home folder is not replaced.
    active_folders: Vec<String>,
    /// The jobs without an end that do not wait or run, but whose process still exists, and the time
    /// when this list changed. The next event of such a job or the end of its process comes soon.
    /// But after a restart of the computer, the process number can belong to another process.
    gap: (Vec<String>, Instant),
    computer: ComputerMeter,
    /// One for each active job that has a queue process.
    meters: Vec<ActiveMeter>,
    heavy: HeavyMeter,
    /// The start of the clock of `heavy`.
    began: Instant,
    snapshot: Snapshot,
}

struct ActiveMeter {
    /// The queue process of the job and the start of the job.
    job: (i32, f64),
    meter: Meter,
    /// The time of the last measurement. Before the first one, it is the start of the job.
    time: f64,
}

/// The state of the queue files. If it changes, the jobs changed.
#[derive(Debug, Clone, PartialEq)]
struct State {
    log_error: Option<String>,
    active: Vec<ActiveJob>,
    tickets: Vec<String>,
}

/// All facts at one moment.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// Two jobs at most. The job in the second place comes last.
    pub active: Vec<Active>,
    /// The waiting jobs in the order in which they run.
    pub waiting: Vec<JobView>,
    /// The jobs of the last 7 days that do not wait or run. The last one that ended comes first.
    pub finished: Arc<Vec<JobView>>,
    /// The builds and the other heavy commands that run outside the queue.
    pub outside: Vec<Outside>,
    /// The use of the computer in the last 30 minutes, from old to new. It starts with the first
    /// measurement.
    pub computer: Vec<ComputerPoint>,
    /// Why the event log cannot be read. The active and waiting jobs are still right, but facts can
    /// be missing.
    pub log_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Active {
    pub job: JobView,
    /// It started beside another job, in the second place.
    pub is_beside: bool,
    /// The queue expects that it ends soon.
    pub is_short: bool,
    /// False after "kill -9" of the queue process, while the command of the job still runs.
    pub has_queue: bool,
    /// `None` if `has_queue` is false or if nothing was measured yet.
    pub usage: Option<Usage>,
    pub steps: Vec<Step>,
}

/// What a job uses now, with its child processes and its simulators.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Usage {
    /// 100 is one core. This is the mean value since the measurement before.
    pub cpu: f64,
    /// In bytes.
    pub memory: u64,
}

/// A step of `check-before-push.sh`. It ends when the next step starts.
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub name: String,
    /// The start, in seconds since 1970.
    pub since: f64,
}

/// A command outside the queue that can slow down the active job.
#[derive(Debug, Clone, PartialEq)]
pub struct Outside {
    pub pid: i32,
    /// A short text, for example "cargo test".
    pub command: String,
    /// The cores that it used, as a mean value over the last `HEAVY_SPAN` seconds. `None` for a
    /// build that gives a warning in any case.
    pub cores: Option<f64>,
    pub folder: String,
    pub thread: Option<Thread>,
}

/// The time in which a job ran, for a chart.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Run<'a> {
    pub job: &'a JobView,
    pub is_active: bool,
    /// In seconds since 1970. This can be before the start of the chart.
    pub start: f64,
    pub end: f64,
}

impl Dashboard {
    pub fn new(paths: Paths) -> Self {
        let home = env::home_dir().unwrap_or_else(|| "/".into());
        Self::with_home(paths, home)
    }

    fn with_home(paths: Paths, home: PathBuf) -> Self {
        Self {
            history: History::new(&paths.log),
            queue: Queue::open(paths),
            lookup: Lookup::new(home),
            shown: None,
            active_folders: Vec::new(),
            gap: (Vec::new(), Instant::now()),
            computer: ComputerMeter::new(),
            meters: Vec::new(),
            heavy: HeavyMeter::default(),
            began: Instant::now(),
            snapshot: Snapshot::default(),
        }
    }

    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    /// Reads the queue files and the new lines of the log. It returns true if it made a new list of
    /// the jobs. If nothing changed, this is fast, so call it after each change of a file and also
    /// from time to time: after "kill -9" of a job, no file changes.
    ///
    /// It returns an error if it cannot read the queue folder. An error of the log is in the
    /// snapshot, because the active and waiting jobs do not need the log.
    pub fn update_jobs(&mut self) -> io::Result<bool> {
        let log_error = match self.history.refresh() {
            Ok(has_new_lines) => {
                if has_new_lines {
                    // This stays if the next step fails. The next call then shows the new lines.
                    self.shown = None;
                }
                None
            }
            Err(error) => Some(reason(&error)),
        };
        let mut state = State {
            log_error,
            tickets: self.queue.tickets()?,
            // A job that starts writes "active" before it removes its ticket. So this reads "active"
            // after the tickets. It can see a job twice, but it cannot miss one.
            active: self.queue.active_jobs(),
        };
        for active in state.active.iter().filter(|active| active.is_alive) {
            state
                .tickets
                .retain(|id| ticket_pid(id) != Some(active.pid));
        }
        let is_same =
            |(shown, read): &(State, Instant)| *shown == state && read.elapsed() < MAX_AGE;
        let (jobs, since) = &self.gap;
        let has_gap = !jobs.is_empty() && since.elapsed() < MAX_AGE;
        if !has_gap && self.shown.as_ref().is_some_and(is_same) {
            return Ok(false);
        }
        self.read_jobs(&state, now());
        self.shown = Some((state, Instant::now()));
        Ok(true)
    }

    fn read_jobs(&mut self, state: &State, now: f64) {
        let active: Vec<_> = state
            .active
            .iter()
            .map(|active| self.active_job(active))
            .collect();
        let waiting: Vec<_> = state
            .tickets
            .iter()
            .filter_map(|id| self.waiting_job(id))
            .collect();

        let live: HashSet<_> = active
            .iter()
            .chain(&waiting)
            .map(|job| job.id.as_str())
            .collect();
        let mut gap = Vec::new();
        let finished = self.history.jobs().iter().filter(|job| {
            let last = job.ended.map_or(job.queued, |end| end.time);
            if last <= now - KEEP || live.contains(job.id.as_str()) {
                return false;
            }
            // A job without an end can be between two files at this moment. If its process is gone,
            // the job was killed.
            let is_over = job.ended.is_some() || !job.pid.is_some_and(sys::process_exists);
            if !is_over {
                gap.push(job.id.clone());
            }
            is_over
        });
        let mut finished: Vec<_> = finished
            .map(|job| view(job, &mut self.lookup, FINISHED))
            .collect();
        if self.gap.0 != gap {
            self.gap = (gap, Instant::now());
        }
        finished.sort_by(|a, b| b.last_time().total_cmp(&a.last_time()));

        self.active_folders = active.iter().map(|job| self.folder(job)).collect();
        self.snapshot.log_error = state.log_error.clone();
        let old = std::mem::take(&mut self.snapshot.active);
        let active = active.into_iter().zip(&state.active).map(|(job, file)| {
            let job = self.with_live_facts(job, &finished);
            // The next measurement brings new values.
            let old = old.iter().find(|old| old.job.id == job.id);
            Active {
                job,
                is_beside: file.place == Place::Beside,
                is_short: file.is_short,
                has_queue: file.is_alive,
                usage: old.and_then(|old| old.usage).filter(|_| file.is_alive),
                steps: old.map_or_else(Vec::new, |old| old.steps.clone()),
            }
        });
        self.snapshot.active = active.collect();
        self.snapshot.waiting = waiting
            .into_iter()
            .map(|job| self.with_live_facts(job, &finished))
            .collect();
        self.snapshot.finished = Arc::new(finished);
    }

    fn active_job(&mut self, active: &ActiveJob) -> JobView {
        let is_it = |job: &&LoggedJob| {
            job.pid == Some(active.pid)
                && job.ended.is_none()
                // The process number can belong to a lost job too.
                && match job.started {
                    Some(started) => (started - active.since).abs() < 5.0,
                    None => job.name == active.name,
                }
        };
        let mut job = match self.history.jobs().iter().rfind(is_it) {
            Some(job) => view(job, &mut self.lookup, LIVE),
            None => {
                let id = format!("active-{}-{}", active.pid, active.since);
                self.unknown_job(id, active.pid, &active.name, false, active.since)
            }
        };
        job.started = Some(active.since);
        job
    }

    fn waiting_job(&mut self, id: &str) -> Option<JobView> {
        if let Some(job) = self.history.job(id) {
            return Some(view(job, &mut self.lookup, LIVE));
        }
        let (low, queued) = ticket_start(id)?;
        let name = self.queue.read(id);
        Some(self.unknown_job(id.into(), ticket_pid(id)?, &name, low, queued))
    }

    /// A job that the log does not have, for example because the log cannot be written.
    fn unknown_job(&mut self, id: String, pid: i32, name: &str, low: bool, queued: f64) -> JobView {
        let Places { folder, session } = self.lookup.places(pid, name);
        JobView {
            id,
            pid: Some(pid),
            name: name.into(),
            low,
            exclusive: false,
            job_type: JobType::of(name, ""),
            folder: self.lookup.short(&folder),
            command: String::new(),
            full_folder: folder,
            shell_command: String::new(),
            branch: None,
            thread: self.lookup.thread("", &session, LIVE),
            queued,
            started: None,
            ended: None,
            expected: None,
        }
    }

    /// Adds the facts that only active and waiting jobs need.
    fn with_live_facts(&mut self, mut job: JobView, finished: &[JobView]) -> JobView {
        let folder = self.folder(&job);
        job.branch = self.lookup.branch(&folder);
        let logged = self.history.job(&job.id);
        let usual = logged.and_then(|logged| self.history.usual(&logged.command));
        job.expected = estimate::expected(&job, finished, usual.map(|time| time.as_secs_f64()));
        job
    }

    /// The folder of an active or waiting job, with the full path.
    fn folder(&mut self, job: &JobView) -> String {
        match (self.history.job(&job.id), job.pid) {
            (Some(logged), _) => logged.folder.clone(),
            (None, Some(pid)) => self.lookup.places(pid, &job.name).folder,
            (None, None) => String::new(),
        }
    }

    /// Measures the use of the computer, what the active jobs use, their steps, and the heavy work
    /// outside the queue. No file tells about a change of these, so call it every few seconds.
    pub fn measure(&mut self) {
        // This can wait for a moment, so it comes before the time.
        let used = self.computer.measure();
        let now = now();
        if let Some(used) = used {
            let point = ComputerPoint { time: now, used };
            self.snapshot.computer.push(point);
        }
        // After a change of the clock, a point can be in the future.
        let is_good = |point: &ComputerPoint| (now - COMPUTER_SPAN..=now).contains(&point.time);
        self.snapshot.computer.retain(is_good);

        self.measure_active(now);
        self.measure_heavy();
        let processes = sys::processes();
        // If the system does not give the processes, the old values stay.
        if !processes.is_empty() {
            self.use_processes(&processes, sys::arguments);
        }
        let folders = &self.active_folders;
        for (n, active) in self.snapshot.active.iter_mut().enumerate() {
            let folder = &folders[n];
            let since = active.job.started.unwrap_or(active.job.queued);
            // Two jobs in the same folder would both show the steps of one of them. Only a short job
            // can run in the folder of another one.
            let is_shared = folders
                .iter()
                .enumerate()
                .any(|(m, other)| m != n && other == folder);
            active.steps = if active.is_short && (active.is_beside || is_shared) {
                Vec::new()
            } else {
                steps(Path::new(folder), since)
            };
        }
    }

    fn measure_active(&mut self, now: f64) {
        let mut old = std::mem::take(&mut self.meters);
        for active in &mut self.snapshot.active {
            let since = active.job.started.unwrap_or(active.job.queued);
            let Some(pid) = active.job.pid.filter(|_| active.has_queue) else {
                continue;
            };
            let job = (pid, since);
            let known = old.iter().position(|old| old.job == job);
            let mut active_meter = known.map_or_else(
                || ActiveMeter {
                    job,
                    meter: Meter::new(pid, since),
                    time: since,
                },
                |place| old.swap_remove(place),
            );
            let meter = &mut active_meter.meter;
            let before = meter.cpu_time;
            meter.measure();
            // The clock can go back, and two measurements can be close to each other.
            let seconds = (now - active_meter.time).max(0.1);
            active.usage = Some(Usage {
                // The time of a process that ends at this moment can be missing until the next
                // measurement.
                cpu: (100.0 * (meter.cpu_time - before) / seconds).max(0.0),
                memory: meter.memory,
            });
            active_meter.time = now;
            self.meters.push(active_meter);
        }
    }

    fn measure_heavy(&mut self) {
        let with_queue = self.snapshot.active.iter().filter(|job| job.has_queue);
        let jobs = with_queue.map(|active| &active.job);
        let jobs = jobs.chain(&self.snapshot.waiting);
        let queues = jobs.filter_map(|job| job.pid).collect();
        let members = self.meters.iter().flat_map(|active| active.meter.pids());
        let members = members.collect();
        let now = self.began.elapsed().as_secs_f64();
        let cores = crate::cores::all();
        let (tasks, usage) = (sys::tasks(), sys::task_use);
        self.heavy
            .measure(now, tasks, usage, &queues, &members, cores);
    }

    /// `arguments` gives the arguments of a process. To read them for all processes takes much
    /// longer than to read the names, so this asks only for the processes that need it.
    fn use_processes(&mut self, processes: &[Process], arguments: impl Fn(i32) -> Option<String>) {
        let known = RefCell::new(HashMap::new());
        let command = |process: &Process| -> String {
            let mut known = known.borrow_mut();
            let command = known.entry(process.pid).or_insert_with(|| {
                // The system does not give the arguments of another user.
                arguments(process.pid).unwrap_or_else(|| process.name.clone())
            });
            command.clone()
        };
        let active = &self.snapshot.active;
        let with_queue = active.iter().filter(|active| active.has_queue);
        let members: HashSet<_> = with_queue
            .filter_map(|active| active.job.pid)
            .flat_map(|pid| family(processes, pid))
            .collect();
        // After "kill -9" of the queue process, nothing connects the processes of the job with it.
        // The folder is the only sign that a build belongs to the job.
        let orphan_folders: Vec<_> = active
            .iter()
            .zip(&self.active_folders)
            .filter(|(active, folder)| !active.has_queue && !folder.is_empty())
            .map(|(_, folder)| folder.clone())
            .collect();
        let is_of_orphan = |folder: &str| {
            let folder = Path::new(folder);
            orphan_folders
                .iter()
                .any(|orphan| folder.starts_with(orphan))
        };
        let mut outside = Vec::new();
        let mut listed = HashSet::new();
        for process in processes {
            if process.name != BUILD || members.contains(&process.pid) {
                continue;
            }
            let command_line = command(process);
            // A script can have this name too. Its program is a shell.
            if program(&command_line) != BUILD {
                continue;
            }
            let group = self.heavy.group_of(process.pid);
            listed.extend(group);
            let places = self.places(process, group, processes, command);
            if !is_of_orphan(&places.folder) {
                outside.push(self.outside(process.pid, &command_line, None, &places));
            }
        }

        let by_pid: HashMap<_, _> = processes
            .iter()
            .map(|process| (process.pid, process))
            .collect();
        let is_shell = |pid| {
            let process = by_pid.get(&pid);
            process.is_some_and(|process| is_shell(&command(process)))
        };
        for heavy in self.heavy.heavy(heavy::limit(crate::cores::all())) {
            if listed.contains(&heavy.group) {
                continue;
            }
            let main = self.heavy.main_process(heavy.group, is_shell);
            // It can be gone since the measurement.
            let Some(process) = main.and_then(|pid| by_pid.get(&pid)) else {
                continue;
            };
            let places = self.places(process, Some(heavy.group), processes, command);
            if self.lookup.is_work_folder(&places.folder) && !is_of_orphan(&places.folder) {
                let cores = Some(heavy.cores);
                outside.push(self.outside(process.pid, &command(process), cores, &places));
            }
        }
        self.snapshot.outside = outside;
    }

    /// The folder and the session of a command. In a pipe, only the shell that started the command
    /// has the output file with the session. This shell is the first process of the group.
    fn places(
        &mut self,
        process: &Process,
        group: Option<i32>,
        all: &[Process],
        command: impl Fn(&Process) -> String,
    ) -> Places {
        let mut places = self.lookup.places(process.pid, &command(process));
        if places.session.is_empty()
            && let Some(first) = all.iter().find(|first| Some(first.pid) == group)
        {
            places.session = self.lookup.places(first.pid, &command(first)).session;
        }
        places
    }

    fn outside(&mut self, pid: i32, command: &str, cores: Option<f64>, places: &Places) -> Outside {
        Outside {
            pid,
            command: short_command(command),
            cores,
            folder: self.lookup.short(&places.folder),
            thread: self.lookup.thread("", &places.session, LIVE),
        }
    }
}

impl Snapshot {
    pub fn schedule(&self, now: f64) -> Schedule {
        estimate::schedule(&self.active, &self.waiting, now)
    }

    /// The jobs that ran at any time between `from` and `now`. A lost job is not in the list,
    /// because nobody knows its end.
    pub fn runs(&self, from: f64, now: f64) -> Vec<Run<'_>> {
        let finished = self.finished.iter().filter_map(|job| {
            Some(Run {
                job,
                is_active: false,
                start: job.started?,
                end: job.ended?.time,
            })
        });
        let active = self.active.iter().filter_map(|active| {
            Some(Run {
                job: &active.job,
                is_active: true,
                start: active.job.started?,
                end: now,
            })
        });
        finished
            .chain(active)
            .filter(|run| run.end > from)
            .collect()
    }
}

impl Outside {
    /// The folder of the command, and its thread if it is known.
    pub fn place(&self) -> String {
        match &self.thread {
            Some(_) => format!(
                "{} · {}",
                self.folder,
                job::thread_text(self.thread.as_ref())
            ),
            None => self.folder.clone(),
        }
    }
}

fn view(job: &LoggedJob, lookup: &mut Lookup, title_age: Duration) -> JobView {
    let command = job.command.join(" ");
    JobView {
        id: job.id.clone(),
        pid: job.pid,
        name: job.name.clone(),
        low: job.low,
        exclusive: job.exclusive,
        job_type: JobType::of(&job.name, &command),
        folder: lookup.short(&job.folder),
        command: lookup.short(&command),
        full_folder: job.folder.clone(),
        shell_command: job::shell_command(&job.command),
        branch: None,
        thread: lookup.thread(&job.thread, &job.session, title_age),
        queued: job.queued,
        started: job.started,
        ended: job.ended,
        expected: None,
    }
}

/// The steps of `check-before-push.sh`: it writes one log file for each step that started.
fn steps(folder: &Path, since: f64) -> Vec<Step> {
    let files = fs::read_dir(folder.join(".tmp/check"));
    let mut steps: Vec<_> = files
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|file| {
            let name = file.file_name().into_string().ok()?;
            let created = file.metadata().ok()?.created().ok()?;
            let step = Step {
                name: name.strip_suffix(".log")?.to_string(),
                since: created.duration_since(UNIX_EPOCH).ok()?.as_secs_f64(),
            };
            // The files of an earlier run can still be there.
            (!name.starts_with('.') && step.since >= since - 1.0).then_some(step)
        })
        .collect();
    steps.sort_by(|a, b| a.since.total_cmp(&b.since));
    steps
}

/// A process and all processes below it. It is empty if the process does not exist.
fn family(processes: &[Process], root: i32) -> HashSet<i32> {
    let mut children: HashMap<i32, Vec<i32>> = HashMap::new();
    for process in processes {
        children
            .entry(process.parent)
            .or_default()
            .push(process.pid);
    }
    let mut found = HashSet::new();
    let mut open = Vec::new();
    if processes.iter().any(|process| process.pid == root) {
        open.push(root);
    }
    while let Some(pid) = open.pop() {
        if found.insert(pid) {
            open.extend(children.get(&pid).into_iter().flatten());
        }
    }
    found
}

fn is_shell(command: &str) -> bool {
    // A login shell has "-" before its name.
    let name = program(command).trim_start_matches('-');
    ["sh", "bash", "zsh", "dash", "fish", "ksh"].contains(&name)
}

/// The name of the program, without its folder.
fn program(command: &str) -> &str {
    file_name(split_program(command).0)
}

/// The program and its first argument if that is not an option, for example "cargo test" or
/// "python3 render.py".
fn short_command(command: &str) -> String {
    let (program, arguments) = split_program(command);
    let program = file_name(program);
    let argument = arguments.split_whitespace().next().map(file_name);
    match argument.filter(|argument| !argument.is_empty() && !argument.starts_with('-')) {
        Some(argument) => format!(
            "{program} {}",
            argument.chars().take(40).collect::<String>()
        ),
        None => program.to_string(),
    }
}

/// The program of a command and the text after it. A command has one argument per line.
///
/// Only a path keeps its spaces. Some programs replace their arguments with one text, for example
/// "npm run build", and then the first word is the best name.
fn split_program(command: &str) -> (&str, &str) {
    let command = command.trim_start();
    let is_path = ["/", "./", "../"]
        .iter()
        .any(|start| command.starts_with(start));
    let end = if is_path {
        // The text of such a program can also start with a path, for example
        // "/a/chrome --type=renderer". It has no lines.
        command.find('\n').or_else(|| command.find(" --"))
    } else {
        command.find(char::is_whitespace)
    };
    command.split_at(end.unwrap_or(command.len()))
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::{Task, TaskUse};
    use serde_json::{Value, json};
    use std::{
        fs::File,
        io::Write,
        process::{self, Command},
        thread,
    };
    use tempfile::TempDir;

    /// No process has this number.
    const GONE: i32 = i32::MAX;

    struct Test {
        dir: TempDir,
        dashboard: Dashboard,
    }

    impl Test {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let paths = Paths {
                dir: dir.path().into(),
                log: dir.path().join("events.jsonl"),
            };
            // On macOS, the temporary folder is behind a link. The system gives the real path.
            let home = dir.path().canonicalize().unwrap().join("home");
            Self {
                dashboard: Dashboard::with_home(paths, home),
                dir,
            }
        }

        fn log(&self, event: Value) {
            let mut options = File::options();
            let log = self.dir.path().join("events.jsonl");
            let mut file = options.append(true).create(true).open(log).unwrap();
            writeln!(file, "{event}").unwrap();
        }

        fn queued(&self, id: &str, name: &str, pid: i32, time: f64) {
            let folder = self.dir.path().canonicalize().unwrap().join("home/work");
            self.log(json!({
                "event": "queued", "id": id, "t": time, "pid": pid, "name": name, "low": 0,
                "cwd": folder, "command": ["sh", folder.join("run.sh")], "thread": "",
                "session": "",
            }));
        }

        fn ran(&self, id: &str, name: &str, start: f64, seconds: f64, code: u8) {
            self.queued(id, name, GONE, start);
            self.log(json!({"event": "started", "id": id, "t": start}));
            let end = start + seconds;
            self.log(json!({"event": "ended", "id": id, "t": end, "code": code, "stopped": 0}));
        }

        /// Writes a file of the queue folder and locks it, as the process of a job does.
        fn locked(&self, name: &str, text: &str) -> File {
            let mut file = File::create(self.dir.path().join(name)).unwrap();
            file.lock().unwrap();
            file.write_all(text.as_bytes()).unwrap();
            file
        }

        fn ticket(&self, low: u8, waited: f64, pid: i32, name: &str) -> (String, File) {
            let id = format!("{low}-{:017.6}-{pid}", now() - waited);
            let file = self.locked(&id, &format!("{name}\n"));
            (id, file)
        }

        fn active(&self, pid: i32, since: f64, name: &str) -> [File; 2] {
            let active = self.locked("active", &format!("{pid}\t{since:.6}\t{name}"));
            [active, self.locked("lock", "")]
        }

        fn update(&mut self) -> &Snapshot {
            assert!(self.dashboard.update_jobs().unwrap());
            self.dashboard.snapshot()
        }
    }

    fn names<'a>(jobs: impl IntoIterator<Item = &'a JobView>) -> Vec<&'a str> {
        jobs.into_iter().map(|job| job.name.as_str()).collect()
    }

    #[test]
    fn the_active_job_has_the_facts_of_the_log() {
        let _guard = crate::test_guard::needs_locks();
        let mut test = Test::new();
        let start = now() - 30.0;
        for (n, seconds) in [40.0, 60.0, 50.0].into_iter().enumerate() {
            let id = format!("old-{n}");
            test.ran(&id, "FER-1 build", start - 900.0 + n as f64, seconds, 0);
        }
        // A lost job had the same process number.
        test.queued("lost", "FER-1 build", GONE, start - 5000.0);
        test.log(json!({"event": "started", "id": "lost", "t": start - 5000.0}));
        test.queued("now", "FER-1 build", GONE, start - 10.0);
        test.log(json!({"event": "started", "id": "now", "t": start}));
        let _files = test.active(GONE, start, "FER-1 build");

        let snapshot = test.update();
        let job = &snapshot.active[0].job;
        assert_eq!(job.id, "now");
        assert_eq!(job.folder, "~/work");
        assert_eq!(job.command, "sh ~/work/run.sh");
        // The clipboard gets the full paths.
        assert!(job.full_folder.starts_with('/') && job.full_folder.ends_with("/work"));
        assert_eq!(job.shell_command, format!("sh {}/run.sh", job.full_folder));
        assert_eq!(job.expected, Some(50.0));
        let free = snapshot.schedule(start + 30.0).free.unwrap();
        assert!((free - 20.0).abs() < 0.1, "{free}");
        let expected = ["FER-1 build"; 4];
        assert_eq!(names(&*snapshot.finished), expected, "the lost job is over");
    }

    #[test]
    fn a_short_job_beside_another_one_has_its_own_facts() {
        let _guard = crate::test_guard::starts_processes();
        let mut test = Test::new();
        let start = now() - 30.0;
        for (id, pid, start) in [("long", GONE, start), ("short", GONE - 1, start + 20.0)] {
            test.queued(id, id, pid, start);
            test.log(json!({"event": "started", "id": id, "t": start}));
        }
        let [long, _lock] = test.active(GONE, start, "long");
        let text = format!("{}\t{:.6}\tshort", GONE - 1, start + 20.0);
        let _short = [
            test.locked("beside-active", &text),
            test.locked("beside-lock", ""),
        ];
        let facts = |active: &Active| (active.job.id.clone(), active.is_beside, active.has_queue);
        let active: Vec<_> = test.update().active.iter().map(facts).collect();
        let short = ("short".into(), true, true);
        assert_eq!(active, [("long".into(), false, true), short.clone()]);

        test.dashboard.measure();
        let usage = |active: &Active| active.usage.is_some();
        assert!(test.dashboard.snapshot().active.iter().all(usage));

        // A build of each job is a part of the queue.
        test.dashboard.use_rows(&[
            (GONE, 1, "hilera long"),
            (8, GONE, "xcodebuild"),
            (GONE - 1, 1, "hilera short"),
            (9, GONE - 1, "xcodebuild"),
        ]);
        assert_eq!(test.dashboard.snapshot().outside, []);

        fs::remove_file(test.dir.path().join("active")).unwrap();
        long.unlock().unwrap();
        let active: Vec<_> = test.update().active.iter().map(facts).collect();
        assert_eq!(active, [short]);
    }

    #[test]
    fn the_waiting_jobs_have_the_order_of_the_queue() {
        let _guard = crate::test_guard::starts_processes();
        let mut test = Test::new();
        let _files = [
            test.ticket(0, 60.0, 11, "second"),
            test.ticket(1, 1300.0, 12, "a low job that waited 20 minutes"),
            test.ticket(1, 90.0, 13, "last"),
            test.ticket(0, 30.0, 14, "third"),
        ];
        // The active job still has its ticket for a moment.
        let ticket = test.ticket(0, 99.0, 15, "active");
        let _active = test.active(15, now(), "active");
        let order = [
            "a low job that waited 20 minutes",
            "second",
            "third",
            "last",
        ];
        let snapshot = test.update();
        assert_eq!(names(&snapshot.waiting), order);
        assert!(snapshot.waiting[0].low && !snapshot.waiting[1].low);
        // The active job has no ticket from this moment on. The status then shows the same order.
        fs::remove_file(test.dir.path().join(&ticket.0)).unwrap();
        assert_eq!(test.dashboard.queue.waiting().unwrap(), order);
    }

    #[test]
    fn a_job_that_waits_is_not_in_the_history() {
        let _guard = crate::test_guard::needs_locks();
        let mut test = Test::new();
        let own = process::id() as i32;
        let (id, file) = test.ticket(0, 5.0, own, "waits");
        test.queued(&id, "waits", own, now() - 5.0);
        test.queued("killed", "killed", GONE, now() - 9.0);
        test.queued("old", "old", GONE, now() - 8.0 * 86_400.0);
        test.ran("failed", "failed", now() - 99.0, 5.0, 1);
        let snapshot = test.update();
        assert_eq!(names(&snapshot.waiting), ["waits"]);
        assert_eq!(names(&*snapshot.finished), ["killed", "failed"]);
        assert_eq!(snapshot.finished[0].outcome(), Outcome::Lost);

        // The job left its ticket, but it did not write the next event yet.
        file.unlock().unwrap();
        let snapshot = test.update();
        assert_eq!(names(&snapshot.waiting), [""; 0]);
        assert_eq!(names(&*snapshot.finished), ["killed", "failed"]);
    }

    #[test]
    fn an_update_without_a_change_does_nothing() {
        let _guard = crate::test_guard::starts_processes();
        let mut test = Test::new();
        test.ran("one", "one", now() - 50.0, 5.0, 0);
        test.update();
        assert!(!test.dashboard.update_jobs().unwrap());
        test.ran("two", "two", now() - 40.0, 5.0, 0);
        assert_eq!(names(&*test.update().finished), ["two", "one"]);
        let (_, file) = test.ticket(0, 1.0, 11, "three");
        test.update();
        // After "kill -9", only the lock is gone.
        file.unlock().unwrap();
        assert_eq!(test.update().waiting, []);
        assert!(!test.dashboard.update_jobs().unwrap());
    }

    #[test]
    fn a_job_without_a_log_entry_shows_its_process() {
        let _guard = crate::test_guard::starts_processes();
        let mut test = Test::new();
        let own = process::id() as i32;
        let (id, _file) = test.ticket(1, 5.0, own, "FER-9 tests");
        assert_eq!(ticket_pid(&id), Some(own));
        let job = &test.update().waiting[0];
        assert_eq!((job.name.as_str(), job.low), ("FER-9 tests", true));
        assert!(job.folder.ends_with("hilera-core"), "{}", job.folder);
        assert!((now() - job.queued - 5.0).abs() < 3.0);
    }

    /// The number, the parent and the command. A space or a new line ends an argument. If the
    /// command has a new line, only a new line does, so an argument can then have a space.
    type Row<'a> = (i32, i32, &'a str);

    impl Dashboard {
        fn use_rows(&mut self, rows: &[Row]) {
            let lines = |row: &Row| match row.2.contains('\n') {
                true => row.2.to_string(),
                false => row.2.replace(' ', "\n"),
            };
            let process = |row: &Row| Process {
                pid: row.0,
                parent: row.1,
                name: file_name(lines(row).lines().next().unwrap()).into(),
            };
            let processes: Vec<_> = rows.iter().map(process).collect();
            self.use_processes(&processes, |pid| {
                let row = rows.iter().find(|row| row.0 == pid)?;
                Some(lines(row))
            });
        }
    }

    #[test]
    fn a_build_outside_the_queue_gives_a_warning() {
        let _guard = crate::test_guard::starts_processes();
        let mut test = Test::new();
        test.queued("now", "a job", 7, now());
        let files = test.active(7, now(), "a job");
        test.update();
        test.dashboard.use_rows(&[
            (1, 0, "init"),
            (7, 1, "hilera a job"),
            (8, 7, "sh build.sh"),
            (9, 8, "/usr/bin/xcodebuild test"),
            (20, 1, "xcodebuild"),
            (21, 1, "vim xcodebuild"),
            (22, 1, "/usr/bin/xcodebuild-log"),
        ]);
        let snapshot = test.dashboard.snapshot();
        let outside: Vec<_> = snapshot.outside.iter().map(|build| build.pid).collect();
        assert_eq!(outside, [20]);
        let build = &snapshot.outside[0];
        assert_eq!((build.command.as_str(), build.cores), ("xcodebuild", None));

        // The queue process was killed, but the command still runs. The log has no event for it.
        let [active, _lock] = files;
        active.unlock().unwrap();
        let builds = ["home/work/app", "home/other"].map(|folder| {
            let folder = test.dir.path().canonicalize().unwrap().join(folder);
            fs::create_dir_all(&folder).unwrap();
            let mut build = Command::new("sleep");
            build.arg("60").current_dir(folder).spawn().unwrap()
        });
        let table: Vec<_> = builds
            .iter()
            .map(|build| (build.id() as i32, 1, "xcodebuild test"))
            .collect();
        test.update();
        test.dashboard.use_rows(&table);
        let snapshot = test.dashboard.snapshot();
        let active = &snapshot.active[0];
        assert_eq!((active.has_queue, active.usage), (false, None));
        let outside: Vec<_> = snapshot.outside.iter().map(|build| build.pid).collect();
        assert_eq!(outside, [table[1].0], "only the build in the other folder");
        for mut build in builds {
            build.kill().unwrap();
            build.wait().unwrap();
        }
    }

    #[test]
    fn a_build_with_a_space_in_the_path_of_xcode_gives_a_warning() {
        let _guard = crate::test_guard::starts_processes();
        let mut test = Test::new();
        test.update();
        let xcodebuild = "/Applications/Xcode 26.app/Contents/Developer/usr/bin/xcodebuild";
        let command = format!("{xcodebuild}\ntest");
        test.dashboard.use_rows(&[(20, 1, &command)]);
        let [build] = &test.dashboard.snapshot().outside[..] else {
            panic!("{:?}", test.dashboard.snapshot().outside);
        };
        assert_eq!((build.pid, build.cores), (20, None));
        assert_eq!(build.command, "xcodebuild test");
    }

    #[test]
    fn a_build_of_another_user_gives_a_warning_but_a_script_with_its_name_does_not() {
        let _guard = crate::test_guard::starts_processes();
        let mut test = Test::new();
        test.update();
        let processes = [20, 21].map(|pid| Process {
            pid,
            parent: 1,
            name: BUILD.into(),
        });
        // The system does not give the arguments of another user.
        let arguments = |pid| (pid == 21).then(|| "/bin/sh\n/a b/xcodebuild".into());
        test.dashboard.use_processes(&processes, arguments);
        let [build] = &test.dashboard.snapshot().outside[..] else {
            panic!("{:?}", test.dashboard.snapshot().outside);
        };
        assert_eq!((build.pid, build.command.as_str()), (20, BUILD));
    }

    #[test]
    fn heavy_work_outside_the_queue_gives_a_warning() {
        let _guard = crate::test_guard::starts_processes();
        let mut test = Test::new();
        let home = test.dir.path().canonicalize().unwrap().join("home");
        let session = "53d607ca-4485-4ca3-9306-19574d1310de";
        let output = home.join(format!("claude-501/-a/{session}/tasks"));
        let project = home.join(".claude/projects/a");
        for folder in [&output, &project, &home.join("work")] {
            fs::create_dir_all(folder).unwrap();
        }
        let title = r#"{"type":"ai-title","aiTitle":"Tests"}"#;
        fs::write(project.join(format!("{session}.jsonl")), title).unwrap();
        // The shell of an agent has the output file, but the command in its pipe does not.
        let file = File::create(output.join("a.output")).unwrap();
        let start = |folder: PathBuf, output: process::Stdio| {
            let mut command = Command::new("sleep");
            command.arg("60").current_dir(folder).stdout(output);
            // The error output of the tests can be a file of a real session.
            command.stderr(process::Stdio::null());
            command.spawn().unwrap()
        };
        let mut started = [
            start(home.join("work"), file.into()),
            start(home.join("work"), process::Stdio::null()),
            // An app does not run in a folder of a project.
            start(home.clone(), process::Stdio::null()),
        ];
        let [shell, cargo, app] = started.each_ref().map(|child| child.id() as i32);
        let tasks = [(shell, 1, shell), (cargo, shell, shell), (app, 1, app)];
        let cpu = 30.0 * crate::cores::all() as f64;
        for time in [0.0, 30.0] {
            let tasks = tasks.map(|(pid, parent, group)| Task {
                pid,
                parent,
                group,
                started: 0,
                simulator: None,
            });
            let usage = |pid| {
                Some(TaskUse {
                    cpu: if pid == shell { 0.0 } else { cpu * time / 30.0 },
                    ..TaskUse::default()
                })
            };
            let (queues, members) = Default::default();
            let heavy = &mut test.dashboard.heavy;
            heavy.measure(
                time,
                tasks.into(),
                usage,
                &queues,
                &members,
                crate::cores::all(),
            );
        }
        test.dashboard.use_rows(&[
            (shell, 1, "/bin/zsh -c cargo test | tail"),
            (cargo, shell, "/a/bin/cargo test --workspace"),
            (app, 1, "/Applications/Browser.app/Contents/MacOS/Browser"),
        ]);
        for child in &mut started {
            child.kill().unwrap();
            child.wait().unwrap();
        }
        let [work] = &test.dashboard.snapshot().outside[..] else {
            panic!("{:?}", test.dashboard.snapshot().outside);
        };
        assert_eq!((work.pid, work.command.as_str()), (cargo, "cargo test"));
        assert_eq!(work.cores, Some(cpu / 30.0));
        assert_eq!(work.place(), "~/work · Tests (Claude Code)");
    }

    #[test]
    fn a_short_command_has_no_options_and_no_folders() {
        let cases = [
            ("/a/bin/cargo test --workspace", "cargo test"),
            ("python3 /a/render.py 1", "python3 render.py"),
            ("perl -e work", "perl"),
            ("make", "make"),
            ("", ""),
            ("/a/bin/cargo\ntest\n--workspace", "cargo test"),
            ("/a b/xcodebuild\ntest", "xcodebuild test"),
            ("/a b/xcodebuild", "xcodebuild"),
            ("./a b/xcodebuild\n-scheme\na", "xcodebuild"),
            ("/a -- b/xcodebuild\ntest", "xcodebuild test"),
            ("/a b/python3\n/c/render.py\n1", "python3 render.py"),
            // An argument that starts with "/" is not always a path.
            ("claude\n/review pull request https://a/b", "claude review"),
            // Some programs replace their arguments with one text.
            ("npm run build", "npm run"),
            ("nginx: master process /a/nginx", "nginx: master"),
            ("/a/chrome --type=renderer --b=/c/d", "chrome"),
        ];
        for (command, short) in cases {
            assert_eq!(short_command(command), short);
        }
    }

    #[test]
    fn an_error_of_the_queue_folder_does_not_hide_new_lines() {
        let _guard = crate::test_guard::needs_locks();
        let mut test = Test::new();
        test.update();
        test.ran("one", "one", now() - 50.0, 5.0, 0);
        let dir = std::mem::replace(
            &mut test.dashboard.queue.paths.dir,
            "/does/not/exist".into(),
        );
        assert!(test.dashboard.update_jobs().is_err());
        test.dashboard.queue.paths.dir = dir;
        assert_eq!(names(&*test.update().finished), ["one"]);
    }

    #[test]
    fn the_live_jobs_do_not_need_the_log() {
        let _guard = crate::test_guard::starts_processes();
        let mut test = Test::new();
        let log = test.dir.path().join("events.jsonl");
        fs::write(&log, "").unwrap();
        // A file is not a folder, so the system gives an error for this path.
        test.dashboard.history = History::new(log.join("events.jsonl"));
        let (_, _ticket) = test.ticket(0, 5.0, 11, "waits");
        let snapshot = test.update();
        assert_eq!(names(&snapshot.waiting), ["waits"]);
        assert!(snapshot.log_error.is_some());
        assert!(!test.dashboard.update_jobs().unwrap(), "the same error");
        test.dashboard.history = History::new(log);
        assert_eq!(test.update().log_error, None);
    }

    #[test]
    fn a_killed_job_comes_when_its_process_is_gone() {
        let _guard = crate::test_guard::starts_processes();
        let mut test = Test::new();
        let mut killed = Command::new("sleep").arg("60").spawn().unwrap();
        test.queued("killed", "killed", killed.id() as i32, now());
        // The lock is free, but the process is not gone yet.
        assert_eq!(names(&*test.update().finished), [""; 0]);
        killed.kill().unwrap();
        killed.wait().unwrap();
        assert_eq!(names(&*test.update().finished), ["killed"]);
        assert!(!test.dashboard.update_jobs().unwrap());
    }

    #[test]
    fn a_lost_job_with_the_number_of_another_process_makes_no_lists() {
        let _guard = crate::test_guard::needs_locks();
        let mut test = Test::new();
        let other = process::id() as i32;
        test.queued("lost", "lost", other, now());
        test.update();
        assert!(test.dashboard.update_jobs().unwrap(), "the end can come");
        test.dashboard.gap.1 = Instant::now().checked_sub(MAX_AGE).unwrap();
        assert!(!test.dashboard.update_jobs().unwrap());
        // The next killed job gets its own time.
        test.queued("new", "new", other, now());
        test.update();
        assert!(test.dashboard.update_jobs().unwrap());
    }

    #[test]
    fn a_new_job_can_have_the_process_number_of_a_killed_job() {
        let _guard = crate::test_guard::starts_processes();
        let mut test = Test::new();
        let [active, _lock] = test.active(11, now(), "killed");
        active.unlock().unwrap();
        let _ticket = test.ticket(0, 5.0, 11, "new");
        let snapshot = test.update();
        assert_eq!(names(&snapshot.waiting), ["new"]);
        assert!(!snapshot.active[0].has_queue);
    }

    #[test]
    fn the_use_of_the_computer_has_only_the_last_30_minutes() {
        let _guard = crate::test_guard::starts_processes();
        let mut test = Test::new();
        let time = now();
        // The clock went back, so the first point is in the future.
        let times = [time + 99.0, time - COMPUTER_SPAN - 9.0, time - 60.0];
        let used = ComputerMeter::new().measure().unwrap();
        let points = times.map(|time| ComputerPoint { time, used });
        test.dashboard.snapshot.computer = points.into();
        test.dashboard.measure();
        let kept = &test.dashboard.snapshot().computer;
        assert_eq!(kept.len(), 2);
        assert_eq!(kept[0], points[2]);
    }

    #[test]
    fn measure_adds_the_use_of_the_computer_and_the_steps() {
        let _guard = crate::test_guard::starts_processes();
        let mut test = Test::new();
        let logs = test.dir.path().join("home/work/.tmp/check");
        fs::create_dir_all(&logs).unwrap();
        let began = now();
        test.queued("now", "a job", 7, began);
        let _files = test.active(7, began, "a job");
        for name in ["lint.log", "build.log", "notes.txt"] {
            fs::write(logs.join(name), "").unwrap();
            thread::sleep(Duration::from_millis(20));
        }
        test.update();
        test.dashboard.measure();
        let snapshot = test.dashboard.snapshot();
        assert_eq!(snapshot.computer.len(), 1);
        let steps = &snapshot.active[0].steps;
        let steps: Vec<_> = steps.iter().map(|step| step.name.as_str()).collect();
        assert_eq!(steps, ["lint", "build"]);
        assert_eq!(super::steps(&logs.join("../.."), now() + 60.0), []);
    }

    #[test]
    fn measure_shows_what_the_active_job_uses() {
        let _guard = crate::test_guard::starts_processes();
        let mut test = Test::new();
        // This process is the queue process of the job, and its child process uses one core.
        let work = "while ((times)[0] < 60) {}";
        let mut child = Command::new("perl").args(["-e", work]).spawn().unwrap();
        let _files = test.active(process::id() as i32, now(), "a job");
        test.update();
        test.dashboard.measure();
        thread::sleep(Duration::from_millis(1500));
        test.dashboard.measure();
        child.kill().unwrap();
        child.wait().unwrap();
        let usage = test.dashboard.snapshot().active[0].usage;
        let usage = usage.unwrap();
        // The limits are wide, because the computer can be very busy.
        assert!((0.5..300.0).contains(&usage.cpu), "{usage:?}");
        assert!(usage.memory > 100_000, "{usage:?}");
    }

    #[test]
    fn runs_have_the_jobs_of_the_chart() {
        let _guard = crate::test_guard::starts_processes();
        let mut test = Test::new();
        let time = now();
        test.ran("old", "old", time - 9000.0, 5.0, 0);
        test.ran("cut", "cut", time - 2000.0, 500.0, 0);
        test.queued("lost", "lost", GONE, time - 50.0);
        test.log(json!({"event": "started", "id": "lost", "t": time - 50.0}));
        let _files = test.active(7, time - 9.0, "active");
        let snapshot = test.update();
        let runs = snapshot.runs(time - COMPUTER_SPAN, time);
        let runs: Vec<_> = runs
            .iter()
            .map(|r| (r.job.name.as_str(), r.is_active))
            .collect();
        assert_eq!(runs, [("cut", false), ("active", true)]);
    }

    #[test]
    fn a_family_ends_also_if_the_table_has_a_circle() {
        let processes = [(1, 2), (2, 1), (3, 9)].map(|(pid, parent)| Process {
            pid,
            parent,
            name: String::new(),
        });
        assert_eq!(family(&processes, 1), HashSet::from([1, 2]));
        assert_eq!(family(&processes, 9), HashSet::new());
    }

    #[test]
    fn git_is_not_needed_for_the_history() {
        // The branch is only for active and waiting jobs.
        let _guard = crate::test_guard::starts_processes();
        let mut test = Test::new();
        let folder = test.dir.path().join("home/work");
        let mut git = Command::new("git");
        git.args(["init", "-q", "-b", "main"]).arg(&folder);
        assert!(git.status().unwrap().success());
        test.ran("done", "done", now() - 50.0, 5.0, 0);
        test.queued("now", "a job", 7, now());
        let _files = test.active(7, now(), "a job");
        let snapshot = test.update();
        let active = &snapshot.active[0].job;
        assert_eq!(active.branch.as_deref(), Some("main"));
        assert_eq!(snapshot.finished[0].branch, None);
    }
}
