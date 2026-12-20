use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Write},
    path::PathBuf,
    process,
};

use crate::{Paths, events::now, reason, sys};

/// The folder that all `mac-queue` processes share.
///
/// - A ticket is a file for a waiting job. Its name gives the order: `<class>-<time>-<process>`.
///   Its process holds a file lock on it, and the system releases that lock when the process ends.
/// - `lock` is held while a job runs.
/// - `active` describes the job that runs. Its process holds a file lock on it, as on a ticket.
pub struct Queue {
    pub paths: Paths,
}

/// The ticket of this process. It disappears when this value is dropped.
pub(crate) struct Ticket {
    pub id: String,
    path: PathBuf,
    _lock: File,
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

impl Queue {
    pub fn open(paths: Paths) -> Self {
        // If this fails, the first use of the folder reports it.
        let _ = fs::create_dir(&paths.dir);
        Self { paths }
    }

    /// The names of the waiting jobs, in order.
    pub fn waiting(&self) -> io::Result<Vec<String>> {
        let tickets = self.tickets()?;
        Ok(tickets.iter().map(|id| self.read(id)).collect())
    }

    /// The active job with its time, for example "FER-1 check (3 min)".
    pub fn active(&self) -> Option<String> {
        let text = self.read("active");
        let mut parts = text.splitn(3, '\t').skip(1);
        let since: f64 = parts.next()?.parse().ok()?;
        let name = parts.next()?;
        // After "kill -9" of the queue, the file stays. Its command then still holds the lock.
        let lock = File::open(self.paths.dir.join("lock")).ok()?;
        is_locked(&lock).then(|| format!("{name} ({} min)", ((now() - since) / 60.0) as i64))
    }

    /// The tickets in order. This deletes the tickets of jobs that are gone.
    pub(crate) fn tickets(&self) -> io::Result<Vec<String>> {
        let mut tickets = Vec::new();
        let entries = fs::read_dir(&self.paths.dir).map_err(|error| {
            let dir = self.paths.dir.display();
            io::Error::other(format!("cannot read {dir}: {}", reason(&error)))
        })?;
        for entry in entries {
            let Ok(id) = entry?.file_name().into_string() else {
                continue;
            };
            let Some(pid) = ticket_pid(&id) else { continue };
            let path = self.paths.dir.join(&id);
            let Ok(file) = File::open(&path) else {
                continue;
            };
            if is_locked(&file) {
                tickets.push(id);
            } else if !sys::process_exists(pid) {
                // The Perl tool does not lock its tickets. If the process exists, the ticket can
                // belong to that tool, which waits forever without its ticket.
                let _ = fs::remove_file(path);
            }
        }
        tickets.sort();
        Ok(tickets)
    }

    pub(crate) fn add_ticket(&self, name: &str, low: bool) -> io::Result<Ticket> {
        let pid = process::id();
        let id = format!("{}-{:017.6}-{pid}", u8::from(low), now());
        let path = self.paths.dir.join(&id);
        // The ticket gets its real name after the lock. Nobody can then see it without a lock.
        let draft = self.paths.dir.join(format!("new-{pid}"));
        let mut file = File::create(&draft)?;
        file.lock()?;
        writeln!(file, "{name}")?;
        fs::rename(draft, &path)?;
        Ok(Ticket {
            id,
            path,
            _lock: file,
        })
    }

    pub(crate) fn open_lock(&self) -> io::Result<File> {
        OpenOptions::new()
            .append(true)
            .create(true)
            .open(self.paths.dir.join("lock"))
    }

    /// Describes the active job. The result holds the lock on the file.
    pub(crate) fn set_active(&self, name: &str) -> io::Result<File> {
        let pid = process::id();
        let draft = self.paths.dir.join(format!("active-{pid}"));
        let mut file = File::create(&draft)?;
        file.lock()?;
        write!(file, "{pid}\t{:.6}\t{name}", now())?;
        fs::rename(draft, self.paths.dir.join("active"))?;
        Ok(file)
    }

    pub(crate) fn clear_active(&self) {
        let _ = fs::remove_file(self.paths.dir.join("active"));
    }

    fn read(&self, file: &str) -> String {
        let bytes = fs::read(self.paths.dir.join(file)).unwrap_or_default();
        String::from_utf8_lossy(&bytes)
            .trim_end_matches('\n')
            .to_string()
    }
}

/// The process number in the name of a ticket, or `None` if the file is not a ticket.
pub(crate) fn ticket_pid(id: &str) -> Option<i32> {
    let rest = id.strip_prefix("0-").or_else(|| id.strip_prefix("1-"))?;
    rest.rsplit_once('-')?.1.parse().ok()
}

/// Tells if another open file holds the lock. The test uses a shared lock, so that two tests at the
/// same time do not see each other.
pub(crate) fn is_locked(file: &File) -> bool {
    matches!(file.try_lock_shared(), Err(TryLockError::WouldBlock))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_tickets_have_a_process_number() {
        assert_eq!(ticket_pid("0-1797733603.952373-92960"), Some(92960));
        assert_eq!(ticket_pid("1-1797733603.952373-7"), Some(7));
        for other in [
            "lock",
            "active",
            "active-7",
            "new-7",
            "events.jsonl",
            "2-1-7",
        ] {
            assert_eq!(ticket_pid(other), None, "{other}");
        }
    }
}
