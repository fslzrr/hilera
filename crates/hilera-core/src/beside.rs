//! Decides if a job can run beside the active job: the job must be short, and the computer must have
//! room for it.

use std::{
    env,
    time::{Duration, Instant},
};

use crate::{
    ComputerMeter, ComputerUse, History, Job, LoggedJob, Paths, Pressure, events::now, say,
};

/// A job with a longer run time than this is not short.
pub(crate) const SHORT: Duration = Duration::from_secs(60);
/// After this time, a short job takes much longer than expected. The queue never stops it, but it
/// starts no other job beside it.
pub(crate) const OVERRUN: Duration = Duration::from_secs(2 * 60);
/// The number of earlier runs that must pass before the queue knows that a job is short.
const MIN_RUNS: usize = 2;
/// Only the last runs count, because a job can change.
const LAST_RUNS: usize = 5;

/// The share of the cores that must be free.
const FREE_CORES: f64 = 0.25;
/// The available memory that a job needs at least, in bytes. If an earlier run used more, the job
/// needs that.
const FREE_MEMORY: u64 = 2_000_000_000;
/// The active job must run for this time in seconds, because the first seconds of a build use few
/// cores.
const MIN_AGE: f64 = 10.0;
/// The CPU use must be low for this time. A build has short pauses that are not free room.
const SAMPLE: Duration = Duration::from_secs(2);

/// Finds out if a job is short. `None` means that it is not, or that nobody knows it.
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
    if job.short {
        if let Some(time) = contradiction(&runs) {
            say!(
                "ignores --short, because the last run of this job took {} s",
                time.as_secs()
            );
            return None;
        }
    } else if !is_short(&runs) {
        return None;
    }
    let used = runs.iter().filter_map(|run| run.ended?.used);
    Some(Room {
        always,
        memory: used
            .map(|used| used.peak_memory)
            .fold(FREE_MEMORY, u64::max),
        meter: None,
    })
}

/// The last runs of the same job, from old to new. A job is the same if it runs in the same folder
/// with the same command, or with the same name and the same script. The type of a job or the script
/// alone is not enough: their run times are very different.
fn last_runs<'a>(
    jobs: &'a [LoggedJob],
    name: &str,
    folder: &str,
    command: &[String],
) -> Vec<&'a LoggedJob> {
    let is_same = |job: &&LoggedJob| {
        job.folder == folder
            && (job.command == command
                || job.name == name
                    && job.kind().is_some()
                    && job.kind() == crate::history::kind(command))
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

/// Measures if a short job can start now.
pub(crate) struct Room {
    /// The user wants no measurement.
    always: bool,
    /// The available memory that the job needs, in bytes.
    memory: u64,
    /// With the time of the last measurement.
    meter: Option<(ComputerMeter, Instant)>,
}

impl Room {
    /// Tells if the computer has room for a job beside the active one, which started at `since`. Call
    /// it often while the job can start. The first answers are false, because a measurement needs
    /// some time.
    pub fn is_free(&mut self, since: f64) -> bool {
        if self.always {
            return true;
        }
        if now() - since < MIN_AGE {
            self.forget();
            return false;
        }
        let (meter, last) = self
            .meter
            .get_or_insert_with(|| (ComputerMeter::new(), Instant::now()));
        if last.elapsed() < SAMPLE {
            return false;
        }
        let used = meter.measure();
        *last = Instant::now();
        used.is_some_and(|used| has_room(&used, self.memory))
    }

    /// Call it while the job cannot start for another reason. The next measurement then does not
    /// include this time.
    pub fn forget(&mut self) {
        self.meter = None;
    }
}

fn has_room(used: &ComputerUse, memory: u64) -> bool {
    used.free_cores() >= FREE_CORES * used.cores as f64
        && used.memory.pressure == Pressure::Normal
        && used.memory.available >= memory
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
    fn a_long_last_run_wins_over_the_option() {
        let time = |jobs: &[LoggedJob]| contradiction(&jobs.iter().collect::<Vec<_>>());
        assert_eq!(time(&[]), None);
        assert_eq!(time(&[lint(120.0, 0)]), None);
        assert_eq!(time(&[lint(500.0, 0), lint(100.0, 0)]), None);
        let long = [lint(9.0, 0), lint(121.0, 1)];
        assert_eq!(time(&long), Some(Duration::from_secs(121)));
    }

    #[test]
    fn a_job_needs_free_cores_and_free_memory() {
        let room = |busy_cores, pressure, available| {
            let memory = Memory {
                pressure,
                available,
            };
            let used = ComputerUse {
                cores: 10,
                busy_cores,
                memory,
            };
            has_room(&used, 3_000)
        };
        assert!(room(7.5, Pressure::Normal, 3_000));
        assert!(!room(7.6, Pressure::Normal, 3_000));
        assert!(!room(7.5, Pressure::High, 3_000));
        assert!(!room(7.5, Pressure::Normal, 2_999));
    }
}
