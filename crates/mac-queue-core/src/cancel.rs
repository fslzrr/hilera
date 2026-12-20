use std::{
    fs::File,
    io::{self, Read},
};

use crate::{
    Queue,
    queue::{is_locked, ticket_pid},
    sys,
};

/// A waiting or active job of any `mac-queue` process.
pub struct Entry {
    /// The number of the `mac-queue` process of the job.
    pub pid: i32,
    pub name: String,
    pub active: bool,
    /// The ticket or the file `active`. The process of the job holds a lock on it. The lock proves
    /// that `pid` is still that process, and its release tells that the job ended.
    file: File,
}

impl Queue {
    /// The jobs that `cancel` can stop. The active job comes first, then the waiting jobs in order.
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
                    file,
                });
            }
        }
        // A job that starts writes "active" before it removes its ticket. This reads "active" after
        // all tickets, so it cannot miss that job. It can see the job twice.
        if let Some(active) = self.active_entry() {
            entries.retain(|entry| entry.pid != active.pid);
            entries.insert(0, active);
        }
        Ok(entries)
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
        match self.active_entry() {
            Some(active) if active.pid == entry.pid && active.name == entry.name => {
                // A second stop can cut off the clean-up of the job.
                if !stopped {
                    sys::stop(active.pid)?;
                }
                until_unlocked(&active.file)
            }
            _ => Ok(()),
        }
    }

    fn active_entry(&self) -> Option<Entry> {
        let (file, text) = self.read_locked("active")?;
        let mut parts = text.splitn(3, '\t');
        Some(Entry {
            pid: parts.next()?.parse().ok()?,
            name: parts.nth(1)?.to_string(),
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
    use crate::Paths;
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

    /// A process that takes the place of a `mac-queue` process.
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
}
