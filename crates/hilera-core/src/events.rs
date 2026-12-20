//! The event log. Each job adds one JSON line when it is queued, starts and ends.

use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};

use crate::sys;

const DAY: f64 = 86_400.0;
/// A move keeps the jobs of the last 7 days in the log, because the dashboard shows these.
const KEEP: f64 = 7.0 * DAY;
/// A move starts when a job in the log is older than this. It is longer than `KEEP`, so that there
/// is one move per week and not one per job.
const MOVE: f64 = 14.0 * DAY;
/// After a move, the time that another process has to finish a write to the old file.
const SETTLE: Duration = Duration::from_secs(1);

/// The seconds since 1970, as in the ticket names and in the log.
pub fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// One good line of the log.
pub(crate) struct Event {
    pub id: String,
    pub time: f64,
    pub fields: Value,
}

impl Event {
    /// Returns `None` for a damaged line.
    pub fn parse(line: &[u8]) -> Option<Self> {
        // A command can contain bytes that are not UTF-8, and the Perl tool writes them as they are.
        let fields: Value = serde_json::from_str(&String::from_utf8_lossy(line)).ok()?;
        Some(Self {
            id: fields.get("id")?.as_str()?.to_string(),
            time: fields.get("t")?.as_f64()?,
            fields,
        })
    }
}

/// The part of `bytes` that ends with a line end. The rest is a line that is not complete yet.
pub(crate) fn complete_lines(bytes: &[u8]) -> &[u8] {
    let end = bytes.iter().rposition(|b| *b == b'\n').map_or(0, |n| n + 1);
    &bytes[..end]
}

/// Adds one line to the event log. A problem with the log must never stop a job, so this ignores
/// errors.
pub fn write(log: &Path, mut event: Value) {
    event["t"] = json!(now());
    let mut options = OpenOptions::new();
    options.append(true).create(true);
    sys::only_for_owner(&mut options);
    if let Ok(mut file) = options.open(log) {
        // One write for the whole line, so that the lines of two jobs do not mix.
        let _ = file.write_all(format!("{event}\n").as_bytes());
    }
}

/// Moves old jobs out of the log if it has jobs from more than 14 days ago. It returns the new
/// file with the old events, or `None` if there was nothing to do.
///
/// Other processes can write at any moment, and the Perl tool does not use a lock for that. So the
/// old file stays as it is and only gets a new name. A copy of its recent jobs takes its place in
/// one step. A process that opened the old file before that step still writes into a file that
/// stays. This function copies such late lines to the new log.
pub(crate) fn move_old(log: &Path, now: f64) -> io::Result<Option<PathBuf>> {
    // This comes before the open, because the open of a named pipe can wait forever.
    let found = fs::metadata(log)?;
    // The new log belongs to the user of this process. After a move by "sudo mac-queue", the jobs of
    // the normal user could not write to it. So only a job of the owner moves events.
    if !found.is_file() || !sys::is_own(&found) {
        return Ok(None);
    }
    let mut old = File::open(log)?;
    if !starts_before(&old, now - MOVE)? {
        return Ok(None);
    }
    // If the log is a link, the move must not replace the link.
    let log = &log.canonicalize()?;
    // Only one process moves events. The locks end when the files close.
    if old.try_lock().is_err() || !is_at(&old, log)? {
        return Ok(None);
    }
    old.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::new();
    old.read_to_end(&mut bytes)?;
    let lines = complete_lines(&bytes);
    let Some(recent) = recent_lines(lines, now) else {
        return Ok(None);
    };

    let draft = with_suffix(log, "new");
    let mut options = OpenOptions::new();
    options.append(true).create(true);
    sys::only_for_owner(&mut options);
    let mut new = options.open(&draft)?;
    new.try_lock()?;
    // A killed process can leave a draft.
    new.set_len(0)?;
    new.set_permissions(found.permissions())?;
    new.write_all(&recent)?;
    new.sync_all()?;

    let archive = link_archive(log)?;
    fs::rename(&draft, log)?;

    let mut copied = lines.len() as u64;
    let step = SETTLE / 10;
    for _ in 0..=10 {
        old.seek(SeekFrom::Start(copied))?;
        bytes.clear();
        old.read_to_end(&mut bytes)?;
        let late = complete_lines(&bytes);
        new.write_all(late)?;
        copied += late.len() as u64;
        thread::sleep(step);
    }
    Ok(Some(archive))
}

/// Tells if the first good line is from before `limit`. This is the fast test for most calls.
fn starts_before(log: &File, limit: f64) -> io::Result<bool> {
    for line in BufReader::new(log).split(b'\n') {
        if let Some(event) = Event::parse(&line?) {
            return Ok(event.time < limit);
        }
    }
    Ok(false)
}

/// The lines of the jobs that stay in the log, or `None` if no job is old enough for a move. All
/// lines of a job stay together. The last event of a job gives its age.
fn recent_lines(lines: &[u8], now: f64) -> Option<Vec<u8>> {
    struct Age {
        last: f64,
        pid: Option<i32>,
        ended: bool,
    }
    let mut ages: HashMap<String, Age> = HashMap::new();
    let mut events = Vec::new();
    for line in lines.split_inclusive(|b| *b == b'\n') {
        // A damaged line stays in the old file only.
        let Some(event) = Event::parse(line) else {
            continue;
        };
        let age = ages.entry(event.id.clone()).or_insert(Age {
            last: event.time,
            pid: None,
            ended: false,
        });
        age.last = age.last.max(event.time);
        age.pid = age.pid.or_else(|| pid(&event.fields));
        age.ended |= event.fields["event"] == "ended";
        events.push((event.id, line));
    }
    // A job that still waits or runs stays, whatever its age.
    let is_before = |age: &Age, limit: f64| {
        age.last < limit && (age.ended || !age.pid.is_some_and(sys::process_exists))
    };
    if !ages.values().any(|age| is_before(age, now - MOVE)) {
        return None;
    }
    ages.retain(|_, age| !is_before(age, now - KEEP));
    let recent = events.iter().filter(|(id, _)| ages.contains_key(id));
    Some(recent.flat_map(|(_, line)| line.iter().copied()).collect())
}

pub(crate) fn pid(fields: &Value) -> Option<i32> {
    fields["pid"].as_i64()?.try_into().ok()
}

/// Gives the log a second name with the first free number. The number does not give the order of the
/// files, because the user can delete some of them. The modification date does: it is the time of the
/// last event, and a new name does not change it.
fn link_archive(log: &Path) -> io::Result<PathBuf> {
    let mut number = 1;
    loop {
        let archive = with_suffix(log, &number.to_string());
        match fs::hard_link(log, &archive) {
            Ok(()) => return Ok(archive),
            // A process that was killed before the rename already gave the log this name.
            Err(_) if is_same(log, &archive) => return Ok(archive),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => number += 1,
            Err(error) => return Err(error),
        }
    }
}

/// Puts a word before the extension: "events.jsonl" becomes "events.1.jsonl".
fn with_suffix(log: &Path, word: &str) -> PathBuf {
    let mut name = log.file_stem().unwrap_or_default().to_os_string();
    name.push(".");
    name.push(word);
    if let Some(extension) = log.extension() {
        name.push(".");
        name.push(extension);
    }
    log.with_file_name(name)
}

fn is_same(one: &Path, other: &Path) -> bool {
    let id = |path| fs::metadata(path).map(|found| sys::file_id(&found));
    matches!((id(one), id(other)), (Ok(one), Ok(other)) if one == other)
}

fn is_at(file: &File, path: &Path) -> io::Result<bool> {
    Ok(sys::file_id(&file.metadata()?) == sys::file_id(&fs::metadata(path)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    const NOW: f64 = 1_800_000_000.0;

    fn line(event: &str, id: &str, days_ago: f64) -> String {
        // No process has this number.
        let t = NOW - days_ago * DAY;
        format!(
            "{}\n",
            json!({"event": event, "id": id, "t": t, "pid": i32::MAX})
        )
    }

    fn log(text: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.jsonl");
        fs::write(&path, text).unwrap();
        (dir, path)
    }

    #[test]
    fn a_move_keeps_the_recent_and_the_live_jobs() {
        let _guard = crate::test_guard::needs_locks();
        let own = std::process::id();
        let live = format!(
            "{}\n",
            json!({"event": "queued", "id": "live", "t": NOW - 20.0 * DAY, "pid": own})
        );
        let recent = [
            line("queued", "long", 7.5),
            live,
            line("ended", "long", 6.5),
            line("queued", "new", 1.0),
        ];
        let text = [
            "damaged\n".to_string(),
            line("queued", "old", 15.0),
            recent[0].clone(),
            line("ended", "old", 14.5),
            line("queued", "killed", 8.0),
            recent[1..].concat(),
        ]
        .concat();
        let (dir, path) = log(&text);

        let archive = move_old(&path, NOW).unwrap().unwrap();
        assert_eq!(
            archive,
            path.canonicalize()
                .unwrap()
                .with_file_name("events.1.jsonl")
        );
        assert_eq!(fs::read_to_string(&archive).unwrap(), text);
        assert_eq!(fs::read_to_string(&path).unwrap(), recent.concat());

        // The log now has nothing to move. A week later, the next number is in use.
        assert!(move_old(&path, NOW).unwrap().is_none());
        let next = move_old(&path, NOW + 8.0 * DAY).unwrap().unwrap();
        assert!(next.ends_with("events.2.jsonl"));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
    }

    #[test]
    fn a_log_without_jobs_older_than_14_days_stays() {
        let _guard = crate::test_guard::needs_locks();
        let text = line("queued", "a", 13.0) + &line("queued", "b", 1.0);
        let (dir, path) = log(&text);
        assert!(move_old(&path, NOW).unwrap().is_none());
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn the_modification_date_gives_the_order_of_the_old_files() {
        let _guard = crate::test_guard::needs_locks();
        let (dir, path) = log("");
        let modified = |path: &Path| fs::metadata(path).unwrap().modified().unwrap();
        let move_next = || {
            fs::write(&path, line("queued", "old", 15.0)).unwrap();
            let written = modified(&path);
            // The move ends more than a second later, so its own time is clearly different.
            let archive = move_old(&path, NOW).unwrap().unwrap();
            assert_eq!(modified(&archive), written);
            archive
        };
        let first = move_next();
        let second = move_next();
        fs::remove_file(&first).unwrap();
        let third = move_next();
        assert_eq!(third, first, "the free number is in use again");
        assert!(modified(&third) > modified(&second));
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
    }

    #[test]
    fn a_move_after_a_killed_move_uses_the_same_old_file() {
        let _guard = crate::test_guard::needs_locks();
        let (dir, path) = log(&line("queued", "old", 15.0));
        // The state after a kill between the link and the rename.
        link_archive(&path).unwrap();
        fs::write(with_suffix(&path, "new"), "a draft that is not complete").unwrap();
        let archive = move_old(&path, NOW).unwrap().unwrap();
        assert!(archive.ends_with("events.1.jsonl"));
        assert_eq!(fs::read_to_string(&path).unwrap(), "");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[cfg(unix)]
    #[test]
    fn a_move_keeps_the_permissions_of_the_log() {
        let _guard = crate::test_guard::needs_locks();
        use std::os::unix::fs::PermissionsExt;
        let (_dir, path) = log(&line("queued", "old", 15.0));
        for mode in [0o644, 0o600] {
            fs::write(&path, line("queued", "old", 15.0)).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            move_old(&path, NOW).unwrap().unwrap();
            let found = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(found & 0o777, mode);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_named_pipe_as_the_log_does_not_block() {
        let _guard = crate::test_guard::starts_processes();
        let dir = tempfile::tempdir().unwrap();
        let pipe = dir.path().join("pipe");
        let made = std::process::Command::new("mkfifo").arg(&pipe).status();
        assert!(made.unwrap().success());
        let (sender, result) = std::sync::mpsc::channel();
        thread::spawn(move || sender.send(move_old(&pipe, NOW).unwrap()));
        let moved = result.recv_timeout(Duration::from_secs(10));
        assert_eq!(moved.expect("the move does not wait"), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_the_log_stays_a_link() {
        let _guard = crate::test_guard::needs_locks();
        let (dir, path) = log(&line("queued", "old", 15.0));
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(move_old(&link, NOW).unwrap().is_some());
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(fs::read_to_string(&link).unwrap(), "");
    }

    #[test]
    fn a_move_loses_no_events_of_other_writers() {
        let _guard = crate::test_guard::needs_locks();
        for _ in 0..3 {
            let (_dir, path) = log("{\"event\":\"queued\",\"id\":\"old\",\"t\":1}\n");
            let stop = AtomicBool::new(false);
            let (moves, counts) = thread::scope(|scope| {
                let writers = [0, 1, 2, 3].map(|writer| {
                    let (path, stop) = (&path, &stop);
                    scope.spawn(move || {
                        let mut count = 0;
                        while !stop.load(Ordering::Relaxed) {
                            let id = format!("{writer}-{count}");
                            write(path, json!({"event": "queued", "id": id}));
                            count += 1;
                        }
                        count
                    })
                });
                thread::sleep(Duration::from_millis(20));
                // Two jobs end at the same time. Only one of them moves the events.
                let movers = [0, 1].map(|_| scope.spawn(|| move_old(&path, now()).unwrap()));
                let moves = movers.map(|mover| mover.join().unwrap());
                stop.store(true, Ordering::Relaxed);
                (moves, writers.map(|writer| writer.join().unwrap()))
            });
            assert_eq!(moves.iter().flatten().count(), 1);

            let mut found: Vec<_> = fs::read(&path)
                .unwrap()
                .split_inclusive(|b| *b == b'\n')
                .map(|line| Event::parse(line).expect("no line is damaged").id)
                .collect();
            let mut written: Vec<_> = (0..4)
                .flat_map(|writer| (0..counts[writer]).map(move |n| format!("{writer}-{n}")))
                .collect();
            assert!(written.len() > 100);
            found.sort();
            written.sort();
            assert!(found == written, "each event is in the new log one time");
        }
    }
}
