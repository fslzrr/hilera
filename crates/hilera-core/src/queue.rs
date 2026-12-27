use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Read, Write},
    path::PathBuf,
    process,
    time::SystemTime,
};

use crate::{Paths, events::now, reason, sys};

/// A job that waited this long goes to the front, in seconds. Without this limit, a low job can wait
/// as long as new normal jobs come.
const MAX_WAIT: f64 = 20.0 * 60.0;
/// The start of the name of a file that marks the ticket of a short job.
const MARK: &str = "short-";

/// The folder that all `hilera` processes share.
///
/// - A ticket is a file for a waiting job. Its name is `<class>-<time>-<process>`. The class is 0 for
///   a normal job and 1 for a low job. The class and the time give the order.
///   Its process holds a file lock on it, and the system releases that lock when the process ends.
/// - `short-<ticket>` marks the ticket of a short job, which can run beside the active job. It is not
///   in the ticket, because older versions read the whole ticket as the name of the job.
/// - `lock` is held while a job runs in the main place.
/// - `active` describes the job in the main place. Its process holds a file lock on it, as on a
///   ticket.
/// - `beside-lock` and `beside-active` are the same for the place of a short job. Older versions do
///   not know these files, and use only the main place.
///
/// An exclusive job holds both locks, so nothing can run beside it, also no job of an older version.
pub struct Queue {
    pub paths: Paths,
}

/// Where a job runs. Each place has one job at most.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Place {
    Main,
    /// Only for short jobs, and they start here only while a job runs in the main place.
    Beside,
}

impl Place {
    pub const ALL: [Self; 2] = [Self::Main, Self::Beside];

    pub fn active_file(self) -> &'static str {
        match self {
            Self::Main => "active",
            Self::Beside => "beside-active",
        }
    }

    pub fn lock_file(self) -> &'static str {
        match self {
            Self::Main => "lock",
            Self::Beside => "beside-lock",
        }
    }
}

/// The content of the file `active` or `beside-active`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ActiveJob {
    pub place: Place,
    /// The number of the `hilera` process.
    pub pid: i32,
    /// False after "kill -9" of that process, while its command still runs. The number can then
    /// belong to another process.
    pub is_alive: bool,
    /// The start, in seconds since 1970.
    pub since: f64,
    pub name: String,
}

/// The ticket of this process. It disappears when this value is dropped.
pub(crate) struct Ticket {
    pub id: String,
    path: PathBuf,
    mark: PathBuf,
    _lock: File,
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_file(&self.mark);
    }
}

impl Queue {
    pub fn open(paths: Paths) -> Self {
        // If this fails, the first use of the folder reports it.
        let _ = fs::create_dir_all(&paths.dir);
        Self { paths }
    }

    /// The names of the waiting jobs, in order.
    pub fn waiting(&self) -> io::Result<Vec<String>> {
        let tickets = self.tickets()?;
        Ok(tickets.iter().map(|id| self.read(id)).collect())
    }

    /// The active jobs with their times, for example "FER-1 check (3 min)". The job in the main
    /// place comes first.
    pub fn active(&self) -> Vec<String> {
        let text = |ActiveJob { name, since, .. }| {
            format!("{name} ({} min)", ((now() - since) / 60.0) as i64)
        };
        self.active_jobs().into_iter().map(text).collect()
    }

    pub(crate) fn active_jobs(&self) -> Vec<ActiveJob> {
        let jobs = Place::ALL.map(|place| self.active_job(place));
        jobs.into_iter().flatten().collect()
    }

    pub(crate) fn active_job(&self, place: Place) -> Option<ActiveJob> {
        let mut file = File::open(self.paths.dir.join(place.active_file())).ok()?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).ok()?;
        let text = String::from_utf8_lossy(&bytes);
        let mut parts = text.trim_end_matches('\n').splitn(3, '\t');
        let active = ActiveJob {
            place,
            pid: parts.next()?.parse().ok()?,
            is_alive: is_locked(&file),
            since: parts.next()?.parse().ok()?,
            name: parts.next()?.to_string(),
        };
        // After "kill -9" of the queue, the file stays. Its command then still holds the lock.
        let lock = File::open(self.paths.dir.join(place.lock_file())).ok()?;
        is_locked(&lock).then_some(active)
    }

    /// When a file in the folder last appeared, disappeared or got a new name. A lock does not change
    /// this time.
    pub(crate) fn last_change(&self) -> Option<SystemTime> {
        fs::metadata(&self.paths.dir).ok()?.modified().ok()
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
            let path = self.paths.dir.join(&id);
            if let Some(ticket) = id.strip_prefix(MARK) {
                // A killed job can leave its mark. A new job writes the mark before its ticket, so a
                // missing ticket is not enough.
                let is_old = ticket_pid(ticket).is_some_and(|pid| !sys::process_exists(pid));
                if is_old {
                    let _ = fs::remove_file(path);
                }
                continue;
            }
            let Some(pid) = ticket_pid(&id) else { continue };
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
        sort(&mut tickets, now());
        Ok(tickets)
    }

    /// The first of these tickets that can run beside the active job.
    pub(crate) fn first_short<'a>(&self, tickets: &'a [String]) -> Option<&'a String> {
        let is_short = |id: &&String| self.paths.dir.join(format!("{MARK}{id}")).exists();
        tickets.iter().find(is_short)
    }

    /// `is_short` tells if the job can run beside the active job.
    pub(crate) fn add_ticket(&self, name: &str, low: bool, is_short: bool) -> io::Result<Ticket> {
        let pid = process::id();
        let id = format!("{}-{:017.6}-{pid}", u8::from(low), now());
        let path = self.paths.dir.join(&id);
        // The ticket gets its real name after the lock. Nobody can then see it without a lock.
        let draft = self.paths.dir.join(format!("new-{pid}"));
        // The usual cause is a sandbox that allows no writes there, so the message names the folder.
        let mut file = File::create(&draft).map_err(|error| {
            let dir = self.paths.dir.display();
            io::Error::other(format!("cannot write to {dir}: {}", reason(&error)))
        })?;
        file.lock()?;
        writeln!(file, "{name}")?;
        let ticket = Ticket {
            mark: self.paths.dir.join(format!("{MARK}{id}")),
            id,
            path,
            _lock: file,
        };
        if is_short {
            File::create(&ticket.mark)?;
        }
        fs::rename(draft, &ticket.path)?;
        Ok(ticket)
    }

    pub(crate) fn open_lock(&self, place: Place) -> io::Result<File> {
        let path = self.paths.dir.join(place.lock_file());
        let file = OpenOptions::new().append(true).create(true).open(&path);
        file.map_err(|error| {
            let text = format!("cannot write to {}: {}", path.display(), reason(&error));
            io::Error::other(text)
        })
    }

    /// Describes the active job in this place. The result holds the lock on the file.
    pub(crate) fn set_active(&self, place: Place, name: &str) -> io::Result<File> {
        let pid = process::id();
        let file = place.active_file();
        let draft = self.paths.dir.join(format!("{file}-{pid}"));
        let path = self.paths.dir.join(file);
        let mut file = File::create(&draft)?;
        file.lock()?;
        write!(file, "{pid}\t{:.6}\t{name}", now())?;
        fs::rename(draft, path)?;
        Ok(file)
    }

    pub(crate) fn clear_active(&self, place: Place) {
        let _ = fs::remove_file(self.paths.dir.join(place.active_file()));
    }

    /// The text of a file in the folder, without the line end. For a ticket, this is the job name.
    pub(crate) fn read(&self, file: &str) -> String {
        let bytes = fs::read(self.paths.dir.join(file)).unwrap_or_default();
        String::from_utf8_lossy(&bytes)
            .trim_end_matches('\n')
            .to_string()
    }
}

/// Puts the tickets in the order in which the jobs run:
///
/// 1. the jobs that waited `MAX_WAIT`, normal and low
/// 2. the other normal jobs
/// 3. the other low jobs
///
/// In each group, the job that came first goes first.
fn sort(tickets: &mut [String], now: f64) {
    tickets.sort_by_cached_key(|id| {
        let mut parts = id.splitn(3, '-');
        let class = parts.next().unwrap_or_default().to_string();
        let time = parts.next().unwrap_or_default().to_string();
        let is_late = time.parse().is_ok_and(|time: f64| now - time >= MAX_WAIT);
        // All times have the same number of digits, so their texts have the right order.
        let group = if is_late { String::new() } else { class };
        (group, time, id.clone())
    });
}

/// The process number in the name of a ticket, or `None` if the file is not a ticket.
pub(crate) fn ticket_pid(id: &str) -> Option<i32> {
    let rest = id.strip_prefix("0-").or_else(|| id.strip_prefix("1-"))?;
    rest.rsplit_once('-')?.1.parse().ok()
}

/// The class and the time in the name of a ticket: true for a low job, and seconds since 1970.
pub(crate) fn ticket_start(id: &str) -> Option<(bool, f64)> {
    let mut parts = id.splitn(3, '-');
    Some((parts.next()? == "1", parts.next()?.parse().ok()?))
}

/// Tells if another open file holds the lock. The test uses a shared lock, so that two tests at the
/// same time do not see each other.
pub(crate) fn is_locked(file: &File) -> bool {
    matches!(file.try_lock_shared(), Err(TryLockError::WouldBlock))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sorts tickets with these classes and waits. Each wait is in seconds.
    fn sorted<const N: usize>(mut jobs: [(u8, f64); N]) -> [(u8, f64); N] {
        const NOW: f64 = 1_800_000_000.0;
        let id = |(class, wait): (u8, f64)| format!("{class}-{:017.6}-7", NOW - wait);
        let mut tickets = jobs.map(id);
        sort(&mut tickets, NOW);
        jobs.sort_by_key(|job| tickets.iter().position(|ticket| *ticket == id(*job)));
        jobs
    }

    #[test]
    fn normal_jobs_go_before_low_jobs_and_each_group_keeps_its_order() {
        assert_eq!(
            sorted([(1, 900.0), (0, 10.0), (1, 5.0), (0, 600.0)]),
            [(0, 600.0), (0, 10.0), (1, 900.0), (1, 5.0)]
        );
    }

    #[test]
    fn a_job_that_waited_20_minutes_goes_to_the_front() {
        assert_eq!(
            sorted([(0, 1199.0), (1, 1200.0)]),
            [(1, 1200.0), (0, 1199.0)]
        );
        assert_eq!(
            sorted([(1, 1199.0), (0, 1.0)]),
            [(0, 1.0), (1, 1199.0)],
            "the limit is not reached yet"
        );
        assert_eq!(
            sorted([(0, 1300.0), (0, 5.0), (1, 1250.0), (1, 6000.0)]),
            [(1, 6000.0), (0, 1300.0), (1, 1250.0), (0, 5.0)],
            "after the limit, only the time counts"
        );
    }

    #[test]
    fn only_tickets_have_a_process_number() {
        assert_eq!(ticket_pid("0-1797733603.952373-92960"), Some(92960));
        assert_eq!(ticket_pid("1-1797733603.952373-7"), Some(7));
        for other in [
            "lock",
            "active",
            "active-7",
            "beside-lock",
            "beside-active",
            "beside-active-7",
            "short-0-1797733603.952373-92960",
            "new-7",
            "events.jsonl",
            "2-1-7",
        ] {
            assert_eq!(ticket_pid(other), None, "{other}");
        }
    }
}
