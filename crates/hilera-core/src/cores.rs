//! Tells a job how many cores it can use. This is only a request: nothing stops a command that uses
//! more cores.

use std::{env, ffi::OsStr, thread};

use crate::{beside::FREE_CORES, queue::Facts, say};

/// The number of cores for a job. A script can read it.
const CORES: &str = "HILERA_CORES";
/// Cargo reads its number of build tasks from this variable, and otherwise uses all cores.
///
/// Two similar variables are not here. "make" runs one task at a time without `MAKEFLAGS`, so the
/// variable would give it more tasks and not fewer. `RUST_TEST_THREADS` would win over the
/// configuration file of a project whose tests must not run at the same time, and they would fail.
const CARGO: &str = "CARGO_BUILD_JOBS";

/// The number of cores that the caller chose for this job. A wrong value shows a message.
pub(crate) fn chosen() -> Option<usize> {
    let value = env::var_os(CORES).filter(|value| !value.is_empty())?;
    let cores = parse(&value);
    if cores.is_none() {
        let value = value.to_string_lossy();
        say!("ignores {CORES}={value}. Use a number above 0");
    }
    cores
}

fn parse(value: &OsStr) -> Option<usize> {
    value.to_str()?.parse().ok().filter(|cores| *cores > 0)
}

/// All cores that a job can have. Cargo uses the same number. On Linux, it includes the limits for
/// this process.
pub(crate) fn all() -> usize {
    thread::available_parallelism().map_or(1, usize::from)
}

/// The variables for the command of this job. `is_beside` tells if it starts beside another job, and
/// `chosen` is the number of the caller.
pub(crate) fn variables(
    job: &Facts,
    is_beside: bool,
    chosen: Option<usize>,
) -> Vec<(&'static str, String)> {
    let all = all();
    let cores = chosen.unwrap_or_else(|| share(job, is_beside, all));
    let has_cargo = env::var_os(CARGO).is_some();
    choose(cores, all, chosen.is_some(), has_cargo)
}

/// How many of `all` cores this job can use.
///
/// The command gets the number only once, at its start. A job that starts alone leaves a fifth of the
/// cores to the apps of the user. An exclusive job gets all cores, because it can measure time. The
/// number does not get lower for a job that runs beside it later. That job can end soon, but a lower
/// number would slow down this job until its end.
///
/// A short job beside another one gets the cores that must be free before it starts. A longer job gets
/// half of all cores: it can still run when the other job ends, and a quarter would then slow it down.
///
/// A lower priority is not a good way to help the apps. macOS ignores "nice", and its class
/// "utility" makes a build much slower.
fn share(job: &Facts, is_beside: bool, all: usize) -> usize {
    if job.exclusive {
        all
    } else if !is_beside {
        all - all / 5
    } else if job.short {
        (all as f64 * FREE_CORES).ceil() as usize
    } else {
        all.div_ceil(2)
    }
}

/// `is_chosen` tells if the number is from the caller. `has_cargo` tells if the caller set the
/// variable of Cargo. That value stays.
fn choose(
    cores: usize,
    all: usize,
    is_chosen: bool,
    has_cargo: bool,
) -> Vec<(&'static str, String)> {
    let mut variables = vec![(CORES, cores.to_string())];
    // The variable wins over the configuration file of a project. All cores are the default of
    // Cargo, so the variable would then only hide a lower number in that file.
    if !has_cargo && (is_chosen || cores < all) {
        variables.push((CARGO, cores.to_string()));
    }
    variables
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_leaves_cores_to_the_apps_unless_it_is_exclusive() {
        let job = |exclusive: bool, short| Facts {
            beside: !exclusive,
            always: false,
            short,
            exclusive,
            memory: 0,
            folder: String::new(),
        };
        for (all, alone, short, long) in [
            (1, 1, 1, 1),
            (2, 2, 1, 1),
            (4, 4, 1, 2),
            (5, 4, 2, 3),
            (8, 7, 2, 4),
            (10, 8, 3, 5),
            (16, 13, 4, 8),
        ] {
            assert_eq!(share(&job(true, false), false, all), all);
            assert_eq!(share(&job(false, false), false, all), alone, "{all} cores");
            assert_eq!(share(&job(false, true), false, all), alone, "{all} cores");
            assert_eq!(share(&job(false, true), true, all), short, "{all} cores");
            assert_eq!(share(&job(false, false), true, all), long, "{all} cores");
        }
    }

    #[test]
    fn cargo_gets_a_number_only_if_it_differs_from_its_default_or_the_caller_chose_it() {
        let text = |cores, is_chosen, has_cargo| {
            let variables = choose(cores, 8, is_chosen, has_cargo);
            let text = variables.iter().map(|(name, n)| format!("{name}={n}"));
            text.collect::<Vec<_>>().join(" ")
        };
        let both = |n| format!("HILERA_CORES={n} CARGO_BUILD_JOBS={n}");
        assert_eq!(text(8, false, false), "HILERA_CORES=8");
        assert_eq!(text(2, false, false), both(2));
        assert_eq!(text(2, false, true), "HILERA_CORES=2");
        assert_eq!(text(5, true, false), both(5));
        assert_eq!(text(8, true, false), both(8));
        assert_eq!(text(5, true, true), "HILERA_CORES=5");
    }

    #[test]
    fn the_number_of_the_caller_must_be_above_0() {
        assert_eq!(parse(OsStr::new("5")), Some(5));
        // A shell reads a number that starts with 0 in another way, so the command gets "8".
        assert_eq!(parse(OsStr::new("08")), Some(8));
        for bad in ["0", "-1", "many", "2.5"] {
            assert_eq!(parse(OsStr::new(bad)), None, "{bad}");
        }
    }
}
