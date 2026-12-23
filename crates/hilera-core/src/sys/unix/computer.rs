//! The counters of the whole computer, read from the system without a command.

use crate::computer::{Pressure, Reading};
use std::time::{Duration, Instant};

/// What the system tells about the memory. `Reading` describes the fields.
#[derive(Debug, PartialEq)]
struct Memory {
    available: u64,
    pressure: Pressure,
    waited: Option<(Duration, Duration)>,
}

/// Reads the counters now. The result is `None` if the system does not give one of them.
pub fn computer() -> Option<Reading> {
    let (busy, idle) = system::ticks()?;
    let memory = system::memory()?;
    Some(Reading {
        time: Instant::now(),
        busy,
        idle,
        cores: usize::try_from(system_value(libc::_SC_NPROCESSORS_ONLN)?).ok()?,
        available: memory.available,
        pressure: memory.pressure,
        waited: memory.waited,
    })
}

fn system_value(name: i32) -> Option<u64> {
    // SAFETY: the function only returns a number.
    let value = unsafe { libc::sysconf(name) };
    value.try_into().ok().filter(|value| *value > 0)
}

#[cfg(not(target_os = "linux"))]
mod system {
    use super::{Memory, Pressure, system_value};
    use std::{ffi::CStr, mem, ptr, sync::LazyLock};

    /// The right to ask the system about this computer. Each call of `mach_host_self` counts, so
    /// this calls it only one time.
    #[allow(deprecated)]
    // SAFETY: the function only returns a number.
    static HOST: LazyLock<libc::mach_port_t> = LazyLock::new(|| unsafe { libc::mach_host_self() });

    /// The CPU time of all cores together, in ticks: busy and idle.
    pub fn ticks() -> Option<(u32, u32)> {
        let mut count = libc::HOST_CPU_LOAD_INFO_COUNT;
        // SAFETY: all zeros is a good value for this type, and `count` is its size.
        let info = unsafe {
            let mut info: libc::host_cpu_load_info = mem::zeroed();
            let buffer = (&raw mut info).cast();
            let result = libc::host_statistics(*HOST, libc::HOST_CPU_LOAD_INFO, buffer, &mut count);
            (result == libc::KERN_SUCCESS).then_some(info)?
        };
        let ticks = |state: libc::c_int| info.cpu_ticks[state as usize];
        let busy = ticks(libc::CPU_STATE_USER)
            .wrapping_add(ticks(libc::CPU_STATE_SYSTEM))
            .wrapping_add(ticks(libc::CPU_STATE_NICE));
        Some((busy, ticks(libc::CPU_STATE_IDLE)))
    }

    pub fn memory() -> Option<Memory> {
        let pressure = match number::<i32>(c"kern.memorystatus_vm_pressure_level")? {
            1 => Pressure::Normal,
            2 => Pressure::High,
            _ => Pressure::Critical,
        };
        let mut count = libc::HOST_VM_INFO64_COUNT;
        // SAFETY: all zeros is a good value for this type, and `count` is its size.
        let info = unsafe {
            let mut info: libc::vm_statistics64 = mem::zeroed();
            let buffer = (&raw mut info).cast();
            let result = libc::host_statistics64(*HOST, libc::HOST_VM_INFO64, buffer, &mut count);
            (result == libc::KERN_SUCCESS).then_some(info)?
        };
        // This is "Memory Used" of Activity Monitor: the memory of the apps, of the system and of
        // the compressor. The rest is free, or it has copies of files that the system can drop.
        let used = u64::from(info.internal_page_count).saturating_sub(info.purgeable_count.into())
            + u64::from(info.wire_count)
            + u64::from(info.compressor_page_count);
        let used = used * system_value(libc::_SC_PAGESIZE)?;
        // The system keeps a part of the memory for itself from its start. Older versions of macOS
        // do not tell the size without this part.
        let all = number::<u64>(c"hw.memsize_usable").or_else(|| number(c"hw.memsize"))?;
        Some(Memory {
            available: all.saturating_sub(used),
            pressure,
            waited: None,
        })
    }

    /// A value of the system. `T` must be the integer type that the system uses for it.
    fn number<T: Copy + Default>(name: &CStr) -> Option<T> {
        let mut value = T::default();
        let mut size = mem::size_of::<T>();
        // SAFETY: the function writes `size` bytes at most, and each integer is a good value.
        let result = unsafe {
            let buffer = (&raw mut value).cast();
            libc::sysctlbyname(name.as_ptr(), buffer, &mut size, ptr::null_mut(), 0)
        };
        (result == 0 && size == mem::size_of::<T>()).then_some(value)
    }
}

#[cfg(target_os = "linux")]
mod system {
    use super::{Memory, parse};
    use std::fs;

    /// The CPU time of all cores together, in ticks: busy and idle.
    pub fn ticks() -> Option<(u32, u32)> {
        parse::ticks(&fs::read_to_string("/proc/stat").ok()?)
    }

    pub fn memory() -> Option<Memory> {
        let sizes = fs::read_to_string("/proc/meminfo").ok()?;
        // Some systems do not have this file, or give an error when a program reads it.
        let waits = fs::read_to_string("/proc/pressure/memory").unwrap_or_default();
        parse::memory(&sizes, &waits)
    }
}

/// The files of Linux.
#[cfg(any(test, target_os = "linux"))]
mod parse {
    use super::{Duration, Memory, Pressure};

    /// The first line has the ticks of all cores: user, nice, system, idle, iowait, irq, softirq
    /// and steal. The two numbers after them are already a part of "user" and "nice".
    pub fn ticks(stat: &str) -> Option<(u32, u32)> {
        let line = stat.lines().next()?.strip_prefix("cpu ")?;
        let ticks: Vec<u64> = line
            .split_whitespace()
            .take(8)
            .map(|ticks| ticks.parse().ok())
            .collect::<Option<_>>()?;
        // While a core waits for a disk, it is free for other work.
        let idle = ticks.get(3)? + ticks.get(4)?;
        let all: u64 = ticks.iter().sum();
        // `Reading` needs only the last 32 bits.
        Some(((all - idle) as u32, idle as u32))
    }

    pub fn memory(meminfo: &str, waits: &str) -> Option<Memory> {
        let bytes = |name: &str| {
            let line = meminfo.lines().find_map(|line| line.strip_prefix(name))?;
            let kilobytes: u64 = line.split_whitespace().next()?.parse().ok()?;
            Some(kilobytes * 1024)
        };
        let available = bytes("MemAvailable:")?;
        let share = available as f64 / bytes("MemTotal:")? as f64;
        Some(Memory {
            available,
            pressure: if share < 0.05 {
                Pressure::Critical
            } else if share < 0.1 {
                Pressure::High
            } else {
                Pressure::Normal
            },
            waited: total(waits, "some ").zip(total(waits, "full ")),
        })
    }

    /// How long some tasks or all tasks waited for memory since the start of the computer. The
    /// system also has mean values, but the shortest one is over 10 seconds and reacts late.
    fn total(waits: &str, line: &str) -> Option<Duration> {
        let line = waits.lines().find_map(|text| text.strip_prefix(line))?;
        let mut parts = line.split_whitespace();
        let total = parts.find_map(|part| part.strip_prefix("total="))?;
        Some(Duration::from_micros(total.parse().ok()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ticks_of_linux() {
        let stat = "cpu  100 20 30 1000 200 4 5 6 70 8\ncpu0 1 1 1 1 1 1 1 1 1 1\n";
        assert_eq!(parse::ticks(stat), Some((165, 1200)));
        let long = "cpu  4294967296 0 7 4294967299 0 0 0 0 0 0\n";
        assert_eq!(parse::ticks(long), Some((7, 3)));
        for bad in ["", "cpu  1 2 3", "cpu  1 2 3 4 a", "intr 1 2 3 4 5"] {
            assert_eq!(parse::ticks(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_memory_of_linux() {
        let sizes = |available: u64| {
            format!("MemTotal: 1000 kB\nMemFree: 1 kB\nMemAvailable: {available} kB\n")
        };
        let memory = |available| parse::memory(&sizes(available), "").unwrap();
        assert_eq!(memory(100).available, 102_400);
        assert_eq!(memory(100).pressure, Pressure::Normal);
        assert_eq!(memory(99).pressure, Pressure::High);
        assert_eq!(memory(49).pressure, Pressure::Critical);
        assert_eq!(memory(49).waited, None);
        let waits = "some avg10=9.00 avg60=9.00 avg300=9.00 total=2000000\nfull avg10=9.00 avg60=9.00 avg300=9.00 total=7\n";
        let waited = parse::memory(&sizes(100), waits).unwrap().waited;
        let expected = (Duration::from_secs(2), Duration::from_micros(7));
        assert_eq!(waited, Some(expected));
        assert_eq!(parse::memory("", waits), None);
    }

    #[test]
    fn the_counters_of_this_computer_are_known() {
        let reading = computer().unwrap();
        assert!(reading.cores >= 1);
        assert!(reading.available > 1_000_000, "{reading:?}");
    }
}
