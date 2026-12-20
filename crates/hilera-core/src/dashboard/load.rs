//! The load of the computer in the last 30 minutes.

/// How long the dashboard keeps the load, in seconds.
pub const SPAN: f64 = 30.0 * 60.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoadPoint {
    /// In seconds since 1970.
    pub time: f64,
    /// The mean number of tasks that run or wait, over about one minute. If it is above the number
    /// of cores, tasks wait.
    pub load: f64,
}

/// Two short texts about the last value: the state with its trend, and the numbers.
pub fn describe(points: &[LoadPoint], cores: usize) -> Option<(String, String)> {
    let last = points.last()?;
    let (load, room) = (last.load, cores as f64);
    let state = if load < room {
        "The computer has room"
    } else if load < 3.0 * room {
        "The computer is busy"
    } else {
        "The computer is overloaded"
    };
    let before = points.iter().rfind(|p| p.time <= last.time - 60.0);
    let trend = match before {
        Some(before) if load > before.load * 1.05 + 0.3 => ", load rises",
        Some(before) if load < before.load * 0.95 - 0.3 => ", load falls",
        _ => "",
    };
    let numbers = match (load - room).round() {
        1.0 => "1 task waits for a core".to_string(),
        wait if wait > 1.0 => format!("{wait} tasks wait for a core"),
        _ => format!("{} of {cores} cores busy", load.round().min(room)),
    };
    Some((format!("{state}{trend}"), numbers))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(loads: &[(f64, f64)]) -> (String, String) {
        let points: Vec<_> = loads
            .iter()
            .map(|&(time, load)| LoadPoint { time, load })
            .collect();
        describe(&points, 10).unwrap()
    }

    #[test]
    fn the_state_depends_on_the_cores() {
        let pair = |a: &str, b: &str| (a.to_string(), b.to_string());
        assert_eq!(
            texts(&[(0.0, 7.2)]),
            pair("The computer has room", "7 of 10 cores busy")
        );
        assert_eq!(
            texts(&[(0.0, 11.0)]),
            pair("The computer is busy", "1 task waits for a core")
        );
        assert_eq!(
            texts(&[(0.0, 35.0)]),
            pair("The computer is overloaded", "25 tasks wait for a core")
        );
        assert_eq!(describe(&[], 10), None);
    }

    #[test]
    fn the_trend_compares_with_the_value_of_one_minute_before() {
        assert!(
            texts(&[(0.0, 2.0), (30.0, 9.0), (60.0, 5.0)])
                .0
                .ends_with("load rises")
        );
        assert!(texts(&[(0.0, 8.0), (60.0, 5.0)]).0.ends_with("load falls"));
        assert!(texts(&[(0.0, 5.0), (60.0, 5.2)]).0.ends_with("room"));
        assert!(texts(&[(10.0, 1.0), (60.0, 5.0)]).0.ends_with("room"));
    }
}
