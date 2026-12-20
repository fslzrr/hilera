//! Times as text.

/// A length of time for a person, for example "45 s", "12 min" or "2 h 5 min".
pub fn duration(seconds: f64) -> String {
    let seconds = seconds.max(0.0).round() as u64;
    let minutes = seconds.saturating_add(30) / 60;
    match (seconds, minutes / 60) {
        (..60, _) => format!("{seconds} s"),
        (_, 0) => format!("{minutes} min"),
        (_, hours) => format!("{hours} h {} min", minutes % 60),
    }
}

/// A running clock, for example "0:07" or "1:02:03".
pub fn clock(seconds: f64) -> String {
    let seconds = seconds.max(0.0) as u64;
    let (hours, minutes, rest) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{rest:02}")
    } else {
        format!("{minutes}:{rest:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn durations() {
        let cases = [
            (-5.0, "0 s"),
            (59.4, "59 s"),
            (59.6, "1 min"),
            (89.0, "1 min"),
            (90.0, "2 min"),
            (3599.0, "1 h 0 min"),
            (7500.0, "2 h 5 min"),
            (f64::NAN, "0 s"),
        ];
        for (seconds, text) in cases {
            assert_eq!(duration(seconds), text, "{seconds}");
        }
    }

    #[test]
    fn a_time_without_sense_does_not_stop_the_app() {
        // A job name can have any number.
        assert!(duration(1e20).ends_with(" min"));
        assert!(clock(f64::INFINITY).contains(':'));
    }

    #[test]
    fn clocks() {
        assert_eq!(clock(-1.0), "0:00");
        assert_eq!(clock(67.9), "1:07");
        assert_eq!(clock(3723.0), "1:02:03");
    }
}
