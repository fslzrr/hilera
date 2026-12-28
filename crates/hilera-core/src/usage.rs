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
    /// `largest_child` before the command.
    largest_child: u64,
}

impl Measurement {
    /// Call this after the start of the command, but before this process waits for its end. It
    /// returns `None` if the system has no thread for it, because the job must run in any case.
    pub fn start() -> Option<Self> {
        let queue = process::id() as i32;
        let mut meter = Meter::new(queue, now());
        // On Linux, a process keeps these values if it starts another program in its own place. So
        // a script that ends with "exec hilera" gives the values of its earlier commands.
        meter.received.seen = sys::task_use(queue).map_or(0.0, |queue| queue.ended);
        meter.settled = -meter.received.seen;
        let largest_child = sys::largest_child();
        let (stop, stopped) = mpsc::channel();
        let measure = move || {
            let mut rest = FIRST;
            loop {
                meter.measure();
                if stopped.recv_timeout(rest) != Err(RecvTimeoutError::Timeout) {
                    return meter;
                }
                rest = (rest * 2).min(MEASURE);
            }
        };
        let thread = thread::Builder::new().spawn(measure).ok()?;
        Some(Self {
            stop,
            thread,
            largest_child,
        })
    }

    /// Call this after this process waited for the end of the command. The system then knows the
    /// CPU time of the processes that ended between two measurements.
    pub fn end(self) -> Option<Used> {
        drop(self.stop);
        let mut meter = self.thread.join().ok()?;
        meter.measure();
        // A process can start, use much memory and end between two measurements.
        let largest = sys::largest_child();
        let is_new = largest > self.largest_child;
        let peak_memory = meter.peak_memory.max(if is_new { largest } else { 0 });
        Some(Used {
            cpu_time: meter.cpu_time,
            peak_memory,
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
    /// What the queue process got from the child processes that ended.
    received: Received,
    /// The CPU time of processes that ended without a parent in the job, minus the time from before
    /// the job of all processes that ended.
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
    /// Its own CPU time.
    own: f64,
    /// The CPU time of its child processes that ended.
    received: Received,
    /// The part of `cpu` from before the job.
    before: f64,
}

impl Member {
    fn cpu(&self) -> f64 {
        self.own + self.received.time()
    }
}

/// The CPU time that a process got from its child processes that ended.
///
/// The value of the system alone is not enough. It does not have the time of a child process whose
/// parent did not wait for it or ended before it. And on macOS, it starts again at 0 if the process
/// starts another program in its own place. So this also adds up the last measurements of the child
/// processes that ended. The value never falls.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Received {
    /// The last value of the system.
    system: f64,
    /// The value at the last measurement, plus what the processes that ended since then had.
    seen: f64,
    /// The value from before the system started again at 0.
    earlier: f64,
}

impl Received {
    pub fn time(&self) -> f64 {
        self.earlier + self.system.max(self.seen)
    }

    /// Adds a new value of the system, and the time of the child processes that are gone since the
    /// last measurement. The system can give the parent their time later, so this must not count it
    /// again then.
    pub fn update(&mut self, system: f64, gone: f64) {
        self.seen = self.seen.max(self.system) + gone;
        if system < self.system {
            self.earlier += self.seen;
            self.seen = 0.0;
        }
        self.system = system;
    }
}

impl Meter {
    /// Measures the job of a queue process. `since` is its start, in seconds since 1970.
    pub fn new(queue: i32, since: f64) -> Self {
        Self {
            queue,
            since: (since * 1e6) as u64,
            named: HashSet::new(),
            members: HashMap::new(),
            received: Received::default(),
            settled: 0.0,
            cpu_time: 0.0,
            memory: 0,
            peak_memory: 0,
        }
    }

    pub fn measure(&mut self) {
        // This needs the arguments only to find simulators, and Linux has none.
        let arguments = |pid| {
            if cfg!(target_os = "linux") {
                None
            } else {
                sys::arguments(pid)
            }
        };
        self.add(&sys::tasks(), sys::task_use, arguments);
    }

    /// The processes of the job at the last measurement, with its simulators.
    pub fn pids(&self) -> impl Iterator<Item = i32> {
        self.members.keys().copied()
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
        let known: HashMap<_, _> = tasks
            .iter()
            .filter_map(|task| Some((task.pid, (task, old.get(&task.pid)?))))
            .filter(|(_, (task, member))| member.started == task.started)
            .collect();
        // The others are below one of these.
        let known = &known;
        let known = |is_simulated| {
            let tasks = known.values().filter(move |(task, member)| {
                member.is_simulated == is_simulated && !known.contains_key(&task.parent)
            });
            tasks.map(|(task, _)| *task)
        };
        let children = below.get(&self.queue).into_iter().flatten().copied();
        let family = with_children(children.chain(known(false)), &below);
        // Each measurement reads the arguments again, because a process can start another program
        // in its own place. The queue process has the whole command of the job in its arguments.
        for pid in family.iter().map(|task| task.pid).chain([self.queue]) {
            if let Some(text) = arguments(pid) {
                self.named.extend(device_ids(&text));
            }
        }
        let is_named = |task: &&Task| {
            let device = task.simulator.as_ref();
            device.is_some_and(|device| self.named.contains(device))
        };
        let simulators = tasks.iter().filter(is_named).chain(known(true));
        let simulated = with_children(simulators, &below);

        // This reads each parent before its child processes. If a child process ends in this moment,
        // its time can be missing in the parent, but it cannot be in both.
        let queue = usage(self.queue);
        self.memory = 0;
        let mut members = HashMap::new();
        let all = family.into_iter().map(|task| (task, false));
        for (task, is_simulated) in all.chain(simulated.into_iter().map(|task| (task, true))) {
            let Some(used) = usage(task.pid) else {
                continue;
            };
            self.memory += used.memory;
            members.insert(task.pid, (task, is_simulated, used));
        }
        let is_running = |pid: i32, old: &Member| {
            let member = members.get(&pid);
            member.is_some_and(|(task, ..)| task.started == old.started)
        };
        // The time of the processes that are gone, for each process that must have it now.
        let mut gone: HashMap<i32, f64> = HashMap::new();
        for (pid, old) in &self.members {
            if is_running(*pid, old) {
                continue;
            }
            // The time of a process also has the part from before the job.
            self.settled -= old.before;
            match self.heir(old, is_running) {
                Some(heir) => *gone.entry(heir).or_default() += old.cpu(),
                None => self.settled += old.cpu(),
            }
        }
        let gone = |pid| gone.get(&pid).copied().unwrap_or(0.0);

        let mut next = HashMap::new();
        for (pid, (task, is_simulated, used)) in members {
            let old = self.members.get(&pid);
            let old = old.filter(|old| old.started == task.started);
            let mut member = Member {
                started: task.started,
                parent: task.parent,
                is_simulated,
                own: used.cpu,
                received: old.map_or(Received::default(), |old| old.received),
                before: old.map_or(0.0, |old| old.before),
            };
            member.received.update(used.ended, gone(pid));
            // The simulator was open before the job.
            if old.is_none() && is_simulated && task.started < self.since {
                member.before = member.cpu();
            }
            next.insert(pid, member);
        }
        let ended = queue.map_or(self.received.system, |queue| queue.ended);
        self.received.update(ended, gone(self.queue));
        self.members = next;
        self.peak_memory = self.peak_memory.max(self.memory);
        let running: f64 = self.members.values().map(|m| m.cpu() - m.before).sum();
        self.cpu_time = self.received.time() + self.settled + running;
    }

    /// The process that has the CPU time of a process that is gone. The time goes to the parent. If
    /// the parent is gone too, the time went on to the parent of the parent. `None` if no process of
    /// the job has it.
    fn heir(&self, gone: &Member, is_running: impl Fn(i32, &Member) -> bool) -> Option<i32> {
        let mut parent = gone.parent;
        // A process number can be in use again, so the parents can make a circle.
        for _ in 0..=self.members.len() {
            if parent == self.queue {
                return Some(parent);
            }
            let old = self.members.get(&parent)?;
            if is_running(parent, old) {
                return Some(parent);
            }
            parent = old.parent;
        }
        None
    }
}

/// These processes and all processes below them. Each process comes after its parent.
pub(crate) fn with_children<'a>(
    tasks: impl Iterator<Item = &'a Task>,
    below: &HashMap<i32, Vec<&'a Task>>,
) -> Vec<&'a Task> {
    let mut open: Vec<_> = tasks.collect();
    let mut found = Vec::new();
    let mut pids = HashSet::new();
    while let Some(task) = open.pop() {
        if pids.insert(task.pid) {
            found.push(task);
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
            group: pid,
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
    fn the_time_stays_if_the_parent_does_not_get_it() {
        let mut meter = meter();
        let queue = fake(QUEUE, 1, 0.0, 0.0, "");
        let shell = fake(8, QUEUE, 1.0, 0.0, "");
        let work = fake(9, 8, 20.0, 0.0, "");
        assert_eq!(
            measure(&mut meter, &[queue.clone(), shell.clone(), work]).0,
            21.0
        );
        // The shell never waited for its child process.
        assert_eq!(measure(&mut meter, &[queue.clone(), shell.clone()]).0, 21.0);
        // It waits now. The time does not count again.
        let shell = fake(8, QUEUE, 1.0, 20.5, "");
        let work = fake(10, 8, 4.0, 0.0, "");
        assert_eq!(measure(&mut meter, &[queue, shell, work]).0, 25.5);
        // A stop ended the shell first, and then its child process. The queue got only the time of
        // the shell.
        let queue = fake(QUEUE, 1, 0.0, 21.5, "");
        assert_eq!(measure(&mut meter, &[queue]).0, 25.5);
    }

    #[test]
    fn the_time_stays_if_a_process_starts_another_program() {
        let mut meter = meter();
        let queue = fake(QUEUE, 1, 0.0, 0.0, "");
        let table = |ended, work: Option<Fake>| {
            let mut table = vec![queue.clone(), fake(8, QUEUE, 1.0, ended, "")];
            table.extend(work);
            table
        };
        let work = |pid, cpu| Some(fake(pid, 8, cpu, 0.0, ""));
        assert_eq!(measure(&mut meter, &table(3.0, work(9, 5.0))).0, 9.0);
        // The child process ended, and then macOS set the time of the child processes to 0.
        assert_eq!(measure(&mut meter, &table(0.0, None)).0, 9.0);
        // The new program does the same, but no measurement saw a value of the system before.
        assert_eq!(measure(&mut meter, &table(0.0, work(10, 2.0))).0, 11.0);
        assert_eq!(measure(&mut meter, &table(0.0, None)).0, 11.0);
        let end = [fake(QUEUE, 1, 0.0, 1.0, "")];
        assert_eq!(measure(&mut meter, &end).0, 11.0);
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
