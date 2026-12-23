//! Tells a job how many cores it can use. This is only a request: nothing stops a command that uses
//! more cores.

use std::{env, ffi::OsString, thread};

use crate::{beside::FREE_CORES, queue::Place, say};

/// The number of cores for a job. A script can read it.
const CORES: &str = "HILERA_CORES";
/// Variables with the same number, for tools that otherwise use all cores. A tool that runs one task
/// at a time without its variable, for example "make", does not belong here: the variable would give
/// it more tasks and not fewer.
const TOOLS: [&str; 2] = ["CARGO_BUILD_JOBS", "RUST_TEST_THREADS"];

/// The variables for the command of a job that starts in this place. A variable that the caller set
/// is not in the result, so the command gets the value of the caller.
pub(crate) fn variables(place: Place) -> Vec<(&'static str, String)> {
    // Cargo uses the same number. On Linux, it includes the limits for this process.
    let all = thread::available_parallelism().map_or(1, usize::from);
    choose(share(place, all), |name| env::var_os(name))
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

fn choose(cores: usize, caller: impl Fn(&str) -> Option<OsString>) -> Vec<(&'static str, String)> {
    let mut variables = Vec::new();
    let mut cores = cores.to_string();
    match caller(CORES).filter(|value| !value.is_empty()) {
        Some(value) => match value.to_str().and_then(|text| text.parse().ok()) {
            Some(1usize..) => cores = value.to_string_lossy().into_owned(),
            _ => {
                say!(
                    "ignores {CORES}={}. Use a number above 0",
                    value.to_string_lossy()
                );
                variables.push((CORES, cores.clone()));
            }
        },
        None => variables.push((CORES, cores.clone())),
    }
    let is_free = |name: &&str| caller(name).is_none();
    variables.extend(
        TOOLS
            .into_iter()
            .filter(is_free)
            .map(|n| (n, cores.clone())),
    );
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
    fn a_value_of_the_caller_stays() {
        let chosen = |set: &[(&str, &str)]| {
            let value = |name: &str| set.iter().find(|(set, _)| *set == name);
            let chosen = choose(8, |name| value(name).map(|(_, value)| value.into()));
            let text = chosen.iter().map(|(name, value)| format!("{name}={value}"));
            text.collect::<Vec<_>>().join(" ")
        };
        let all = "HILERA_CORES=8 CARGO_BUILD_JOBS=8 RUST_TEST_THREADS=8";
        assert_eq!(chosen(&[]), all);
        assert_eq!(
            chosen(&[("CARGO_BUILD_JOBS", "2")]),
            "HILERA_CORES=8 RUST_TEST_THREADS=8"
        );
        // The tools follow the number of the caller.
        assert_eq!(
            chosen(&[("HILERA_CORES", "5"), ("RUST_TEST_THREADS", "1")]),
            "CARGO_BUILD_JOBS=5"
        );
        for bad in ["", "0", "-1", "many"] {
            assert_eq!(chosen(&[("HILERA_CORES", bad)]), all, "{bad}");
        }
    }
}
