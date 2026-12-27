//! Expected run times and expected starts.

use std::sync::LazyLock;

use regex_lite::Regex;

use super::{Active, JobType, JobView};
use crate::beside::{SHORT, hold};

/// The number of earlier runs that an estimate usually needs.
const MIN_RUNS: usize = 3;

static TIME_IN_NAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\((?:about )?[^()]*?(\d+) min\)").unwrap());

/// The expected run time of a job in seconds. The first of these that is known:
///
/// 1. the usual time of finished jobs with the same name
/// 2. the time in the name, for example "(about 4 min)"
/// 3. the usual time of finished jobs of the same type
/// 4. `usual`, the usual time of the same command
pub(super) fn expected(job: &JobView, finished: &[JobView], usual: Option<f64>) -> Option<f64> {
    let passed = |other: &JobView| other.ended.is_some_and(|end| end.code == Some(0));
    let same_type = |other: &JobView| other.job_type == job.job_type;
    middle(finished, MIN_RUNS, |other| {
        passed(other) && other.name == job.name
    })
    .or_else(|| {
        let found = TIME_IN_NAME.captures(&job.name)?;
        Some(found[1].parse::<f64>().ok()? * 60.0)
    })
    .or_else(|| match job.job_type {
        JobType::Other => None,
        _ => middle(finished, MIN_RUNS, |other| {
            passed(other) && same_type(other)
        }),
    })
    .or_else(|| match job.job_type {
        // A full check is rare, so one run is enough, also if it failed.
        JobType::FullCheck => middle(finished, 1, same_type),
        _ => None,
    })
    .or(usual)
}

/// The middle run time of the jobs that fit, or `None` if there are less than `min` of them. Jobs
/// that somebody stopped do not count.
fn middle(jobs: &[JobView], min: usize, fits: impl Fn(&JobView) -> bool) -> Option<f64> {
    let mut times: Vec<f64> = jobs
        .iter()
        .filter(|job| !job.ended.is_some_and(|end| end.stopped) && fits(job))
        .filter_map(JobView::run_time)
        .collect();
    times.sort_by(f64::total_cmp);
    (times.len() >= min).then(|| times[times.len() / 2])
}

/// When the waiting jobs can start. All values are in seconds from now.
#[derive(Debug, Clone, PartialEq)]
pub struct Schedule {
    /// One value for each waiting job. It is `None` if a job before it has no expected time.
    pub starts: Vec<Option<f64>>,
    /// When all jobs are done.
    pub free: Option<f64>,
}

/// This does not know which jobs will run beside other ones. They start earlier, so the real times are
/// usually earlier too.
pub(super) fn schedule(active: &[Active], waiting: &[JobView], now: f64) -> Schedule {
    let mut next = Some(0.0);
    // When the job in the second place is over.
    let mut beside = Some(0.0);
    let mut is_short = true;
    let mut beside_ran = 0.0;
    for active in active {
        let left = |time: f64| (time - (now - active.job.started.unwrap_or(now))).max(0.0);
        if active.is_beside {
            beside_ran = now - active.job.started.unwrap_or(now);
            is_short = active.is_short;
            let usual = is_short.then(|| SHORT.as_secs_f64());
            beside = active.job.expected.or(usual).map(left);
        } else {
            next = active.job.expected.map(left);
        }
    }
    let starts = waiting
        .iter()
        .map(|job| {
            next = next.zip(beside).map(|(next, beside)| {
                if job.exclusive || !is_short {
                    next.max(beside)
                } else {
                    // A short job that takes too long holds up the next job for some time.
                    next.max(beside.min(next + hold(beside_ran + next)))
                }
            });
            let start = next;
            next = next.zip(job.expected).map(|(start, time)| start + time);
            start
        })
        .collect();
    Schedule {
        starts,
        free: next.zip(beside).map(|(next, beside)| next.max(beside)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{End, dashboard::job::tests::view};
    use std::slice;

    fn ran(name: &str, seconds: f64, code: i64, stopped: bool) -> JobView {
        let mut job = view(name);
        job.started = Some(100.0);
        job.ended = Some(End {
            time: 100.0 + seconds,
            code: Some(code),
            stopped,
            used: None,
        });
        job
    }

    fn passed(name: &str, seconds: f64) -> JobView {
        ran(name, seconds, 0, false)
    }

    #[test]
    fn the_same_name_comes_first() {
        let job = view("FER-1 tests (9 min)");
        let mut finished = vec![
            passed(&job.name, 30.0),
            passed(&job.name, 10.0),
            ran(&job.name, 1.0, 1, false),
            ran(&job.name, 1.0, 0, true),
        ];
        assert_eq!(expected(&job, &finished, None), Some(540.0), "only 2 runs");
        finished.push(passed(&job.name, 20.0));
        assert_eq!(expected(&job, &finished, None), Some(20.0));
    }

    #[test]
    fn the_time_in_the_name() {
        for (name, minutes) in [
            ("a (about 4 min)", 4.0),
            ("a (2-10 min)", 10.0),
            ("a (3 runs, 12 min)", 12.0),
        ] {
            let time = expected(&view(name), &[], Some(1.0));
            assert_eq!(time, Some(minutes * 60.0), "{name}");
        }
        assert_eq!(expected(&view("a 4 min"), &[], Some(1.0)), Some(1.0));
    }

    #[test]
    fn the_type_comes_before_the_command() {
        let finished = [5.0, 7.0, 6.0].map(|time| passed("other tests", time));
        let time = expected(&view("my tests"), &finished, Some(1.0));
        assert_eq!(time, Some(6.0));
        // "Other" is not one kind of work.
        let finished = [5.0, 7.0, 6.0].map(|time| passed("build", time));
        assert_eq!(expected(&view("lint"), &finished, Some(1.0)), Some(1.0));
        assert_eq!(expected(&view("lint"), &finished, None), None);
    }

    #[test]
    fn one_failed_run_of_a_full_check_is_enough() {
        let job = view("FER-2 full check");
        let stopped = ran("FER-1 full check", 3.0, 143, true);
        assert_eq!(expected(&job, &[stopped], None), None);
        let failed = ran("FER-1 full check", 900.0, 1, false);
        assert_eq!(expected(&job, &[failed], None), Some(900.0));
    }

    fn job(started: Option<f64>, expected: Option<f64>) -> JobView {
        JobView {
            started,
            expected,
            ..view("a job")
        }
    }

    fn active(job: JobView, is_beside: bool) -> Active {
        Active {
            job,
            is_beside,
            is_short: is_beside,
            has_queue: true,
            usage: None,
            steps: Vec::new(),
        }
    }

    #[test]
    fn only_an_exclusive_job_waits_for_the_job_in_the_second_place() {
        let short = active(job(Some(100.0), Some(50.0)), true);
        let mut waiting = [job(None, Some(10.0)), job(None, Some(10.0))];
        let plan = schedule(slice::from_ref(&short), &waiting, 100.0);
        assert_eq!(plan.starts, [Some(0.0), Some(10.0)]);
        assert_eq!(plan.free, Some(50.0));
        waiting[1].exclusive = true;
        let plan = schedule(&[short], &waiting, 100.0);
        assert_eq!(plan.starts, [Some(0.0), Some(50.0)]);
        assert_eq!(plan.free, Some(60.0));
    }

    #[test]
    fn the_next_start_is_safe_after_the_end_of_a_long_job_in_the_second_place() {
        let waiting = [job(None, Some(10.0))];
        let start = |expected| {
            let mut long = active(job(Some(100.0), expected), true);
            long.is_short = false;
            schedule(&[long], &waiting, 100.0).starts[0]
        };
        assert_eq!(start(Some(600.0)), Some(600.0));
        assert_eq!(start(None), None);
    }

    #[test]
    fn a_short_job_that_takes_too_long_holds_up_the_next_start() {
        let waiting = [job(None, Some(10.0))];
        let start = |ran: f64, expected: f64| {
            let short = active(job(Some(5000.0 - ran), Some(expected)), true);
            schedule(&[short], &waiting, 5000.0).starts[0]
        };
        assert_eq!(start(60.0, 600.0), Some(0.0));
        assert_eq!(start(180.0, 600.0), Some(420.0));
        assert_eq!(start(600.0, 9000.0), Some(600.0), "at most 20 minutes");
        assert_eq!(start(1300.0, 9000.0), Some(0.0));
    }

    #[test]
    fn each_start_follows_the_jobs_before_it() {
        let active = active(job(Some(100.0), Some(60.0)), false);
        let waiting = [10.0, 20.0].map(|time| job(None, Some(time)));
        let plan = schedule(slice::from_ref(&active), &waiting, 140.0);
        assert_eq!(plan.starts, [Some(20.0), Some(30.0)]);
        assert_eq!(plan.free, Some(50.0));
        // The active job takes longer than usual.
        let plan = schedule(&[active], &waiting, 500.0);
        assert_eq!(plan.starts, [Some(0.0), Some(10.0)]);
        assert_eq!(schedule(&[], &[], 0.0).free, Some(0.0));
    }

    #[test]
    fn a_job_without_an_expected_time_hides_the_later_starts() {
        let waiting = [Some(10.0), None, Some(20.0)].map(|time| job(None, time));
        let plan = schedule(&[], &waiting, 0.0);
        assert_eq!(plan.starts, [Some(0.0), Some(10.0), None]);
        assert_eq!(plan.free, None);
        let active = active(job(Some(1.0), None), false);
        assert_eq!(schedule(&[active], &waiting, 5.0).starts, [None; 3]);
    }
}
