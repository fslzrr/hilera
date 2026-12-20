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
    Queue, events, reason, say,
    sys::{self, Group},
};

/// How often a waiting job looks if it is the next one.
const POLL: Duration = Duration::from_millis(500);
/// How often a waiting job tells the user that it waits.
const REMIND: Duration = Duration::from_secs(60);
/// After a stop, the time that the child processes of a command have to end.
const GRACE: Duration = Duration::from_secs(60);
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

        queue.set_active(&self.name)?;
        drop(ticket);
        say!(
            "\"{}\" starts after {} s",
            self.name,
            queued.elapsed().as_secs()
        );
        let started = Instant::now();
        record.started();
        let mut stopped = false;
        let code = match sys::start(self.command().env("MAC_QUEUE_HELD", "1"), &lock) {
            Ok((mut child, group)) => {
                thread::spawn(move || sender.send(Signal::Ended(child.wait())));
                let status = loop {
                    match signals.recv().map_err(io::Error::other)? {
                        Signal::Stop => {
                            stopped = true;
                            group.stop();
                        }
                        Signal::Ended(status) => break status?,
                    }
                };
                if stopped {
                    // The next job must have a free computer.
                    finish(group, GRACE, &signals);
                }
                sys::exit_code(status)
            }
            Err(error) => {
                say!("cannot run {}: {}", self.program.display(), reason(&error));
                127
            }
        };
        queue.clear_active();
        say!(
            "\"{}\" ends after {} s",
            self.name,
            started.elapsed().as_secs()
        );
        record.ended(code, stopped);
        // A background process of the command can still have the lock file open. This unlocks it for
        // that process too. Only after "kill -9" of this process does the command keep the lock.
        lock.unlock()?;
        Ok(code)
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
            let tickets = queue.tickets().map_err(|error| {
                let dir = queue.paths.dir.display();
                io::Error::other(format!("cannot read {dir}: {}", reason(&error)))
            })?;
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

/// Waits until the whole group is gone. After `grace`, it ends the rest by force.
///
/// On macOS, a child process that starts at the instant of the stop can miss the signal. It then
/// runs until the end of `grace`. This does not repeat the signal, because a second TERM can cut
/// off the clean-up of the other processes.
fn finish(group: Group, grace: Duration, signals: &Receiver<Signal>) {
    let began = Instant::now();
    while group.is_alive() {
        if began.elapsed() > grace {
            return group.kill();
        }
        if let Ok(Signal::Stop) = signals.recv_timeout(Duration::from_millis(100)) {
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

    fn ended(&mut self, code: u8, stopped: bool) {
        self.open = false;
        events::write(
            &self.queue.paths.log,
            json!({"event": "ended", "id": self.id, "code": code, "stopped": u8::from(stopped)}),
        );
    }
}

impl Drop for Record<'_> {
    fn drop(&mut self) {
        if self.open {
            self.ended(STOPPED, true);
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{io::Read, process::Stdio};

    #[test]
    fn finish_ends_a_group_that_ignores_the_stop() {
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
        group.stop();
        let (_sender, signals) = mpsc::channel();
        finish(group, Duration::from_millis(300), &signals);
        assert_eq!(sys::exit_code(child.wait().unwrap()), 128 + 9);
    }
}
