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
/// cores from the job. On a small computer, one busy core is not enough, but most of all cores is.
pub fn limit(cores: usize) -> f64 {
    let cores = cores as f64;
    (cores * 0.3).max(1.5).min(cores * 0.8)
}

/// If the processes that are not shells have less than this part of the CPU time of a group, the
/// shells do the work themselves or with very short commands.
const REAL_PART: f64 = 0.25;

/// How long a process counts as a caller after the last measurement that saw its job, in seconds. A
/// script can start jobs that end between two measurements.
const CALLER: f64 = 60.0;

/// The longest time between two measurements in which the time of ended child processes counts, in
/// seconds. A command can start and end between two measurements, and only its caller then has its
/// time. In this time, even all cores together stay below `limit`, so the caller gets no blame.
/// If the measurements are longer apart, also with an open window on a very slow computer, the work of
/// short child processes gives no warning.
const MAX_ENDED: f64 = 7.5;

/// Measures all processes of this user. Keep this value and call `measure` every few seconds.
#[derive(Default)]
pub struct HeavyMeter {
    /// The time of the last measurement, in seconds.
    last: Option<f64>,
    /// The start of the newest process until now, in the unit of `Task::started`. On macOS, if the
    /// clock goes back, the first sample of each new process does not count until the clock is at
    /// this time again.
    newest: u64,
    processes: HashMap<i32, Seen>,
    /// The CPU time that each process group used between two measurements, from old to new.
    groups: HashMap<i32, VecDeque<Sample>>,
}

/// A process at the last measurement.
struct Seen {
    task: Task,
    own: f64,
    received: Received,
    /// Until this time, it is a caller: it started a job of the queue, or a process below it did.
    /// When a job ends, the system adds its CPU time to its callers. So the time of the child
    /// processes that ended does not count for a caller.
    caller_until: f64,
    /// The CPU time of about the last `SPAN` seconds. Older time counts less.
    recent: f64,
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
    /// active and waiting jobs, and `members` has the processes of these jobs that are known
    /// already. No command can use more than `cores`.
    pub fn measure(
        &mut self,
        now: f64,
        mut tasks: Vec<Task>,
        usage: impl Fn(i32) -> Option<TaskUse>,
        queues: &HashSet<i32>,
        members: &HashSet<i32>,
        cores: usize,
    ) {
        // This reads a parent before its child processes. If a child process ends in this moment,
        // its time can be missing in the parent, but it cannot be in both.
        tasks.sort_by_key(|task| task.started);
        let queued = queued(&tasks, queues, members);
        let callers = callers(&tasks, queues);
        let seconds = self.last.map_or(0.0, |last| now - last);
        let newest = self.newest;
        self.newest = tasks.last().map_or(newest, |task| task.started.max(newest));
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
        // The part of it that the group used lately. Without it, the next command of a shell would
        // get the blame for the last one.
        let mut gone_recent: HashMap<i32, f64> = HashMap::new();
        for seen in old.values() {
            if running.get(&seen.task.pid) != Some(&seen.task.started)
                && let Some(heir) = heir(seen, &old, &running)
            {
                *gone.entry(heir).or_default() += seen.cpu();
                if old[&heir].task.group == seen.task.group {
                    *gone_recent.entry(heir).or_default() += seen.recent;
                }
            }
        }

        let mut groups: HashMap<i32, f64> = HashMap::new();
        for (used, task) in used {
            let known = old.get(&task.pid);
            let known = known.filter(|known| known.task.started == task.started);
            let gone = gone.get(&task.pid).copied().unwrap_or(0.0);
            let mut received = known.map_or(Received::default(), |known| known.received);
            received.update(used.ended, gone);
            let own = used.cpu;
            let caller_until = if callers.contains(&task.pid) {
                now + CALLER
            } else {
                known.map_or(0.0, |known| known.caller_until)
            };
            let only_own = now < caller_until || seconds > MAX_ENDED;
            let new = match known {
                Some(known) if only_own => own - known.own,
                Some(known) => own + received.time() - known.cpu() - gone,
                // It ran before the first measurement, or a measurement missed it.
                None if self.last.is_none() || task.started < newest => 0.0,
                None if only_own => own,
                None => own + received.time(),
            };
            let new = if queued.contains(&task.pid) {
                0.0
            } else {
                new.max(0.0)
            };
            *groups.entry(task.group).or_default() += new;
            let recent = known.map_or(0.0, |known| known.recent)
                + gone_recent.get(&task.pid).copied().unwrap_or(0.0);
            let seen = Seen {
                task,
                own,
                received,
                caller_until,
                recent: recent * (-seconds / SPAN).exp() + new,
            };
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
                // The system can give the time of a process late, all at once.
                cpu: cpu.min(cores as f64 * (now - start)),
            });
        }
    }

    /// The groups that use more than `limit` cores. The one that uses the most comes first.
    pub fn heavy(&self, limit: f64) -> Vec<Heavy> {
        let heavy = self.groups.iter().filter_map(|(group, samples)| {
            // The first sample can start before the span. Only its part in the span counts.
            let from = samples.back()?.end - SPAN;
            let part = |sample: &Sample| {
                let seconds = sample.end - sample.start.max(from);
                sample.cpu * (seconds / (sample.end - sample.start)).clamp(0.0, 1.0)
            };
            let cores = samples.iter().map(part).sum::<f64>() / SPAN;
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
    /// is the one that used the most CPU time lately with its child processes. If the shells
    /// themselves used almost all of the time, it is a shell.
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
            *totals.entry(top.task.pid).or_default() += seen.recent;
        }
        let all: f64 = totals.values().sum();
        let best = |shells: bool| {
            let totals = totals.iter().filter(|(pid, _)| is_shell(**pid) == shells);
            totals.max_by(|a, b| a.1.total_cmp(b.1).then(b.0.cmp(a.0)))
        };
        let command = best(false).filter(|(_, cpu)| **cpu >= all * REAL_PART);
        let best = command.or_else(|| best(true)).or_else(|| best(false));
        best.map(|(pid, _)| *pid)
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
    all.map(|task| task.pid)
        .chain(queues.iter().copied())
        .collect()
}

/// All processes above the queue processes, for example the shell and the agent that started a job.
fn callers(tasks: &[Task], queues: &HashSet<i32>) -> HashSet<i32> {
    let parents: HashMap<_, _> = tasks.iter().map(|task| (task.pid, task.parent)).collect();
    let mut callers = HashSet::new();
    for queue in queues {
        let mut pid = queue;
        while let Some(parent) = parents.get(pid)
            && callers.insert(*parent)
        {
            pid = parent;
        }
    }
    callers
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
        meter.measure(now, tasks.collect(), usage, &set(queues), &set(members), 10);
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
        measure(&mut meter, 30.0, &[(10, 1, 10, 200.0, 0.0)], &[], &[]);
        assert_eq!(heavy(&meter).len(), 1);
        measure(&mut meter, 35.0, &[], &[], &[]);
        assert_eq!(heavy(&meter), []);
    }

    #[test]
    fn short_child_processes_count_but_an_old_child_process_counts_once() {
        let mut meter = HeavyMeter::default();
        // An agent waits for a command in another group.
        let start = [(5, 1, 5, 0.0, 0.0), (10, 5, 10, 0.0, 900.0)];
        measure(&mut meter, 0.0, &start, &[], &[]);
        // The command started processes that ended between two measurements.
        for n in 1..=6 {
            let ended = 900.0 + 25.0 * f64::from(n);
            let work = [(5, 1, 5, 0.0, 0.0), (10, 5, 10, 0.0, ended)];
            measure(&mut meter, 5.0 * f64::from(n), &work, &[], &[]);
        }
        assert_eq!(heavy(&meter), [(10, 5.0)]);
        // The command ended, and the agent reads its exit code only later.
        measure(&mut meter, 35.0, &[(5, 1, 5, 0.0, 0.0)], &[], &[]);
        measure(&mut meter, 40.0, &[(5, 1, 5, 0.0, 1050.0)], &[], &[]);
        // One measurement of 5 seconds adds 1.7 cores at most, so the usual limit would hide an error.
        assert_eq!(meter.heavy(0.1), []);
    }

    #[test]
    fn a_long_time_between_two_measurements_gives_no_wrong_and_no_late_warning() {
        // The agent 5 waits for commands. With a closed window, no measurement sees this one.
        let mut meter = HeavyMeter::default();
        measure(&mut meter, 0.0, &[(5, 1, 5, 0.0, 0.0)], &[], &[]);
        measure(&mut meter, 15.0, &[(5, 1, 5, 0.0, 120.0)], &[], &[]);
        assert_eq!(meter.heavy(0.1), []);
        measure(&mut meter, 20.0, &[(5, 1, 5, 0.0, 120.0)], &[], &[]);
        assert_eq!(meter.heavy(0.1), [], "the time does not come later");

        // A group used all cores until shortly before the window opened.
        let mut meter = HeavyMeter::default();
        measure(&mut meter, 0.0, &[(10, 1, 10, 0.0, 0.0)], &[], &[]);
        let mut seen = Vec::new();
        for time in [15.0, 20.0, 25.0, 30.0, 35.0, 40.0] {
            measure(&mut meter, time, &[(10, 1, 10, 135.0, 0.0)], &[], &[]);
            seen.push(heavy(&meter).first().map_or(0.0, |heavy| heavy.1));
        }
        assert_eq!(seen, [4.5, 4.5, 4.5, 4.5, 3.0, 0.0]);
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
        // The job ended. The shell gets all of its time, also the part since the last measurement.
        measure(&mut meter, 35.0, &[(6, 1, 6, 0.0, 700.0)], &[], &[]);
        assert_eq!(heavy(&meter), [], "{:?}", meter.groups);

        // The same shell starts heavy work beside the queue process.
        let mut meter = HeavyMeter::default();
        measure(&mut meter, 0.0, &rows(0.0), &[7], &[30]);
        let mut both = rows(300.0).to_vec();
        both.push((95, 6, 6, 150.0, 0.0));
        measure(&mut meter, 30.0, &both, &[7], &[30]);
        assert_eq!(heavy(&meter), [(6, 5.0)]);
    }

    #[test]
    fn a_series_of_short_jobs_is_not_heavy() {
        let mut meter = HeavyMeter::default();
        let mut ended = 0.0;
        for n in 0..12 {
            // Each job uses 8 cores and ends soon after a measurement. The process number of each
            // queue process is new. Nobody can measure the last job, as with "sudo".
            let queue = 100 + 2 * n;
            let rows = [
                (5, 1, 5, 0.0, ended),
                (6, 5, 6, 0.0, ended),
                (queue, 6, 6, 0.0, 16.0),
                (queue + 1, queue, queue + 1, 8.0, 0.0),
            ];
            measure(&mut meter, 5.0 * f64::from(n), &rows, &[queue], &[]);
            // The limit is very low, because one wrong sample is only a small part of the mean.
            assert_eq!(meter.heavy(0.1), [], "{n}");
            ended += 40.0;
        }
        // No measurement sees the next jobs.
        for n in 12..20 {
            let rows = [(5, 1, 5, 0.0, ended), (6, 5, 6, 0.0, ended)];
            measure(&mut meter, 5.0 * f64::from(n), &rows, &[], &[]);
            assert_eq!(meter.heavy(0.1), [], "{n}");
            ended += 40.0;
        }
    }

    #[test]
    fn short_commands_of_a_script_count_again_some_time_after_its_job() {
        let mut meter = HeavyMeter::default();
        let job = [(6, 1, 6, 0.0, 0.0), (7, 6, 6, 0.0, 0.0)];
        measure(&mut meter, 0.0, &job, &[7], &[]);
        for n in 1..=20 {
            // 8 cores, but each process ends between two measurements.
            let rows = [(6, 1, 6, 0.0, 40.0 * f64::from(n))];
            measure(&mut meter, 5.0 * f64::from(n), &rows, &[], &[]);
        }
        assert_eq!(heavy(&meter), [(6, 8.0)]);
    }

    #[test]
    fn a_new_command_does_not_get_the_blame_for_the_last_one() {
        let mut meter = HeavyMeter::default();
        // The shell 10 runs a build, and then a server that waits.
        let build = |cpu: f64| [(10, 1, 10, 0.0, 0.0), (11, 10, 10, cpu, 0.0)];
        measure(&mut meter, 0.0, &build(0.0), &[], &[]);
        measure(&mut meter, 25.0, &build(200.0), &[], &[]);
        let main = |meter: &HeavyMeter| meter.main_process(10, |pid| pid == 10);
        assert_eq!(main(&meter), Some(11));
        let server = [(10, 1, 10, 0.0, 200.0), (12, 10, 10, 0.1, 0.0)];
        measure(&mut meter, 30.0, &server, &[], &[]);
        assert_eq!(heavy(&meter).len(), 1);
        assert_eq!(main(&meter), Some(10));
    }

    #[test]
    fn a_process_that_one_measurement_missed_does_not_count_from_its_start() {
        let mut meter = HeavyMeter::default();
        let other = (50, 1, 50, 0.0, 0.0);
        measure(
            &mut meter,
            0.0,
            &[(10, 1, 10, 5000.0, 0.0), other],
            &[],
            &[],
        );
        measure(&mut meter, 5.0, &[other], &[], &[]);
        measure(
            &mut meter,
            10.0,
            &[(10, 1, 10, 5001.0, 0.0), other],
            &[],
            &[],
        );
        assert_eq!(meter.heavy(0.1), []);
    }

    #[test]
    fn a_command_never_has_more_cores_than_the_computer() {
        let mut meter = HeavyMeter::default();
        measure(&mut meter, 0.0, &[(10, 1, 10, 0.0, 0.0)], &[], &[]);
        measure(&mut meter, 30.0, &[(10, 1, 10, 9000.0, 0.0)], &[], &[]);
        assert_eq!(heavy(&meter), [(10, 10.0)]);
    }

    #[test]
    fn a_computer_with_one_core_can_give_a_warning() {
        assert_eq!([1, 2, 4, 10].map(limit), [0.8, 1.5, 1.5, 3.0]);
    }

    #[test]
    fn the_main_process_did_the_work_of_the_last_seconds() {
        let mut meter = HeavyMeter::default();
        // The shell 10 started the server 11 long ago, and now it runs the build 12. The shell 20
        // works itself while "sleep" waits.
        let rows = |cpu: f64| {
            [
                (10, 1, 10, 0.0, 0.0),
                (11, 10, 10, 5000.0, 0.0),
                (12, 10, 10, cpu, 0.0),
                (20, 1, 20, cpu, 0.0),
                (21, 20, 20, 0.0, 0.0),
            ]
        };
        measure(&mut meter, 0.0, &rows(0.0), &[], &[]);
        measure(&mut meter, 30.0, &rows(200.0), &[], &[]);
        let main = |group| meter.main_process(group, |pid| pid == 10 || pid == 20);
        assert_eq!((main(10), main(20)), (Some(12), Some(20)));
    }

    #[test]
    fn the_main_process_is_the_command_below_the_shells() {
        let mut meter = HeavyMeter::default();
        let rows = [
            (10, 1, 10, 8.0, 0.0),
            (11, 10, 10, 1.0, 0.0),
            (12, 11, 10, 5.0, 0.0),
            (13, 10, 10, 2.0, 0.0),
            (20, 1, 20, 1.0, 0.0),
        ];
        measure(
            &mut meter,
            0.0,
            &rows.map(|row| (row.0, row.1, row.2, 0.0, 0.0)),
            &[],
            &[],
        );
        measure(&mut meter, 5.0, &rows, &[], &[]);
        let main = |group| meter.main_process(group, |pid| pid == 10 || pid == 20);
        assert_eq!(main(10), Some(11), "with its child, it used the most");
        assert_eq!(main(20), Some(20), "only a shell");
        assert_eq!(main(99), None);
    }
}
