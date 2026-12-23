//! What the whole computer uses now: its CPU cores and its memory. The load of the system is not
//! good for this, because it is a mean value over about one minute and reacts late.

use std::{
    thread,
    time::{Duration, Instant},
};

use crate::sys;

/// The shortest time between two readings. A shorter time has too few ticks for a good value.
const MIN_TIME: Duration = Duration::from_millis(220);
/// A shorter difference, in ticks of each core, is an old answer of the system. macOS answers only a
/// few requests per second and then repeats the last answer until the second is over.
const MIN_TICKS: u64 = 10;
/// How long `measure` waits for new ticks at most.
const LIMIT: Duration = Duration::from_secs(2);
/// The memory pressure is high if some tasks waited for memory in this share of the time. It is
/// critical if all tasks waited at the same time for this share.
const MAX_WAIT: f64 = 0.1;

/// What the computer uses. A process of any user counts.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ComputerUse {
    pub cores: usize,
    /// How many cores were busy, as a mean value since the measurement before. It is never above
    /// `cores`.
    pub busy_cores: f64,
    /// At the moment of the measurement.
    pub memory: Memory,
}

impl ComputerUse {
    /// How many cores have no work.
    pub fn free_cores(&self) -> f64 {
        self.cores as f64 - self.busy_cores
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Memory {
    pub pressure: Pressure,
    /// The memory that new processes can get without a cost for the other ones, in bytes. It
    /// includes copies of files that the system can drop.
    pub available: u64,
}

/// How hard it is for the system to give memory to the processes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Pressure {
    Normal,
    /// The system compresses or moves memory, and this costs time.
    High,
    /// The processes wait for memory, or the system soon ends some of them.
    Critical,
}

/// The counters of the system at one moment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reading {
    pub time: Instant,
    /// The CPU time of all cores together, in ticks of 0.01 seconds. macOS has only 32 bits for
    /// it, so the values start again at 0 after some weeks.
    pub busy: u32,
    pub idle: u32,
    pub cores: usize,
    pub available: u64,
    /// The memory pressure at this moment.
    pub pressure: Pressure,
    /// How long some tasks and all tasks waited for memory until now. If the system knows this, it
    /// replaces `pressure`.
    pub waited: Option<(Duration, Duration)>,
}

/// Measures the computer. The CPU use is a difference between two readings, so keep this value only
/// if you call `measure` every few seconds. For one value, make a new meter: an old one gives the
/// mean value since its last call.
pub struct ComputerMeter {
    last: Option<Reading>,
}

impl ComputerMeter {
    /// The first measurement starts at this moment.
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self {
            last: sys::computer(),
        }
    }

    /// The use since the last call. If that was less than 0.2 seconds ago, this waits first,
    /// usually for 0.2 seconds and never for much more than 2 seconds. The result is `None` if the system gives no values.
    pub fn measure(&mut self) -> Option<ComputerUse> {
        let end = Instant::now() + LIMIT;
        if let Some(last) = &self.last {
            // Each request counts for the limit of macOS, so this does not ask too early.
            thread::sleep(MIN_TIME.saturating_sub(last.time.elapsed()));
        }
        loop {
            let new = sys::computer()?;
            let old = *self.last.get_or_insert(new);
            let (busy, idle) = ticks(&old, &new);
            if busy + idle >= MIN_TICKS * new.cores as u64 || Instant::now() >= end {
                self.last = Some(new);
                return between(&old, &new);
            }
            thread::sleep(MIN_TIME);
        }
    }
}

/// The busy and the idle ticks between two readings.
fn ticks(old: &Reading, new: &Reading) -> (u64, u64) {
    // On Linux, the idle time can go back a little. The difference is then below 0.
    let ticks = |old: u32, new: u32| new.wrapping_sub(old).cast_signed().max(0) as u64;
    (ticks(old.busy, new.busy), ticks(old.idle, new.idle))
}

fn between(old: &Reading, new: &Reading) -> Option<ComputerUse> {
    let (busy, idle) = ticks(old, new);
    let share = busy as f64 / (busy + idle) as f64;
    (busy + idle > 0).then_some(ComputerUse {
        cores: new.cores,
        busy_cores: share * new.cores as f64,
        memory: Memory {
            pressure: pressure(old, new),
            available: new.available,
        },
    })
}

fn pressure(old: &Reading, new: &Reading) -> Pressure {
    let (Some(old_waited), Some(waited)) = (old.waited, new.waited) else {
        return new.pressure;
    };
    let limit = (new.time - old.time).mul_f64(MAX_WAIT);
    if waited.1.saturating_sub(old_waited.1) >= limit {
        Pressure::Critical
    } else if waited.0.saturating_sub(old_waited.0) >= limit {
        Pressure::High
    } else {
        Pressure::Normal
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn reading(busy: u32, idle: u32) -> Reading {
        Reading {
            busy,
            idle,
            cores: 10,
            time: Instant::now(),
            available: 1,
            pressure: Pressure::Normal,
            waited: None,
        }
    }

    #[test]
    fn the_waits_for_memory_count_only_since_the_last_reading() {
        let old = Reading {
            waited: Some((Duration::from_secs(900), Duration::from_secs(800))),
            ..reading(0, 0)
        };
        let after = |some, all| {
            let (some, all) = (Duration::from_millis(some), Duration::from_millis(all));
            let new = Reading {
                time: old.time + Duration::from_secs(5),
                waited: old.waited.map(|waited| (waited.0 + some, waited.1 + all)),
                // The waits are more exact.
                pressure: Pressure::Critical,
                ..old
            };
            pressure(&old, &new)
        };
        assert_eq!(after(0, 0), Pressure::Normal);
        assert_eq!(after(499, 0), Pressure::Normal);
        assert_eq!(after(500, 499), Pressure::High);
        assert_eq!(after(500, 500), Pressure::Critical);
        let high = Reading {
            pressure: Pressure::High,
            ..reading(0, 0)
        };
        assert_eq!(pressure(&old, &high), Pressure::High, "no waits are known");
    }

    #[test]
    fn the_cpu_use_is_the_share_of_the_busy_ticks() {
        let busy = |old, new| between(&old, &new).map(|used| used.busy_cores);
        assert_eq!(busy(reading(500, 500), reading(700, 1300)), Some(2.0));
        assert_eq!(busy(reading(5, 5), reading(9, 5)), Some(10.0));
        assert_eq!(busy(reading(5, 5), reading(5, 5)), None);
        let near_end = reading(u32::MAX - 9, u32::MAX);
        assert_eq!(busy(near_end, reading(10, 19)), Some(5.0), "a new start");
        assert_eq!(busy(reading(5, 500), reading(9, 499)), Some(10.0));
        let used = between(&reading(0, 0), &reading(25, 75)).unwrap();
        assert_eq!(used.free_cores(), 7.5);
    }

    #[test]
    fn a_measurement_directly_after_another_one_waits() {
        let mut meter = ComputerMeter::new();
        for _ in 0..2 {
            let began = Instant::now();
            let used = meter.measure().unwrap();
            assert!(began.elapsed() > Duration::from_millis(100));
            let cores = used.cores as f64;
            assert!((0.0..=cores).contains(&used.busy_cores), "{used:?}");
        }
    }

    #[test]
    fn the_work_of_a_process_counts() {
        let _guard = crate::test_guard::starts_processes();
        let mut meter = ComputerMeter::new();
        let work = "while ((times)[0] < 60) {}";
        let mut child = Command::new("perl").args(["-e", work]).spawn().unwrap();
        thread::sleep(Duration::from_secs(1));
        let used = meter.measure();
        child.kill().unwrap();
        child.wait().unwrap();
        // The process uses one core. The limit is low, because the start takes some time.
        assert!(used.unwrap().busy_cores > 0.5, "{used:?}");
    }
}
