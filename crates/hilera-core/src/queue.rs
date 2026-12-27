use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process,
    time::SystemTime,
};

use serde_json::{Value, json};

use crate::{Paths, beside::FREE_MEMORY, events::now, reason, sys};

/// A job that waited this long goes to the front, in seconds. Without this limit, a low job can wait
/// as long as new normal jobs come.
const MAX_WAIT: f64 = 20.0 * 60.0;
/// The start of the name of a file that marks the ticket of a short job.
const MARK: &str = "short-";
/// The start of the name of a file with the facts about a waiting job.
const FACTS: &str = "facts-";

/// The folder that all `hilera` processes share.
///
/// - A ticket is a file for a waiting job. Its name is `<class>-<time>-<process>`. The class is 0 for
///   a normal job and 1 for a low job. The class and the time give the order.
///   Its process holds a file lock on it, and the system releases that lock when the process ends.
/// - `short-<ticket>` marks the ticket of a short job, which can run beside the active job. It is not
///   in the ticket, because older versions read the whole ticket as the name of the job.
/// - `facts-<ticket>` has the facts that decide if the job can run beside another one.
/// - `lock` is held while a job runs in the main place.
/// - `active` describes the job in the main place. Its process holds a file lock on it, as on a
///   ticket.
/// - `beside-lock` and `beside-active` are the same for the second place. The oldest versions do not
///   know these files, and use only the main place.
/// - `active-facts` and `beside-active-facts` have the facts about the active jobs. They are not in the
///   other files for the same reason as above.
///
/// An exclusive job holds both locks, so nothing can run beside it, also no job of an older version.
pub struct Queue {
    pub paths: Paths,
}

/// Where a job runs. Each place has one job at most.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Place {
    Main,
    /// A job starts here only while another one runs in the main place. It stays here if that job ends.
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
    /// The queue expects that it ends soon.
    pub is_short: bool,
    /// Empty if a job of an older version did not tell it.
    pub folder: String,
}

/// What other jobs must know about a job, to decide if two jobs can run at the same time.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Facts {
    /// It can run beside another job.
    pub beside: bool,
    /// It does that without a measurement of the computer.
    pub always: bool,
    pub short: bool,
    pub exclusive: bool,
    /// The available memory that it needs to start beside another job, in bytes.
    pub memory: u64,
    pub folder: String,
}

impl Facts {
    fn to_json(&self, pid: u32) -> String {
        json!({
            "pid": pid, "beside": self.beside, "always": self.always, "short": self.short, "exclusive": self.exclusive,
            "memory": self.memory, "folder": self.folder,
        })
        .to_string()
    }
}

/// The ticket of this process. It disappears when this value is dropped.
pub(crate) struct Ticket {
    pub id: String,
    path: PathBuf,
    mark: PathBuf,
    facts: PathBuf,
    _lock: File,
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_file(&self.mark);
        let _ = fs::remove_file(&self.facts);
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
        let pid = parts.next()?.parse().ok()?;
        // The file of an earlier job can still be there after a job of an older version starts.
        let facts = self.facts(&facts_file(place)).filter(|(of, _)| *of == pid);
        let active = ActiveJob {
            place,
            pid,
            is_alive: is_locked(&file),
            since: parts.next()?.parse().ok()?,
            name: parts.next()?.to_string(),
            // Older versions run only short jobs in the second place.
            is_short: facts
                .as_ref()
                .map_or(place == Place::Beside, |(_, facts)| facts.short),
            folder: facts.map_or_else(String::new, |(_, facts)| facts.folder),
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
            if let Some(ticket) = id.strip_prefix(MARK).or_else(|| id.strip_prefix(FACTS)) {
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

    /// The first of these tickets that can start in this place beside a job in this folder, with this
    /// available memory. `None` if no job can.
    pub(crate) fn first_beside<'a>(
        &self,
        tickets: &'a [String],
        place: Place,
        folder: &str,
        available: u64,
    ) -> Option<&'a String> {
        let jobs: Vec<_> = tickets
            .iter()
            .map(|id| (id, self.ticket_facts(id, place)))
            .collect();
        // If the main place is free, an exclusive job at the front takes it and waits there for the end
        // of the other job. Also a short job must then not take the place before it.
        let is_kept = |(_, facts): &(&String, Facts)| place == Place::Main && facts.exclusive;
        if jobs.first().is_some_and(is_kept) {
            return None;
        }
        first_beside(&jobs, folder, available, now())
    }

    fn ticket_facts(&self, id: &str, place: Place) -> Facts {
        // An older version has only the mark. It starts beside another job only in the second place.
        // Without this check, the new jobs would wait for it while the main place is free.
        let short = self.paths.dir.join(format!("{MARK}{id}")).exists();
        let facts = self.facts(&format!("{FACTS}{id}"));
        facts.map_or_else(
            || Facts {
                beside: short && place == Place::Beside,
                always: false,
                short,
                exclusive: false,
                memory: FREE_MEMORY,
                folder: String::new(),
            },
            |(_, facts)| facts,
        )
    }

    /// The facts in this file and the number of the process that wrote them.
    fn facts(&self, file: &str) -> Option<(i32, Facts)> {
        let bytes = fs::read(self.paths.dir.join(file)).ok()?;
        let value: Value = serde_json::from_slice(&bytes).ok()?;
        let facts = Facts {
            beside: value["beside"].as_bool()?,
            always: value["always"].as_bool()?,
            short: value["short"].as_bool()?,
            exclusive: value["exclusive"].as_bool()?,
            memory: value["memory"].as_u64()?,
            folder: value["folder"].as_str()?.to_string(),
        };
        Some((value["pid"].as_i64()?.try_into().ok()?, facts))
    }

    pub(crate) fn add_ticket(&self, name: &str, low: bool, facts: &Facts) -> io::Result<Ticket> {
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
            facts: self.paths.dir.join(format!("{FACTS}{id}")),
            id,
            path,
            _lock: file,
        };
        if facts.short {
            File::create(&ticket.mark)?;
        }
        fs::write(&ticket.facts, facts.to_json(pid))?;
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
    pub(crate) fn set_active(&self, place: Place, name: &str, facts: &Facts) -> io::Result<File> {
        let pid = process::id();
        // A new file replaces the old one in one step, also if the old one belongs to another user.
        let path = self.paths.dir.join(facts_file(place));
        let draft = self.paths.dir.join(format!("{}-{pid}", facts_file(place)));
        fs::write(&draft, facts.to_json(pid))?;
        fs::rename(draft, path)?;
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
        let _ = fs::remove_file(self.paths.dir.join(facts_file(place)));
    }

    /// The text of a file in the folder, without the line end. For a ticket, this is the job name.
    pub(crate) fn read(&self, file: &str) -> String {
        let bytes = fs::read(self.paths.dir.join(file)).unwrap_or_default();
        String::from_utf8_lossy(&bytes)
            .trim_end_matches('\n')
            .to_string()
    }
}

fn facts_file(place: Place) -> String {
    format!("{}-facts", place.active_file())
}

/// Short jobs come first, because they end soon. A longer job can pass a job that does not fit, but
/// not an exclusive job and no job that waited `MAX_WAIT`. Without this rule, such a job could wait
/// forever.
fn first_beside<'a>(
    jobs: &[(&'a String, Facts)],
    folder: &str,
    available: u64,
    now: f64,
) -> Option<&'a String> {
    let fits = |facts: &Facts| facts.beside && (facts.always || facts.memory <= available);
    if let Some((id, _)) = jobs.iter().find(|(_, facts)| facts.short && fits(facts)) {
        return Some(id);
    }
    for (id, facts) in jobs {
        if !facts.short && fits(facts) && !share_files(folder, &facts.folder) {
            return Some(id);
        }
        let is_late = ticket_start(id).is_some_and(|(_, time)| now - time >= MAX_WAIT);
        if facts.exclusive || is_late {
            return None;
        }
    }
    None
}

/// Tells if one folder is the other one or contains it. Two jobs there can change the same files. An
/// empty text is an unknown folder, so the answer is then true.
fn share_files(a: &str, b: &str) -> bool {
    Path::new(a).starts_with(b) || Path::new(b).starts_with(a)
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

    fn facts(folder: &str) -> Facts {
        Facts {
            beside: true,
            always: false,
            short: false,
            exclusive: false,
            memory: 2,
            folder: folder.into(),
        }
    }

    /// The place in the queue of the job that can start beside a job in "/a". Each wait is in seconds.
    fn first(jobs: &[(f64, Facts)], available: u64) -> Option<usize> {
        const NOW: f64 = 1_800_000_000.0;
        let ids: Vec<_> = jobs
            .iter()
            .map(|(wait, _)| format!("0-{:017.6}-7", NOW - wait))
            .collect();
        let jobs: Vec<_> = ids
            .iter()
            .zip(jobs.iter().map(|job| job.1.clone()))
            .collect();
        let first = first_beside(&jobs, "/a", available, NOW)?;
        ids.iter().position(|id| id == first)
    }

    #[test]
    fn a_job_that_fits_passes_the_jobs_that_do_not_fit() {
        let big = Facts {
            memory: 9,
            ..facts("/b")
        };
        let never = Facts {
            beside: false,
            ..facts("/b")
        };
        let jobs = [
            (9.0, big),
            (8.0, never),
            (7.0, facts("/a")),
            (6.0, facts("/c")),
            (5.0, facts("/d")),
        ];
        assert_eq!(first(&jobs, 2), Some(3));
        assert_eq!(first(&jobs, 9), Some(0));
        assert_eq!(first(&jobs, 1), None);
    }

    #[test]
    fn a_job_without_a_measurement_passes_the_jobs_that_need_one() {
        let always = Facts {
            always: true,
            ..facts("/c")
        };
        let jobs = [(9.0, facts("/b")), (8.0, always)];
        assert_eq!(first(&jobs, 0), Some(1));
        assert_eq!(first(&jobs, 2), Some(0));
        let jobs = [(1200.0, facts("/b")), jobs[1].clone()];
        assert_eq!(first(&jobs, 0), None, "the first job waited 20 minutes");
    }

    #[test]
    fn a_job_of_an_older_version_starts_beside_another_one_only_in_the_second_place() {
        let dir = tempfile::tempdir().unwrap();
        let queue = Queue::open(Paths {
            dir: dir.path().into(),
            log: dir.path().join("events.jsonl"),
        });
        let tickets = ["0-1797733603.952373-7".to_string()];
        fs::write(dir.path().join(format!("{MARK}{}", tickets[0])), "").unwrap();
        let first = |place| queue.first_beside(&tickets, place, "/a", FREE_MEMORY);
        assert_eq!(first(Place::Beside), Some(&tickets[0]));
        assert_eq!(first(Place::Main), None);
    }

    #[test]
    fn no_job_takes_the_main_place_before_an_exclusive_job_at_the_front() {
        let dir = tempfile::tempdir().unwrap();
        let queue = Queue::open(Paths {
            dir: dir.path().into(),
            log: dir.path().join("events.jsonl"),
        });
        let tickets = ["0-1797733603.952373-7", "0-1797733604.952373-8"].map(String::from);
        let exclusive = Facts {
            beside: false,
            exclusive: true,
            ..facts("/b")
        };
        let short = Facts {
            short: true,
            ..facts("/c")
        };
        for (id, facts) in tickets.iter().zip([exclusive, short]) {
            fs::write(dir.path().join(format!("{FACTS}{id}")), facts.to_json(7)).unwrap();
        }
        let first = |tickets, place| queue.first_beside(tickets, place, "/a", 2);
        assert_eq!(first(&tickets, Place::Main), None);
        assert_eq!(first(&tickets, Place::Beside), Some(&tickets[1]));
        assert_eq!(first(&tickets[1..], Place::Main), Some(&tickets[1]));
    }

    #[test]
    fn only_a_short_job_passes_an_exclusive_job_and_a_job_that_waited_20_minutes() {
        let exclusive = Facts {
            beside: false,
            exclusive: true,
            ..facts("/b")
        };
        let short = Facts {
            short: true,
            ..facts("/a")
        };
        for (wait, before) in [(9.0, exclusive), (1200.0, facts("/a"))] {
            let mut jobs = vec![(wait, before), (5.0, facts("/c"))];
            assert_eq!(first(&jobs, 2), None);
            jobs.push((1.0, short.clone()));
            assert_eq!(first(&jobs, 2), Some(2));
        }
        assert_eq!(first(&[(1200.0, facts("/b"))], 2), Some(0));
        assert_eq!(
            first(&[(1199.0, facts("/a")), (5.0, facts("/c"))], 2),
            Some(1)
        );
    }

    #[test]
    fn a_folder_shares_its_files_with_the_folders_in_it() {
        assert!(share_files("/a", "/a"));
        assert!(share_files("/a", "/a/b"));
        assert!(share_files("/a/b", "/a"));
        assert!(share_files("", "/a"), "nobody knows the folder");
        assert!(!share_files("/a", "/ab"));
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
            "facts-0-1797733603.952373-92960",
            "active-facts",
            "new-7",
            "events.jsonl",
            "2-1-7",
        ] {
            assert_eq!(ticket_pid(other), None, "{other}");
        }
    }
}
