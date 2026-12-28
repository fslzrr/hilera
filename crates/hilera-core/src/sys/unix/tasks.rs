//! What each process uses, read from the system without "ps". One call of "ps" for all processes
//! costs much more, and the queue measures as long as a job runs.

/// A process that this user can measure.
#[derive(Debug, Clone, PartialEq)]
pub struct Task {
    pub pid: i32,
    pub parent: i32,
    /// The process group. A shell with job control makes one for each command.
    pub group: i32,
    /// The start of the process. With `pid`, it is different for each process. On macOS, it is in
    /// microseconds since 1970. On Linux, it is in ticks since the start of the computer.
    pub started: u64,
    /// The device ID of a simulator, if this is its first process. The other processes of the
    /// simulator are below it.
    pub simulator: Option<String>,
}

/// A process of any user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Process {
    pub pid: i32,
    pub parent: i32,
    /// The name of the program file, without its folder. The system keeps only its first 15 or 16
    /// characters.
    pub name: String,
}

/// What a process used until now.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TaskUse {
    /// The CPU time of the process itself, in seconds.
    pub cpu: f64,
    /// The CPU time of the child processes that ended and that the process waited for, in seconds.
    /// This includes the time that these child processes got from their own child processes.
    pub ended: f64,
    /// The memory that the process uses now, in bytes. On macOS, this is the value of Activity
    /// Monitor. It does not count memory that many processes share.
    pub memory: u64,
}

#[cfg(not(target_os = "linux"))]
pub use macos::{arguments, largest_child, processes, task_use, tasks};

#[cfg(target_os = "linux")]
pub use linux::{arguments, largest_child, processes, task_use, tasks};

/// The memory of the largest child process that ended, in the unit of the system.
fn max_rss_of_children() -> u64 {
    // SAFETY: all zeros is a good value for this type, and the function only writes to it.
    let usage = unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_CHILDREN, &mut usage);
        usage
    };
    usage.ru_maxrss.try_into().unwrap_or(0)
}

#[cfg(not(target_os = "linux"))]
mod macos {
    use super::{Process, Task, TaskUse};
    use std::{ffi::CStr, mem, ptr, sync::LazyLock};

    pub fn tasks() -> Vec<Task> {
        pids().into_iter().filter_map(task).collect()
    }

    /// All processes that run now. The list is empty if the system does not give it.
    pub fn processes() -> Vec<Process> {
        pids().into_iter().filter_map(process).collect()
    }

    fn pids() -> Vec<i32> {
        // SAFETY: without a buffer, the function only returns the number of processes.
        let count = unsafe { libc::proc_listallpids(ptr::null_mut(), 0) };
        // Processes can start between the two calls.
        let mut pids = vec![0i32; usize::try_from(count).unwrap_or(0) + 64];
        let size = mem::size_of_val(pids.as_slice()) as i32;
        // SAFETY: the function writes `size` bytes at most.
        let count = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), size) };
        pids.truncate(usize::try_from(count).unwrap_or(0));
        pids
    }

    /// Returns `None` for a process that is gone. The system gives these few facts also for a
    /// process of another user.
    fn process(pid: i32) -> Option<Process> {
        let size = mem::size_of::<libc::proc_bsdshortinfo>() as i32;
        // SAFETY: all zeros is a good value for this type, and the function writes `size` bytes at
        // most.
        let info = unsafe {
            let mut info: libc::proc_bsdshortinfo = mem::zeroed();
            let buffer = (&raw mut info).cast();
            let written = libc::proc_pidinfo(pid, libc::PROC_PIDT_SHORTBSDINFO, 0, buffer, size);
            (written == size).then_some(info)?
        };
        // A long name can use the whole field, without a zero at its end.
        let name = info.pbsi_comm.iter().map(|c| *c as u8);
        let name: Vec<_> = name.take_while(|c| *c != 0).collect();
        Some(Process {
            pid,
            parent: info.pbsi_ppid as i32,
            name: String::from_utf8_lossy(&name).into_owned(),
        })
    }

    /// Returns `None` for a process of another user and for a process that is gone.
    fn task(pid: i32) -> Option<Task> {
        let size = mem::size_of::<libc::proc_bsdinfo>() as i32;
        // SAFETY: all zeros is a good value for this type, and the function writes `size` bytes at
        // most.
        let info = unsafe {
            let mut info: libc::proc_bsdinfo = mem::zeroed();
            let buffer = (&raw mut info).cast();
            let written = libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, buffer, size);
            (written == size).then_some(info)?
        };
        // SAFETY: the system ends the name with a zero.
        let name = unsafe { CStr::from_ptr(info.pbi_comm.as_ptr()) };
        let is_simulator = name.to_bytes() == b"launchd_sim";
        Some(Task {
            pid,
            parent: info.pbi_ppid as i32,
            group: info.pbi_pgid as i32,
            started: info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec,
            simulator: is_simulator
                .then(|| crate::usage::device_ids(&arguments(pid)?).next())
                .flatten(),
        })
    }

    pub fn task_use(pid: i32) -> Option<TaskUse> {
        // SAFETY: all zeros is a good value for this type, and the flavor belongs to the type.
        let info = unsafe {
            let mut info: libc::rusage_info_v2 = mem::zeroed();
            let buffer = (&raw mut info).cast();
            let result = libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V2, buffer);
            (result == 0).then_some(info)?
        };
        let seconds = |ticks: u64| ticks as f64 * *TICK;
        Some(TaskUse {
            cpu: seconds(info.ri_user_time + info.ri_system_time),
            ended: seconds(info.ri_child_user_time + info.ri_child_system_time),
            memory: info.ri_phys_footprint,
        })
    }

    /// The length of one tick of the CPU times, in seconds.
    #[allow(deprecated)]
    static TICK: LazyLock<f64> = LazyLock::new(|| {
        let mut base = libc::mach_timebase_info { numer: 0, denom: 0 };
        // SAFETY: the function only writes to `base`.
        unsafe {
            libc::mach_timebase_info(&mut base);
        }
        f64::from(base.numer) / f64::from(base.denom.max(1)) / 1e9
    });

    /// The arguments of a process, one per line. `None` for a process of another user.
    pub fn arguments(pid: i32) -> Option<String> {
        // The longest list of arguments that macOS allows. The system uses only the first part of
        // the buffer, and only that part costs memory.
        let mut bytes = vec![0u8; 1 << 20];
        let mut size = bytes.len();
        let mut name = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
        // SAFETY: the function writes `size` bytes at most.
        let result = unsafe {
            let buffer = bytes.as_mut_ptr().cast();
            libc::sysctl(name.as_mut_ptr(), 3, buffer, &mut size, ptr::null_mut(), 0)
        };
        if result != 0 {
            return None;
        }
        parse_arguments(bytes.get(..size)?)
    }

    /// The number of arguments, the path of the program, some zeros, the arguments, and the
    /// environment. A zero ends each text.
    fn parse_arguments(bytes: &[u8]) -> Option<String> {
        let (count, rest) = bytes.split_first_chunk()?;
        let count = usize::try_from(i32::from_ne_bytes(*count)).ok()?;
        let path_end = rest.iter().position(|b| *b == 0)?;
        let rest = &rest[path_end..];
        let start = rest.iter().position(|b| *b != 0)?;
        let words = rest[start..].split(|b| *b == 0).take(count);
        let words: Vec<_> = words.map(String::from_utf8_lossy).collect();
        Some(words.join("\n"))
    }

    /// The memory of the largest child process that ended, in bytes.
    pub fn largest_child() -> u64 {
        super::max_rss_of_children()
    }

    #[test]
    fn the_arguments_do_not_have_the_environment() {
        let bytes = |count: i32, text: &str| [&count.to_ne_bytes(), text.as_bytes()].concat();
        let parse = |count, text| parse_arguments(&bytes(count, text));
        let text = "/bin/a\0\0\0\0a\0\0b c\0HOME=/\0";
        assert_eq!(parse(3, text), Some("a\n\nb c".into()));
        assert_eq!(parse(1, "/bin/a"), None);
        assert_eq!(parse(-1, text), None);
        assert_eq!(parse_arguments(&[]), None);
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{Process, Task, TaskUse};
    use std::fs;

    pub fn tasks() -> Vec<Task> {
        let task = |pid| {
            let stat = Stat::read(pid)?;
            Some(Task {
                pid,
                parent: stat.number(1)?,
                group: stat.number(2)?,
                started: stat.number(19)?,
                simulator: None,
            })
        };
        pids().filter_map(task).collect()
    }

    /// All processes that run now. The list is empty if the system does not give it.
    pub fn processes() -> Vec<Process> {
        let process = |pid| {
            let stat = Stat::read(pid)?;
            Some(Process {
                pid,
                parent: stat.number(1)?,
                name: stat.name,
            })
        };
        pids().filter_map(process).collect()
    }

    fn pids() -> impl Iterator<Item = i32> {
        let entries = fs::read_dir("/proc").into_iter().flatten().flatten();
        entries.filter_map(|entry| entry.file_name().to_str()?.parse().ok())
    }

    pub fn task_use(pid: i32) -> Option<TaskUse> {
        let stat = Stat::read(pid)?;
        let seconds = |field| Some(stat.number::<f64>(field)? / system(libc::_SC_CLK_TCK) as f64);
        Some(TaskUse {
            cpu: seconds(11)? + seconds(12)?,
            ended: seconds(13)? + seconds(14)?,
            memory: stat.number::<u64>(21)? * system(libc::_SC_PAGESIZE),
        })
    }

    /// The file "stat" of a process. The second field is the name of the program in parentheses,
    /// and it can contain spaces and parentheses.
    struct Stat {
        name: String,
        /// The third field and all fields after it.
        rest: String,
    }

    impl Stat {
        fn read(pid: i32) -> Option<Self> {
            let bytes = fs::read(format!("/proc/{pid}/stat")).ok()?;
            let text = String::from_utf8_lossy(&bytes);
            let (start, rest) = text.rsplit_once(')')?;
            Some(Self {
                name: start.split_once('(')?.1.to_string(),
                rest: rest.to_string(),
            })
        }

        fn number<T: std::str::FromStr>(&self, field: usize) -> Option<T> {
            self.rest.split_whitespace().nth(field)?.parse().ok()
        }
    }

    fn system(name: i32) -> u64 {
        // SAFETY: the function only returns a number.
        let value = unsafe { libc::sysconf(name) };
        value.try_into().unwrap_or(1).max(1)
    }

    /// The arguments of a process, one per line. `None` for a process without arguments, for
    /// example a part of the system.
    pub fn arguments(pid: i32) -> Option<String> {
        let bytes = fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        // A zero ends each argument.
        let bytes = bytes.strip_suffix(&[0]).unwrap_or(&bytes);
        let text = String::from_utf8_lossy(bytes).replace('\0', "\n");
        (!text.is_empty()).then_some(text)
    }

    /// The memory of the largest child process that ended, in bytes.
    pub fn largest_child() -> u64 {
        super::max_rss_of_children() * 1024
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        process::{Command, Stdio},
        time::{Duration, Instant},
    };

    #[test]
    fn the_time_of_child_processes_stays_after_they_ended() {
        let _guard = crate::test_guard::starts_processes();
        // The shell waits for a child process that uses the CPU for about half a second, and then
        // for a line.
        let work = "perl -e 'while ((times)[0] < 0.5) {}'; echo; read line";
        let mut shell = Command::new("sh");
        shell.args(["-c", work, "a word"]).stdin(Stdio::piped());
        let mut shell = shell.stdout(Stdio::piped()).spawn().unwrap();
        std::io::Read::read_exact(shell.stdout.as_mut().unwrap(), &mut [0]).unwrap();
        let pid = shell.id() as i32;
        let used = task_use(pid).unwrap();
        assert!((0.45..5.0).contains(&used.ended), "{used:?}");
        assert!(used.cpu < 0.4, "{used:?}");
        assert!((10_000..100_000_000).contains(&used.memory), "{used:?}");
        let task = tasks().into_iter().find(|task| task.pid == pid).unwrap();
        assert_eq!(task.parent, std::process::id() as i32);
        assert_eq!(task.group, rustix::process::getpgrp().as_raw_pid());
        assert_eq!(arguments(pid).unwrap(), format!("sh\n-c\n{work}\na word"));
        drop(shell.stdin.take());
        shell.wait().unwrap();
        assert!(task_use(pid).is_none());
        assert!(largest_child() > 10_000);
    }

    #[test]
    fn processes_have_the_processes_of_all_users() {
        let _guard = crate::test_guard::starts_processes();
        let mut child = Command::new("sleep").arg("60").spawn().unwrap();
        let all = processes();
        child.kill().unwrap();
        child.wait().unwrap();
        let find = |pid| all.iter().find(|process| process.pid == pid);
        let expected = Process {
            pid: child.id() as i32,
            parent: std::process::id() as i32,
            name: "sleep".into(),
        };
        assert_eq!(find(expected.pid), Some(&expected));
        // The first process belongs to root.
        assert_eq!(find(1).unwrap().parent, 0);
    }

    #[test]
    fn a_measurement_is_much_faster_than_ps() {
        let began = Instant::now();
        let all = tasks();
        let own = all.iter().filter(|task| task_use(task.pid).is_some());
        let own = own.filter(|t| arguments(t.pid).is_some()).count();
        let time = began.elapsed();
        println!("{} processes, {own} with arguments: {time:?}", all.len());
        // The usual time is some milliseconds. The limit is high, because tests run on busy
        // computers.
        assert!(time < Duration::from_secs(2), "{time:?}");
    }
}
