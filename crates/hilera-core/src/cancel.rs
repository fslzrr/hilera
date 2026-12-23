use std::{
    fs::File,
    io::{self, Read},
};

use crate::{
    Queue,
    dashboard::JobView,
    queue::{ActiveJob, Place, is_locked, ticket_pid},
    sys,
};

/// A waiting or active job of any `hilera` process.
pub struct Entry {
    /// The number of the `hilera` process of the job.
    pub pid: i32,
    pub name: String,
    pub active: bool,
    identity: Identity,
    /// The ticket or the file of its place, for example `active`. The process of the job holds a lock on it. The lock proves
    /// that `pid` is still that process, and its release tells that the job ended.
    file: File,
}

/// What makes a job different from a later job with the same name and process number.
enum Identity {
    /// The name of the ticket of a waiting job.
    Ticket(String),
    /// The start of the active job, in seconds since 1970.
    Start(f64),
}

impl Entry {
    /// Tells if this is the job that a window showed some time ago. The job can have started since.
    fn is(&self, job: &JobView) -> bool {
        Some(self.pid) == job.pid
            && match (&self.identity, job.started) {
                (Identity::Ticket(id), None) => *id == job.id,
                (Identity::Start(start), Some(shown)) => *start == shown,
                // The process number is still in use, and the name is the same.
                (Identity::Start(_), None) => self.name == job.name.trim_end_matches('\n'),
                (Identity::Ticket(_), Some(_)) => false,
            }
    }
}

impl Queue {
    /// The jobs that `cancel` can stop. The active jobs come first, then the waiting jobs in order.
    ///
    /// A job of the Perl tool has no lock on its files, so it is not in this list. The same is true
    /// for a command that still runs after "kill -9" of its queue process.
    pub fn entries(&self) -> io::Result<Vec<Entry>> {
        let mut entries = Vec::new();
        for id in self.tickets()? {
            let Some(pid) = ticket_pid(&id) else { continue };
            if let Some((file, name)) = self.read_locked(&id) {
                entries.push(Entry {
                    pid,
                    name,
                    active: false,
                    identity: Identity::Ticket(id),
                    file,
                });
            }
        }
        // A job that starts writes "active" before it removes its ticket. This reads "active" after
        // all tickets, so it cannot miss that job. It can see the job twice.
        let active = self.active_entries();
        entries.retain(|entry| active.iter().all(|active| active.pid != entry.pid));
        entries.splice(0..0, active);
        Ok(entries)
    }

    /// The entry of an active or waiting job of a snapshot, or `None` if the job ended. It can be
    /// active now although it waits in the snapshot.
    pub fn find(&self, job: &JobView) -> io::Result<Option<Entry>> {
        let found = self.entries()?.into_iter().find(|entry| entry.is(job));
        let is_it =
            |active: &ActiveJob| Some(active.pid) == job.pid && Some(active.since) == job.started;
        if found.is_none() && self.active_jobs().iter().any(is_it) {
            return Err(io::Error::other(
                "its queue process is gone, so hilera cannot stop its command",
            ));
        }
        Ok(found)
    }

    /// Stops a job and waits until it ended, with its child processes. It does nothing if the job
    /// ended before.
    ///
    /// It cannot find a process that left both the process group and the parent of the job, as a
    /// daemon does.
    pub fn cancel(&self, entry: &Entry) -> io::Result<()> {
        // The entry can be old, for example in the app. Its process number can then belong to
        // another process.
        let stopped = is_locked(&entry.file);
        if stopped {
            sys::stop(entry.pid)?;
            until_unlocked(&entry.file)?;
        }
        if entry.active {
            return Ok(());
        }
        // The job can start after the caller got the entry, or just before the stop reaches it.
        match self.started(entry) {
            Some(active) => {
                // A second stop can cut off the clean-up of the job.
                if !stopped {
                    sys::stop(active.pid)?;
                }
                until_unlocked(&active.file)
            }
            None => Ok(()),
        }
    }

    /// As `cancel`, but only for a job that waits. If the job is active now, this returns false and
    /// sends no signal. A job that starts in the instant before the signal still stops.
    pub fn cancel_waiting(&self, entry: &Entry) -> io::Result<bool> {
        // A job that starts writes "active" before it releases its ticket. So this reads "active"
        // after the ticket, and it cannot miss that job.
        let waits = is_locked(&entry.file);
        if entry.active || self.started(entry).is_some() {
            return Ok(false);
        }
        if waits {
            sys::stop(entry.pid)?;
            until_unlocked(&entry.file)?;
            if let Some(active) = self.started(entry) {
                until_unlocked(&active.file)?;
            }
        }
        Ok(true)
    }

    /// The entry of a job that waited before and is active now.
    fn started(&self, entry: &Entry) -> Option<Entry> {
        self.active_entries()
            .into_iter()
            .find(|active| active.pid == entry.pid && active.name == entry.name)
    }

    fn active_entries(&self) -> Vec<Entry> {
        let entries = Place::ALL.map(|place| self.active_entry(place));
        entries.into_iter().flatten().collect()
    }

    fn active_entry(&self, place: Place) -> Option<Entry> {
        let (file, text) = self.read_locked(place.active_file())?;
        let mut parts = text.splitn(3, '\t');
        Some(Entry {
            pid: parts.next()?.parse().ok()?,
            identity: Identity::Start(parts.next()?.parse().ok()?),
            name: parts.next()?.to_string(),
            active: true,
            file,
        })
    }

    /// Opens and reads a file, if a process holds a lock on it.
    fn read_locked(&self, name: &str) -> Option<(File, String)> {
        let mut file = File::open(self.paths.dir.join(name)).ok()?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).ok()?;
        let text = String::from_utf8_lossy(&bytes);
        let text = text.trim_end_matches('\n').to_string();
        is_locked(&file).then_some((file, text))
    }
}

fn until_unlocked(file: &File) -> io::Result<()> {
    file.lock_shared()?;
    file.unlock()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::{Paths, dashboard::sample_job as view};
    use std::{
        fs,
        io::Write,
        os::unix::process::ExitStatusExt,
        process::{Child, Command},
        thread,
    };

    fn queue(dir: &tempfile::TempDir) -> Queue {
        Queue::open(Paths {
            dir: dir.path().into(),
            log: dir.path().join("events.jsonl"),
        })
    }

    /// A process that takes the place of a `hilera` process.
    fn start_sleep() -> Child {
        Command::new("sleep").arg("60").spawn().unwrap()
    }

    fn write_locked(queue: &Queue, name: &str, text: &str) -> File {
        let mut file = File::create(queue.paths.dir.join(name)).unwrap();
        file.lock().unwrap();
        file.write_all(text.as_bytes()).unwrap();
        file
    }

    #[test]
    fn an_old_entry_does_not_stop_another_process() {
        let _guard = crate::test_guard::starts_processes();
        let dir = tempfile::tempdir().unwrap();
        let queue = queue(&dir);
        let mut other = start_sleep();
        let pid = other.id();
        let active = write_locked(&queue, "active", &format!("{pid}\t1.0\tactive job"));
        let ticket = write_locked(&queue, &format!("0-1.0-{}", pid + 1), "waiting job\n");
        let mut entries = queue.entries().unwrap();
        assert_eq!(entries.len(), 2);
        entries[1].pid = entries[0].pid;
        // Both jobs end. The process number now belongs to a process that is not a queue.
        // An explicit unlock is safe if another test starts a process at the same time.
        active.unlock().unwrap();
        ticket.unlock().unwrap();
        for entry in &entries {
            queue.cancel(entry).unwrap();
        }
        assert!(other.try_wait().unwrap().is_none(), "it still runs");
        other.kill().unwrap();
        other.wait().unwrap();
    }

    #[test]
    fn cancel_stops_a_job_that_started_after_the_caller_got_the_entry() {
        let _guard = crate::test_guard::starts_processes();
        let dir = tempfile::tempdir().unwrap();
        let queue = queue(&dir);
        let mut job = start_sleep();
        let pid = job.id();
        let id = format!("0-1.0-{pid}");
        let ticket = write_locked(&queue, &id, "a job\n");
        let entries = queue.entries().unwrap();
        assert!(!entries[0].active);

        let active = write_locked(&queue, "active", &format!("{pid}\t1.0\ta job"));
        // For a moment, the job has both files. It is still one job.
        let both = queue.entries().unwrap();
        assert_eq!((both.len(), both[0].active), (1, true));
        fs::remove_file(queue.paths.dir.join(id)).unwrap();
        ticket.unlock().unwrap();

        let end = thread::spawn(move || {
            let status = job.wait().unwrap();
            active.unlock().unwrap();
            status
        });
        queue.cancel(&entries[0]).unwrap();
        assert_eq!(end.join().unwrap().signal(), Some(15));
    }

    #[test]
    fn a_job_in_the_second_place_is_active_too() {
        let _guard = crate::test_guard::starts_processes();
        let dir = tempfile::tempdir().unwrap();
        let queue = queue(&dir);
        let jobs = [start_sleep(), start_sleep()];
        let pid = jobs[1].id();
        let id = format!("0-1.0-{pid}");
        let ticket = write_locked(&queue, &id, "short\n");
        let entry = queue.entries().unwrap().remove(0);
        let text = format!("{}\t1.0\tlong", jobs[0].id());
        let _long = write_locked(&queue, "active", &text);
        let active = write_locked(&queue, "beside-active", &format!("{pid}\t2.0\tshort"));
        fs::remove_file(queue.paths.dir.join(id)).unwrap();
        ticket.unlock().unwrap();
        let entries = queue.entries().unwrap();
        let names: Vec<_> = entries.iter().map(|entry| entry.name.as_str()).collect();
        assert_eq!(names, ["long", "short"]);

        let mut shown = view("short");
        (shown.pid, shown.started) = (Some(pid as i32), Some(2.0));
        assert!(queue.find(&shown).unwrap().unwrap().active);
        assert!(!queue.cancel_waiting(&entry).unwrap());
        let [mut long, mut short] = jobs;
        let end = thread::spawn(move || {
            let status = short.wait().unwrap();
            active.unlock().unwrap();
            status
        });
        // The entry is from the time before the start.
        queue.cancel(&entry).unwrap();
        assert_eq!(end.join().unwrap().signal(), Some(15));
        assert!(long.try_wait().unwrap().is_none(), "it still runs");
        long.kill().unwrap();
        long.wait().unwrap();
    }

    #[test]
    fn cancel_waiting_does_not_stop_a_job_that_started() {
        let _guard = crate::test_guard::starts_processes();
        let dir = tempfile::tempdir().unwrap();
        let queue = queue(&dir);
        let mut job = start_sleep();
        let pid = job.id();
        let id = format!("0-1.0-{pid}");
        let ticket = write_locked(&queue, &id, "a job\n");
        let entry = queue.entries().unwrap().remove(0);

        // At first the job has both files, and then only "active".
        let active = write_locked(&queue, "active", &format!("{pid}\t1.0\ta job"));
        assert!(!queue.cancel_waiting(&entry).unwrap());
        fs::remove_file(queue.paths.dir.join(&id)).unwrap();
        ticket.unlock().unwrap();
        assert!(!queue.cancel_waiting(&entry).unwrap());
        let active_entry = queue.entries().unwrap().remove(0);
        assert!(!queue.cancel_waiting(&active_entry).unwrap());
        thread::sleep(std::time::Duration::from_millis(100));
        assert!(job.try_wait().unwrap().is_none(), "it still runs");

        // Another job is active, and this one waits.
        fs::remove_file(queue.paths.dir.join("active")).unwrap();
        active.unlock().unwrap();
        let ticket = write_locked(&queue, &id, "a job\n");
        let entry = queue.entries().unwrap().remove(0);
        let end = thread::spawn(move || {
            let status = job.wait().unwrap();
            ticket.unlock().unwrap();
            status
        });
        assert!(queue.cancel_waiting(&entry).unwrap());
        assert_eq!(end.join().unwrap().signal(), Some(15));
        assert!(queue.cancel_waiting(&entry).unwrap(), "it ended before");
    }

    #[test]
    fn find_gets_exactly_the_job_that_the_window_showed() {
        let _guard = crate::test_guard::starts_processes();
        let dir = tempfile::tempdir().unwrap();
        let queue = queue(&dir);
        let pid = std::process::id();
        let id = format!("0-1.0-{pid}");
        let ticket = write_locked(&queue, &id, "a job\n");
        let mut waiting = view("a job");
        waiting.id = id.clone();
        waiting.pid = Some(pid as i32);
        let find = |job: &JobView| queue.find(job).unwrap().map(|entry| entry.active);
        assert_eq!(find(&waiting), Some(false));

        // Another job with the same name and process number.
        let mut other = waiting.clone();
        other.id = format!("0-2.0-{pid}");
        assert_eq!(find(&other), None);

        let active = write_locked(&queue, "active", &format!("{pid}\t5.0\ta job"));
        fs::remove_file(queue.paths.dir.join(id)).unwrap();
        ticket.unlock().unwrap();
        assert_eq!(find(&waiting), Some(true), "it started");
        let mut running = waiting.clone();
        running.started = Some(5.0);
        assert_eq!(find(&running), Some(true));
        running.started = Some(4.0);
        assert_eq!(find(&running), None, "an earlier job");

        // "kill -9" of the queue process: only the command still holds its lock.
        running.started = Some(5.0);
        active.unlock().unwrap();
        let lock = queue.open_lock(Place::Main).unwrap();
        lock.lock().unwrap();
        assert!(queue.find(&running).is_err());
        lock.unlock().unwrap();
        assert_eq!(find(&running), None);
    }
}
