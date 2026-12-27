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
    Queue, Used,
    beside::{self, Room},
    cores, events,
    queue::{ActiveJob, Facts, Place},
    reason, say,
    sys::{self, Group},
    usage::Measurement,
};

/// How often a waiting job looks if it is the next one, also if no file of the queue changed. After
/// "kill -9" of a queue process, the end of its command changes no file.
const POLL: Duration = Duration::from_millis(500);
/// How often a waiting job looks if the files of the queue changed. This reads only the time of the
/// folder, so it is much cheaper than a full look.
const GLANCE: Duration = Duration::from_millis(50);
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
    /// The caller says that the job is short, so it has simpler rules to run beside the active job.
    pub short: bool,
    /// No other job runs beside it. This wins over `short`.
    pub exclusive: bool,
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

    /// The program and its arguments, as the log has them.
    pub(crate) fn words(&self) -> Vec<String> {
        let words = [&self.program].into_iter().chain(&self.args);
        words
            .map(|word| word.to_string_lossy().into_owned())
            .collect()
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

        let folder = env::current_dir().unwrap_or_default();
        let folder = folder.to_string_lossy();
        // The user sees a message about a wrong value before the wait.
        let cores = cores::chosen();
        let mut room = beside::room_for(self, &folder, &queue.paths);
        // For example after "sudo", this file can belong to another user. Only an exclusive job
        // needs it. The other jobs then use the main place.
        let beside = match queue.open_lock(Place::Beside) {
            Ok(lock) => Some(lock),
            Err(error) if self.exclusive => return Err(error),
            Err(error) => {
                if room.take().is_some() {
                    say!("{error}. The job cannot run beside the active job");
                }
                None
            }
        };
        let facts = Facts {
            beside: room.is_some(),
            always: room.as_ref().is_some_and(|room| room.always),
            short: room.as_ref().is_some_and(|room| room.short),
            exclusive: self.exclusive,
            memory: room.as_ref().map_or(0, |room| room.memory),
            folder: folder.to_string(),
        };
        let ticket = queue.add_ticket(&self.name, self.low, &facts)?;
        let mut record = Record::queued(queue, self, &facts, &ticket.id);
        let queued = Instant::now();
        let Some(turn) = self.wait(queue, &ticket.id, room, beside, &signals)? else {
            return Ok(STOPPED);
        };

        // Who cancels this job waits for the end of this lock.
        let active = queue.set_active(turn.place, &self.name, &facts)?;
        drop(ticket);
        say!(
            "\"{}\" starts after {} s{}",
            self.name,
            queued.elapsed().as_secs(),
            if turn.is_beside {
                ", beside the active job"
            } else {
                ""
            }
        );
        let started = Instant::now();
        record.started(turn.is_beside);
        let held = if self.exclusive { HELD_ALONE } else { "1" };
        if let Some(second) = &turn.second {
            sys::keep_open(second)?;
        }
        let mut stopped = false;
        let mut used = None;
        let mut command = self.command();
        command
            .env("HILERA_HELD", held)
            .envs(cores::variables(&facts, turn.is_beside, cores));
        let code = match sys::start(&mut command, &turn.lock) {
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
        queue.clear_active(turn.place);
        say!(
            "\"{}\" ends after {} s",
            self.name,
            started.elapsed().as_secs()
        );
        record.ended(code, stopped, used);
        // A background process of the command can still have the lock file open. This unlocks it for
        // that process too. Only after "kill -9" of this process does the command keep the lock.
        turn.lock.unlock()?;
        if let Some(second) = &turn.second {
            second.unlock()?;
        }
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

    /// Returns the turn when this job has the locks that it needs, and `None` if a stop signal came
    /// first. `room` is `None` for a job that cannot start beside another one. `beside` is the file for
    /// the lock of the second place.
    fn wait(
        &self,
        queue: &Queue,
        id: &str,
        mut room: Option<Room>,
        mut beside: Option<File>,
        signals: &Receiver<Signal>,
    ) -> io::Result<Option<Turn>> {
        let main = queue.open_lock(Place::Main)?;
        // An exclusive job can hold the main lock while it still waits for the end of a job in the
        // other place. No other job can start in the meantime.
        let mut has_main = false;
        let mut told: Option<Instant> = None;
        let mut last_change = None;
        loop {
            // This comes before the look, so that no change during the look gets lost.
            let change = queue.last_change();
            // The end of a job removes its file a moment before it unlocks the place, and the unlock
            // changes no file. After each change, there is therefore a second look.
            let is_settled = change == last_change;
            last_change = change;
            let tickets = queue.tickets()?;
            let is_first = tickets.first().is_some_and(|first| first == id);
            if is_first && !has_main && try_lock(&main)? {
                has_main = true;
                // After "kill -9", the file of the old job is still there.
                queue.clear_active(Place::Main);
            } else if !is_first && has_main {
                main.unlock()?;
                has_main = false;
            }
            let mut start = None;
            if has_main {
                if self.can_start(queue, beside.as_ref())? {
                    start = Some((Place::Main, false));
                } else if !self.exclusive {
                    // Another job can fit beside the active job, also if this one does not.
                    main.unlock()?;
                    has_main = false;
                }
            }
            if let (None, Some(room), Some(beside)) = (start, &mut room, &beside) {
                let place = place_beside(queue, id, &tickets, [&main, beside], room)?;
                start = place.map(|place| (place, true));
            }
            if let Some((place, is_beside)) = start {
                let (lock, second) = match (place, beside.take()) {
                    (Place::Beside, Some(beside)) => (beside, None),
                    (_, beside) => (main, beside.filter(|_| self.exclusive)),
                };
                let turn = Turn {
                    place,
                    is_beside,
                    lock,
                    second,
                };
                let is_stopped = !matches!(signals.try_recv(), Err(TryRecvError::Empty));
                return Ok((!is_stopped).then_some(turn));
            }
            if told.is_none_or(|t| t.elapsed() > REMIND) {
                say!(
                    "\"{}\" waits. Active: {}. Waiting before it: {}",
                    self.name,
                    active_text(queue),
                    tickets.iter().take_while(|t| *t != id).count()
                );
                told = Some(Instant::now());
            }
            let looked = Instant::now();
            loop {
                if !matches!(signals.recv_timeout(GLANCE), Err(RecvTimeoutError::Timeout)) {
                    return Ok(None);
                }
                if !is_settled || looked.elapsed() >= POLL || queue.last_change() != change {
                    break;
                }
            }
        }
    }

    /// Tells if this job can start in the main place, whose lock it has, without a measurement of the
    /// computer. An exclusive job also gets the lock of the other place.
    fn can_start(&self, queue: &Queue, beside: Option<&File>) -> io::Result<bool> {
        if let Some(beside) = beside.filter(|_| self.exclusive) {
            let is_alone = try_lock(beside)?;
            if is_alone {
                queue.clear_active(Place::Beside);
            }
            return Ok(is_alone);
        }
        if let Some(active) = queue.active_job(Place::Beside) {
            return Ok(!needs_room(&active));
        }
        // A job that starts there now has the lock, but its file does not exist yet.
        if let Some(beside) = beside {
            if !try_lock(beside)? {
                return Ok(false);
            }
            beside.unlock()?;
        }
        Ok(true)
    }
}

/// The value of `HILERA_HELD` for the command of an exclusive job. Other jobs have "1".
pub const HELD_ALONE: &str = "exclusive";

/// The place of a job that can start now, with its locks.
struct Turn {
    place: Place,
    /// The job starts beside another one after a check of the computer. This is also possible in the
    /// main place, if the first job there ended before the second one.
    is_beside: bool,
    lock: File,
    /// An exclusive job also holds the lock of the other place.
    second: Option<File>,
}

/// Tells if the next job can start beside this job in the second place only if the computer has room.
/// A short job usually ends soon, so the next job does not wait for it. This is not true for a short
/// job that takes much longer than expected.
fn needs_room(active: &ActiveJob) -> bool {
    !active.is_short || beside::hold(events::now() - active.since) > 0.0
}

/// The free place beside the only active job, if the job with the ticket `id` can start there now. It
/// then has the lock for that place. `locks` has the locks of the main and the second place.
fn place_beside(
    queue: &Queue,
    id: &str,
    tickets: &[String],
    locks: [&File; 2],
    room: &mut Room,
) -> io::Result<Option<Place>> {
    // An exclusive job or the next job can hold the main lock without a job in the main place.
    let actives = Place::ALL.map(|place| queue.active_job(place));
    let (active, place, lock) = match actives {
        [Some(active), None] => (active, Place::Beside, locks[1]),
        [None, Some(active)] if needs_room(&active) => (active, Place::Main, locks[0]),
        _ => {
            room.forget();
            return Ok(None);
        }
    };
    let Some(available) = room.measure(active.since) else {
        return Ok(None);
    };
    let first = queue.first_beside(tickets, place, &active.folder, available);
    if first.is_none_or(|first| first != id) || !try_lock(lock)? {
        return Ok(None);
    }
    // The measurement took some time, so the active job can be over now. The main place is then
    // free for the first waiting job.
    let is_same = |now: ActiveJob| (now.pid, now.since) == (active.pid, active.since);
    if queue.active_job(active.place).is_some_and(is_same) {
        // After "kill -9", the file of the old job is still there.
        queue.clear_active(place);
        return Ok(Some(place));
    }
    lock.unlock()?;
    Ok(None)
}

/// Returns false if another process has the lock.
fn try_lock(lock: &File) -> io::Result<bool> {
    match lock.try_lock() {
        Ok(()) => Ok(true),
        Err(TryLockError::WouldBlock) => Ok(false),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

fn active_text(queue: &Queue) -> String {
    match queue.active() {
        active if active.is_empty() => "nothing".into(),
        active => active.join(" and "),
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
    fn queued(queue: &'a Queue, job: &Job, facts: &Facts, id: &str) -> Self {
        let text = |value: OsString| value.to_string_lossy().into_owned();
        let var = |name| env::var_os(name).map(text).unwrap_or_default();
        let mut event = json!({
            "event": "queued", "id": id, "pid": process::id(), "name": job.name,
            "low": u8::from(job.low), "cwd": facts.folder, "command": job.words(),
            "thread": var("T3CODE_THREAD_ID"), "session": var("CLAUDE_CODE_SESSION_ID"),
        });
        for (field, is_on) in [("short", facts.short), ("exclusive", facts.exclusive)] {
            if is_on {
                event[field] = json!(1);
            }
        }
        events::write(&queue.paths.log, event);
        Self {
            queue,
            id: id.to_string(),
            open: true,
        }
    }

    fn started(&self, is_beside: bool) {
        let mut event = json!({"event": "started", "id": self.id});
        if is_beside {
            event["beside"] = json!(1);
        }
        events::write(&self.queue.paths.log, event);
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
