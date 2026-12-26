//! Tells a job how many cores it can use. This is only a request: nothing stops a command that uses
//! more cores.

use std::{env, ffi::OsStr, thread};

use crate::{beside::FREE_CORES, queue::Place, say};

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

/// The variables for the command of a job that starts in this place. `chosen` is the number of the
/// caller.
pub(crate) fn variables(place: Place, chosen: Option<usize>) -> Vec<(&'static str, String)> {
    // Cargo uses the same number. On Linux, it includes the limits for this process.
    let all = thread::available_parallelism().map_or(1, usize::from);
    choose(place, all, chosen, env::var_os(CARGO).is_some())
}

/// How many of `all` cores a job in this place can use.
///
/// The command gets the number only once, at its start. A job in the main place gets all cores, also
/// if a short job runs beside it now or later. The short job ends soon, but a lower number would slow
/// down the long job until its end. A short job gets the cores that must be free before it starts.
fn share(place: Place, all: usize) -> usize {
    match place {
        Place::Main => all,
        Place::Beside => (all as f64 * FREE_CORES).ceil() as usize,
    }
}

/// `has_cargo` tells if the caller set the variable of Cargo. That value stays.
fn choose(
    place: Place,
    all: usize,
    chosen: Option<usize>,
    has_cargo: bool,
) -> Vec<(&'static str, String)> {
    let cores = chosen.unwrap_or_else(|| share(place, all));
    let mut variables = vec![(CORES, cores.to_string())];
    // The variable wins over the configuration file of a project. All cores are the default of
    // Cargo, so the variable would then only hide a lower number in that file.
    if !has_cargo && (chosen.is_some() || cores < all) {
        variables.push((CARGO, cores.to_string()));
    }
    variables
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_job_beside_another_one_gets_a_quarter_of_the_cores() {
        for (all, beside) in [(1, 1), (2, 1), (4, 1), (8, 2), (10, 3), (16, 4)] {
            assert_eq!(share(Place::Main, all), all);
            assert_eq!(share(Place::Beside, all), beside, "{all} cores");
        }
    }

    #[test]
    fn cargo_gets_a_number_only_if_it_differs_from_its_default_or_the_caller_chose_it() {
        let text = |place, chosen, has_cargo| {
            let variables = choose(place, 8, chosen, has_cargo);
            let text = variables.iter().map(|(name, n)| format!("{name}={n}"));
            text.collect::<Vec<_>>().join(" ")
        };
        let both = |n| format!("HILERA_CORES={n} CARGO_BUILD_JOBS={n}");
        assert_eq!(text(Place::Main, None, false), "HILERA_CORES=8");
        assert_eq!(text(Place::Beside, None, false), both(2));
        assert_eq!(text(Place::Beside, None, true), "HILERA_CORES=2");
        for place in Place::ALL {
            assert_eq!(text(place, Some(5), false), both(5));
            assert_eq!(text(place, Some(8), false), both(8));
            assert_eq!(text(place, Some(5), true), "HILERA_CORES=5");
        }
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
