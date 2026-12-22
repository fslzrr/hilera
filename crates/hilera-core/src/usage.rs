//! What a job uses: its processes and its simulators.
//!
//! macOS starts the processes of a simulator, so they are not below the job. But a process of the
//! job names the device ID of each simulator that it uses, for example
//! `xcodebuild -destination id=<device ID>`. The first process of a simulator, `launchd_sim`, has
//! the same ID in its command. So this finds the simulators of a job, also if other jobs or the user
//! have other simulators open.

use std::{
    collections::{HashMap, HashSet},
    process,
    sync::mpsc::{self, RecvTimeoutError, Sender},
    thread::{self, JoinHandle},
    time::Duration,
};

use crate::{
    events::now,
    sys::{self, Task, TaskUse},
};

/// How often the queue measures a job. At the start of the job, it measures more often, because the
/// job can be short.
const MEASURE: Duration = Duration::from_secs(2);
const FIRST: Duration = Duration::from_millis(50);

/// What a job used from its start to its end.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Used {
    /// In seconds.
    pub cpu_time: f64,
    /// The highest measured value, in bytes. It is never below the memory of the largest process
    /// that the command or its child processes waited for.
    pub peak_memory: u64,
}

/// Measures the active job of this process on a thread of its own.
pub(crate) struct Measurement {
    stop: Sender<()>,
    thread: JoinHandle<Meter>,
}

impl Measurement {
    pub fn start() -> Self {
        let mut meter = Meter::new(process::id() as i32, now());
        let (stop, stopped) = mpsc::channel();
        let thread = thread::spawn(move || {
            let mut rest = FIRST;
            loop {
                meter.measure();
                if stopped.recv_timeout(rest) != Err(RecvTimeoutError::Timeout) {
                    return meter;
                }
                rest = (rest * 2).min(MEASURE);
            }
        });
        Self { stop, thread }
    }

    /// Call this after this process waited for the end of the command. The system then knows the
    /// CPU time of all processes of the command, also of those that ended between two measurements.
    pub fn end(self) -> Option<Used> {
        drop(self.stop);
        let mut meter = self.thread.join().ok()?;
        meter.measure();
        Some(Used {
            cpu_time: meter.cpu_time,
            // A process can start, use much memory and end between two measurements.
            peak_memory: meter.peak_memory.max(sys::largest_child()),
        })
    }
}

/// Adds up what the processes of one job use. Keep this value for the whole job.
pub(crate) struct Meter {
    /// The queue process of the job. Only its child processes count, and not the process itself.
    queue: i32,
    /// The start of the job, in microseconds since 1970.
    since: u64,
    /// The device IDs that the processes of the job named until now.
    named: HashSet<String>,
    /// The processes of the last measurement.
    members: HashMap<i32, Member>,
    /// The CPU time of processes that ended and whose parent does not have it.
    settled: f64,
    /// Until the last measurement, in seconds.
    pub cpu_time: f64,
    /// At the last measurement, in bytes.
    pub memory: u64,
    pub peak_memory: u64,
}

struct Member {
    started: u64,
    parent: i32,
    /// It is a process of a simulator.
    is_simulated: bool,
    /// Its own CPU time and that of its child processes that ended.
    cpu: f64,
    /// The part of `cpu` from before the job.
    before: f64,
}

impl Meter {
    /// Measures the job of a queue process. `since` is its start, in seconds since 1970.
    pub fn new(queue: i32, since: f64) -> Self {
        Self {
            queue,
            since: (since * 1e6) as u64,
            named: HashSet::new(),
            members: HashMap::new(),
            settled: 0.0,
            cpu_time: 0.0,
            memory: 0,
            peak_memory: 0,
        }
    }

    pub fn measure(&mut self) {
        self.add(&sys::tasks(), sys::task_use, sys::arguments);
    }

    fn add(
        &mut self,
        tasks: &[Task],
        usage: impl Fn(i32) -> Option<TaskUse>,
        arguments: impl Fn(i32) -> Option<String>,
    ) {
        let mut below: HashMap<i32, Vec<&Task>> = HashMap::new();
        for task in tasks.iter().filter(|task| task.pid != self.queue) {
            below.entry(task.parent).or_default().push(task);
        }
        // A process stays in the job if its parent ends before it.
        let old = &self.members;
        let known = |is_simulated| {
            tasks.iter().filter(move |task| {
                let member = old.get(&task.pid);
                member.is_some_and(|m| m.started == task.started && m.is_simulated == is_simulated)
            })
        };
        let children = below.get(&self.queue).into_iter().flatten().copied();
        let family = with_children(children.chain(known(false)), &below);
        // Each measurement reads the arguments again, because a process can start another program
        // in its own place. The queue process has the whole command of the job in its arguments.
        for pid in family.keys().chain([&self.queue]) {
            if let Some(text) = arguments(*pid) {
                self.named.extend(device_ids(&text));
            }
        }
        let is_named = |task: &&Task| {
            let device = task.simulator.as_ref();
            device.is_some_and(|device| self.named.contains(device))
        };
        let simulators = tasks.iter().filter(is_named).chain(known(true));
        let simulated = with_children(simulators, &below);

        self.memory = 0;
        let mut members = HashMap::new();
        let all = family.into_values().map(|task| (task, false));
        for (task, is_simulated) in all.chain(simulated.into_values().map(|task| (task, true))) {
            let Some(used) = usage(task.pid) else {
                continue;
            };
            self.memory += used.memory;
            let cpu = used.cpu + used.ended;
            let before = match old.get(&task.pid).filter(|old| old.started == task.started) {
                Some(old) => old.before,
                // The simulator was open before the job.
                None if is_simulated && task.started < self.since => cpu,
                None => 0.0,
            };
            let member = Member {
                started: task.started,
                parent: task.parent,
                is_simulated,
                cpu,
                before,
            };
            members.insert(task.pid, member);
        }
        for (pid, old) in &self.members {
            if members.get(pid).is_some_and(|m| m.started == old.started) {
                continue;
            }
            // The parent now has all the time of the process, also the part from before the job.
            self.settled -= old.before;
            if !self.has_heir(old, &members) {
                self.settled += old.cpu;
            }
        }
        self.members = members;
        self.peak_memory = self.peak_memory.max(self.memory);
        let ended = usage(self.queue).map_or(0.0, |queue| queue.ended);
        let running: f64 = self.members.values().map(|m| m.cpu - m.before).sum();
        self.cpu_time = ended + self.settled + running;
    }

    /// Tells if a process that still runs got the CPU time of a process that ended. The time goes
    /// to the parent. If the parent ended too, the time went on to the parent of the parent.
    fn has_heir(&self, ended: &Member, members: &HashMap<i32, Member>) -> bool {
        let mut parent = ended.parent;
        // A process number can be in use again, so the parents can make a circle.
        for _ in 0..=self.members.len() {
            if parent == self.queue {
                return true;
            }
            let Some(old) = self.members.get(&parent) else {
                return false;
            };
            if members
                .get(&parent)
                .is_some_and(|m| m.started == old.started)
            {
                return true;
            }
            parent = old.parent;
        }
        false
    }
}

/// These processes and all processes below them.
fn with_children<'a>(
    tasks: impl Iterator<Item = &'a Task>,
    below: &HashMap<i32, Vec<&'a Task>>,
) -> HashMap<i32, &'a Task> {
    let mut open: Vec<_> = tasks.collect();
    let mut found = HashMap::new();
    while let Some(task) = open.pop() {
        if found.insert(task.pid, task).is_none() {
            open.extend(below.get(&task.pid).into_iter().flatten());
        }
    }
    found
}

/// The device IDs in a text, for example "157C8187-7920-4F54-ABAB-A19688606668".
pub(crate) fn device_ids(text: &str) -> impl Iterator<Item = String> {
    let words = text.split(|c: char| !c.is_ascii_hexdigit() && c != '-');
    let is_id = |word: &&str| {
        let is_dash = |n| matches!(n, 8 | 13 | 18 | 23);
        word.len() == 36
            && word
                .bytes()
                .enumerate()
                .all(|(n, b)| (b == b'-') == is_dash(n))
    };
    words.filter(is_id).map(str::to_ascii_uppercase)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: &str = "157C8187-7920-4F54-ABAB-A19688606668";
    const TWO: &str = "00000000-0000-0000-0000-000000000002";
    const QUEUE: i32 = 7;
    /// The start of the job, in microseconds.
    const START: u64 = 1_000_000;

    /// A process with its CPU time, the time of its ended child processes, and its arguments. Each
    /// one uses 100 bytes.
    #[derive(Clone)]
    struct Fake(Task, f64, f64, String);

    fn fake(pid: i32, parent: i32, cpu: f64, ended: f64, command: &str) -> Fake {
        let task = Task {
            pid,
            parent,
            started: START + pid as u64,
            simulator: None,
        };
        Fake(task, cpu, ended, command.into())
    }

    fn simulator(pid: i32, device: &str, cpu: f64, ended: f64) -> Fake {
        let mut fake = fake(pid, 1, cpu, ended, "");
        fake.0.simulator = Some(device.into());
        fake
    }

    fn meter() -> Meter {
        Meter::new(QUEUE, START as f64 / 1e6)
    }

    /// The CPU time and the memory after a measurement of these processes.
    fn measure(meter: &mut Meter, fakes: &[Fake]) -> (f64, u64) {
        let tasks: Vec<_> = fakes.iter().map(|fake| fake.0.clone()).collect();
        let find = |pid| fakes.iter().find(|fake| fake.0.pid == pid);
        let usage = |pid| {
            find(pid).map(|fake| TaskUse {
                cpu: fake.1,
                ended: fake.2,
                memory: 100,
            })
        };
        meter.add(&tasks, usage, |pid| Some(find(pid)?.3.clone()));
        (meter.cpu_time, meter.memory)
    }

    #[test]
    fn only_the_simulators_that_the_job_names_count() {
        let mut meter = meter();
        let mut table = vec![
            fake(QUEUE, 1, 50.0, 0.0, "hilera check"),
            fake(8, QUEUE, 1.0, 0.0, "sh check"),
            simulator(20, ONE, 2.0, 0.0),
            fake(21, 20, 4.0, 0.0, "SpringBoard"),
            simulator(30, TWO, 8.0, 0.0),
            fake(31, 30, 16.0, 0.0, "SpringBoard"),
            // This process is not of the job.
            fake(40, 1, 32.0, 0.0, &format!("simctl boot {TWO}")),
        ];
        assert_eq!(measure(&mut meter, &table), (1.0, 100));
        let boot = format!("simslim\non\n{}", ONE.to_lowercase());
        table.push(fake(9, 8, 0.0, 0.0, &boot));
        assert_eq!(measure(&mut meter, &table), (7.0, 400));
        // The simulator stays in the job after the process that named it ended.
        table.pop();
        assert_eq!(measure(&mut meter, &table), (7.0, 300));
        assert_eq!(meter.peak_memory, 400);

        // The queue process has the command of the job.
        let mut other = Meter::new(QUEUE, 0.0);
        table[0].3 = format!("hilera\ncheck\nxcodebuild\nid={TWO}");
        assert_eq!(measure(&mut other, &table), (25.0, 300));
    }

    #[test]
    fn the_time_of_a_simulator_from_before_the_job_does_not_count() {
        let mut meter = meter();
        let mut table = vec![
            fake(QUEUE, 1, 0.0, 0.0, ONE),
            simulator(20, ONE, 5.0, 100.0),
            fake(21, 20, 40.0, 0.0, ""),
        ];
        table[1].0.started = START - 9;
        table[2].0.started = START - 8;
        assert_eq!(measure(&mut meter, &table).0, 0.0);
        table[2].1 = 43.0;
        table.push(fake(22, 20, 1.0, 0.0, ""));
        assert_eq!(measure(&mut meter, &table).0, 4.0);
        // The old process ended 1 second later, and the simulator got all of its time.
        table.remove(2);
        table[1].2 = 144.0;
        assert_eq!(measure(&mut meter, &table).0, 5.0);
        // The simulator shuts down.
        assert_eq!(measure(&mut meter, &table[..1]), (5.0, 0));
    }

    #[test]
    fn the_time_of_an_ended_process_counts_one_time() {
        let mut meter = meter();
        let table = [
            fake(QUEUE, 1, 0.0, 0.0, ""),
            fake(8, QUEUE, 1.0, 0.0, ""),
            fake(9, 8, 2.0, 0.0, ""),
            fake(10, 9, 4.0, 0.0, ""),
        ];
        assert_eq!(measure(&mut meter, &table).0, 7.0);
        // Two processes ended, and also one that no measurement saw. It used 8 seconds.
        let rest = [table[0].clone(), fake(8, QUEUE, 1.0, 14.0, "")];
        assert_eq!(measure(&mut meter, &rest).0, 15.0);
        let end = [fake(QUEUE, 1, 0.0, 15.5, "")];
        assert_eq!(measure(&mut meter, &end).0, 15.5);
    }

    #[test]
    fn a_process_without_its_parent_stays_in_the_job() {
        let mut meter = meter();
        let queue = fake(QUEUE, 1, 0.0, 0.0, "");
        let parent = fake(8, QUEUE, 1.0, 0.0, "");
        let table = [queue.clone(), parent, fake(9, 8, 2.0, 0.0, "")];
        assert_eq!(measure(&mut meter, &table).0, 3.0);
        let queue = fake(QUEUE, 1, 0.0, 1.0, "");
        let table = [queue.clone(), fake(9, 1, 3.0, 0.0, "")];
        assert_eq!(measure(&mut meter, &table), (4.0, 100));
        assert_eq!(measure(&mut meter, std::slice::from_ref(&queue)).0, 4.0);
        // Another process gets the same number.
        let mut other = fake(9, 1, 50.0, 0.0, "");
        other.0.started += 1;
        assert_eq!(measure(&mut meter, &[queue, other]).0, 4.0);
    }

    #[test]
    fn device_ids_in_a_command() {
        let text = format!(
            "-destination\nplatform=iOS Simulator,id={}\n/Devices/{TWO}/data {ONE}0 {}",
            ONE.to_lowercase(),
            ONE.replace('-', "0"),
        );
        assert_eq!(device_ids(&text).collect::<Vec<_>>(), [ONE, TWO]);
    }
}
