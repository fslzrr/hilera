//! Finds heavy work outside the queue: commands that use many cores for some time.
//!
//! A command here is a process group. A shell with job control and an agent start each command in a
//! group of its own, and its child processes stay in this group. The tree of all processes is not
//! good for this, because all commands of all agents are below the same app.

use std::collections::{HashMap, HashSet, VecDeque};

use crate::{
    sys::{Task, TaskUse},
    usage::{Received, with_children},
};

/// How long a command must use the cores, in seconds. The use is the mean value over this time, so
/// a command that uses all cores of a large computer shows up earlier.
pub const SPAN: f64 = 30.0;

/// How many cores a command outside the queue can use without a warning.
///
/// Measured on an M1 Pro with 10 cores, as the mean value over 30 seconds: a "cargo test" with its
/// build used up to 5.5 cores and a render up to 6.9, but each app and each agent used less than
/// 0.3. A normal job leaves a fifth of the cores to the apps, so a command above this limit takes
/// cores from the job.
pub fn limit(cores: usize) -> f64 {
    (cores as f64 * 0.3).max(1.5)
}

/// Measures all processes of this user. Keep this value and call `measure` every few seconds.
#[derive(Default)]
pub struct HeavyMeter {
    /// The time of the last measurement, in seconds.
    last: Option<f64>,
    processes: HashMap<i32, Seen>,
    /// The CPU time that each process group used between two measurements, from old to new.
    groups: HashMap<i32, VecDeque<Sample>>,
}

/// A process at the last measurement.
struct Seen {
    task: Task,
    own: f64,
    received: Received,
}

impl Seen {
    fn cpu(&self) -> f64 {
        self.own + self.received.time()
    }
}

#[derive(Debug, Clone, Copy)]
struct Sample {
    start: f64,
    end: f64,
    cpu: f64,
}

/// A process group that uses many cores.
#[derive(Debug, Clone, PartialEq)]
pub struct Heavy {
    pub group: i32,
    /// The mean value over the last `SPAN` seconds.
    pub cores: f64,
}

impl HeavyMeter {
    /// `now` is a time in seconds that never goes back. `queues` has the queue processes of the
    /// active jobs, and `members` has the processes of these jobs that are known already.
    pub fn measure(
        &mut self,
        now: f64,
        mut tasks: Vec<Task>,
        usage: impl Fn(i32) -> Option<TaskUse>,
        queues: &HashSet<i32>,
        members: &HashSet<i32>,
    ) {
        // This reads a parent before its child processes. If a child process ends in this moment,
        // its time can be missing in the parent, but it cannot be in both.
        tasks.sort_by_key(|task| task.started);
        let queued = queued(&tasks, queues, members);
        let used: Vec<_> = tasks
            .into_iter()
            .filter_map(|task| Some((usage(task.pid)?, task)))
            .collect();

        let old = std::mem::take(&mut self.processes);
        let running: HashMap<_, _> = used
            .iter()
            .map(|(_, task)| (task.pid, task.started))
            .collect();
        // The system adds the time of a process that ended to its parent. This time is not new.
        let mut gone: HashMap<i32, f64> = HashMap::new();
        for seen in old.values() {
            if running.get(&seen.task.pid) != Some(&seen.task.started)
                && let Some(heir) = heir(seen, &old, &running)
            {
                *gone.entry(heir).or_default() += seen.cpu();
            }
        }

        let mut groups: HashMap<i32, f64> = HashMap::new();
        for (used, task) in used {
            let known = old.get(&task.pid);
            let known = known.filter(|known| known.task.started == task.started);
            let gone = gone.get(&task.pid).copied().unwrap_or(0.0);
            let mut received = known.map_or(Received::default(), |known| known.received);
            received.update(used.ended, gone);
            let before = known.map_or(0.0, |known| known.cpu() + gone);
            let own = used.cpu;
            let seen = Seen {
                task,
                own,
                received,
            };
            let group = groups.entry(seen.task.group).or_default();
            if !queued.contains(&seen.task.pid) {
                *group += (seen.cpu() - before).max(0.0);
            }
            self.processes.insert(seen.task.pid, seen);
        }

        // The first measurement has the time since the start of each process.
        let Some(start) = self.last.replace(now) else {
            return;
        };
        self.groups.retain(|group, _| groups.contains_key(group));
        for (group, cpu) in groups {
            let samples = self.groups.entry(group).or_default();
            samples.retain(|sample| sample.end > now - SPAN);
            samples.push_back(Sample {
                start,
                end: now,
                cpu,
            });
        }
    }

    /// The groups that use more than `limit` cores. The one that uses the most comes first.
    pub fn heavy(&self, limit: f64) -> Vec<Heavy> {
        let heavy = self.groups.iter().filter_map(|(group, samples)| {
            let time = samples.back()?.end - samples.front()?.start;
            let cpu: f64 = samples.iter().map(|sample| sample.cpu).sum();
            let cores = cpu / time.max(SPAN);
            (cores >= limit).then_some(Heavy {
                group: *group,
                cores,
            })
        });
        let mut heavy: Vec<_> = heavy.collect();
        heavy.sort_by(|a, b| b.cores.total_cmp(&a.cores).then(a.group.cmp(&b.group)));
        heavy
    }

    pub fn group_of(&self, pid: i32) -> Option<i32> {
        Some(self.processes.get(&pid)?.task.group)
    }

    /// The process that describes a group best. A shell often only starts the real command, so this
    /// is the first process below the shells. If there is more than one, for example in a pipe, it
    /// is the one that used the most CPU time with its child processes.
    pub fn main_process(&self, group: i32, is_shell: impl Fn(i32) -> bool) -> Option<i32> {
        let mut totals: HashMap<i32, f64> = HashMap::new();
        let members = || {
            let all = self.processes.values();
            all.filter(|seen| seen.task.group == group)
        };
        for seen in members() {
            let mut top = seen;
            // A process number can be in use again, so the parents can make a circle.
            for _ in 0..self.processes.len() {
                match self.processes.get(&top.task.parent) {
                    Some(parent) if parent.task.group == group && !is_shell(parent.task.pid) => {
                        top = parent;
                    }
                    _ => break,
                }
            }
            *totals.entry(top.task.pid).or_default() += seen.cpu();
        }
        let key = |(pid, cpu): &(i32, f64)| (!is_shell(*pid), *cpu, -pid);
        let best = totals.into_iter().max_by(|a, b| {
            let (a, b) = (key(a), key(b));
            a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)).then(a.2.cmp(&b.2))
        });
        best.map(|(pid, _)| pid)
    }
}

/// The processes that do not count: the active jobs and all simulators. A simulator can belong to
/// a job that never names it, and it runs no command of a user.
fn queued(tasks: &[Task], queues: &HashSet<i32>, members: &HashSet<i32>) -> HashSet<i32> {
    let mut below: HashMap<i32, Vec<&Task>> = HashMap::new();
    for task in tasks {
        below.entry(task.parent).or_default().push(task);
    }
    let of_job = |task: &&Task| queues.contains(&task.parent) || members.contains(&task.pid);
    let family = with_children(tasks.iter().filter(of_job), &below);
    // A process whose parent ended can still be in a group of the job. The queue process itself is
    // in the group of its caller, and that group can also have other commands.
    let own: HashSet<_> = tasks
        .iter()
        .filter(|task| queues.contains(&task.pid))
        .map(|task| task.group)
        .collect();
    let groups: HashSet<_> = family
        .iter()
        .map(|task| task.group)
        .filter(|group| !own.contains(group))
        .collect();
    let simulators = tasks.iter().filter(|task| task.simulator.is_some());
    let simulated = with_children(simulators, &below);
    let in_group = tasks.iter().filter(|task| groups.contains(&task.group));
    let all = family.into_iter().chain(simulated).chain(in_group);
    all.map(|task| task.pid).collect()
}

/// The process that now has the CPU time of a process that ended: its parent, or the parent of its
/// parent if that one ended too.
fn heir(gone: &Seen, old: &HashMap<i32, Seen>, running: &HashMap<i32, u64>) -> Option<i32> {
    let mut parent = gone.task.parent;
    // A process number can be in use again, so the parents can make a circle.
    for _ in 0..old.len() {
        let seen = old.get(&parent)?;
        if running.get(&parent) == Some(&seen.task.started) {
            return Some(parent);
        }
        parent = seen.task.parent;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The number, the parent, the group, the CPU time, and the time of the child processes that
    /// ended.
    type Row = (i32, i32, i32, f64, f64);

    fn measure(meter: &mut HeavyMeter, now: f64, rows: &[Row], queues: &[i32], members: &[i32]) {
        let tasks = rows.iter().map(|row| Task {
            pid: row.0,
            parent: row.1,
            group: row.2,
            started: row.0 as u64,
            simulator: (row.0 == 90).then(|| "a device".into()),
        });
        let usage = |pid| {
            let row = rows.iter().find(|row| row.0 == pid)?;
            Some(TaskUse {
                cpu: row.3,
                ended: row.4,
                memory: 0,
            })
        };
        let set = |pids: &[i32]| pids.iter().copied().collect();
        meter.measure(now, tasks.collect(), usage, &set(queues), &set(members));
    }

    fn heavy(meter: &HeavyMeter) -> Vec<(i32, f64)> {
        let heavy = meter.heavy(3.0).into_iter();
        heavy.map(|heavy| (heavy.group, heavy.cores)).collect()
    }

    #[test]
    fn a_group_is_heavy_after_some_time_and_not_much_longer_than_its_work() {
        let mut meter = HeavyMeter::default();
        // The time from before the first measurement does not count.
        measure(&mut meter, 0.0, &[(10, 1, 10, 500.0, 0.0)], &[], &[]);
        let mut seen = Vec::new();
        for n in 1..=12 {
            // Two processes of the group use 6 cores for 30 seconds.
            let cpu = 15.0 * f64::from(n.min(6));
            let rows = [(10, 1, 10, 500.0 + cpu, 0.0), (11, 10, 10, cpu, 0.0)];
            measure(&mut meter, 5.0 * f64::from(n), &rows, &[], &[]);
            seen.push(heavy(&meter).first().map_or(0.0, |heavy| heavy.1));
        }
        let expected = [0.0, 0.0, 3.0, 4.0, 5.0, 6.0, 5.0, 4.0, 3.0, 0.0, 0.0, 0.0];
        assert_eq!(seen, expected);
    }

    #[test]
    fn a_group_that_ended_is_not_heavy() {
        let mut meter = HeavyMeter::default();
        measure(&mut meter, 0.0, &[], &[], &[]);
        measure(&mut meter, 5.0, &[(10, 1, 10, 200.0, 0.0)], &[], &[]);
        assert_eq!(heavy(&meter).len(), 1);
        measure(&mut meter, 10.0, &[], &[], &[]);
        assert_eq!(heavy(&meter), []);
    }

    #[test]
    fn short_child_processes_count_but_an_old_child_process_counts_once() {
        let mut meter = HeavyMeter::default();
        // An agent waits for a command in another group.
        let start = [(5, 1, 5, 0.0, 0.0), (10, 5, 10, 0.0, 900.0)];
        measure(&mut meter, 0.0, &start, &[], &[]);
        // The command started processes that ended between two measurements.
        let work = [(5, 1, 5, 0.0, 0.0), (10, 5, 10, 0.0, 1050.0)];
        measure(&mut meter, 30.0, &work, &[], &[]);
        assert_eq!(heavy(&meter), [(10, 5.0)]);
        // The command ended, and the agent reads its exit code only later.
        measure(&mut meter, 35.0, &[(5, 1, 5, 0.0, 0.0)], &[], &[]);
        measure(&mut meter, 40.0, &[(5, 1, 5, 0.0, 1050.0)], &[], &[]);
        assert_eq!(heavy(&meter), []);
    }

    #[test]
    fn the_jobs_of_the_queue_and_the_simulators_are_not_heavy() {
        let mut meter = HeavyMeter::default();
        let rows = |cpu: f64| {
            [
                // The shell of an agent, a queue process and its command.
                (6, 1, 6, 0.0, 0.0),
                (7, 6, 6, 0.0, 0.0),
                (8, 7, 8, cpu, 0.0),
                (9, 8, 9, cpu, 0.0),
                // The parent of this one ended, but it is in the group of the command.
                (20, 1, 8, cpu, 0.0),
                // The meter of the job knows this one from before.
                (30, 1, 30, cpu, 0.0),
                (31, 30, 31, cpu, 0.0),
                // A simulator and its process.
                (90, 1, 90, cpu, 0.0),
                (91, 90, 91, cpu, 0.0),
            ]
        };
        measure(&mut meter, 0.0, &rows(0.0), &[7], &[30]);
        measure(&mut meter, 30.0, &rows(300.0), &[7], &[30]);
        assert_eq!(heavy(&meter), []);
        // The job ended. The shell gets all of its time.
        measure(&mut meter, 35.0, &[(6, 1, 6, 0.0, 600.0)], &[], &[]);
        assert_eq!(heavy(&meter), [], "{:?}", meter.groups);

        // The same shell starts heavy work beside the queue process.
        let mut meter = HeavyMeter::default();
        measure(&mut meter, 0.0, &rows(0.0), &[7], &[30]);
        let mut both = rows(300.0).to_vec();
        both.push((40, 6, 6, 150.0, 0.0));
        measure(&mut meter, 30.0, &both, &[7], &[30]);
        assert_eq!(heavy(&meter), [(6, 5.0)]);
    }

    #[test]
    fn the_main_process_is_the_command_below_the_shells() {
        let mut meter = HeavyMeter::default();
        let rows = [
            (10, 1, 10, 9.0, 0.0),
            (11, 10, 10, 1.0, 0.0),
            (12, 11, 10, 5.0, 0.0),
            (13, 10, 10, 2.0, 0.0),
            (20, 1, 20, 1.0, 0.0),
        ];
        measure(&mut meter, 0.0, &rows, &[], &[]);
        let main = |group| meter.main_process(group, |pid| pid == 10 || pid == 20);
        assert_eq!(main(10), Some(11), "with its child, it used the most");
        assert_eq!(main(20), Some(20), "only a shell");
        assert_eq!(main(99), None);
    }
}
