//! Decides if a job can run beside the active job: the computer must have room for it. A short job has
//! simpler rules than a longer one.

use std::{
    env,
    time::{Duration, Instant},
};

use crate::{
    ComputerMeter, ComputerUse, History, Job, LoggedJob, Paths, Pressure, events::now, say,
};

/// A job with a longer run time than this is not short.
pub(crate) const SHORT: Duration = Duration::from_secs(60);
/// After this time, a short job takes much longer than expected. The queue never stops it, but the
/// next job then needs a computer with room, as beside a longer job.
const OVERRUN: Duration = Duration::from_secs(2 * 60);
/// After this time, other jobs start beside it again. Without this limit, a job that never ends would
/// block the queue.
const GIVE_UP: Duration = Duration::from_secs(20 * 60);
/// The number of earlier runs that must pass before the queue knows that a job is short.
const MIN_RUNS: usize = 2;
/// Only the last runs count, because a job can change.
const LAST_RUNS: usize = 5;

/// The share of the cores that must be free. The job then gets this share.
pub(crate) const FREE_CORES: f64 = 0.25;
/// The available memory that a job needs at least, in bytes. If an earlier run used more, the job
/// needs that.
pub(crate) const FREE_MEMORY: u64 = 2_000_000_000;
/// The active job must run for this time in seconds, because the first seconds of a build use few
/// cores.
const MIN_AGE: f64 = 10.0;
/// The CPU use must be low for this time. A build has short pauses that are not free room.
const SAMPLE: Duration = Duration::from_secs(2);

/// How long the next job must still wait for a short job that already ran for `ran` seconds, if the
/// computer has no room. It is 0 if the next job can start beside it without a measurement.
pub(crate) fn hold(ran: f64) -> f64 {
    if ran < OVERRUN.as_secs_f64() {
        0.0
    } else {
        (GIVE_UP.as_secs_f64() - ran).max(0.0)
    }
}

/// Finds out what a job needs to start beside another one. `None` means that it never does that.
pub(crate) fn room_for(job: &Job, folder: &str, paths: &Paths) -> Option<Room> {
    // An exclusive job runs alone, also if it is short.
    if job.exclusive {
        return None;
    }
    let rule = env::var("HILERA_BESIDE").unwrap_or_default();
    let always = match rule.as_str() {
        "never" => return None,
        "always" => true,
        "" | "auto" => false,
        _ => {
            say!("ignores HILERA_BESIDE={rule}. Use \"auto\", \"always\" or \"never\"");
            false
        }
    };
    let mut history = History::new(&paths.log);
    // If the log cannot be read, nobody knows the earlier runs.
    let _ = history.refresh();
    let runs = last_runs(history.jobs(), &job.name, folder, &job.words());
    let contradiction = contradiction(&runs).filter(|_| job.short);
    if let Some(time) = contradiction {
        say!(
            "ignores --short, because the last run of this job took {} s",
            time.as_secs()
        );
    }
    let short = if job.short {
        contradiction.is_none()
    } else {
        is_short(&runs)
    };
    let used = runs.iter().filter_map(|run| run.ended?.used);
    Some(Room {
        always,
        short,
        memory: used
            .map(|used| used.peak_memory)
            .fold(FREE_MEMORY, u64::max),
        meter: None,
    })
}

/// The last runs of the same job, from old to new. A job is the same if it runs in the same folder
/// with the same command, or with the same name and the same script file. The type of a job or the
/// script alone is not enough: their run times are very different. The same is true for the name with
/// a general tool, for example "cargo fmt" and "cargo test".
fn last_runs<'a>(
    jobs: &'a [LoggedJob],
    name: &str,
    folder: &str,
    command: &[String],
) -> Vec<&'a LoggedJob> {
    let script = script(command);
    let is_same = |job: &&LoggedJob| {
        job.folder == folder
            && (job.command == command
                || job.name == name && script.is_some() && self::script(&job.command) == script)
    };
    let end = |job: &LoggedJob| job.ended.map_or(0.0, |end| end.time);
    let mut runs: Vec<_> = jobs
        .iter()
        .filter(|job| job.run_time().is_some())
        .filter(is_same)
        .collect();
    runs.sort_by(|a, b| end(a).total_cmp(&end(b)));
    runs.split_off(runs.len().saturating_sub(LAST_RUNS))
}

/// The name of the script file that a command runs. A text for "sh -c" is not a script file.
fn script(command: &[String]) -> Option<&str> {
    const ENDS: [&str; 8] = [".sh", ".bash", ".zsh", ".py", ".pl", ".rb", ".js", ".mjs"];
    let kind = crate::history::kind(command)?;
    let is_file = |word: &String| word.ends_with(kind) && !word.contains(char::is_whitespace);
    let is_script = ENDS.iter().any(|end| kind.ends_with(end)) && command.iter().any(is_file);
    is_script.then_some(kind)
}

/// A failed or stopped run can be shorter than usual, so it is no evidence for a short job. But if
/// it was long, the job is not short.
fn is_short(runs: &[&LoggedJob]) -> bool {
    let passed = |run: &&&LoggedJob| run.ended.is_some_and(|end| end.code == Some(0));
    runs.iter().filter(passed).count() >= MIN_RUNS
        && runs.iter().all(|run| run.run_time() <= Some(SHORT))
}

/// The time of the last run, if it shows that the caller is wrong about a short job.
fn contradiction(runs: &[&LoggedJob]) -> Option<Duration> {
    runs.last()?.run_time().filter(|time| *time > OVERRUN)
}

/// Measures if a job can start now beside another one.
pub(crate) struct Room {
    /// The user wants no measurement.
    pub always: bool,
    /// The job is short, as far as the queue knows.
    pub short: bool,
    /// The available memory that the job needs, in bytes.
    pub memory: u64,
    /// With the time of the last measurement.
    meter: Option<(ComputerMeter, Instant)>,
}

impl Room {
    /// The available memory in bytes, if enough cores are free for a job beside the active one, which
    /// started at `since`. Call it often while the job can start. The first answers are `None`,
    /// because a measurement needs some time. Without a measurement, nobody knows the memory, so the
    /// answer is 0. Only jobs that need no measurement fit then.
    pub fn measure(&mut self, since: f64) -> Option<u64> {
        if self.always {
            return Some(0);
        }
        if now() - since < MIN_AGE {
            self.forget();
            return None;
        }
        let (meter, last) = self
            .meter
            .get_or_insert_with(|| (ComputerMeter::new(), Instant::now()));
        if last.elapsed() < SAMPLE {
            return None;
        }
        let used = meter.measure();
        *last = Instant::now();
        used.filter(has_room).map(|used| used.memory.available)
    }

    /// Call it while the job cannot start for another reason. The next measurement then does not
    /// include this time.
    pub fn forget(&mut self) {
        self.meter = None;
    }
}

fn has_room(used: &ComputerUse) -> bool {
    used.free_cores() >= FREE_CORES * used.cores as f64 && used.memory.pressure == Pressure::Normal
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{End, Memory};

    fn words(command: &str) -> Vec<String> {
        command.split(' ').map(String::from).collect()
    }

    fn run(name: &str, folder: &str, command: &str, seconds: f64, code: i64) -> LoggedJob {
        LoggedJob {
            id: String::new(),
            pid: None,
            name: name.into(),
            low: false,
            exclusive: false,
            folder: folder.into(),
            command: words(command),
            thread: String::new(),
            session: String::new(),
            queued: 0.0,
            started: Some(100.0),
            ended: Some(End {
                time: 100.0 + seconds,
                code: Some(code),
                stopped: false,
                used: None,
            }),
        }
    }

    fn lint(seconds: f64, code: i64) -> LoggedJob {
        run("lint", "/a", "sh lint.sh", seconds, code)
    }

    fn short(jobs: &[LoggedJob]) -> bool {
        is_short(&last_runs(jobs, "lint", "/a", &words("sh lint.sh")))
    }

    #[test]
    fn two_short_runs_make_a_short_job() {
        assert!(!short(&[]));
        assert!(!short(&[lint(9.0, 0)]));
        assert!(short(&[lint(9.0, 0), lint(60.0, 0)]));
        assert!(!short(&[lint(9.0, 0), lint(61.0, 0), lint(8.0, 0)]));
    }

    #[test]
    fn a_failed_run_is_no_evidence_for_a_short_job() {
        assert!(!short(&[lint(9.0, 0), lint(1.0, 1)]));
        assert!(short(&[lint(9.0, 0), lint(1.0, 1), lint(9.0, 0)]));
        let long = lint(90.0, 1);
        assert!(!short(&[lint(9.0, 0), lint(9.0, 0), long]));
    }

    #[test]
    fn only_the_last_five_runs_count() {
        // The time of the end gives the order.
        let run = |n: u32, seconds: f64| {
            let mut run = lint(seconds, 0);
            let start = 1000.0 * f64::from(n);
            run.started = Some(start);
            run.ended.as_mut().unwrap().time = start + seconds;
            run
        };
        let mut runs: Vec<_> = (2..=5).map(|n| run(n, 9.0)).collect();
        runs.push(run(1, 300.0));
        assert!(!short(&runs));
        runs.push(run(6, 9.0));
        assert!(short(&runs));
    }

    #[test]
    fn a_similar_job_is_not_the_same_job() {
        let is_same = |name, folder, command| {
            let jobs = [run(name, folder, command, 9.0, 0)];
            !last_runs(&jobs, "lint", "/a", &words("sh lint.sh")).is_empty()
        };
        assert!(is_same("lint", "/a", "sh lint.sh"));
        assert!(is_same("lint", "/a", "bash x/lint.sh --all"));
        assert!(is_same("other", "/a", "sh lint.sh"));
        assert!(!is_same("lint", "/b", "sh lint.sh"));
        assert!(!is_same("lint", "/a", "sh all.sh"));
        assert!(!is_same("other", "/a", "sh lint.sh --all"));
    }

    #[test]
    fn the_same_name_with_a_general_tool_is_not_the_same_job() {
        let is_same = |old: &str, new: &[&str]| {
            let new: Vec<_> = new.iter().map(|word| word.to_string()).collect();
            let jobs = [run("review", "/a", old, 1.0, 0)];
            !last_runs(&jobs, "review", "/a", &new).is_empty()
        };
        assert!(!is_same("cargo fmt", &["cargo", "test"]));
        assert!(is_same("cargo fmt", &["cargo", "fmt"]));
        assert!(!is_same("python3.12 a.py", &["python3.12", "b.py"]));
        assert!(is_same("/x/a.py 1", &["./a.py", "2"]));
        assert!(!is_same("sh x/a.sh", &["sh", "-c", "make; x/a.sh"]));
    }

    #[test]
    fn a_short_job_holds_the_next_job_only_for_a_limited_time() {
        assert_eq!(hold(119.0), 0.0);
        assert_eq!(hold(120.0), 1080.0);
        assert_eq!(hold(1199.0), 1.0);
        assert_eq!(hold(9999.0), 0.0);
    }

    #[test]
    fn a_measurement_needs_an_active_job_that_is_not_new() {
        let mut room = Room {
            always: false,
            short: true,
            memory: FREE_MEMORY,
            meter: None,
        };
        let old = now() - MIN_AGE - 1.0;
        assert_eq!(room.measure(old), None);
        assert!(room.meter.is_some(), "the measurement began");
        assert_eq!(room.measure(now()), None);
        assert!(room.meter.is_none());
        room.always = true;
        assert_eq!(room.measure(now()), Some(0));
    }

    #[test]
    fn a_long_last_run_wins_over_the_option() {
        let time = |jobs: &[LoggedJob]| contradiction(&jobs.iter().collect::<Vec<_>>());
        assert_eq!(time(&[]), None);
        assert_eq!(time(&[lint(120.0, 0)]), None);
        assert_eq!(time(&[lint(500.0, 0), lint(100.0, 0)]), None);
        let long = [lint(9.0, 0), lint(121.0, 1)];
        assert_eq!(time(&long), Some(Duration::from_secs(121)));
    }

    #[test]
    fn a_job_needs_free_cores_and_a_normal_memory_pressure() {
        let room = |busy_cores, pressure| {
            let memory = Memory {
                pressure,
                available: 0,
            };
            let used = ComputerUse {
                cores: 10,
                busy_cores,
                memory,
            };
            has_room(&used)
        };
        assert!(room(7.5, Pressure::Normal));
        assert!(!room(7.6, Pressure::Normal));
        assert!(!room(7.5, Pressure::High));
    }
}
