//! The CPU use and the memory of the computer in the last 30 minutes.

use crate::computer::{ComputerUse, Pressure};

/// How long the dashboard keeps the values, in seconds.
pub const SPAN: f64 = 30.0 * 60.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ComputerPoint {
    /// In seconds since 1970.
    pub time: f64,
    pub used: ComputerUse,
}

/// Two short texts about the last value: the state with its trend, and the numbers. Only the trend
/// uses older values.
pub fn describe(points: &[ComputerPoint]) -> Option<(String, String)> {
    let last = points.last()?;
    let used = last.used;
    let cores = used.cores as f64;
    let is_full = used.free_cores() < 0.1 * cores;
    let state = match used.memory.pressure {
        Pressure::Critical => "The computer is overloaded",
        Pressure::Normal if !is_full => "The computer has room",
        _ => "The computer is busy",
    };
    let before = points.iter().rfind(|p| p.time <= last.time - 60.0);
    let change = before.map_or(0.0, |before| used.busy_cores - before.used.busy_cores);
    // The CPU use always changes a little.
    let trend = if change > 0.15 * cores {
        ", CPU use rises"
    } else if change < -0.15 * cores {
        ", CPU use falls"
    } else {
        ""
    };
    let memory = match used.memory.pressure {
        Pressure::Normal => "",
        Pressure::High => ", memory is low",
        Pressure::Critical => ", memory is very low",
    };
    // With few cores, the rounded number can be all cores although there is still room.
    let most = if is_full { cores } else { cores - 1.0 };
    let busy = used.busy_cores.round().min(most);
    let numbers = format!("{busy} of {cores} cores busy{memory}");
    Some((format!("{state}{trend}"), numbers))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computer::Memory;

    /// The texts for these times and busy cores. The memory is for the last point.
    fn texts(values: &[(f64, f64)], pressure: Pressure) -> (String, String) {
        let point = |&(time, busy_cores)| ComputerPoint {
            time,
            used: ComputerUse {
                cores: 10,
                busy_cores,
                memory: Memory {
                    pressure,
                    available: 0,
                },
            },
        };
        let points: Vec<_> = values.iter().map(point).collect();
        describe(&points).unwrap()
    }

    #[test]
    fn the_state_depends_on_the_free_cores_and_the_memory() {
        let cases = [
            (7.2, Pressure::Normal, "has room", "7 of 10 cores busy"),
            (9.4, Pressure::Normal, "is busy", "9 of 10 cores busy"),
            (
                2.0,
                Pressure::High,
                "is busy",
                "2 of 10 cores busy, memory is low",
            ),
            (
                2.0,
                Pressure::Critical,
                "is overloaded",
                "2 of 10 cores busy, memory is very low",
            ),
        ];
        for (busy, pressure, state, numbers) in cases {
            let expected = (format!("The computer {state}"), numbers.to_string());
            assert_eq!(texts(&[(0.0, busy)], pressure), expected);
        }
        assert_eq!(describe(&[]), None);
    }

    #[test]
    fn the_numbers_fit_the_state_with_few_cores() {
        let numbers = |busy_cores| {
            let memory = Memory {
                pressure: Pressure::Normal,
                available: 0,
            };
            let used = ComputerUse {
                cores: 4,
                busy_cores,
                memory,
            };
            describe(&[ComputerPoint { time: 0.0, used }]).unwrap()
        };
        let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(
            numbers(3.55),
            pair("The computer has room", "3 of 4 cores busy")
        );
        assert_eq!(
            numbers(3.7),
            pair("The computer is busy", "4 of 4 cores busy")
        );
    }

    #[test]
    fn the_state_follows_at_the_next_measurement() {
        let mut values: Vec<_> = (0..12).map(|n| (5.0 * f64::from(n), 10.0)).collect();
        let state = |values: &[_]| texts(values, Pressure::Normal).0;
        assert_eq!(state(&values), "The computer is busy");
        values.push((60.0, 2.0));
        assert_eq!(state(&values), "The computer has room, CPU use falls");
    }

    #[test]
    fn the_trend_compares_with_the_value_of_one_minute_before() {
        let state = |values: &[_]| texts(values, Pressure::Normal).0;
        assert!(state(&[(0.0, 2.0), (30.0, 9.0), (60.0, 5.0)]).ends_with("CPU use rises"));
        assert!(state(&[(0.0, 8.0), (60.0, 5.0)]).ends_with("CPU use falls"));
        assert!(state(&[(0.0, 5.0), (60.0, 6.2)]).ends_with("room"));
        assert!(state(&[(10.0, 1.0), (60.0, 5.0)]).ends_with("room"));
    }
}
