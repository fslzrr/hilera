use std::{
    env,
    ffi::OsString,
    fs::{File, TryLockError},
    io,
    process::{self, Command, ExitStatus},
    sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError},
    thread,
    time::{Duration, Instant},
};

use serde_json::json;

use crate::{
    Queue, Used, events, reason, say,
    sys::{self, Group},
    usage::Measurement,
};

/// How often a waiting job looks if it is the next one.
const POLL: Duration = Duration::from_millis(500);
/// How often a waiting job tells the user that it waits.
const REMIND: Duration = Duration::from_secs(60);
/// After a stop, the time that a command has to end. After that, its child processes get the same
/// time.
const GRACE: Duration = Duration::from_secs(60);
/// After a stop, how often the queue looks for new processes of the job. After the end by force, it
/// only looks this often if signals can reach the command.
const WATCH: Duration = Duration::from_millis(200);
/// How long a command can run after this process can no longer signal it, before the user gets a
/// message. The system refuses the signals for the group of the command, for example because the
/// group belongs to another user. Or all groups are gone. After the end by force, it is enough that
/// the system refuses the signals for the process of the command. In the normal case, the end of the
/// command arrives almost at once.
const LOST: Duration = Duration::from_secs(5);
/// The shortest time between two attempts to end a command by force. Each new attempt runs "ps".
const RETRY: Duration = Duration::from_secs(2);
/// The exit code of a command that TERM stopped.
const STOPPED: u8 = 128 + 15;

pub struct Job {
    pub name: String,
    pub low: bool,
    pub program: OsString,
    pub args: Vec<OsString>,
}

enum Signal {
    Stop,
    Ended(io::Result<ExitStatus>),
}

impl Job {
    pub fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.args);
        command
    }

    /// Waits for the turn of this job, runs it and returns its exit code.
    pub fn run(&self, queue: &Queue) -> io::Result<u8> {
        // A command that cannot start must not wait for its turn first.
        if let Err(error) = sys::can_run(&self.program) {
            return Ok(self.cannot_run(&error));
        }

        // Stop signals go through this channel. None gets lost, whatever this process does.
        let (sender, signals) = mpsc::channel();
        let stops = sender.clone();
        sys::on_stop(move || {
            let _ = stops.send(Signal::Stop);
        })?;

        let ticket = queue.add_ticket(&self.name, self.low)?;
        let mut record = Record::queued(queue, self, &ticket.id);
        let lock = queue.open_lock()?;
        let queued = Instant::now();
        if !self.wait(queue, &ticket.id, &lock, &signals)? {
            return Ok(STOPPED);
        }

        // Who cancels this job waits for the end of this lock.
        let active = queue.set_active(&self.name)?;
        drop(ticket);
        say!(
            "\"{}\" starts after {} s",
            self.name,
            queued.elapsed().as_secs()
        );
        let started = Instant::now();
        record.started();
        let mut stopped = false;
        let mut used = None;
        let code = match sys::start(self.command().env("HILERA_HELD", "1"), &lock) {
            Ok((mut child, mut group)) => {
                let measurement = Measurement::start();
                thread::spawn(move || sender.send(Signal::Ended(child.wait())));
                let status;
                (status, stopped) = until_ended(&mut group, GRACE, &signals, |error| {
                    say!(
                        "cannot stop the command: {}. It can continue to run",
                        reason(error)
                    );
                })?;
                if stopped {
                    // The next job must have a free computer.
                    finish(&mut group, GRACE, &signals);
                }
                used = measurement.and_then(Measurement::end);
                sys::exit_code(status)
            }
            Err(error) => self.cannot_run(&error),
        };
        queue.clear_active();
        say!(
            "\"{}\" ends after {} s",
            self.name,
            started.elapsed().as_secs()
        );
        record.ended(code, stopped, used);
        // A background process of the command can still have the lock file open. This unlocks it for
        // that process too. Only after "kill -9" of this process does the command keep the lock.
        lock.unlock()?;
        drop(active);
        // The next job and "cancel" do not wait for this. A problem with the log must never stop a
        // job.
        let _ = events::move_old(&queue.paths.log, events::now());
        Ok(code)
    }

    /// Tells the user about the error and returns the exit code for it.
    pub fn cannot_run(&self, error: &io::Error) -> u8 {
        say!("cannot run {}: {}", self.program.display(), reason(error));
        127
    }

    /// Returns true when this job has the lock, and false if a stop signal came first.
    fn wait(
        &self,
        queue: &Queue,
        id: &str,
        lock: &File,
        signals: &Receiver<Signal>,
    ) -> io::Result<bool> {
        let mut told: Option<Instant> = None;
        loop {
            let tickets = queue.tickets()?;
            if tickets.first().is_some_and(|first| first == id) {
                match lock.try_lock() {
                    Ok(()) => return Ok(matches!(signals.try_recv(), Err(TryRecvError::Empty))),
                    Err(TryLockError::WouldBlock) => {}
                    Err(TryLockError::Error(error)) => return Err(error),
                }
            }
            if told.is_none_or(|t| t.elapsed() > REMIND) {
                say!(
                    "\"{}\" waits. Active: {}. Waiting before it: {}",
                    self.name,
                    queue.active().as_deref().unwrap_or("nothing"),
                    tickets.iter().take_while(|t| *t != id).count()
                );
                told = Some(Instant::now());
            }
            if !matches!(signals.recv_timeout(POLL), Err(RecvTimeoutError::Timeout)) {
                return Ok(false);
            }
        }
    }
}

/// Waits until the command ends. It passes each stop on to the group. If the command still runs
/// `grace` after the first stop, it ends the group by force. If the system refuses that, it tries
/// again when the system accepts signals. It calls `tell` once at most, if no stop can reach the
/// command for the time `LOST`. The result tells if a stop came.
fn until_ended(
    group: &mut Group,
    grace: Duration,
    signals: &Receiver<Signal>,
    mut tell: impl FnMut(&io::Error),
) -> io::Result<(ExitStatus, bool)> {
    let mut stopped: Option<Instant> = None;
    // The last attempt to end the command by force, and if it reached the command.
    let mut killed: Option<Instant> = None;
    let mut reached = false;
    let mut lost: Option<Instant> = None;
    let mut told = false;
    loop {
        let signal = if let Some(since) = stopped {
            // A command that handles the stop can still start processes. After the end by force,
            // the command can run for a long time, so "ps" then runs only before a new attempt.
            if killed.is_none() {
                group.find_children();
            }
            let error = group.cannot_stop();
            if let Some(error) = &error {
                // This can also occur after the system accepted the end by force, because the
                // signal can reach only a part of the group.
                reached = false;
                if lost.get_or_insert_with(Instant::now).elapsed() >= LOST && !told {
                    tell(error);
                    told = true;
                }
            } else {
                // The system can accept the signals again.
                lost = None;
            }
            match killed {
                None if since.elapsed() >= grace => {
                    reached = group.kill();
                    killed = Some(Instant::now());
                }
                Some(last) if !reached && error.is_none() && last.elapsed() >= RETRY => {
                    group.find_children();
                    reached = group.kill();
                    killed = Some(Instant::now());
                }
                _ => {}
            }
            signals.recv_timeout(WATCH)
        } else {
            signals.recv().map_err(RecvTimeoutError::from)
        };
        match signal {
            Ok(Signal::Stop) => {
                stopped.get_or_insert_with(Instant::now);
                group.find_children();
                group.stop();
            }
            Ok(Signal::Ended(status)) => {
                group.command_ended();
                return Ok((status?, stopped.is_some()));
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(error) => return Err(io::Error::other(error)),
        }
    }
}

/// Waits until all process groups of the job are gone. After `grace`, it ends the rest by force.
///
/// On macOS, a child process that starts at the instant of the stop can miss the signal. It then
/// runs until the end of `grace`. The same is true for a process that starts after the stop. This
/// does not repeat the signal, because a second TERM can cut off the clean-up of the job.
fn finish(group: &mut Group, grace: Duration, signals: &Receiver<Signal>) {
    let began = Instant::now();
    loop {
        group.find_children();
        if !group.is_alive() {
            return;
        }
        if began.elapsed() >= grace {
            group.kill();
            return;
        }
        if let Ok(Signal::Stop) = signals.recv_timeout(WATCH) {
            group.stop();
        }
    }
}

/// The events of one job in the log. If the job ends before its command starts, the log also gets
/// an end.
struct Record<'a> {
    queue: &'a Queue,
    id: String,
    open: bool,
}

impl<'a> Record<'a> {
    fn queued(queue: &'a Queue, job: &Job, id: &str) -> Self {
        let text = |value: &OsString| value.to_string_lossy().into_owned();
        let var = |name| env::var_os(name).as_ref().map(text).unwrap_or_default();
        let command: Vec<_> = [&job.program]
            .into_iter()
            .chain(&job.args)
            .map(text)
            .collect();
        let cwd = env::current_dir().map(OsString::from).unwrap_or_default();
        events::write(
            &queue.paths.log,
            json!({
                "event": "queued", "id": id, "pid": process::id(), "name": job.name,
                "low": u8::from(job.low), "cwd": text(&cwd), "command": command,
                "thread": var("T3CODE_THREAD_ID"), "session": var("CLAUDE_CODE_SESSION_ID"),
            }),
        );
        Self {
            queue,
            id: id.to_string(),
            open: true,
        }
    }

    fn started(&self) {
        events::write(
            &self.queue.paths.log,
            json!({"event": "started", "id": self.id}),
        );
    }

    fn ended(&mut self, code: u8, stopped: bool, used: Option<Used>) {
        self.open = false;
        let mut event =
            json!({"event": "ended", "id": self.id, "code": code, "stopped": u8::from(stopped)});
        if let Some(used) = used {
            event["cpu_time"] = json!((used.cpu_time * 1000.0).round() / 1000.0);
            event["peak_memory"] = json!(used.peak_memory);
        }
        events::write(&self.queue.paths.log, event);
    }
}

impl Drop for Record<'_> {
    fn drop(&mut self) {
        if self.open {
            self.ended(STOPPED, true, None);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::sys::System;
    use rustix::{io::Errno, process::Pid};
    use std::{
        cell::Cell,
        io::{BufRead, BufReader, Read},
        process::Stdio,
    };

    /// Starts a shell that ignores TERM.
    fn start_stubborn() -> (process::Child, Group) {
        let lock = File::open("/dev/null").unwrap();
        let mut command = Command::new("sh");
        command
            .args([
                "-c",
                "trap '' TERM; echo ready; while :; do sleep 0.1; done",
            ])
            .stdout(Stdio::piped());
        let (mut child, group) = sys::start(&mut command, &lock).unwrap();
        // The shell ignores TERM from this moment on.
        child
            .stdout
            .take()
            .unwrap()
            .read_exact(&mut [0; 5])
            .unwrap();
        (child, group)
    }

    #[test]
    fn a_command_that_ignores_the_stop_ends_by_force() {
        let _guard = crate::test_guard::starts_processes();
        let (mut child, mut group) = start_stubborn();
        let (sender, signals) = mpsc::channel();
        sender.send(Signal::Stop).unwrap();
        thread::spawn(move || sender.send(Signal::Ended(child.wait())));
        let (status, stopped) =
            until_ended(&mut group, Duration::from_millis(300), &signals, |_| {}).unwrap();
        assert_eq!((sys::exit_code(status), stopped), (128 + 9, true));
    }

    #[test]
    fn a_process_group_that_starts_after_the_stop_ends_by_force() {
        let _guard = crate::test_guard::starts_processes();
        let step = "setpgrp; $| = 1; print \"$$\\n\"; sleep 30";
        for script in [
            // The command itself handles the stop.
            "trap 'perl -e \"$0\"' TERM; echo ready; while :; do sleep 0.1; done",
            // The command ends at once, and its child process handles the stop.
            "(trap 'perl -e \"$0\"; exit' TERM; echo ready; while :; do sleep 0.1; done) & wait",
        ] {
            let lock = File::open("/dev/null").unwrap();
            let mut command = Command::new("sh");
            command.args(["-c", script, step]).stdout(Stdio::piped());
            let (mut child, mut group) = sys::start(&mut command, &lock).unwrap();
            let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
            assert_eq!(lines.next().unwrap().unwrap(), "ready");

            let (sender, signals) = mpsc::channel();
            let _open = sender.clone();
            sender.send(Signal::Stop).unwrap();
            thread::spawn(move || sender.send(Signal::Ended(child.wait())));
            let grace = Duration::from_secs(2);
            until_ended(&mut group, grace, &signals, |_| {}).unwrap();
            finish(&mut group, grace, &signals);

            let pid = lines.next().unwrap().unwrap().parse().unwrap();
            let began = Instant::now();
            while sys::process_exists(pid) {
                assert!(began.elapsed() < Duration::from_secs(10), "{script}");
                thread::sleep(Duration::from_millis(20));
            }
        }
    }

    #[test]
    fn a_stop_reaches_a_command_that_was_of_another_user_for_a_moment() {
        thread_local! {
            static MISSED: Cell<bool> = const { Cell::new(false) };
        }
        // As on Linux for a command that runs as root until it missed the stop. `until_ended` sends
        // each signal on this thread, so the flag can belong to the thread.
        fn root_for_a_moment(group: Pid, signal: Option<rustix::process::Signal>) -> sys::Answer {
            if MISSED.get() {
                return sys::signal_group(group, signal);
            }
            MISSED.set(signal == Some(rustix::process::Signal::TERM));
            Err(Errno::PERM)
        }
        let _guard = crate::test_guard::starts_processes();
        MISSED.set(false);
        let lock = File::open("/dev/null").unwrap();
        // Under load, "ps" can use its full limit of 5 seconds more than once before the end by
        // force. The command must run much longer than that.
        let (mut child, mut group) = sys::start(Command::new("sleep").arg("60"), &lock).unwrap();
        group.with_system(System {
            signal_group: root_for_a_moment,
            ..System::REAL
        });
        let (sender, signals) = mpsc::channel();
        sender.send(Signal::Stop).unwrap();
        thread::spawn(move || sender.send(Signal::Ended(child.wait())));
        let (status, stopped) =
            until_ended(&mut group, Duration::from_secs(2), &signals, |_| {}).unwrap();
        // Without the fix, the end by force goes to no process, and "sleep" ends with 0.
        assert_eq!((sys::exit_code(status), stopped), (128 + 9, true));
        assert!(MISSED.get(), "the system refused the TERM");
    }

    thread_local! {
        /// The state of the fake systems below. `until_ended` calls them on the thread of the test.
        static SEEN: Cell<Seen> = const { Cell::new(Seen::NOTHING) };
    }

    #[derive(Clone, Copy)]
    struct Seen {
        terms: u32,
        kills: u32,
        messages: u32,
        /// The tests of the group after a certain moment.
        tests: u32,
        /// The searches for child processes after the first end by force. Each one runs "ps".
        searches: u32,
    }

    impl Seen {
        const NOTHING: Self = Self {
            terms: 0,
            kills: 0,
            messages: 0,
            tests: 0,
            searches: 0,
        };

        fn change(change: impl FnOnce(&mut Self)) -> Self {
            let mut seen = SEEN.get();
            change(&mut seen);
            SEEN.set(seen);
            seen
        }
    }

    /// Counts the searches for child processes and finds none.
    fn count_searches() -> io::Result<String> {
        Seen::change(|seen| seen.searches += u32::from(seen.kills > 0));
        Ok(String::new())
    }

    type SignalGroup = fn(Pid, Option<rustix::process::Signal>) -> sys::Answer;

    /// Stops a command of 60 seconds with this fake system. Returns its exit code and what the
    /// system and the user saw.
    fn stop_with(
        signal_group: SignalGroup,
        test_process: fn(Pid) -> sys::Answer,
        grace: Duration,
    ) -> (u8, Seen) {
        SEEN.set(Seen::NOTHING);
        let lock = File::open("/dev/null").unwrap();
        let (mut child, mut group) = sys::start(Command::new("sleep").arg("60"), &lock).unwrap();
        group.with_system(System {
            signal_group,
            test_process,
            process_table: count_searches,
        });
        let (sender, signals) = mpsc::channel();
        sender.send(Signal::Stop).unwrap();
        thread::spawn(move || sender.send(Signal::Ended(child.wait())));
        let tell = |error: &io::Error| {
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            Seen::change(|seen| seen.messages += 1);
        };
        let (status, stopped) = until_ended(&mut group, grace, &signals, tell).unwrap();
        assert!(stopped);
        (sys::exit_code(status), SEEN.get())
    }

    #[test]
    fn a_refused_end_by_force_shows_one_message() {
        /// Refuses all signals. The command ends some tests after the end by force and the message,
        /// so that a second message has the time to show.
        fn refuse(group: Pid, signal: Option<rustix::process::Signal>) -> sys::Answer {
            let seen = Seen::change(|seen| match signal {
                Some(rustix::process::Signal::KILL) => seen.kills += 1,
                None if seen.kills > 0 && seen.messages > 0 => seen.tests += 1,
                _ => {}
            });
            if seen.tests == 5 {
                let _ = sys::signal_group(group, Some(rustix::process::Signal::KILL));
            }
            Err(Errno::PERM)
        }
        /// The same, but it refuses nothing before the end by force. The command ignores the stop.
        fn refuse_late(group: Pid, signal: Option<rustix::process::Signal>) -> sys::Answer {
            if SEEN.get().kills == 0 && signal != Some(rustix::process::Signal::KILL) {
                return Ok(());
            }
            refuse(group, signal)
        }
        let _guard = crate::test_guard::starts_processes();
        // Without the fix, there is no message, and "sleep" ends with 0.
        let (code, seen) = stop_with(refuse_late, |_| Ok(()), Duration::ZERO);
        assert_eq!((code, seen.messages), (128 + 9, 1));
        assert_eq!(
            seen.searches, 0,
            "\"ps\" must not run while the command runs"
        );
        // Here the message usually shows before the end by force.
        let (code, seen) = stop_with(refuse, |_| Ok(()), LOST + Duration::from_secs(2));
        assert_eq!((code, seen.messages), (128 + 9, 1));
    }

    #[test]
    fn a_refused_end_by_force_repeats_until_it_reaches_the_command() {
        /// Refuses only the first end by force. The command ignores the stop.
        fn refuse_once(group: Pid, signal: Option<rustix::process::Signal>) -> sys::Answer {
            match signal {
                Some(rustix::process::Signal::TERM) => {
                    Seen::change(|seen| seen.terms += 1);
                    Ok(())
                }
                Some(rustix::process::Signal::KILL)
                    if Seen::change(|seen| seen.kills += 1).kills == 1 =>
                {
                    Err(Errno::PERM)
                }
                _ => sys::signal_group(group, signal),
            }
        }
        /// The first end by force reaches only other processes in the group of the command. After
        /// that, the system refuses the signals for some tests.
        fn reach_a_part(group: Pid, signal: Option<rustix::process::Signal>) -> sys::Answer {
            if signal.is_none() && SEEN.get().kills == 1 {
                let seen = Seen::change(|seen| seen.tests += 1);
                return if seen.tests <= 3 {
                    Err(Errno::PERM)
                } else {
                    Ok(())
                };
            }
            let answer = refuse_once(group, signal);
            if SEEN.get().kills == 1 {
                return Ok(());
            }
            answer
        }
        let _guard = crate::test_guard::starts_processes();
        for system in [refuse_once, reach_a_part] {
            // Without the fix, "sleep" ends with 0.
            let began = Instant::now();
            let (code, seen) = stop_with(system, |_| Ok(()), Duration::ZERO);
            assert!(began.elapsed() >= RETRY, "there is a pause before it");
            assert_eq!((code, seen.kills), (128 + 9, 2));
            assert_eq!(seen.searches, 1, "one for the new attempt");
            assert_eq!(seen.terms, 1, "a second TERM can cut off the clean-up");
        }
    }

    #[test]
    fn an_accepted_signal_for_the_group_does_not_hide_a_refused_command() {
        /// As on Linux for a group with a command of root and a process that ended: the system
        /// accepts each signal, but the first end by force does not reach the command.
        fn accept(group: Pid, signal: Option<rustix::process::Signal>) -> sys::Answer {
            if signal == Some(rustix::process::Signal::KILL)
                && Seen::change(|seen| seen.kills += 1).kills > 1
            {
                return sys::signal_group(group, signal);
            }
            Ok(())
        }
        fn refuse_if(refused: bool) -> sys::Answer {
            if refused { Err(Errno::PERM) } else { Ok(()) }
        }
        let _guard = crate::test_guard::starts_processes();
        // The command belongs to root until the message shows. Without the test of its process,
        // there is no message, and "sleep" ends with 0.
        let until_message = |_| refuse_if(SEEN.get().messages == 0);
        let (code, seen) = stop_with(accept, until_message, Duration::ZERO);
        assert_eq!((code, seen.kills, seen.messages), (128 + 9, 2, 1));
        // The command belongs to root only until the first end by force, so no later test fails.
        let until_kill = |_| refuse_if(SEEN.get().kills == 0);
        let (code, seen) = stop_with(accept, until_kill, Duration::ZERO);
        assert_eq!((code, seen.kills, seen.messages), (128 + 9, 2, 0));
    }

    #[test]
    fn finish_does_not_wait_for_processes_of_another_user() {
        let _guard = crate::test_guard::starts_processes();
        let lock = File::open("/dev/null").unwrap();
        let (mut child, mut group) = sys::start(&mut Command::new("true"), &lock).unwrap();
        // As if the command left a process of root in its group.
        group.with_system(System {
            signal_group: |_, _| Err(Errno::PERM),
            ..System::REAL
        });
        let (sender, signals) = mpsc::channel();
        sender.send(Signal::Ended(child.wait())).unwrap();
        until_ended(&mut group, GRACE, &signals, |_| {}).unwrap();
        let grace = Duration::from_secs(5);
        let began = Instant::now();
        finish(&mut group, grace, &signals);
        assert!(began.elapsed() < grace);
    }

    #[test]
    fn finish_ends_a_group_that_ignores_the_stop() {
        let _guard = crate::test_guard::starts_processes();
        let (mut child, mut group) = start_stubborn();
        group.stop();
        let (_sender, signals) = mpsc::channel();
        finish(&mut group, Duration::from_millis(300), &signals);
        assert_eq!(sys::exit_code(child.wait().unwrap()), 128 + 9);
    }
}
