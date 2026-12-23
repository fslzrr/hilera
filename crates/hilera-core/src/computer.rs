//! What the whole computer uses now: its CPU cores and its memory. The load of the system is not
//! good for this, because it is a mean value over about one minute and reacts late.

use std::{
    thread,
    time::{Duration, Instant},
};

use crate::sys;

/// The shortest time between two readings, in ticks of each core. This is 0.2 seconds. A shorter
/// time has too few ticks for a good value.
const MIN_TICKS: u64 = 20;
/// How long `measure` waits for new ticks at most. If many programs ask, macOS repeats an old answer
/// for up to a second.
const LIMIT: Duration = Duration::from_secs(2);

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
    /// The CPU time of all cores together, in ticks of 0.01 seconds. macOS has only 32 bits for
    /// it, so the values start again at 0 after some weeks.
    pub busy: u32,
    pub idle: u32,
    pub cores: usize,
    pub memory: Memory,
}

/// Measures the computer. Keep this value, because the CPU use is a difference between two readings.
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

    /// The use since the last call. If that was less than 0.2 seconds ago, this waits first. The
    /// result is `None` if the system gives no values.
    pub fn measure(&mut self) -> Option<ComputerUse> {
        let end = Instant::now() + LIMIT;
        loop {
            let new = sys::computer()?;
            let old = *self.last.get_or_insert(new);
            let (busy, idle) = ticks(&old, &new);
            if busy + idle >= MIN_TICKS * new.cores as u64 || Instant::now() >= end {
                self.last = Some(new);
                return between(&old, &new);
            }
            thread::sleep(Duration::from_millis(50));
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
        memory: new.memory,
    })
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
            memory: Memory {
                pressure: Pressure::Normal,
                available: 1,
            },
        }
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
