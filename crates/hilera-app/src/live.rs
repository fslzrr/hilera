//! The facts of the queue, always up to date. A thread finds them, so that a slow disk or a slow
//! "ps" never stops the window.

use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::Path,
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::{Duration, Instant, SystemTime},
};

use futures::{
    StreamExt,
    channel::mpsc::{UnboundedSender, unbounded},
};
use gpui::{App, Entity, Global, prelude::*};
use hilera_core::{
    Paths,
    dashboard::{Dashboard, Snapshot},
    reason,
};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};

/// How often the thread measures the computer and looks for heavy work outside the queue.
const MEASURE: Duration = Duration::from_secs(5);
/// The start or the end of a job changes more than one file. The thread waits for all of them.
const SETTLE: Duration = Duration::from_millis(50);

/// The facts of the queue as a GPUI model. It exists also when no window is open.
pub struct Live {
    /// `None` until the first facts come.
    pub snapshot: Option<Snapshot>,
    /// Why the queue cannot be read now.
    pub error: Option<String>,
}

struct Shared(Entity<Live>);
impl Global for Shared {}

type Update = Result<Snapshot, String>;

impl Live {
    /// Starts the thread. Call it one time.
    pub fn start(paths: Paths, cx: &mut App) {
        let live = cx.new(|_| Self {
            snapshot: None,
            error: None,
        });
        cx.set_global(Shared(live.clone()));
        let (updates, mut received) = unbounded();
        thread::spawn(move || collect(paths, &updates));
        cx.spawn(async move |cx| {
            while let Some(update) = received.next().await {
                live.update(cx, |live, cx| {
                    match update {
                        Ok(snapshot) => {
                            live.snapshot = Some(snapshot);
                            live.error = None;
                        }
                        Err(error) => live.error = Some(error),
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Uses these facts and starts no thread.
    #[cfg(test)]
    pub fn set(snapshot: Snapshot, cx: &mut App) {
        let live = cx.new(|_| Self {
            snapshot: Some(snapshot),
            error: None,
        });
        cx.set_global(Shared(live));
    }

    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<Shared>().0.clone()
    }
}

/// Sends the facts each time that they change, until nobody receives them.
fn collect(paths: Paths, updates: &UnboundedSender<Update>) {
    let (changed, changes) = mpsc::channel();
    let mut dashboard = Dashboard::new(paths.clone());
    // If the system cannot watch the files, the changes come with the next measurement.
    let mut watch = Watch::new(paths, changed);
    let mut measured: Option<Instant> = None;
    loop {
        let must_measure = measured.is_none_or(|at| at.elapsed() >= MEASURE);
        if must_measure {
            watch.renew();
        }
        let jobs = dashboard.update_jobs();
        let has_failed = jobs.is_err();
        let update = match jobs {
            Ok(true) => Some(Ok(dashboard.snapshot().clone())),
            Ok(false) => None,
            Err(error) => Some(Err(reason(&error))),
        };
        if update.is_some_and(|update| updates.unbounded_send(update).is_err()) {
            return;
        }
        if must_measure {
            measured = Some(Instant::now());
            dashboard.measure();
            let is_lost = !has_failed
                && updates
                    .unbounded_send(Ok(dashboard.snapshot().clone()))
                    .is_err();
            if is_lost {
                return;
            }
        }
        let rest = measured.map_or(MEASURE, |at| MEASURE.saturating_sub(at.elapsed()));
        wait(&changes, rest);
    }
}

/// Waits for a change of the files, but not longer than `limit`.
fn wait(changes: &Receiver<()>, limit: Duration) {
    if changes.recv_timeout(limit).is_ok() {
        thread::sleep(SETTLE);
        while changes.try_recv().is_ok() {}
    }
}

/// Sends a message for each change in the folder of the queue and in the folder of the log.
struct Watch {
    paths: Paths,
    changed: Sender<()>,
    watcher: Option<RecommendedWatcher>,
    /// The folders that `watcher` watches.
    folders: [Option<Folder>; 2],
}

/// The numbers of a folder and the time when it was made. If somebody deletes a folder and makes it
/// again, the new one can have the same numbers.
type Folder = (u64, u64, Option<SystemTime>);

impl Watch {
    fn new(paths: Paths, changed: Sender<()>) -> Self {
        Self {
            paths,
            changed,
            watcher: None,
            folders: [None; 2],
        }
    }

    /// Starts to watch the folders. It does nothing if it watches them already. After somebody
    /// deleted a folder, the system does not watch the new folder with the same name.
    fn renew(&mut self) {
        let log = self.paths.log.parent().unwrap_or(Path::new("."));
        let paths = [self.paths.dir.as_path(), log];
        let mut folders = paths.map(folder);
        if self.watcher.is_some() && self.folders == folders {
            return;
        }
        let changed = self.changed.clone();
        let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            // On Linux, a read is an event too. This app reads the files, so it must ignore these.
            if !event.is_ok_and(|event| matches!(event.kind, EventKind::Access(_))) {
                let _ = changed.send(());
            }
        });
        self.watcher = watcher.ok();
        let Some(watcher) = &mut self.watcher else {
            return;
        };
        // One of the folders can be missing. The other one is still useful.
        for (n, path) in paths.into_iter().enumerate() {
            let is_second_name = n == 1 && paths[0] == paths[1];
            if !is_second_name && watcher.watch(path, RecursiveMode::NonRecursive).is_err() {
                // The next call tries it again if the folder exists.
                folders[n] = None;
            }
        }
        self.folders = folders;
    }
}

fn folder(path: &Path) -> Option<Folder> {
    let data = fs::metadata(path).ok()?;
    Some((data.dev(), data.ino(), data.created().ok()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::TryRecvError;

    #[test]
    fn a_change_of_the_queue_or_the_log_comes_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().canonicalize().unwrap();
        let paths = Paths {
            dir: dir.join("queue"),
            log: dir.join("events.jsonl"),
        };
        fs::create_dir(&paths.dir).unwrap();
        let (changed, changes) = mpsc::channel();
        let mut watch = Watch::new(paths.clone(), changed);
        watch.renew();
        let limit = Duration::from_secs(20);
        let quiet = || {
            while changes.recv_timeout(Duration::from_millis(500)).is_ok() {}
        };
        quiet();
        fs::write(paths.dir.join("active"), "a").unwrap();
        changes.recv_timeout(limit).expect("the queue changed");
        quiet();
        fs::write(&paths.log, "a").unwrap();
        changes.recv_timeout(limit).expect("the log changed");
        quiet();
        fs::read(&paths.log).unwrap();
        fs::read_dir(&paths.dir).unwrap().count();
        thread::sleep(Duration::from_millis(500));
        assert_eq!(changes.try_recv(), Err(TryRecvError::Empty), "only a read");

        fs::remove_dir_all(&paths.dir).unwrap();
        watch.renew();
        quiet();
        fs::write(&paths.log, "b").unwrap();
        changes
            .recv_timeout(limit)
            .expect("the log changed while the queue folder was missing");
        fs::create_dir(&paths.dir).unwrap();
        watch.renew();
        quiet();
        fs::write(paths.dir.join("active"), "b").unwrap();
        changes.recv_timeout(limit).expect("the new folder changed");
    }

    #[test]
    fn the_thread_sends_the_facts_and_each_change() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            dir: dir.path().into(),
            log: dir.path().join("events.jsonl"),
        };
        let log = paths.log.clone();
        let (updates, mut received) = unbounded();
        let thread = thread::spawn(move || collect(paths, &updates));
        let mut next = || {
            futures::executor::block_on(received.next())
                .unwrap()
                .unwrap()
        };
        assert_eq!(next().computer.len(), 0);
        assert_eq!(next().computer.len(), 1);

        // No process has this number, so this job was killed.
        let now = hilera_core::now();
        let pid = i32::MAX;
        let event = format!(
            "{{\"event\": \"queued\", \"id\": \"1\", \"t\": {now}, \"pid\": {pid}, \"name\": \"a job\"}}\n"
        );
        fs::write(log, event).unwrap();
        let snapshot = next();
        assert_eq!(snapshot.finished[0].name, "a job");
        assert_eq!(
            snapshot.computer.len(),
            1,
            "it came before the next measurement"
        );

        drop(received);
        // The next measurement sees that nobody receives the facts.
        thread.join().unwrap();
    }
}
